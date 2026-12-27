//! What a project adds to a chat (spec sections 4.3 and 4.5). Tauri-free, no note bodies:
//!
//! - the **source manifest**: per `inclusions` entry the kind, a label, a count and up to 20
//!   sample paths (the most recently changed first, with their day), capped overall, resolved
//!   through a [`SourceIndex`] (the window's vault index, the folder walk while it is not ready, a
//!   fake in tests); built once per spawn ([`SpawnSources`]), no per-send diff is sent yet;
//! - the **instruction audit**: the CLI loads `CLAUDE.md` from the working directory and every
//!   parent, falling back to `AGENTS.md` in a directory without one. An `AGENTS.md` is
//!   "shadowed" (and Writer injects its text through `--append-system-prompt`) only when its
//!   directory also holds a `CLAUDE.md` that does not import it, or the CLI is older than the
//!   verified version, or the setting forces `always`;
//! - [`build`], which assembles the appended system prompt from both.
//!
//! Writer never creates or edits a `CLAUDE.md`.

use super::events::{AgentPermissionMode, ProjectSource};
use super::mcp_wiring::ToolsAdapter;
use super::ports::{InjectAgentsMd, ProjectPort, SpawnContext};
use super::project::{self, ProjectDetail, ProjectUpdate, AGENTS_FILE, CLAUDE_FILE};
use super::roles::Rendered;
use super::skills_wiring::SkillsAdapter;
use super::tool_route::Route;
use super::writer_prompt::{self, MemoryNote};
use crate::index::{FileFilter, FileOrder, Index};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Samples listed per source.
pub const SAMPLES_PER_SOURCE: usize = 20;
/// Sample paths listed over all sources; the rest is "and N more".
pub const MAX_LISTED_PATHS: usize = 100;
/// Inline injection cap for an `AGENTS.md`; larger files are referenced by path.
pub const MAX_INJECT_BYTES: u64 = 64 * 1024;
/// Rows fetched per source (newest first) so exclusions can be applied before sampling.
const FETCH_ROWS: usize = 500;
/// The one wider fetch when exclusions left fewer than [`SAMPLES_PER_SOURCE`] of the first
/// [`FETCH_ROWS`]: the bound of a source's rows ever read.
const FETCH_ROWS_WIDE: usize = 5_000;
/// Rows fetched for a note source (matches of one file name).
const NOTE_ROWS: usize = 200;
/// The first CLI version where the `AGENTS.md` fallback was verified (spec A.6).
pub const VERIFIED_CLI: (u32, u32, u32) = (2, 1, 325);

// -------------------------------------------------------------------------------------------
// Index port

#[derive(Debug, Clone, PartialEq)]
pub enum SourceQuery {
    /// Every listed file inside a vault-relative folder (recursive), newest first.
    Folder(String),
    /// Files carrying a tag (nested tags included), newest first.
    Tag(String),
    /// Files whose frontmatter defines the property (the value is not queryable here), newest
    /// first.
    HasProperty(String),
    /// Notes whose file name equals `name` (with `.md`), or whose path equals it, by path.
    Note(String),
}

/// One matching file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SourceFile {
    /// Vault-relative.
    pub path: String,
    /// Last modification, epoch milliseconds (UTC); `None` when the file system has none.
    pub mtime_ms: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct QueryHits {
    /// Matches before the row limit.
    pub total: usize,
    /// Up to the asked limit, in the query's order.
    pub files: Vec<SourceFile>,
    /// What the agent should know about the count: the walk stopped at its cap, or the folder
    /// is a link the vault's listings do not follow.
    pub warning: Option<String>,
}

/// Read-only view of the vault the manifest needs. Both implementations list what the one
/// visibility policy lists (`code_files::rel_is_listed`) and order folder, tag and property
/// matches by modification time, newest first, ties by path, files without one last.
pub trait SourceIndex {
    fn query(&self, q: &SourceQuery, limit: usize) -> Result<QueryHits, String>;
    /// Can it answer for the vault at `root` (canonical) now? The vault index is not ready during
    /// its first build, closed after a vault switch, and serves one vault.
    fn serves(&self, _root: &Path) -> bool {
        true
    }
}

/// Newest first, ties by path, no time last: the order of every source but a note.
fn newest_first(files: &mut [SourceFile]) {
    files.sort_by(|a, b| {
        b.mtime_ms
            .cmp(&a.mtime_ms)
            .then_with(|| a.path.cmp(&b.path))
    });
}

impl SourceIndex for Index {
    fn query(&self, q: &SourceQuery, limit: usize) -> Result<QueryHits, String> {
        if let SourceQuery::Note(p) = q {
            return note_on_index(self, p);
        }
        let mut f = FileFilter {
            listed_only: true,
            order: FileOrder::Mtime,
            descending: true,
            limit: Some(limit.min(u32::MAX as usize) as u32),
            ..Default::default()
        };
        match q {
            SourceQuery::Folder(p) => f.folder = Some(p.clone()),
            SourceQuery::Tag(t) => f.tag = Some(t.clone()),
            SourceQuery::HasProperty(p) => f.has_property = Some(p.clone()),
            SourceQuery::Note(_) => unreachable!("answered above"),
        }
        let page = self.query_files(&f).map_err(|e| e.to_string())?;
        let total = page.total.max(0) as usize;
        let warning = match q {
            SourceQuery::Folder(p) if total == 0 => linked_folder(self.root(), p),
            _ => None,
        };
        Ok(QueryHits {
            total,
            files: page.rows.into_iter().map(source_file).collect(),
            warning,
        })
    }

    fn serves(&self, root: &Path) -> bool {
        self.is_ready() && !self.is_closed() && self.root().canonicalize().is_ok_and(|r| r == root)
    }
}

/// An index row as a [`SourceFile`] (the index stores 0 for a file without a modification time).
fn source_file(r: crate::index::FileRow) -> SourceFile {
    SourceFile {
        path: r.path,
        mtime_ms: (r.mtime > 0).then_some(r.mtime),
    }
}

/// A note source on the index: the files of exactly that name (`Index::find_files_by_name`), or
/// that path when the source has a `/`, listed ones only, by path.
fn note_on_index(index: &Index, p: &str) -> Result<QueryHits, String> {
    let name = p.rsplit('/').next().unwrap_or(p);
    let mut files = Vec::new();
    for path in index
        .find_files_by_name(name, None)
        .map_err(|e| e.to_string())?
        .into_iter()
        // listed ones first, so hidden namesakes never use up the candidates
        .filter(|x| is_note_match(x, p) && crate::code_files::rel_is_listed(Path::new(x)))
        .take(NOTE_ROWS)
    {
        // its row, for the modification time and the listing rule
        let (folder, _) = path.rsplit_once('/').unwrap_or(("", &path));
        let page = index
            .query_files(&FileFilter {
                folder: Some(folder.to_string()),
                direct_only: true,
                name_contains: Some(name.to_string()),
                listed_only: true,
                ..Default::default()
            })
            .map_err(|e| e.to_string())?;
        files.extend(
            page.rows
                .into_iter()
                .filter(|r| r.path == path)
                .map(source_file),
        );
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(QueryHits {
        total: files.len(),
        files,
        warning: None,
    })
}

/// Does the vault-relative `path` answer the note source `p` (its path, or its file name)?
fn is_note_match(path: &str, p: &str) -> bool {
    path == p
        || (!p.contains('/')
            && path
                .rsplit('/')
                .next()
                .is_some_and(|n| n.eq_ignore_ascii_case(p)))
}

/// The [`SourceIndex`] for a spawn while the vault index cannot answer: one walk of the vault with
/// the index's own walker (`index::walk_builder_with`: `.gitignore`, the visibility policy, links
/// never followed), kept to the listed files the project's sources can match, done once on the
/// first query. A query filters the kept paths, then reads the modification time of the matches
/// only, once per file. Tags and properties answer `Err`, which the manifest shows as "not
/// counted" and leaves for the agent's `writer` CLI skills. The walk is bounded twice, by the
/// files it keeps ([`WALK_MAX_FILES`]) and by the entries it visits ([`WALK_MAX_ENTRIES`], so a
/// tree of empty folders or unlisted files cannot hold a chat's start); a stopped walk says so.
#[derive(Debug)]
pub struct FsSourceIndex {
    root: std::path::PathBuf,
    /// The sources the walk keeps files for (`None`: every listed file).
    scope: Option<Vec<SourceQuery>>,
    caps: (usize, usize),
    walked: std::cell::OnceCell<Walked>,
    /// Modification times read so far, by path.
    times: std::cell::RefCell<std::collections::HashMap<String, Option<i64>>>,
}

#[derive(Debug, Default)]
struct Walked {
    paths: Vec<String>,
    capped: bool,
}

/// Files the fallback walk keeps.
pub const WALK_MAX_FILES: usize = 50_000;
/// Entries (folders and files, listed or not) the fallback walk visits.
pub const WALK_MAX_ENTRIES: usize = 200_000;
/// What a source resolved by a stopped walk says.
const WALK_PARTIAL: &str = "counted in part of the vault only: the walk stopped early";

/// The warning of a folder source reached through a link: the listings do not follow it. The path
/// is read one folder at a time from the vault root, and nothing below the first link is looked at.
fn linked_folder(root: &Path, folder: &str) -> Option<String> {
    let mut at = root.to_path_buf();
    for part in folder.split('/').filter(|p| !p.is_empty()) {
        at.push(part);
        let meta = std::fs::symlink_metadata(&at).ok()?;
        if meta.file_type().is_symlink() {
            return Some("linked folder, not followed".to_string());
        }
        if !meta.is_dir() {
            return None;
        }
    }
    None
}

/// Can a file at `rel` answer one of `scope`'s sources?
fn in_scope(scope: &[SourceQuery], rel: &str) -> bool {
    scope.iter().any(|q| match q {
        SourceQuery::Folder(p) => rel.starts_with(&format!("{}/", p.trim_matches('/'))),
        SourceQuery::Note(p) => is_note_match(rel, p),
        SourceQuery::Tag(_) | SourceQuery::HasProperty(_) => false,
    })
}

impl FsSourceIndex {
    /// A walk that keeps every listed file.
    pub fn new(root: std::path::PathBuf) -> Self {
        Self {
            root,
            scope: None,
            caps: (WALK_MAX_FILES, WALK_MAX_ENTRIES),
            walked: Default::default(),
            times: Default::default(),
        }
    }

    /// A walk that keeps only the files `sources` can match, so unrelated files never use up the
    /// cap.
    pub fn for_sources(root: std::path::PathBuf, sources: Vec<SourceQuery>) -> Self {
        Self {
            scope: Some(sources),
            ..Self::new(root)
        }
    }

    #[cfg(test)]
    fn with_caps(mut self, files: usize, entries: usize) -> Self {
        self.caps = (files, entries);
        self
    }

    fn walked(&self) -> &Walked {
        self.walked.get_or_init(|| {
            let policy = crate::code_files::policy();
            let (max_files, max_entries) = self.caps;
            let mut out = Walked::default();
            let walk = crate::index::walk_builder_with(&self.root, policy.clone()).build();
            for (seen, e) in walk.flatten().enumerate() {
                if seen == max_entries {
                    out.capped = true;
                    break;
                }
                if !e.file_type().is_some_and(|t| t.is_file()) {
                    continue;
                }
                let Some(rel) = e
                    .path()
                    .strip_prefix(&self.root)
                    .ok()
                    .and_then(crate::index::paths::rel_to_string)
                else {
                    continue;
                };
                if self.scope.as_deref().is_some_and(|s| !in_scope(s, &rel))
                    || !crate::code_files::rel_is_listed_with(&policy, Path::new(&rel))
                {
                    continue;
                }
                if out.paths.len() == max_files {
                    out.capped = true;
                    break;
                }
                out.paths.push(rel);
            }
            out
        })
    }

    fn mtime(&self, rel: &str) -> Option<i64> {
        *self
            .times
            .borrow_mut()
            .entry(rel.to_string())
            .or_insert_with(|| {
                crate::index::ms(
                    std::fs::symlink_metadata(self.root.join(rel)).and_then(|m| m.modified()),
                )
            })
    }

    /// The matches of `keep` among the walked files, each with its modification time.
    fn matching(&self, keep: impl Fn(&str) -> bool) -> (Vec<SourceFile>, bool) {
        let walked = self.walked();
        let files = walked
            .paths
            .iter()
            .filter(|p| keep(p))
            .map(|p| SourceFile {
                mtime_ms: self.mtime(p),
                path: p.clone(),
            })
            .collect();
        (files, walked.capped)
    }
}

impl SourceIndex for FsSourceIndex {
    fn query(&self, q: &SourceQuery, limit: usize) -> Result<QueryHits, String> {
        let (mut files, capped) = match q {
            SourceQuery::Folder(p) => {
                let prefix = format!("{}/", p.trim_matches('/'));
                let (mut all, capped) = self.matching(|x| x.starts_with(&prefix));
                newest_first(&mut all);
                (all, capped)
            }
            SourceQuery::Note(p) => {
                let (mut all, capped) = self.matching(|x| is_note_match(x, p));
                all.sort_by(|a, b| a.path.cmp(&b.path));
                (all, capped)
            }
            SourceQuery::Tag(_) | SourceQuery::HasProperty(_) => {
                return Err("resolve with the writer CLI".into())
            }
        };
        let total = files.len();
        files.truncate(limit);
        let warning = if capped {
            Some(WALK_PARTIAL.to_string())
        } else {
            match q {
                SourceQuery::Folder(p) if total == 0 => linked_folder(&self.root, p),
                _ => None,
            }
        };
        Ok(QueryHits {
            total,
            files,
            warning,
        })
    }
}

// -------------------------------------------------------------------------------------------
// Manifest

/// One sample of a source: a path and the local day it last changed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ManifestSample {
    pub path: String,
    /// Local `YYYY-MM-DD` of the last modification; `None` when the file has no time.
    pub modified: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ManifestEntry {
    /// `folder`, `note`, `tag`, `property`, `url`.
    pub kind: String,
    pub label: String,
    /// `None` when the source could not be resolved (see `warning`).
    pub count: Option<usize>,
    /// The count with what is counted ("3 files", "1 note"), the one wording of the agent's text
    /// and the project home; `None` with `count`.
    pub count_text: Option<String>,
    /// The most recently changed matches first.
    pub samples: Vec<ManifestSample>,
    pub warning: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub entries: Vec<ManifestEntry>,
    /// Sample paths that did not fit under [`MAX_LISTED_PATHS`].
    pub more: usize,
    pub exclusions: Vec<String>,
    /// Unrecognised entries, shown to the user and mentioned to the agent verbatim.
    pub unsupported: Vec<String>,
    pub web_urls: Vec<String>,
    pub youtube_urls: Vec<String>,
}

/// The vault-relative path of `name` in the vault-relative folder `dir` (`""` is the root).
fn in_folder(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

fn is_excluded(path: &str, excluded_folders: &[String], excluded_notes: &[String]) -> bool {
    excluded_notes.iter().any(|n| n == path)
        || excluded_folders
            .iter()
            .any(|f| path == f || path.starts_with(&format!("{f}/")))
}

/// What a source counts, singular and plural.
#[derive(Clone, Copy)]
struct Unit(&'static str, &'static str);

/// Any listed file: a folder lists every kind; tags and properties are on any file the index
/// reads frontmatter from (notes and drawing notes).
const FILES: Unit = Unit("file", "files");
const NOTES: Unit = Unit("note", "notes");

fn count_text(n: usize, unit: Unit) -> String {
    format!("{n} {}", if n == 1 { unit.0 } else { unit.1 })
}

/// How one kind of source is shown and resolved.
struct Described {
    kind: &'static str,
    label: String,
    query: Option<SourceQuery>,
    warning: Option<String>,
    unit: Unit,
}

fn describe(src: &ProjectSource) -> Described {
    let (kind, label, query, warning, unit) = match src {
        ProjectSource::Folder { path, .. } => (
            "folder",
            format!("{path}/"),
            Some(SourceQuery::Folder(path.clone())),
            None,
            FILES,
        ),
        ProjectSource::Note { path, .. } => (
            "note",
            path.clone(),
            Some(SourceQuery::Note(path.clone())),
            None,
            NOTES,
        ),
        ProjectSource::Tag { tag, .. } => (
            "tag",
            format!("#{tag}"),
            Some(SourceQuery::Tag(tag.clone())),
            None,
            FILES,
        ),
        ProjectSource::Property { name, value, .. } => (
            "property",
            match value {
                Some(v) => format!("{name}:{v}"),
                None => format!("{name}:*"),
            },
            Some(SourceQuery::HasProperty(name.clone())),
            value.as_ref().map(|_| {
                "counted by property name only; the agent should filter by value".to_string()
            }),
            FILES,
        ),
        ProjectSource::Url { url, .. } => ("url", url.clone(), None, None, FILES),
    };
    Described {
        kind,
        label,
        query,
        warning,
        unit,
    }
}

/// An entry that carries no count (a URL, or a source that could not be resolved).
fn uncounted(d: Described, warning: Option<String>) -> ManifestEntry {
    ManifestEntry {
        kind: d.kind.into(),
        label: d.label,
        count: None,
        count_text: None,
        samples: vec![],
        warning,
    }
}

/// Resolve the project's inclusions against the index into a [`Manifest`]. Exclusions of folder
/// and note shape remove paths, and so does the project's own `project.md` (rewritten at every
/// chat start); tag and property exclusions are listed for the agent but not applied to counts.
/// Samples are the most recently changed matches; `day` turns a modification time (epoch ms) into
/// the day shown (`local_time::local_day` in the app).
pub fn build_manifest(
    project: &ProjectDetail,
    index: &dyn SourceIndex,
    day: &dyn Fn(i64) -> String,
) -> Manifest {
    let mut excluded_folders = Vec::new();
    let mut excluded_notes = vec![in_folder(&project.info.path, project::PROJECT_FILE)];
    let mut exclusions = Vec::new();
    for e in &project.info.exclusions {
        match e {
            ProjectSource::Folder { path, raw } => {
                excluded_folders.push(path.clone());
                exclusions.push(raw.clone());
            }
            ProjectSource::Note { path, raw } => {
                excluded_notes.push(path.clone());
                exclusions.push(raw.clone());
            }
            ProjectSource::Tag { raw, .. }
            | ProjectSource::Property { raw, .. }
            | ProjectSource::Url { raw, .. } => exclusions.push(raw.clone()),
        }
    }
    let keep = |hits: &QueryHits| -> Vec<SourceFile> {
        hits.files
            .iter()
            .filter(|f| !is_excluded(&f.path, &excluded_folders, &excluded_notes))
            .cloned()
            .collect()
    };
    let mut entries = Vec::new();
    let mut listed = 0usize;
    let mut more = 0usize;
    for src in &project.info.inclusions {
        let d = describe(src);
        let Some(query) = d.query.clone() else {
            entries.push(uncounted(d, None));
            continue;
        };
        let limit = if matches!(query, SourceQuery::Note(_)) {
            NOTE_ROWS
        } else {
            FETCH_ROWS
        };
        let resolved = index.query(&query, limit).and_then(|hits| {
            let kept = keep(&hits);
            // exclusions took the newest rows: one wider, still bounded, read fills the samples
            if kept.len() < SAMPLES_PER_SOURCE && hits.total > hits.files.len() {
                let wide = index.query(&query, FETCH_ROWS_WIDE)?;
                let kept = keep(&wide);
                return Ok((wide, kept));
            }
            Ok((hits, kept))
        });
        match resolved {
            Ok((hits, kept)) => {
                let removed = hits.files.len() - kept.len();
                let count = hits.total.saturating_sub(removed);
                let room = MAX_LISTED_PATHS.saturating_sub(listed);
                let take = kept.len().min(SAMPLES_PER_SOURCE).min(room);
                more += kept.len().min(SAMPLES_PER_SOURCE) - take;
                listed += take;
                let warning = hits
                    .warning
                    .or(d.warning)
                    .or_else(|| (count == 0).then(|| format!("matches no {}", d.unit.1)));
                entries.push(ManifestEntry {
                    kind: d.kind.into(),
                    label: d.label,
                    count: Some(count),
                    count_text: Some(count_text(count, d.unit)),
                    samples: kept
                        .into_iter()
                        .take(take)
                        .map(|f| ManifestSample {
                            modified: f.mtime_ms.map(day),
                            path: f.path,
                        })
                        .collect(),
                    warning,
                });
            }
            Err(e) => entries.push(uncounted(d, Some(format!("not counted: {e}")))),
        }
    }
    Manifest {
        entries,
        more,
        exclusions,
        unsupported: project.unsupported.clone(),
        web_urls: project.web_urls.clone(),
        youtube_urls: project.youtube_urls.clone(),
    }
}

/// What one spawn resolves a project's sources through: the window's vault index when it is
/// ready, else the folder walk; and the manifest, built on the first rendering and reused by the
/// others (a chat renders its prompt for both tool routes).
pub struct SpawnSources<'a> {
    index: Option<&'a dyn SourceIndex>,
    manifest: std::cell::OnceCell<Manifest>,
}

impl std::fmt::Debug for SpawnSources<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpawnSources")
            .field("index", &self.index.is_some())
            .field("built", &self.manifest.get().is_some())
            .finish()
    }
}

impl<'a> SpawnSources<'a> {
    pub fn new(index: Option<&'a dyn SourceIndex>) -> Self {
        Self {
            index,
            manifest: Default::default(),
        }
    }

    /// The project's manifest for this spawn, built once.
    pub fn manifest(&self, root: &Path, project: &ProjectDetail) -> &Manifest {
        self.manifest
            .get_or_init(|| resolve_manifest(root, project, self.index))
    }
}

/// The one way a project's manifest is resolved, for a spawn and for the project home's preview:
/// through `index` while it serves the vault at `root` (canonical), else through a walk kept to
/// the project's sources.
pub fn resolve_manifest(
    root: &Path,
    project: &ProjectDetail,
    index: Option<&dyn SourceIndex>,
) -> Manifest {
    let walk;
    let index: &dyn SourceIndex = match index.filter(|i| i.serves(root)) {
        Some(i) => i,
        None => {
            let sources = project
                .info
                .inclusions
                .iter()
                .filter_map(|s| describe(s).query)
                .collect();
            walk = FsSourceIndex::for_sources(root.to_path_buf(), sources);
            &walk
        }
    };
    build_manifest(project, index, &crate::local_time::local_day)
}

/// `s` on one line of the prompt: control characters (a newline in a file name) are written as
/// escapes, so no name can start a line of its own.
fn one_line(s: &str) -> std::borrow::Cow<'_, str> {
    if !s.chars().any(char::is_control) {
        return s.into();
    }
    s.chars()
        .map(|c| match c {
            '\n' => "\\n".to_string(),
            '\r' => "\\r".to_string(),
            '\t' => "\\t".to_string(),
            c if c.is_control() => format!("\\u{{{:x}}}", c as u32),
            c => c.to_string(),
        })
        .collect::<String>()
        .into()
}

impl ManifestSample {
    /// `path (YYYY-MM-DD)`, or the bare path without a time, as the agent reads a sample.
    fn line(&self) -> String {
        let path = one_line(&self.path);
        match &self.modified {
            Some(d) => format!("{path} ({d})"),
            None => path.into_owned(),
        }
    }
}

impl Manifest {
    /// The exact text the agent receives, built once per spawn (and shown by "Preview manifest").
    pub fn render(&self) -> String {
        let mut out = String::new();
        if self.entries.is_empty() && self.web_urls.is_empty() && self.youtube_urls.is_empty() {
            return out;
        }
        for e in &self.entries {
            let label = one_line(&e.label);
            match &e.count_text {
                Some(n) => out.push_str(&format!("- {} {label} ({n})", e.kind)),
                None => out.push_str(&format!("- {} {label}", e.kind)),
            }
            if let Some(w) = &e.warning {
                out.push_str(&format!(" [{}]", one_line(w)));
            }
            out.push('\n');
            for s in &e.samples {
                out.push_str(&format!("    {}\n", s.line()));
            }
        }
        if self.more > 0 {
            out.push_str(&format!(
                "- and {} more listed paths not shown\n",
                self.more
            ));
        }
        if !self.exclusions.is_empty() {
            out.push_str(&format!(
                "- excluded: {}\n",
                one_line(&self.exclusions.join(", "))
            ));
        }
        if !self.unsupported.is_empty() {
            out.push_str(&format!(
                "- unrecognised entries (ignore or ask the user): {}\n",
                one_line(&self.unsupported.join(", "))
            ));
        }
        for u in self.web_urls.iter().chain(&self.youtube_urls) {
            out.push_str(&format!("- url {} (by reference only)\n", one_line(u)));
        }
        out
    }
}

/// A one-message diff against the manifest last sent: `None` when nothing changed. Nothing sends
/// it yet (the manifest is built once per spawn; `TODOS.md`).
pub fn diff_manifests(prev: &Manifest, next: &Manifest) -> Option<String> {
    let mut lines = Vec::new();
    for e in &next.entries {
        match prev
            .entries
            .iter()
            .find(|p| p.label == e.label && p.kind == e.kind)
        {
            None => lines.push(format!(
                "+ source {} ({} notes)",
                e.label,
                e.count.unwrap_or(0)
            )),
            Some(p) => {
                let has = |list: &[ManifestSample], path: &str| list.iter().any(|s| s.path == path);
                let added: Vec<&String> = e
                    .samples
                    .iter()
                    .map(|s| &s.path)
                    .filter(|s| !has(&p.samples, s))
                    .collect();
                let removed: Vec<&String> = p
                    .samples
                    .iter()
                    .map(|s| &s.path)
                    .filter(|s| !has(&e.samples, s))
                    .collect();
                if p.count != e.count || !added.is_empty() || !removed.is_empty() {
                    let mut l = format!(
                        "~ {}: {} -> {} notes",
                        e.label,
                        p.count.map_or("?".to_string(), |n| n.to_string()),
                        e.count.map_or("?".to_string(), |n| n.to_string())
                    );
                    for a in added {
                        l.push_str(&format!("\n    + {a}"));
                    }
                    for r in removed {
                        l.push_str(&format!("\n    - {r}"));
                    }
                    lines.push(l);
                }
            }
        }
    }
    for p in &prev.entries {
        if !next
            .entries
            .iter()
            .any(|e| e.label == p.label && e.kind == p.kind)
        {
            lines.push(format!("- source {}", p.label));
        }
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

// -------------------------------------------------------------------------------------------
// Instruction audit

/// `agent.inject-agents-md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum InjectMode {
    #[default]
    Auto,
    Always,
    Never,
}

/// Is `version` (`"2.1.325"` or `"2.1.325 (Claude Code)"`) older than [`VERIFIED_CLI`]? An
/// unparsable or missing version is treated as current.
pub fn cli_is_older(version: Option<&str>) -> bool {
    let Some(v) = version else { return false };
    let first = v.split_whitespace().next().unwrap_or("");
    let nums: Vec<u32> = first
        .split('.')
        .map_while(|p| p.parse::<u32>().ok())
        .collect();
    if nums.len() < 3 {
        return false;
    }
    (nums[0], nums[1], nums[2]) < VERIFIED_CLI
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum InstructionStatus {
    /// The CLI loads it itself (`AGENTS.md` alone, or imported by `CLAUDE.md`).
    LoadedByCli,
    /// Writer appends it to the system prompt, with the reason.
    Injected { reason: String },
    /// Setting `never`.
    NotInjected,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct InstructionAudit {
    /// Vault-relative directory ("" for the vault root).
    pub dir: String,
    pub status: InstructionStatus,
    /// Injected inline text (`None` for a file over the cap or outside the vault, which is
    /// referenced by path).
    pub text: Option<String>,
    pub bytes: u64,
}

impl InstructionAudit {
    pub fn path(&self) -> String {
        in_folder(&self.dir, AGENTS_FILE)
    }
}

fn imports_agents(claude_md: &str) -> bool {
    claude_md.contains("@AGENTS.md") || claude_md.contains("@./AGENTS.md")
}

/// Audit one directory of the vault `root` (two `exists` checks and at most one small read).
pub fn audit_dir(
    root: &Path,
    dir_rel: &str,
    mode: InjectMode,
    cli_old: bool,
) -> std::io::Result<Option<InstructionAudit>> {
    let dir_abs = root.join(dir_rel);
    let agents = dir_abs.join(AGENTS_FILE);
    let meta = match std::fs::metadata(&agents) {
        Ok(m) if m.is_file() => m,
        _ => return Ok(None),
    };
    let make = |status: InstructionStatus| -> std::io::Result<Option<InstructionAudit>> {
        let inject = matches!(status, InstructionStatus::Injected { .. });
        let text = if inject && meta.len() <= MAX_INJECT_BYTES {
            // a file that a link leads to outside the vault is named, never read here: the agent
            // reads it with its own rights
            crate::vault_ops::read_bytes_in(root, &agents)
                .ok()
                .map(|b| String::from_utf8_lossy(&b).into_owned())
        } else {
            None
        };
        Ok(Some(InstructionAudit {
            dir: dir_rel.to_string(),
            status,
            text,
            bytes: meta.len(),
        }))
    };
    if mode == InjectMode::Never {
        return make(InstructionStatus::NotInjected);
    }
    if mode == InjectMode::Always {
        return make(InstructionStatus::Injected {
            reason: "forced by setting".into(),
        });
    }
    if cli_old {
        return make(InstructionStatus::Injected {
            reason: "Claude Code is older than the verified version".into(),
        });
    }
    let claude = dir_abs.join(CLAUDE_FILE);
    match std::fs::metadata(&claude) {
        Ok(m) if m.is_file() => {
            let take = m.len().min(1024 * 1024);
            let mut buf = Vec::new();
            use std::io::Read;
            std::fs::File::open(&claude)?
                .take(take)
                .read_to_end(&mut buf)?;
            if imports_agents(&String::from_utf8_lossy(&buf)) {
                make(InstructionStatus::LoadedByCli)
            } else {
                make(InstructionStatus::Injected {
                    reason: "shadowed by CLAUDE.md".into(),
                })
            }
        }
        _ => make(InstructionStatus::LoadedByCli),
    }
}

// -------------------------------------------------------------------------------------------
// Bundle

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ContextBundle {
    /// Value for `--append-system-prompt`: the Writer block, then instructions, then the project.
    pub append_system_prompt: Option<String>,
    pub manifest: Option<Manifest>,
    pub manifest_text: Option<String>,
    /// Vault root first, project folder last.
    pub instructions: Vec<InstructionAudit>,
}

pub struct BundleInput<'a> {
    /// Canonical vault root.
    pub root: &'a Path,
    pub project: Option<&'a ProjectDetail>,
    pub mode: InjectMode,
    pub cli_version: Option<&'a str>,
    /// The project's resolved sources (`None` with a project: listed as not resolved).
    pub manifest: Option<&'a Manifest>,
    /// The managed `writer` skills are installed for the spawned CLI (selects the Writer block's
    /// variant).
    pub writer_cli: bool,
    /// The sub-agent roles the adapter produced (`None`: orchestration is off): the Writer block's
    /// orchestration line is rendered from them.
    pub orchestration: Option<&'a Rendered>,
    /// The Writer block's memory line (`None`: no memory line).
    pub memory: Option<MemoryNote<'a>>,
    /// The chat's backend: how its Writer block names Writer's tools.
    pub tools: &'a dyn ToolsAdapter,
    /// The chat's backend: how its text names Writer's skills.
    pub skills: &'a dyn SkillsAdapter,
    /// The bundled skills that teach vault queries and are in the chat's bundle
    /// (`managed_skills::query_skills`); the project block names them.
    pub query_skills: &'a [&'static str],
    /// The features' joined guidance for the Writer block's last rule (`None`: no line).
    pub guidance: Option<&'a str>,
    /// The route this launch is rendered for (`tool_route::Route`): on the shell route no text
    /// names an MCP tool.
    pub route: Route,
    /// On the shell route, the route note (`tool_route::note`) the Writer block carries.
    pub route_note: Option<&'a str>,
}

/// The Writer system block for a chat: the vault's folder name and, for a project chat, its name
/// and vault-relative folder (never the absolute path).
fn writer_block(input: &BundleInput) -> String {
    let vault = input
        .root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    writer_prompt::render(&writer_prompt::PromptInput {
        writer_cli: input.writer_cli,
        orchestration: input.orchestration,
        memory: input.memory,
        tools: input.tools,
        guidance: input.guidance,
        route: input.route,
        route_note: input.route_note,
        place: writer_prompt::Place {
            vault,
            project: input
                .project
                .map(|p| (p.info.name.as_str(), p.info.path.as_str())),
        },
        stamps: crate::note_stamp::keeps(input.root),
    })
}

/// Build the per-spawn context. Text only, no note bodies (a shadowed `AGENTS.md` is the one
/// file whose text is included, by design).
pub fn build(input: &BundleInput) -> std::io::Result<ContextBundle> {
    let cli_old = cli_is_older(input.cli_version);
    let mut instructions = Vec::new();
    if let Some(a) = audit_dir(input.root, "", input.mode, cli_old)? {
        instructions.push(a);
    }
    if let Some(p) = input.project {
        if let Some(a) = audit_dir(input.root, &p.info.path, input.mode, cli_old)? {
            instructions.push(a);
        }
    }
    let manifest = match (input.project, input.manifest) {
        (Some(_), Some(m)) => Some(m.clone()),
        (Some(p), None) => Some(Manifest {
            exclusions: vec![],
            unsupported: p.unsupported.clone(),
            web_urls: p.web_urls.clone(),
            youtube_urls: p.youtube_urls.clone(),
            entries: p
                .info
                .inclusions
                .iter()
                .map(|s| uncounted(describe(s), Some("not resolved".into())))
                .collect(),
            more: 0,
        }),
        _ => None,
    };
    let manifest_text = manifest
        .as_ref()
        .map(Manifest::render)
        .filter(|t| !t.is_empty());

    // The Writer system block opens every prompt, before the instruction files and the project.
    let mut sections: Vec<String> = vec![writer_block(input)];
    let injected: Vec<&InstructionAudit> = instructions
        .iter()
        .filter(|a| matches!(a.status, InstructionStatus::Injected { .. }))
        .collect();
    if !injected.is_empty() {
        let mut s = String::from(
            "The following instruction files are not loaded automatically; follow them. Later instructions take precedence over earlier ones.\n",
        );
        for a in injected {
            match &a.text {
                Some(t) => s.push_str(&format!("\n### {}\n\n{}\n", a.path(), t.trim_end())),
                None => s.push_str(&format!(
                    "\n### {}\n\nThis file is large; read it with your file tools before starting: {}\n",
                    a.path(),
                    a.path()
                )),
            }
        }
        sections.push(s);
    }
    if let Some(p) = input.project {
        let mut s = format!("## Project: {}\n", p.info.name);
        if !p.info.description.trim().is_empty() {
            s.push_str(&format!("{}\n", p.info.description.trim()));
        }
        s.push_str(&format!("Project folder: {}\n", p.info.path));
        if let Some(t) = &manifest_text {
            // the skills that document the property, tag and link queries (the ones the bundle
            // holds), by the backend's names
            let skills: Vec<String> = input
                .query_skills
                .iter()
                .map(|n| input.skills.skill_name(n))
                .collect();
            let with = if skills.is_empty() {
                String::new()
            } else {
                format!(" with the writer CLI skills ({})", skills.join(", "))
            };
            s.push_str(&format!(
                "\nContext sources of this project (a focus aid, not a boundary), each with its most recently changed files first and the day of their last change. Open files on demand; resolve tags and properties{with}:\n"
            ));
            s.push_str(t);
        }
        sections.push(s);
    }
    let append_system_prompt = (!sections.is_empty()).then(|| sections.join("\n"));
    Ok(ContextBundle {
        append_system_prompt,
        manifest,
        manifest_text,
        instructions,
    })
}

// -------------------------------------------------------------------------------------------
// The lane 1 port

/// [`ProjectPort`] over `project.rs` and [`build`]; install with
/// `AgentPorts::set_project(Arc::new(ProjectLibrary))`.
#[derive(Debug, Default)]
pub struct ProjectLibrary;

fn inject_mode(m: InjectAgentsMd) -> InjectMode {
    match m {
        InjectAgentsMd::Auto => InjectMode::Auto,
        InjectAgentsMd::Always => InjectMode::Always,
        InjectAgentsMd::Never => InjectMode::Never,
    }
}

impl ProjectPort for ProjectLibrary {
    fn resolve_cwd(
        &self,
        root: &Path,
        project_path: Option<&str>,
    ) -> Result<std::path::PathBuf, String> {
        project::resolve_cwd(root, project_path).map_err(|e| e.to_string())
    }

    fn append_system_prompt(&self, ctx: &SpawnContext<'_>) -> Result<Option<String>, String> {
        // A folder without a valid project.md is a plain folder chat: root-level audit only.
        let detail = match ctx.project_path.filter(|p| !p.is_empty()) {
            Some(p) => match project::read(ctx.root, p) {
                Ok(d) => Some(d),
                Err(project::ProjectError::NotFound(_)) => None,
                Err(e) => return Err(e.to_string()),
            },
            None => None,
        };
        let manifest = detail.as_ref().map(|d| ctx.sources.manifest(ctx.root, d));
        let bundle = build(&BundleInput {
            root: ctx.root,
            project: detail.as_ref(),
            mode: inject_mode(ctx.inject_agents_md),
            cli_version: ctx.cli_version,
            manifest,
            writer_cli: ctx.writer_cli,
            orchestration: ctx.orchestration,
            memory: ctx.memory,
            tools: ctx.tools,
            skills: ctx.skills,
            query_skills: ctx.query_skills,
            guidance: ctx.guidance,
            route: ctx.route,
            route_note: ctx.route_note,
        })
        .map_err(|e| e.to_string())?;
        Ok(
            match (
                ctx.requested_prompt.filter(|r| !r.trim().is_empty()),
                bundle.append_system_prompt,
            ) {
                (Some(r), Some(ours)) => Some(format!("{r}\n\n{ours}")),
                (Some(r), None) => Some(r.to_string()),
                (None, ours) => ours,
            },
        )
    }

    fn project_permission_mode(
        &self,
        root: &Path,
        project_path: Option<&str>,
    ) -> Option<AgentPermissionMode> {
        let detail = project::read(root, project_path?).ok()?;
        match detail.agent_mode.as_deref() {
            Some("acceptEdits") => Some(AgentPermissionMode::AcceptEdits),
            Some("manual") => Some(AgentPermissionMode::Manual),
            _ => None,
        }
    }

    fn touch_last_used(&self, root: &Path, project_path: &str) {
        let now = project::now_ms();
        let up = ProjectUpdate {
            touch_last_used: true,
            ..Default::default()
        };
        if let Err(e) = project::update(root, project_path, &up, now) {
            log::warn!("could not update a project's last-used time: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::claude_adapter::ClaudeAdapter;
    use crate::agent::events::NewProjectRequest;
    use crate::agent::project::{self, ProjectUpdate};
    use std::collections::HashMap;
    use tempfile::TempDir;

    /// A fake index over fixed matches: newest first (a note source by path), cut at the limit,
    /// like the real ones. `asks` records each query's limit.
    struct Fake(
        HashMap<String, Vec<SourceFile>>,
        std::cell::RefCell<Vec<usize>>,
    );
    fn fake(m: HashMap<String, Vec<SourceFile>>) -> Fake {
        Fake(m, Default::default())
    }
    impl SourceIndex for Fake {
        fn query(&self, q: &SourceQuery, limit: usize) -> Result<QueryHits, String> {
            self.1.borrow_mut().push(limit);
            let key = match q {
                SourceQuery::Folder(p) => format!("folder:{p}"),
                SourceQuery::Tag(t) => format!("tag:{t}"),
                SourceQuery::HasProperty(p) => format!("prop:{p}"),
                SourceQuery::Note(p) => format!("note:{p}"),
            };
            let mut files = self.0.get(&key).cloned().unwrap_or_default();
            match q {
                SourceQuery::Note(_) => files.sort_by(|a, b| a.path.cmp(&b.path)),
                _ => newest_first(&mut files),
            }
            let total = files.len();
            files.truncate(limit);
            Ok(QueryHits {
                total,
                files,
                warning: None,
            })
        }
    }

    const DAY_MS: i64 = 86_400_000;

    /// Noon UTC of a calendar day, epoch ms.
    fn noon(y: i64, m: u32, d: u32) -> i64 {
        crate::tasks::date::Day::ymd(y, m, d).unwrap().0 * DAY_MS + DAY_MS / 2
    }

    /// The day of a time in UTC: the tests' `day` (the app's is `local_time::local_day`).
    fn utc_day(ms: i64) -> String {
        crate::local_time::day_at(ms, 0)
    }

    fn file(path: &str, mtime_ms: i64) -> SourceFile {
        SourceFile {
            path: path.into(),
            mtime_ms: Some(mtime_ms),
        }
    }

    fn manifest(p: &ProjectDetail, ix: &dyn SourceIndex) -> Manifest {
        build_manifest(p, ix, &utc_day)
    }

    /// The Writer block as `build` renders it for a bare chat (no orchestration, no memory).
    fn expected_block(root: &Path, project: Option<&ProjectDetail>, writer_cli: bool) -> String {
        writer_block(&BundleInput {
            root,
            project,
            mode: InjectMode::Auto,
            cli_version: None,
            manifest: None,
            writer_cli,
            orchestration: None,
            memory: None,
            tools: &ClaudeAdapter,
            skills: &ClaudeAdapter,
            query_skills: &["writer-search", "writer-bases"],
            guidance: None,
            route: Route::Mcp,
            route_note: None,
        })
    }

    #[test]
    fn the_block_says_the_two_keys_are_writers_by_default_and_not_where_the_vault_turns_them_off() {
        let d = TempDir::new().unwrap();
        let root = d.path().canonicalize().unwrap();
        let said = |root: &Path| {
            expected_block(root, None, true).contains("`created_at` and `updated_at` are Writer's")
        };
        // no setting stored: the schema's default
        assert!(said(&root));
        crate::vault_ops::keep_off_for_test(&root);
        assert!(!said(&root));
    }

    #[test]
    fn the_block_names_the_vault_folder_and_the_project_by_relative_path() {
        let (_d, root, p) = project_with(&[], &[]);
        let vault = root.file_name().unwrap().to_str().unwrap();
        let text = expected_block(&root, Some(&p), false);
        assert!(text.contains(&format!(
            "Vault: {vault}. Working in project P (`Projects/P`).\n"
        )));
        assert!(!text.contains(root.to_str().unwrap()), "no absolute path");
        assert!(expected_block(&root, None, false).contains("Working at the vault root."));
    }

    fn project_with(
        inclusions: &[&str],
        exclusions: &[&str],
    ) -> (TempDir, std::path::PathBuf, ProjectDetail) {
        let d = TempDir::new().unwrap();
        let root = d.path().canonicalize().unwrap();
        let p = project_in(&root, inclusions, exclusions);
        (d, root, p)
    }

    /// The project `Projects/P` in the vault at `root`.
    fn project_in(root: &Path, inclusions: &[&str], exclusions: &[&str]) -> ProjectDetail {
        project::create(
            root,
            &NewProjectRequest {
                name: "P".into(),
                parent: None,
                description: "Desc".into(),
                inclusions: inclusions.iter().map(|s| s.to_string()).collect(),
                instructions: "Be brief.".into(),
            },
            1,
        )
        .unwrap();
        project::update(
            root,
            "Projects/P",
            &ProjectUpdate {
                exclusions: Some(exclusions.iter().map(|s| s.to_string()).collect()),
                ..Default::default()
            },
            1,
        )
        .unwrap()
    }

    /// `n` notes under `prefix`, `n000` the newest, a minute apart, from noon of 2026-12-14 back.
    fn many(prefix: &str, n: usize) -> Vec<SourceFile> {
        (0..n)
            .map(|i| {
                file(
                    &format!("{prefix}/n{i:03}.md"),
                    noon(2026, 12, 14) - i as i64 * 60_000,
                )
            })
            .collect()
    }

    fn paths(e: &ManifestEntry) -> Vec<&str> {
        e.samples.iter().map(|s| s.path.as_str()).collect()
    }

    #[test]
    fn manifest_caps_samples_per_source_and_overall() {
        let (_d, _r, p) = project_with(&["A/", "B/", "C/", "D/", "E/", "F/"], &[]);
        let mut m = HashMap::new();
        for k in ["A", "B", "C", "D", "E", "F"] {
            m.insert(format!("folder:{k}"), many(k, 30));
        }
        let man = manifest(&p, &fake(m));
        assert_eq!(man.entries.len(), 6);
        assert!(man.entries.iter().all(|e| e.count == Some(30)));
        assert!(man.entries[0].samples.len() == SAMPLES_PER_SOURCE);
        let listed: usize = man.entries.iter().map(|e| e.samples.len()).sum();
        assert_eq!(listed, MAX_LISTED_PATHS);
        assert_eq!(man.more, 6 * SAMPLES_PER_SOURCE - MAX_LISTED_PATHS);
        let text = man.render();
        assert!(text.contains("- folder F/ (30 files)\n- and 20 more listed paths not shown\n"));
        assert_eq!(text.lines().filter(|l| l.starts_with("    ")).count(), 100);
    }

    #[test]
    fn manifest_applies_folder_and_note_exclusions() {
        let (_d, _r, p) = project_with(&["Notes/", "#t"], &["Notes/Private/", "Notes/skip.md"]);
        let t = noon(2026, 12, 14);
        let mut m = HashMap::new();
        m.insert(
            "folder:Notes".to_string(),
            vec![
                file("Notes/a.md", t),
                file("Notes/Private/b.md", t),
                file("Notes/skip.md", t),
            ],
        );
        m.insert(
            "tag:t".to_string(),
            vec![file("x/y.md", t), file("Notes/Private/z.md", t)],
        );
        let man = manifest(&p, &fake(m));
        assert_eq!(paths(&man.entries[0]), vec!["Notes/a.md"]);
        assert_eq!(man.entries[0].count, Some(1));
        assert_eq!(paths(&man.entries[1]), vec!["x/y.md"]);
        assert_eq!(man.exclusions.len(), 2);
        assert!(!man.render().contains("Private/b.md"));
    }

    #[test]
    fn exclusions_that_take_the_newest_rows_still_fill_the_samples() {
        let (_d, _r, p) = project_with(&["Notes/"], &["Notes/Private/"]);
        // 600 newer files in the excluded folder hide the 30 others from the first window
        let mut rows: Vec<SourceFile> = (0..600)
            .map(|i| file(&format!("Notes/Private/p{i:03}.md"), noon(2026, 12, 15) - i))
            .collect();
        rows.extend(many("Notes", 30));
        let mut m = HashMap::new();
        m.insert("folder:Notes".to_string(), rows);
        let ix = fake(m);
        let man = manifest(&p, &ix);
        let e = &man.entries[0];
        assert_eq!(e.samples.len(), SAMPLES_PER_SOURCE);
        assert_eq!(e.samples[0].path, "Notes/n000.md");
        assert_eq!(e.samples[19].path, "Notes/n019.md");
        assert_eq!(e.count, Some(30));
        // one first window, then one wider bounded read
        assert_eq!(*ix.1.borrow(), vec![FETCH_ROWS, FETCH_ROWS_WIDE]);
    }

    #[test]
    fn samples_are_newest_first_with_their_day_and_ties_by_path() {
        let (_d, _r, p) = project_with(&["Work/", "Work/plan.md", "#t", "status:*"], &[]);
        let mut m = HashMap::new();
        m.insert(
            "folder:Work".to_string(),
            vec![
                file("Work/old.md", noon(2026, 11, 2)),
                file("Work/tasks.base", noon(2026, 12, 13)),
                file("Work/plan.md", noon(2026, 12, 14)),
                file("Work/paper.pdf", noon(2026, 12, 12)),
                file("Work/run.py", noon(2026, 12, 10)),
                file("Work/Arch.excalidraw.md", noon(2026, 12, 11)),
                file("Work/pic.png", noon(2026, 12, 10)),
                SourceFile {
                    path: "Work/timeless.md".into(),
                    mtime_ms: None,
                },
            ],
        );
        m.insert(
            "note:Work/plan.md".to_string(),
            vec![file("Work/plan.md", noon(2026, 12, 14))],
        );
        m.insert(
            "tag:t".to_string(),
            vec![
                file("a.md", noon(2026, 1, 1)),
                file("b.md", noon(2026, 12, 1)),
            ],
        );
        let man = manifest(&p, &fake(m));
        let text = man.render();
        assert_eq!(
            text,
            "- folder Work/ (8 files)\n\
             \x20   Work/plan.md (2026-12-14)\n\
             \x20   Work/tasks.base (2026-12-13)\n\
             \x20   Work/paper.pdf (2026-12-12)\n\
             \x20   Work/Arch.excalidraw.md (2026-12-11)\n\
             \x20   Work/pic.png (2026-12-10)\n\
             \x20   Work/run.py (2026-12-10)\n\
             \x20   Work/old.md (2026-11-02)\n\
             \x20   Work/timeless.md\n\
             - note Work/plan.md (1 note)\n\
             \x20   Work/plan.md (2026-12-14)\n\
             - tag #t (2 files)\n\
             \x20   b.md (2026-12-01)\n\
             \x20   a.md (2026-01-01)\n\
             - property status:* (0 files) [matches no files]\n"
        );
        assert_eq!(man.entries[0].count_text.as_deref(), Some("8 files"));
        assert_eq!(man.entries[0].samples[7].modified, None);
    }

    #[test]
    fn manifest_diff() {
        let (_d, _r, p) = project_with(&["A/"], &[]);
        let mk = |paths: &[&str]| {
            let mut m = HashMap::new();
            m.insert(
                "folder:A".to_string(),
                paths.iter().map(|x| file(x, noon(2026, 12, 14))).collect(),
            );
            manifest(&p, &fake(m))
        };
        let a = mk(&["A/1.md", "A/2.md"]);
        assert_eq!(diff_manifests(&a, &a), None);
        let b = mk(&["A/1.md", "A/3.md", "A/4.md"]);
        let d = diff_manifests(&a, &b).unwrap();
        assert!(d.contains("2 -> 3 notes"), "{d}");
        assert!(d.contains("+ A/3.md") && d.contains("- A/2.md"), "{d}");
        let empty = Manifest::default();
        assert!(diff_manifests(&empty, &a).unwrap().contains("+ source A/"));
        assert!(diff_manifests(&a, &empty).unwrap().contains("- source A/"));
    }

    #[test]
    fn port_resolves_cwd_builds_prompt_and_reads_mode() {
        let (_d, root, _p) = project_with(&["Notes/"], &[]);
        std::fs::create_dir_all(root.join("Notes")).unwrap();
        std::fs::write(root.join("Notes/a.md"), "x").unwrap();
        std::fs::write(root.join("Projects/P/CLAUDE.md"), "c").unwrap();
        let lib = ProjectLibrary;
        let cwd = lib.resolve_cwd(&root, Some("Projects/P")).unwrap();
        assert_eq!(cwd, root.join("Projects/P"));
        assert!(lib.resolve_cwd(&root, Some("../x")).is_err());
        let ctx = SpawnContext {
            root: &root,
            cwd: &cwd,
            project_path: Some("Projects/P"),
            cli_version: Some("2.1.325"),
            inject_agents_md: InjectAgentsMd::Auto,
            requested_prompt: Some("from ui"),
            writer_cli: false,
            orchestration: None,
            memory: None,
            tools: &ClaudeAdapter,
            skills: &ClaudeAdapter,
            query_skills: &["writer-search", "writer-bases"],
            guidance: None,
            route: Route::Mcp,
            route_note: None,
            sources: &SpawnSources::new(None),
        };
        let s = lib.append_system_prompt(&ctx).unwrap().unwrap();
        assert!(s.starts_with("from ui\n\n"));
        assert!(s.contains("Be brief.") && s.contains("Notes/a.md"));
        assert_eq!(lib.project_permission_mode(&root, Some("Projects/P")), None);
        project::update(
            &root,
            "Projects/P",
            &ProjectUpdate {
                agent_mode: Some("acceptEdits".into()),
                ..Default::default()
            },
            1,
        )
        .unwrap();
        assert_eq!(
            lib.project_permission_mode(&root, Some("Projects/P")),
            Some(AgentPermissionMode::AcceptEdits)
        );
        lib.touch_last_used(&root, "Projects/P");
        assert!(
            project::read(&root, "Projects/P")
                .unwrap()
                .info
                .last_used_at
                .unwrap()
                > 1_000_000
        );
        // Plain folder chat: no project header, only requested prompt.
        std::fs::create_dir_all(root.join("Plain")).unwrap();
        let ctx2 = SpawnContext {
            project_path: Some("Plain"),
            requested_prompt: None,
            ..ctx
        };
        assert_eq!(
            lib.append_system_prompt(&ctx2).unwrap(),
            Some(expected_block(&root, None, false))
        );
    }

    /// Write `rel` with `body`, modified at `ms`.
    fn write_at(root: &Path, rel: &str, body: &str, ms: i64) {
        let abs = root.join(rel);
        std::fs::create_dir_all(abs.parent().unwrap()).unwrap();
        std::fs::write(&abs, body).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&abs)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_millis(ms as u64))
            .unwrap();
    }

    /// A vault with a `Work/` folder of every kind, a secret, a hidden and an ignored folder, and
    /// tagged notes, under the default policy.
    fn mixed_vault() -> (TempDir, std::path::PathBuf) {
        let d = TempDir::new().unwrap();
        let root = d.path().canonicalize().unwrap();
        let w = |rel: &str, body: &str, m: u32, day: u32| {
            write_at(&root, rel, body, noon(2026, m, day))
        };
        w("Work/old.md", "# old\n", 11, 2);
        w("Work/plan.md", "# plan #t\n", 12, 14);
        w("Work/tasks.base", "views: []\n", 12, 13);
        w("Work/paper.pdf", "%PDF-1.4\n", 12, 12);
        w(
            "Work/Arch.excalidraw.md",
            "---\nexcalidraw-plugin: parsed\ntags: [t]\n---\n",
            12,
            11,
        );
        w("Work/pic.png", "x", 12, 10);
        w("Work/run.py", "print(1)\n", 12, 10);
        // never listed, however new
        w("Work/db-password.json", "{}", 12, 15);
        w("Work/.hidden/x.md", "# x\n", 12, 15);
        w("Work/node_modules/dep/y.md", "# y\n", 12, 15);
        w("Work/blob.bin", "x", 12, 15);
        // ignored by Git: neither the index nor the walk lists it
        w(".gitignore", "Work/gen/\n", 1, 1);
        w("Work/gen/out.md", "# out\n", 12, 15);
        w("Other/a.md", "#t\n", 1, 1);
        w("Other/b.md", "---\nstatus: open\n---\n#t\n", 12, 1);
        (d, root)
    }

    const MIXED_WORK: [&str; 7] = [
        "Work/plan.md",
        "Work/tasks.base",
        "Work/paper.pdf",
        "Work/Arch.excalidraw.md",
        "Work/pic.png",
        "Work/run.py",
        "Work/old.md",
    ];

    fn hit_paths(h: &QueryHits) -> Vec<&str> {
        h.files.iter().map(|f| f.path.as_str()).collect()
    }

    #[test]
    fn the_index_lists_every_shown_kind_newest_first() {
        let _policy = crate::code_files::test_policy_guard(crate::code_files::Policy::default());
        let (_d, root) = mixed_vault();
        let data = TempDir::new().unwrap();
        let ix = Index::open_for_cli(&root, Some(data.path())).unwrap();
        let h = ix.query(&SourceQuery::Folder("Work".into()), 500).unwrap();
        assert_eq!(hit_paths(&h), MIXED_WORK);
        assert_eq!(h.total, 7);
        assert_eq!(h.files[0].mtime_ms, Some(noon(2026, 12, 14)));
        // tags and properties: the files the index reads them from, newest first
        let t = ix.query(&SourceQuery::Tag("t".into()), 500).unwrap();
        assert_eq!(
            hit_paths(&t),
            [
                "Work/plan.md",
                "Work/Arch.excalidraw.md",
                "Other/b.md",
                "Other/a.md"
            ]
        );
        let s = ix
            .query(&SourceQuery::HasProperty("status".into()), 500)
            .unwrap();
        assert_eq!(hit_paths(&s), ["Other/b.md"]);
        // a kind the settings hide or a feature switched off is not listed, rows already
        // indexed included
        let hidden = crate::code_files::Policy {
            show_pdfs: false,
            show_images: false,
            features_off: ["bases".to_string()].into(),
            ..crate::code_files::Policy::default()
        };
        let h = crate::code_files::with_policy_for_test(hidden, || {
            ix.query(&SourceQuery::Folder("Work".into()), 500).unwrap()
        });
        assert_eq!(
            hit_paths(&h),
            [
                "Work/plan.md",
                "Work/Arch.excalidraw.md",
                "Work/run.py",
                "Work/old.md"
            ]
        );
        assert_eq!(h.total, 4);
    }

    #[test]
    fn the_folder_walk_lists_the_same_files_in_the_same_order() {
        let _policy = crate::code_files::test_policy_guard(crate::code_files::Policy::default());
        let (_d, root) = mixed_vault();
        let fs = FsSourceIndex::new(root.clone());
        let h = fs.query(&SourceQuery::Folder("Work".into()), 500).unwrap();
        assert_eq!(hit_paths(&h), MIXED_WORK);
        assert_eq!(
            fs.query(&SourceQuery::Folder("Work".into()), 2)
                .unwrap()
                .total,
            7
        );
        assert!(fs
            .query(&SourceQuery::Folder("Work/.hidden".into()), 500)
            .unwrap()
            .files
            .is_empty());
        let hidden = crate::code_files::Policy {
            show_pdfs: false,
            show_images: false,
            features_off: ["bases".to_string()].into(),
            ..crate::code_files::Policy::default()
        };
        // one walk per spawn, under the policy in force when it runs
        let h = crate::code_files::with_policy_for_test(hidden, || {
            FsSourceIndex::new(root.clone())
                .query(&SourceQuery::Folder("Work".into()), 500)
                .unwrap()
        });
        assert_eq!(
            hit_paths(&h),
            [
                "Work/plan.md",
                "Work/Arch.excalidraw.md",
                "Work/run.py",
                "Work/old.md"
            ]
        );
        // the fallback (folder walk) and the index say the same, `.gitignore` included
        let data = TempDir::new().unwrap();
        let ix = Index::open_for_cli(&root, Some(data.path())).unwrap();
        let (_pd, _pr, p) = project_with(&["Work/", "Work/plan.md"], &[]);
        assert_eq!(manifest(&p, &fs).render(), manifest(&p, &ix).render());
        assert!(manifest(&p, &fs)
            .render()
            .starts_with("- folder Work/ (7 files)\n    Work/plan.md (2026-12-14)\n"));
    }

    /// A spawn's context for the project `Projects/P` of `root`, on `route`.
    fn spawn_ctx<'a>(
        root: &'a Path,
        sources: &'a SpawnSources<'a>,
        route: Route,
    ) -> SpawnContext<'a> {
        SpawnContext {
            root,
            cwd: root,
            project_path: Some("Projects/P"),
            cli_version: Some("2.1.325"),
            inject_agents_md: InjectAgentsMd::Auto,
            requested_prompt: None,
            writer_cli: false,
            orchestration: None,
            memory: None,
            tools: &ClaudeAdapter,
            skills: &ClaudeAdapter,
            query_skills: &["writer-search", "writer-bases"],
            guidance: None,
            route,
            route_note: None,
            sources,
        }
    }

    const EVERY_KIND: [&str; 4] = ["Work/", "Work/plan.md", "#t", "status:*"];

    #[test]
    fn the_prompt_resolves_sources_through_the_windows_index() {
        let _policy = crate::code_files::test_policy_guard(crate::code_files::Policy::default());
        let (_d, root) = mixed_vault();
        let p = project_in(&root, &EVERY_KIND, &[]);
        let data = TempDir::new().unwrap();
        let ix = Index::open_for_cli(&root, Some(data.path())).unwrap();
        let sources = SpawnSources::new(Some(&ix));
        let prompt = ProjectLibrary
            .append_system_prompt(&spawn_ctx(&root, &sources, Route::Mcp))
            .unwrap()
            .unwrap();
        // the agent reads what the project home previews, for every kind of source
        let preview = build_manifest(&p, &ix, &crate::local_time::local_day).render();
        assert!(prompt.contains(&preview), "{prompt}");
        let day = |m, d| crate::local_time::local_day(noon(2026, m, d));
        assert!(prompt.contains(&format!(
            "- tag #t (4 files)\n    Work/plan.md ({})\n    Work/Arch.excalidraw.md ({})\n    Other/b.md ({})\n    Other/a.md ({})\n",
            day(12, 14),
            day(12, 11),
            day(12, 1),
            day(1, 1)
        )));
        assert!(prompt.contains("- property status:* (1 file)\n    Other/b.md ("));
    }

    /// An index still building: never asked.
    struct Building;
    impl SourceIndex for Building {
        fn query(&self, _: &SourceQuery, _: usize) -> Result<QueryHits, String> {
            panic!("a building index is not queried")
        }
        fn serves(&self, _: &Path) -> bool {
            false
        }
    }

    #[test]
    fn the_folder_walk_stands_in_while_the_index_is_not_ready() {
        let _policy = crate::code_files::test_policy_guard(crate::code_files::Policy::default());
        let (_d, root) = mixed_vault();
        project_in(&root, &EVERY_KIND, &[]);
        let sources = SpawnSources::new(Some(&Building));
        let prompt = ProjectLibrary
            .append_system_prompt(&spawn_ctx(&root, &sources, Route::Mcp))
            .unwrap()
            .unwrap();
        // folders and notes resolve by the walk; tags and properties are left to the CLI
        assert!(prompt.contains("- folder Work/ (7 files)\n    Work/plan.md ("));
        assert!(prompt.contains("- note Work/plan.md (1 note)\n    Work/plan.md ("));
        assert!(prompt.contains("- tag #t [not counted: resolve with the writer CLI]\n"));
        assert!(prompt.contains("- property status:* [not counted: resolve with the writer CLI]\n"));
        let fs = FsSourceIndex::new(root);
        assert_eq!(
            hit_paths(&fs.query(&SourceQuery::Note("plan.md".into()), 200).unwrap()),
            ["Work/plan.md"]
        );
        assert!(fs
            .query(&SourceQuery::Note("x.md".into()), 200)
            .unwrap()
            .files
            .is_empty());
    }

    #[test]
    fn one_spawn_reads_each_source_once_for_both_routes() {
        let (_d, root, _p) = project_with(&EVERY_KIND, &[]);
        let ix = fake(HashMap::new());
        let sources = SpawnSources::new(Some(&ix));
        for route in [
            Route::Mcp,
            Route::Shell(super::super::tool_route::Reason::Failed),
        ] {
            ProjectLibrary
                .append_system_prompt(&spawn_ctx(&root, &sources, route))
                .unwrap();
        }
        assert_eq!(ix.1.borrow().len(), EVERY_KIND.len());
    }

    /// A walk that stopped at its cap.
    struct Capped;
    impl SourceIndex for Capped {
        fn query(&self, _: &SourceQuery, _: usize) -> Result<QueryHits, String> {
            Ok(QueryHits {
                total: 1,
                files: vec![file("Work/a.md", noon(2026, 12, 14))],
                warning: Some(WALK_PARTIAL.to_string()),
            })
        }
    }

    #[test]
    fn a_capped_walk_says_so() {
        let (_d, _r, p) = project_with(&["Work/"], &[]);
        assert_eq!(
            manifest(&p, &Capped).render(),
            "- folder Work/ (1 file) [counted in part of the vault only: the walk stopped early]\n    Work/a.md (2026-12-14)\n"
        );
    }

    #[test]
    fn a_source_never_leaves_the_vault_or_enters_a_hidden_folder() {
        let _policy = crate::code_files::test_policy_guard(crate::code_files::Policy::default());
        let (_d, root) = mixed_vault();
        let outside = TempDir::new().unwrap();
        write_at(outside.path(), "a.md", "# a\n", noon(2026, 12, 15));
        std::os::unix::fs::symlink(outside.path(), root.join("Linked")).unwrap();
        write_at(&root, ".obsidian/x.md", "# x\n", noon(2026, 12, 15));
        let data = TempDir::new().unwrap();
        let ix = Index::open_for_cli(&root, Some(data.path())).unwrap();
        let fs = FsSourceIndex::new(root.clone());
        for q in [
            SourceQuery::Folder("Linked".into()),
            SourceQuery::Note("Linked/a.md".into()),
            SourceQuery::Note(".obsidian/x.md".into()),
            SourceQuery::Folder(".obsidian".into()),
        ] {
            let (a, b) = (ix.query(&q, 500).unwrap(), fs.query(&q, 500).unwrap());
            assert!(
                a.files.is_empty() && b.files.is_empty(),
                "{q:?}: {a:?} {b:?}"
            );
            assert_eq!((a.total, b.total), (0, 0), "{q:?}");
        }
    }

    #[test]
    fn a_note_source_finds_its_note_among_many_lookalikes() {
        let _policy = crate::code_files::test_policy_guard(crate::code_files::Policy::default());
        let d = TempDir::new().unwrap();
        let root = d.path().canonicalize().unwrap();
        for i in 0..250 {
            write_at(&root, &format!("a/plan{i:03}.md"), "x\n", noon(2026, 12, 1));
        }
        write_at(&root, "z/Plan.md", "# plan\n", noon(2026, 12, 14));
        // the name compares without case, like the index
        write_at(&root, "y/PLAN.MD", "# plan\n", noon(2026, 12, 13));
        let p = project_in(&root, &["Plan.md"], &[]);
        let data = TempDir::new().unwrap();
        let ix = Index::open_for_cli(&root, Some(data.path())).unwrap();
        let fs = FsSourceIndex::new(root.clone());
        let on_index = manifest(&p, &ix);
        assert_eq!(on_index.entries[0].count, Some(2));
        assert_eq!(paths(&on_index.entries[0]), ["y/PLAN.MD", "z/Plan.md"]);
        assert_eq!(on_index.render(), manifest(&p, &fs).render());
    }

    #[test]
    fn chat_notes_never_take_a_folders_rows() {
        let _policy = crate::code_files::test_policy_guard(crate::code_files::Policy::default());
        let d = TempDir::new().unwrap();
        let root = d.path().canonicalize().unwrap();
        for i in 0..600i64 {
            // interleaved by time: each chat is a second newer than its note
            write_at(
                &root,
                &format!("Work/n{i:03}.md"),
                "x\n",
                noon(2026, 12, 1) + i * 2000,
            );
            write_at(
                &root,
                &format!("Work/.chats/c{i:03}.md"),
                "---\ntitle: c\n---\n",
                noon(2026, 12, 1) + i * 2000 + 1000,
            );
        }
        let p = project_in(&root, &["Work/"], &[]);
        let data = TempDir::new().unwrap();
        let ix = Index::open_for_cli(&root, Some(data.path())).unwrap();
        // the chats are indexed (as their own, scoped kind)
        let chats: i64 = ix
            .read(|c| {
                Ok(
                    c.query_row("SELECT COUNT(*) FROM files WHERE kind = 'chat'", [], |r| {
                        r.get(0)
                    })?,
                )
            })
            .unwrap();
        assert_eq!(chats, 600);
        let m = manifest(&p, &ix);
        assert_eq!(m.entries[0].count, Some(600));
        assert_eq!(m.entries[0].samples.len(), SAMPLES_PER_SOURCE);
        assert!(m.entries[0]
            .samples
            .iter()
            .all(|s| !s.path.contains(".chats")));
        assert_eq!(m.entries[0].samples[0].path, "Work/n599.md");
    }

    #[test]
    fn a_control_character_in_a_name_cannot_forge_a_prompt_line() {
        let (_d, _r, p) = project_with(&["Work/"], &[]);
        let mut m = HashMap::new();
        m.insert(
            "folder:Work".to_string(),
            vec![file(
                "Work/a\n- folder Secrets/ (1 file)\u{7}.md",
                noon(2026, 12, 14),
            )],
        );
        let text = manifest(&p, &fake(m)).render();
        assert_eq!(text.lines().count(), 2, "{text}");
        assert!(!text.contains('\u{7}'), "{text}");
        assert!(
            text.contains("Work/a\\n- folder Secrets/ (1 file)\\u{7}.md (2026-12-14)"),
            "{text}"
        );
    }

    #[test]
    fn an_index_of_another_vault_is_not_asked() {
        let _policy = crate::code_files::test_policy_guard(crate::code_files::Policy::default());
        let (_d, root) = mixed_vault();
        project_in(&root, &EVERY_KIND, &[]);
        let (_other, other_root) = mixed_vault();
        let data = TempDir::new().unwrap();
        let other = Index::open_for_cli(&other_root, Some(data.path())).unwrap();
        assert!(other.serves(&other_root) && !other.serves(&root));
        let sources = SpawnSources::new(Some(&other));
        let prompt = ProjectLibrary
            .append_system_prompt(&spawn_ctx(&root, &sources, Route::Mcp))
            .unwrap()
            .unwrap();
        // the walk of the spawn's own vault answered
        assert!(prompt.contains("- tag #t [not counted: resolve with the writer CLI]\n"));
        assert!(prompt.contains("- folder Work/ (7 files)\n"));
        // a closed index does not answer either
        let data2 = TempDir::new().unwrap();
        let own = Index::open_for_cli(&root, Some(data2.path())).unwrap();
        assert!(own.serves(&root));
        own.close();
        assert!(!own.serves(&root));
    }

    #[test]
    fn a_linked_folder_says_it_is_not_followed() {
        let _policy = crate::code_files::test_policy_guard(crate::code_files::Policy::default());
        let (_d, root) = mixed_vault();
        std::os::unix::fs::symlink(root.join("Other"), root.join("Alias")).unwrap();
        let p = project_in(&root, &["Alias/"], &[]);
        let data = TempDir::new().unwrap();
        let ix = Index::open_for_cli(&root, Some(data.path())).unwrap();
        let fs = FsSourceIndex::new(root.clone());
        for m in [manifest(&p, &ix), manifest(&p, &fs)] {
            assert_eq!(
                m.render(),
                "- folder Alias/ (0 files) [linked folder, not followed]\n"
            );
        }
    }

    #[test]
    fn a_kind_enabled_after_indexing_is_listed_at_once() {
        let _policy = crate::code_files::test_policy_guard(crate::code_files::Policy::default());
        let (_d, root) = mixed_vault();
        let data = TempDir::new().unwrap();
        let ix = Index::open_for_cli(&root, Some(data.path())).unwrap();
        // the row as a scan wrote it while PDFs were not listed: no kind (the index's worker
        // thread does not see a test's policy, so the row is set the way that scan leaves it)
        rusqlite::Connection::open(ix.db_path())
            .unwrap()
            .execute(
                "UPDATE files SET kind = '' WHERE path = 'Work/paper.pdf'",
                [],
            )
            .unwrap();
        let h = ix.query(&SourceQuery::Folder("Work".into()), 500).unwrap();
        assert_eq!(hit_paths(&h), MIXED_WORK);
    }

    #[test]
    fn hidden_namesakes_do_not_use_up_a_note_sources_candidates() {
        let d = TempDir::new().unwrap();
        let root = d.path().canonicalize().unwrap();
        for i in 0..NOTE_ROWS + 5 {
            write_at(
                &root,
                &format!("gen/a{i:03}/Plan.md"),
                "x\n",
                noon(2026, 12, 1),
            );
        }
        write_at(&root, "z/q/w/Plan.md", "# plan\n", noon(2026, 12, 14));
        let data = TempDir::new().unwrap();
        let ix =
            crate::code_files::with_policy_for_test(crate::code_files::Policy::default(), || {
                Index::open_for_cli(&root, Some(data.path())).unwrap()
            });
        // `gen` is ignored since the scan: its rows are stale, the deeper note is the one listed
        let mut ignoring = crate::code_files::Policy::default();
        ignoring.ignored_folders.insert("gen".into());
        let _policy = crate::code_files::test_policy_guard(ignoring);
        let h = ix.query(&SourceQuery::Note("Plan.md".into()), 200).unwrap();
        assert_eq!(hit_paths(&h), ["z/q/w/Plan.md"]);
        assert_eq!(h.total, 1);
    }

    /// A folder outside the vault whose `sub` is a plain folder or a link: what a source through
    /// a link to it says must not depend on which.
    #[test]
    fn a_source_through_a_link_never_looks_past_it() {
        let _policy = crate::code_files::test_policy_guard(crate::code_files::Policy::default());
        let render = |sub_is_link: bool| {
            let (_d, root) = mixed_vault();
            let outside = TempDir::new().unwrap();
            if sub_is_link {
                std::os::unix::fs::symlink(outside.path(), outside.path().join("sub")).unwrap();
            } else {
                std::fs::create_dir(outside.path().join("sub")).unwrap();
            }
            std::os::unix::fs::symlink(outside.path(), root.join("Alias")).unwrap();
            let p = project_in(&root, &["Alias/sub/"], &[]);
            let data = TempDir::new().unwrap();
            let ix = Index::open_for_cli(&root, Some(data.path())).unwrap();
            let fs = FsSourceIndex::new(root.clone());
            [manifest(&p, &ix).render(), manifest(&p, &fs).render()]
        };
        let (plain, linked) = (render(false), render(true));
        assert_eq!(plain, linked);
        assert_eq!(
            plain[0],
            "- folder Alias/sub/ (0 files) [linked folder, not followed]\n"
        );
    }

    #[test]
    fn the_preview_and_the_spawn_resolve_alike() {
        let _policy = crate::code_files::test_policy_guard(crate::code_files::Policy::default());
        let (_d, root) = mixed_vault();
        let p = project_in(&root, &EVERY_KIND, &[]);
        let data = TempDir::new().unwrap();
        let own = Index::open_for_cli(&root, Some(data.path())).unwrap();
        let (_o, other_root) = mixed_vault();
        let data2 = TempDir::new().unwrap();
        let other = Index::open_for_cli(&other_root, Some(data2.path())).unwrap();
        let walk = resolve_manifest(&root, &p, None).render();
        assert!(walk.contains("- tag #t [not counted: resolve with the writer CLI]"));
        // an index that serves the vault answers; a building one, or another vault's, does not
        let indexed = resolve_manifest(&root, &p, Some(&own)).render();
        assert!(indexed.contains("- tag #t (4 files)"));
        assert_eq!(resolve_manifest(&root, &p, Some(&Building)).render(), walk);
        assert_eq!(resolve_manifest(&root, &p, Some(&other)).render(), walk);
        // the spawn gets the same text
        for (ix, want) in [(None, &walk), (Some(&own as &dyn SourceIndex), &indexed)] {
            let sources = SpawnSources::new(ix);
            assert_eq!(&sources.manifest(&root, &p).render(), want);
        }
    }

    #[test]
    fn unrelated_files_never_use_up_a_sources_walk() {
        let _policy = crate::code_files::test_policy_guard(crate::code_files::Policy::default());
        let (_d, root) = mixed_vault();
        for i in 0..30 {
            write_at(&root, &format!("Bulk/b{i:02}.md"), "x\n", noon(2026, 12, 1));
        }
        let scoped = FsSourceIndex::for_sources(
            root.clone(),
            vec![
                SourceQuery::Folder("Work".into()),
                SourceQuery::Note("b.md".into()),
            ],
        )
        .with_caps(10, WALK_MAX_ENTRIES);
        let h = scoped
            .query(&SourceQuery::Folder("Work".into()), 500)
            .unwrap();
        assert_eq!(hit_paths(&h), MIXED_WORK);
        assert_eq!(h.warning, None);
        assert_eq!(
            hit_paths(
                &scoped
                    .query(&SourceQuery::Note("b.md".into()), 200)
                    .unwrap()
            ),
            ["Other/b.md"]
        );
    }

    #[test]
    fn a_walk_of_many_unlisted_entries_stops_and_says_so() {
        let _policy = crate::code_files::test_policy_guard(crate::code_files::Policy::default());
        let d = TempDir::new().unwrap();
        let root = d.path().canonicalize().unwrap();
        for i in 0..50 {
            std::fs::create_dir_all(root.join(format!("empty/e{i:02}"))).unwrap();
        }
        write_at(&root, "zz/late.md", "x\n", noon(2026, 12, 1));
        let fs = FsSourceIndex::for_sources(root, vec![SourceQuery::Folder("zz".into())])
            .with_caps(WALK_MAX_FILES, 20);
        let h = fs.query(&SourceQuery::Folder("zz".into()), 500).unwrap();
        assert_eq!(h.warning.as_deref(), Some(WALK_PARTIAL));
    }

    #[test]
    fn the_projects_own_file_is_not_a_sample() {
        let _policy = crate::code_files::test_policy_guard(crate::code_files::Policy::default());
        let (_d, root) = mixed_vault();
        let p = project_in(&root, &["Projects/P/"], &[]);
        let data = TempDir::new().unwrap();
        let ix = Index::open_for_cli(&root, Some(data.path())).unwrap();
        let fs = FsSourceIndex::new(root.clone());
        for m in [manifest(&p, &ix), manifest(&p, &fs)] {
            assert_eq!(paths(&m.entries[0]), ["Projects/P/AGENTS.md"]);
            assert_eq!(m.entries[0].count, Some(1));
        }
    }

    #[test]
    fn listed_only_rows_follow_the_policy_in_force() {
        let _policy = crate::code_files::test_policy_guard(crate::code_files::Policy::default());
        let (_d, root) = mixed_vault();
        write_at(&root, "Work/sub/z.md", "# z\n", noon(2026, 12, 9));
        let data = TempDir::new().unwrap();
        let ix = Index::open_for_cli(&root, Some(data.path())).unwrap();
        let mut ignoring = crate::code_files::Policy::default();
        ignoring.ignored_folders.insert("sub".into());
        let page = crate::code_files::with_policy_for_test(ignoring, || {
            ix.query_files(&FileFilter {
                folder: Some("Work".into()),
                listed_only: true,
                ..Default::default()
            })
            .unwrap()
        });
        let got: Vec<&str> = page.rows.iter().map(|r| r.path.as_str()).collect();
        assert!(!got.contains(&"Work/sub/z.md"), "{got:?}");
        assert!(!got.contains(&"Work/db-password.json"), "{got:?}");
        assert_eq!(page.total as usize, got.len());
    }

    #[test]
    fn cli_version_gate() {
        assert!(cli_is_older(Some("2.1.324 (Claude Code)")));
        assert!(cli_is_older(Some("1.9.999")));
        assert!(!cli_is_older(Some("2.1.325")));
        assert!(!cli_is_older(Some("2.2.0 (Claude Code)")));
        assert!(!cli_is_older(None));
        assert!(!cli_is_older(Some("weird")));
    }

    fn dir_with(files: &[(&str, &str)]) -> TempDir {
        let d = TempDir::new().unwrap();
        for (n, c) in files {
            std::fs::create_dir_all(d.path().join("Projects/P")).unwrap();
            std::fs::write(d.path().join("Projects/P").join(n), c).unwrap();
        }
        d
    }

    fn audit(d: &TempDir, mode: InjectMode, old: bool) -> Option<InstructionAudit> {
        audit_dir(d.path(), "Projects/P", mode, old).unwrap()
    }

    /// On a host the agent can make this link, and the prompt is built by the host's own user.
    #[cfg(unix)]
    #[test]
    fn instructions_that_lead_out_of_the_vault_are_named_and_never_read() {
        let outside = TempDir::new().unwrap();
        let secret = outside.path().join("secrets.json");
        std::fs::write(&secret, "host secret").unwrap();
        let d = dir_with(&[("CLAUDE.md", "other")]);
        std::os::unix::fs::symlink(&secret, d.path().join("Projects/P/AGENTS.md")).unwrap();
        let a = audit(&d, InjectMode::Auto, false).unwrap();
        assert!(matches!(a.status, InstructionStatus::Injected { .. }));
        assert_eq!(a.text, None);
        assert_eq!(a.path(), "Projects/P/AGENTS.md");
    }

    #[test]
    fn shadow_audit_matrix() {
        // AGENTS only: the CLI loads it.
        let d = dir_with(&[("AGENTS.md", "rules")]);
        assert_eq!(
            audit(&d, InjectMode::Auto, false).unwrap().status,
            InstructionStatus::LoadedByCli
        );
        assert!(audit(&d, InjectMode::Auto, false).unwrap().text.is_none());
        // CLAUDE only: nothing to inject.
        let d = dir_with(&[("CLAUDE.md", "x")]);
        assert!(audit(&d, InjectMode::Auto, false).is_none());
        // both, no import: shadowed, injected with its text.
        let d = dir_with(&[("AGENTS.md", "rules"), ("CLAUDE.md", "other")]);
        let a = audit(&d, InjectMode::Auto, false).unwrap();
        assert!(matches!(a.status, InstructionStatus::Injected { .. }));
        assert_eq!(a.text.as_deref(), Some("rules"));
        // both with import: loaded.
        let d = dir_with(&[("AGENTS.md", "rules"), ("CLAUDE.md", "see @AGENTS.md\n")]);
        assert_eq!(
            audit(&d, InjectMode::Auto, false).unwrap().status,
            InstructionStatus::LoadedByCli
        );
        // old CLI: injected even when alone.
        let d = dir_with(&[("AGENTS.md", "rules")]);
        assert!(matches!(
            audit(&d, InjectMode::Auto, true).unwrap().status,
            InstructionStatus::Injected { .. }
        ));
        // forced / disabled.
        assert!(matches!(
            audit(&d, InjectMode::Always, false).unwrap().status,
            InstructionStatus::Injected { .. }
        ));
        let d2 = dir_with(&[("AGENTS.md", "r"), ("CLAUDE.md", "c")]);
        assert_eq!(
            audit(&d2, InjectMode::Never, true).unwrap().status,
            InstructionStatus::NotInjected
        );
        // no AGENTS.md at all.
        let d3 = dir_with(&[]);
        assert!(audit(&d3, InjectMode::Always, true).is_none());
    }

    #[test]
    fn large_agents_md_is_referenced_not_inlined() {
        let big = "x".repeat(MAX_INJECT_BYTES as usize + 1);
        let d = dir_with(&[("AGENTS.md", &big), ("CLAUDE.md", "c")]);
        let a = audit(&d, InjectMode::Auto, false).unwrap();
        assert!(a.text.is_none());
        assert!(matches!(a.status, InstructionStatus::Injected { .. }));
    }

    #[test]
    fn bundle_orders_vault_first_project_last_and_lists_sources() {
        let (_d, root, p) = project_with(&["Notes/"], &[]);
        std::fs::write(root.join("AGENTS.md"), "vault rules").unwrap();
        std::fs::write(root.join("CLAUDE.md"), "claude vault").unwrap();
        std::fs::write(root.join("Projects/P/CLAUDE.md"), "claude project").unwrap();
        let mut m = HashMap::new();
        m.insert(
            "folder:Notes".to_string(),
            vec![file("Notes/a.md", noon(2026, 12, 14))],
        );
        let fake = fake(m);
        let b = build(&BundleInput {
            root: &root,
            project: Some(&p),
            mode: InjectMode::Auto,
            cli_version: Some("2.1.325 (Claude Code)"),
            manifest: Some(&manifest(&p, &fake)),
            writer_cli: true,
            orchestration: None,
            memory: None,
            tools: &ClaudeAdapter,
            skills: &ClaudeAdapter,
            query_skills: &["writer-search", "writer-bases"],
            guidance: None,
            route: Route::Mcp,
            route_note: None,
        })
        .unwrap();
        let s = b.append_system_prompt.unwrap();
        let v = s.find("### AGENTS.md").unwrap();
        let pr = s.find("### Projects/P/AGENTS.md").unwrap();
        assert!(v < pr);
        assert!(s.contains("vault rules") && s.contains("Be brief."));
        assert!(s.contains("## Project: P") && s.contains("Notes/a.md"));
        assert_eq!(b.instructions.len(), 2);
    }

    #[test]
    fn bundle_is_the_writer_block_without_project_or_shadow() {
        let d = TempDir::new().unwrap();
        let root = d.path().canonicalize().unwrap();
        let input = |writer_cli| BundleInput {
            root: &root,
            project: None,
            mode: InjectMode::Auto,
            cli_version: None,
            manifest: None,
            writer_cli,
            orchestration: None,
            memory: None,
            tools: &ClaudeAdapter,
            skills: &ClaudeAdapter,
            query_skills: &["writer-search", "writer-bases"],
            guidance: None,
            route: Route::Mcp,
            route_note: None,
        };
        for cli in [false, true] {
            let b = build(&input(cli)).unwrap();
            assert_eq!(
                b.append_system_prompt.unwrap(),
                expected_block(&root, None, cli)
            );
        }
        // A project with a native-loaded AGENTS.md: the block, then the header, no instruction text.
        let (_d2, root2, p) = project_with(&[], &[]);
        let b = build(&BundleInput {
            root: &root2,
            project: Some(&p),
            mode: InjectMode::Auto,
            cli_version: Some("2.1.325"),
            manifest: None,
            writer_cli: false,
            orchestration: None,
            memory: None,
            tools: &ClaudeAdapter,
            skills: &ClaudeAdapter,
            query_skills: &["writer-search", "writer-bases"],
            guidance: None,
            route: Route::Mcp,
            route_note: None,
        })
        .unwrap();
        let s = b.append_system_prompt.unwrap();
        assert!(s.starts_with(&expected_block(&root2, Some(&p), false)));
        assert!(s.contains("## Project: P") && !s.contains("Be brief."));
    }

    /// Golden order of the whole prompt: Writer block, shadowed instructions (vault then project),
    /// project section; the shadowed audit text is untouched by the block.
    #[test]
    fn golden_prompt_order_with_shadowed_instructions() {
        let (_d, root, p) = project_with(&[], &[]);
        std::fs::write(root.join("AGENTS.md"), "vault rules\n").unwrap();
        std::fs::write(root.join("CLAUDE.md"), "c").unwrap();
        let b = build(&BundleInput {
            root: &root,
            project: Some(&p),
            mode: InjectMode::Auto,
            cli_version: Some("2.1.325"),
            manifest: None,
            writer_cli: true,
            orchestration: None,
            memory: None,
            tools: &ClaudeAdapter,
            skills: &ClaudeAdapter,
            query_skills: &["writer-search", "writer-bases"],
            guidance: None,
            route: Route::Mcp,
            route_note: None,
        })
        .unwrap();
        let expected = format!(
            "{}\nThe following instruction files are not loaded automatically; follow them. Later instructions take precedence over earlier ones.\n\n### AGENTS.md\n\nvault rules\n\n## Project: P\nDesc\nProject folder: Projects/P\n",
            expected_block(&root, Some(&p), true)
        );
        assert_eq!(b.append_system_prompt.unwrap(), expected);
    }
}
