use crate::error::AppError;
use crate::fs_entry::ResolvedEntry;
use crate::ignore::WorkspaceIgnore;
use crate::state::{AppState, WorkspaceState};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tauri::{Emitter, Manager, Runtime};

#[derive(Debug, Clone, Serialize)]
pub struct DirEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub is_markdown: bool,
    pub modified_at: u64,
    /// Creation time in seconds since the epoch. Falls back to the modified
    /// time on filesystems without a birth time (many Linux mounts).
    pub created_at: u64,
    /// Display-title override from frontmatter `title:`. `None` (directories, `.base`, notes
    /// without the property): the entry shows its file name. A heading is never a title.
    pub title: Option<String>,
    /// Vault-relative real path when this entry is a symlink followed inside the vault
    /// (`fs_entry`); absent for ordinary entries. The sidebar shows it as a tooltip.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub symlink_target: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FileContent {
    pub path: String,
    pub content: String,
    pub modified_at: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct WriteResult {
    pub path: String,
    pub modified_at: u64,
    /// The text that reached the disk when it is not the text sent: the note as Writer stamped
    /// it (`created_at`, `updated_at`; `vault_ops::write_note`). The editor takes its two values
    /// into its buffer (`SPECs/note-timestamps-spec.md`, rule 5). Never in an event: the note's
    /// text stays between the save and its caller.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub written: Option<String>,
}

use super::blocking;
use super::vault_edit::WindowCreates;

/// The note's display-title override: a non-empty top-level frontmatter `title:` read from the
/// first few KB. `None` means the note shows its file name; a heading is never a title.
fn extract_title(path: &Path) -> Option<String> {
    use std::io::Read;

    let mut file = fs::File::open(path).ok()?;
    let mut buf = vec![0u8; 4096];
    let n = file.read(&mut buf).ok()?;
    let text = std::str::from_utf8(&buf[..n]).ok()?;
    frontmatter_title(text)
}

fn frontmatter_title(text: &str) -> Option<String> {
    let fm = crate::index::frontmatter::split(text).fm?;
    for line in fm.lines() {
        // Top-level key only: an indented `title:` belongs to a nested property.
        let Some(value) = line.strip_prefix("title:") else {
            continue;
        };
        let value = value.trim();
        let title = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
            .unwrap_or(value)
            .trim();
        if !title.is_empty() {
            return Some(title.to_string());
        }
    }
    None
}

fn epoch_secs(time: std::io::Result<std::time::SystemTime>) -> Option<u64> {
    time.ok().map(|t| {
        t.duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    })
}

pub(crate) fn modified_time(path: &std::path::Path) -> u64 {
    fs::metadata(path)
        .ok()
        .and_then(|m| epoch_secs(m.modified()))
        .unwrap_or(0)
}

/// Creation time, falling back to the modified time where the platform or
/// filesystem exposes none, so created-time sorting degrades to modified-time
/// sorting instead of collapsing to zero.
pub(crate) fn created_time(path: &std::path::Path) -> u64 {
    fs::metadata(path)
        .ok()
        .and_then(|m| epoch_secs(m.created()).or_else(|| epoch_secs(m.modified())))
        .unwrap_or(0)
}

/// Files the sidebar, quick open and the file index surface: Markdown notes,
/// `.base` files (Obsidian Bases), code files and images (`code_files`). `DirEntry::is_markdown` is the
/// "listed file" flag for both; a `.base` has no title.
pub(crate) fn is_listed_file(path: &Path) -> bool {
    crate::code_files::is_listed_path(path)
}

fn is_base_file(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()) == Some("base")
}

/// Only notes carry a frontmatter title; `.base` and code files show their file name.
fn is_note_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("md"))
}

/// Is this directory entry hidden from the tree? Inside a vault the rule is
/// `code_files::rel_is_visible` (dot-folders hidden except `.agents/skills` and
/// `.claude/skills`, the ignored-folder list); outside one (no workspace root) a leading dot or an
/// ignored-folder name hides it.
fn entry_hidden(root: Option<&Path>, path: &Path, name: &str) -> bool {
    match root.and_then(|r| path.strip_prefix(r).ok()) {
        Some(rel) => !crate::code_files::rel_is_visible(rel),
        None => name.starts_with('.') || crate::code_files::rel_in_ignored_folder(Path::new(name)),
    }
}

/// Recursively checks if a directory contains at least one visible .md file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DirectoryContent {
    Markdown,
    Empty,
    Other,
}

/// Vault-relative real path of a followed link, for the sidebar tooltip.
fn symlink_target_label(real: &Path, root_real: Option<&Path>) -> String {
    root_real
        .and_then(|r| real.strip_prefix(r).ok())
        .unwrap_or(real)
        .to_string_lossy()
        .replace('\\', "/")
}

/// One entry of a listed folder that is neither hidden by the visibility policy nor ignored, with
/// symlinks resolved by `fs_entry` (the real path of a link must pass the same checks).
struct VisibleEntry {
    path: PathBuf,
    name: String,
    resolved: ResolvedEntry,
}

/// The walk context shared by every on-disk folder walk of this module.
struct Walk<'a> {
    ignore: Option<&'a WorkspaceIgnore>,
    root: Option<&'a Path>,
    root_real: Option<PathBuf>,
}

impl<'a> Walk<'a> {
    fn new(ignore: Option<&'a WorkspaceIgnore>, root: Option<&'a Path>) -> Self {
        Walk {
            ignore,
            root,
            root_real: crate::fs_entry::canonical_root(root),
        }
    }

    fn visible(
        &self,
        entry: Result<std::fs::DirEntry, std::io::Error>,
        parent_real: &Path,
    ) -> Result<Option<VisibleEntry>, AppError> {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if entry_hidden(self.root, &path, &name) {
            return Ok(None);
        }
        let Some(resolved) = crate::fs_entry::resolve_entry(
            &path,
            entry.file_type()?,
            parent_real,
            self.root_real.as_deref(),
        ) else {
            return Ok(None);
        };
        if let Some(matcher) = self.ignore {
            let is_dir = resolved.is_dir();
            if matcher.is_ignored(&path, is_dir)
                || (resolved.symlink && matcher.is_ignored(&resolved.real, is_dir))
            {
                return Ok(None);
            }
        }
        Ok(Some(VisibleEntry {
            path,
            name,
            resolved,
        }))
    }

    /// Canonical path of a folder about to be walked.
    fn real_of(&self, dir: &Path) -> PathBuf {
        dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf())
    }
}

/// Classify a directory tree through the same visible/ignored lens as the
/// sidebar. Folder-only trees count as empty so a newly created folder stays
/// available for authoring; a visible non-Markdown file makes the tree
/// `Other`. A Markdown file wins immediately. `visited` holds the canonical
/// folders already walked: a symlink cycle (or a folder reachable twice) is walked once.
fn classify_directory_content(
    walk: &Walk,
    path: &Path,
    real: &Path,
    visited: &mut HashSet<PathBuf>,
) -> Result<DirectoryContent, AppError> {
    let mut content = DirectoryContent::Empty;
    for entry in fs::read_dir(path)? {
        let Some(e) = walk.visible(entry, real)? else {
            continue;
        };
        if e.resolved.is_file() {
            if is_listed_file(&e.path) {
                return Ok(DirectoryContent::Markdown);
            }
            content = DirectoryContent::Other;
        } else if visited.insert(e.resolved.real.clone()) {
            match classify_directory_content(walk, &e.path, &e.resolved.real, visited)? {
                DirectoryContent::Markdown => return Ok(DirectoryContent::Markdown),
                DirectoryContent::Other => content = DirectoryContent::Other,
                DirectoryContent::Empty => {}
            }
        }
    }
    Ok(content)
}

/// Does a directory earn a sidebar row? One whose subtree holds a listed file
/// does, and so does an empty folder tree (a fresh folder stays available for
/// authoring); one holding only non-listed files does not. The name mirror
/// answers the common case in O(1), but it trails the watcher: a note an agent
/// just wrote into a new folder, or a scan still catching up on a restart,
/// leaves the mirror saying "no listed file here" while the file is on disk.
/// So a folder the mirror has no listed file for is judged from disk — never
/// hidden on the mirror's word alone, or a fresh folder vanishes until its note
/// is indexed (and stays gone until something refreshes its parent again).
fn directory_is_sidebar_visible(
    path: &Path,
    state: Option<&WorkspaceState>,
) -> Result<bool, AppError> {
    if let Some(state) = state {
        let root = state.workspace_root.read().clone();
        let walk_root = root.as_deref();
        // The name mirror holds REAL paths only (the index never follows links), so a followed
        // symlink folder (`.agents/skills -> ../LLM-Agents/skills`) is asked by its canonical
        // path: asked lexically it is absent, which read as "no listed file here" and, with the
        // index ready, hid the folder as soon as it held a file.
        let real = Walk::new(None, walk_root).real_of(path);
        // `Some(true)`: the mirror already holds a listed file below here.
        if state.names.dir_has_listed(&real) == Some(true) {
            return Ok(true);
        }
        // Snapshot the `Arc<WorkspaceIgnore>` under a brief read lock and
        // release immediately — the recursive fallback below does file I/O
        // and must not hold the RwLock across syscalls (it would block a
        // concurrent workspace switch's `workspace_ignore.write()`).
        let ignore_arc: Option<Arc<WorkspaceIgnore>> =
            state.workspace_ignore.read().as_ref().map(Arc::clone);
        let walk = Walk::new(ignore_arc.as_deref(), walk_root);
        let mut visited = HashSet::from([real.clone()]);
        return Ok(matches!(
            classify_directory_content(&walk, path, &real, &mut visited)?,
            DirectoryContent::Markdown | DirectoryContent::Empty
        ));
    }
    let walk = Walk::new(None, None);
    let real = walk.real_of(path);
    let mut visited = HashSet::from([real.clone()]);
    Ok(matches!(
        classify_directory_content(&walk, path, &real, &mut visited)?,
        DirectoryContent::Markdown | DirectoryContent::Empty
    ))
}

pub fn read_directory_impl(
    path: &str,
    state: Option<&WorkspaceState>,
) -> Result<Vec<DirEntry>, AppError> {
    read_directory_with(path, state, true)
}

/// `titles: false` skips `extract_title`, which opens every markdown file of the folder. The
/// plugin vault walks and lists folders without ever showing a title.
pub fn read_directory_with(
    path: &str,
    state: Option<&WorkspaceState>,
    titles: bool,
) -> Result<Vec<DirEntry>, AppError> {
    let dir_path = PathBuf::from(path);
    if !dir_path.exists() {
        return Err(AppError::NotFound(path.to_string()));
    }

    // Snapshot the `Arc<WorkspaceIgnore>` under a brief read lock and release
    // immediately — we must NOT hold the RwLock across the per-file I/O
    // below. `extract_title` can block for seconds on iCloud placeholders or
    // slow disks; if the guard were still held, a concurrent workspace
    // switch's `workspace_ignore.write()` in `prepare_workspace_state` would
    // be blocked, freezing the switch IPC.
    let ignore_arc: Option<Arc<WorkspaceIgnore>> =
        state.and_then(|s| s.workspace_ignore.read().as_ref().map(Arc::clone));
    let ignore_matcher: Option<&WorkspaceIgnore> = ignore_arc.as_deref();

    let root_snapshot: Option<PathBuf> = state.and_then(|s| s.workspace_root.read().clone());
    let root_ref = root_snapshot.as_deref();

    let mut dirs = Vec::new();
    let mut files = Vec::new();

    let walk = Walk::new(ignore_matcher, root_ref);
    let dir_real = walk.real_of(&dir_path);

    // Hidden and ignored entries never reach here (`Walk::visible`; the workspace `.gitignore`
    // stays available because only listed files and folders are surfaced, never dotfiles, see
    // the sidebar spec). Symlinks arrive resolved (`fs_entry`).
    for entry in fs::read_dir(&dir_path)?.flatten() {
        let Some(VisibleEntry {
            path: entry_path,
            name,
            resolved,
        }) = walk.visible(Ok(entry), &dir_real)?
        else {
            continue;
        };
        let symlink_target = resolved
            .symlink
            .then(|| symlink_target_label(&resolved.real, walk.root_real.as_deref()));

        if resolved.is_dir() {
            // `.agents` / `.claude` show only when they hold a `skills` folder (the rest of
            // those folders is hidden), so a settings-only `.claude` never appears empty. The
            // folder may be a followed symlink; a link leaving the vault does not count.
            // Judged by the real path: a link to a settings-only `.claude` is not shown either.
            let agent_root = walk
                .root_real
                .as_deref()
                .and_then(|r| resolved.real.strip_prefix(r).ok())
                .is_some_and(crate::code_files::is_agent_root_rel);
            let visible = if agent_root {
                crate::fs_entry::resolve_path(
                    &entry_path.join("skills"),
                    &resolved.real,
                    walk.root_real.as_deref(),
                )
                .is_some_and(|s| s.is_dir())
            } else {
                directory_is_sidebar_visible(&entry_path, state)?
            };
            if visible {
                dirs.push(DirEntry {
                    name,
                    path: entry_path.to_string_lossy().to_string(),
                    is_dir: true,
                    is_markdown: false,
                    modified_at: modified_time(&entry_path),
                    created_at: created_time(&entry_path),
                    title: None,
                    symlink_target,
                });
            }
        } else if is_listed_file(&entry_path) {
            let title = if !titles || !is_note_file(&entry_path) {
                None
            } else {
                extract_title(&entry_path)
            };
            files.push(DirEntry {
                name,
                path: entry_path.to_string_lossy().to_string(),
                is_dir: false,
                is_markdown: true,
                modified_at: modified_time(&entry_path),
                created_at: created_time(&entry_path),
                title,
                symlink_target,
            });
        }
    }

    // Sort dirs-first, then alphabetical by filename within each group. This is
    // a stable baseline for every consumer; the sidebar tree re-sorts by its
    // visible label (title or stem) in `flatten-tree.ts`.
    dirs.sort_by_key(|a| a.name.to_lowercase());
    files.sort_by_key(|a| a.name.to_lowercase());
    dirs.extend(files);
    Ok(dirs)
}

#[tauri::command]
pub async fn read_directory(
    path: String,
    titles: Option<bool>,
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<Vec<DirEntry>, AppError> {
    let state = authorized_state(&app, &webview, &[&path])?;
    blocking(move || read_directory_with(&path, Some(&state), titles.unwrap_or(true))).await
}

/// Resolve this window's state and reject any path outside its allowed
/// roots (workspace root, or the one standalone file). Every command that
/// takes a raw path from the webview goes through this, so script running in
/// the webview — including plugin code — cannot reach other files.
fn authorized_state<R: Runtime>(
    app: &tauri::AppHandle<R>,
    webview: &tauri::Webview<R>,
    paths: &[&str],
) -> Result<Arc<WorkspaceState>, AppError> {
    let state = app.state::<AppState>().get_or_create(webview.label());
    for path in paths {
        state.authorize_path(Path::new(path))?;
    }
    Ok(state)
}

pub fn read_file_impl(path: &str) -> Result<FileContent, AppError> {
    let file_path = PathBuf::from(path);
    if !file_path.exists() {
        return Err(AppError::NotFound(path.to_string()));
    }
    // Code files are guarded: never past 20 MiB, never binary or invalid UTF-8.
    let content = if crate::code_files::is_code_path(&file_path) {
        crate::code_files::read_text_guarded(&file_path.canonicalize()?)
            .map_err(|e| AppError::Io(e.to_string()))?
    } else {
        fs::read_to_string(&file_path)?
    };
    Ok(FileContent {
        path: path.to_string(),
        content,
        modified_at: modified_time(&file_path),
    })
}

#[tauri::command]
pub async fn read_file(
    path: String,
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<FileContent, AppError> {
    authorized_state(&app, &webview, &[&path])?;
    blocking(move || read_file_impl(&path)).await
}

pub fn write_file_impl(path: &str, content: &str) -> Result<WriteResult, AppError> {
    write_bytes_impl(path, content.as_bytes())
}

/// The editor's save of `content` over `resolved` (the authorised, resolved form of `path`): a
/// file of the vault at `root` goes through the one note write (`vault_ops::write_note`, which
/// stamps an eligible note in a vault that keeps the keys); anything else (a standalone window's
/// file, no vault) is written as it is.
pub fn save_file_impl(
    root: Option<&Path>,
    resolved: &Path,
    path: &str,
    content: &str,
) -> Result<WriteResult, AppError> {
    save_file_impl_with(root, resolved, path, content, None)
}

/// [`save_file_impl`] with a `shape` of the text that reaches the disk, called after the stamp and
/// before the write commits (never in an event): a caller that records what it is about to write
/// records the final bytes, not its own text.
fn save_file_impl_with(
    root: Option<&Path>,
    resolved: &Path,
    path: &str,
    content: &str,
    shape: Option<&mut dyn FnMut(String) -> Result<String, crate::vault_ops::VaultOpError>>,
) -> Result<WriteResult, AppError> {
    let rel = root.and_then(|r| {
        let root = r.canonicalize().ok()?;
        Some((crate::vault_events::rel_of(&root, resolved)?, root))
    });
    let Some((rel, root)) = rel else {
        let (final_text, written) =
            crate::vault_ops::shape_text(content, content.to_string(), shape)
                .map_err(crate::commands::vault_edit::op_err)?;
        let mut result = write_file_impl(path, &final_text)?;
        result.written = written;
        return Ok(result);
    };
    // the bytes go to the path that was authorised, never to the normalised name `rel`
    let stamping = crate::vault_ops::stamping_for(&root, &rel);
    let written = crate::vault_ops::write_note_over_with(
        &root,
        &rel,
        Path::new(path),
        content,
        crate::vault_ops::Origin::Edit,
        stamping.as_ref(),
        shape,
    )
    .map_err(crate::commands::vault_edit::op_err)?;
    Ok(WriteResult {
        path: path.to_string(),
        modified_at: modified_time(resolved),
        written,
    })
}

#[cfg(test)]
type BeforeRenameFn = Box<dyn Fn(&Path)>;

#[cfg(test)]
type BeforeRenameHook = std::cell::RefCell<Option<BeforeRenameFn>>;

#[cfg(test)]
thread_local! {
    /// A test's hook called with the path right before its rename commits a write.
    static BEFORE_RENAME: BeforeRenameHook = const { std::cell::RefCell::new(None) };
}

/// The atomic write both save paths share: temp file + rename to `file_path`, keeping the
/// mode of the file being replaced.
fn write_bytes_atomic(
    file_path: &Path,
    reported_path: &str,
    content: &[u8],
) -> Result<WriteResult, AppError> {
    write_bytes_atomic_gated(file_path, reported_path, content, &|| true)?
        .ok_or_else(|| AppError::Io("the replacement was refused".into()))
}

/// [`write_bytes_atomic`] that asks `gate` right before the rename and, when it says no, removes
/// the temporary file and replaces nothing (`None`). The gate narrows a rename's window; it
/// cannot close it: a rename replaces whatever is at the path, so a program that saves in the
/// instant between the gate and the rename still loses its save.
fn write_bytes_atomic_gated(
    file_path: &Path,
    reported_path: &str,
    content: &[u8],
    gate: &dyn Fn() -> bool,
) -> Result<Option<WriteResult>, AppError> {
    // Atomic write: write to temp file, then rename, both in the one folder that was opened
    // (`open_folder`: `file_path` comes with its links resolved, and none is followed here)
    let (folder, name) = crate::open_folder::Folder::of(file_path)?;
    let temp = crate::vault_ops::temp_name();
    // Keep the mode of the file being replaced: an edited script stays executable.
    crate::vault_ops::write_new(&folder, &temp, &mut &*content, folder.permissions(name))?;
    #[cfg(test)]
    run_before_rename(file_path);
    if !gate() {
        let _ = folder.remove(&temp);
        return Ok(None);
    }
    crate::vault_writes::about_to_change(file_path);
    if let Err(e) = folder.rename(&temp, &folder, name) {
        let _ = folder.remove(&temp);
        return Err(e.into());
    }

    Ok(Some(WriteResult {
        path: reported_path.to_string(),
        modified_at: modified_time(file_path),
        written: None,
    }))
}

/// [`write_bytes_impl_no_follow`] that replaces the file only while `gate` (asked right before
/// the rename) says yes: `None` when it did not.
pub fn write_bytes_impl_no_follow_gated(
    path: &str,
    content: &[u8],
    gate: &dyn Fn() -> bool,
) -> Result<Option<WriteResult>, AppError> {
    write_bytes_atomic_gated(Path::new(path), path, content, gate)
}

/// A test's hook run with the path right before a write's rename (and before its gate).
#[cfg(test)]
pub(crate) fn before_rename_hook(hook: Option<BeforeRenameFn>) {
    BEFORE_RENAME.with(|h| *h.borrow_mut() = hook);
}

/// Runs the test's hook: every write that commits a temporary file calls it right before.
#[cfg(test)]
pub(crate) fn run_before_rename(path: &Path) {
    BEFORE_RENAME.with(|h| {
        if let Some(f) = h.borrow().as_ref() {
            f(path);
        }
    });
}

/// [`write_file_impl`] for bytes (an exported PNG): the same atomic, link-following write.
/// The command authorised the resolved path (inside the vault), so the links of `path` are followed
/// to its target; a caller that holds the resolved path uses [`write_bytes_impl_no_follow`].
pub fn write_bytes_impl(path: &str, content: &[u8]) -> Result<WriteResult, AppError> {
    // A symlink is written through to its target, never replaced by the rename below. The command
    // authorised the resolved path (inside the vault) before getting here.
    let target = crate::fs_entry::write_target(Path::new(path))?;
    let file_path = crate::vault_ops::resolve_lenient(&target).unwrap_or(target);
    write_bytes_atomic(&file_path, path, content)
}

/// [`write_bytes_impl`] for a caller that holds the resolved path (`vault_ops::write_bytes`): it is
/// written as it stands, so a link planted at the leaf at the last moment is replaced by the
/// rename, never written through, and one planted above it is an error.
pub fn write_bytes_impl_no_follow(path: &str, content: &[u8]) -> Result<WriteResult, AppError> {
    write_bytes_atomic(Path::new(path), path, content)
}

/// The editor's save ([`save_file_impl`]) with the digest of what it did remembered for what may
/// be trusted of a skill file (`features/skills`, `watcher::record_write_digest`): the bytes
/// replaced, read just before the write, and the bytes committed to disk (the stamped text when
/// the save was stamped). Recorded before the rename, so a watcher event for the new file never
/// finds the caller's text.
fn save_recording(
    state: &WorkspaceState,
    root: Option<&Path>,
    resolved: &Path,
    path: &str,
    content: &str,
) -> Result<WriteResult, AppError> {
    let mut before = None;
    if path.contains("/.agents/skills/") {
        before = match crate::open_folder::read(resolved) {
            Ok(b) => Some(Some(b)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(None),
            Err(_) => None,
        };
    }
    if before.is_none() {
        return save_file_impl(root, resolved, path, content);
    }
    let mut hook = |text: String| -> Result<String, crate::vault_ops::VaultOpError> {
        crate::watcher::record_write_digest(
            state,
            Path::new(path),
            before.as_ref().and_then(|b| b.as_deref()),
            text.as_bytes(),
        );
        Ok(text)
    };
    let shape: Option<&mut dyn FnMut(String) -> Result<String, crate::vault_ops::VaultOpError>> =
        Some(&mut hook);
    save_file_impl_with(root, resolved, path, content, shape)
}

#[tauri::command]
pub async fn write_file(
    path: String,
    content: String,
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<WriteResult, AppError> {
    // Record self-write before spawning (fast, just a HashMap insert).
    // The record is per-window so only this window's watcher suppresses
    // the echo — if another window is watching the same workspace it
    // still sees a genuine file-changed event.
    let state = app.state::<AppState>().get_or_create(webview.label());
    let resolved = state.authorize_path(Path::new(&path))?;
    let root = state.workspace_root.read().clone();
    let label = webview.label().to_string();
    crate::watcher::record_write(&state, &PathBuf::from(&path));
    let write_path = PathBuf::from(&path);
    let digest_state = state.clone();
    let result = blocking(move || {
        save_recording(&digest_state, root.as_deref(), &resolved, &path, &content)
    })
    .await?;
    state.update_index_modified_at(&write_path, result.modified_at);
    let _ = app.emit_to(
        label,
        "sidebar:metadata-changed",
        &WriteResult {
            written: None,
            ..result.clone()
        },
    );
    Ok(result)
}

pub(crate) fn markdown_file_entry(path: &Path) -> Option<DirEntry> {
    if !path.is_file()
        || !(path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("md"))
            || is_base_file(path)
            || crate::code_files::is_listed_path(path))
    {
        return None;
    }

    let name = path.file_name()?.to_string_lossy().to_string();
    Some(DirEntry {
        name,
        path: path.to_string_lossy().to_string(),
        is_dir: false,
        is_markdown: true,
        modified_at: modified_time(path),
        created_at: created_time(path),
        title: if is_note_file(path) {
            extract_title(path)
        } else {
            None
        },
        symlink_target: None,
    })
}

pub fn read_recent_files_impl(
    state: &WorkspaceState,
    limit: usize,
    offset: usize,
) -> Result<Vec<DirEntry>, AppError> {
    let paths = state
        .names
        .recent(offset, limit)
        .map_err(crate::commands::index::app_err)?;
    Ok(paths
        .into_iter()
        .filter_map(|path| markdown_file_entry(&path))
        .collect())
}

#[tauri::command]
pub async fn read_recent_files(
    limit: Option<u32>,
    offset: Option<u32>,
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<Vec<DirEntry>, AppError> {
    let limit = limit.unwrap_or(8).clamp(1, 100) as usize;
    let offset = offset.unwrap_or(0) as usize;
    blocking(move || {
        // Opens the window's index (and binds the name mirror) if needed.
        let (state, _) = crate::commands::index::window_index(&app, &webview)?;
        read_recent_files_impl(&state, limit, offset)
    })
    .await
}

/// Drop every path this window may not touch (symlinks and `..` resolved).
pub fn retain_authorized(state: &WorkspaceState, paths: Vec<String>) -> Vec<String> {
    paths
        .into_iter()
        .filter(|p| state.authorize_path(Path::new(p)).is_ok())
        .collect()
}

pub fn read_file_entries_impl(paths: Vec<String>, root: &Path) -> Vec<DirEntry> {
    paths
        .into_iter()
        .filter_map(|path| {
            let path = PathBuf::from(path);
            if !path.starts_with(root) {
                return None;
            }
            markdown_file_entry(&path)
        })
        .collect()
}

#[tauri::command]
pub async fn read_file_entries(
    paths: Vec<String>,
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<Vec<DirEntry>, AppError> {
    let state = app.state::<AppState>().get_or_create(webview.label());
    let root = state
        .workspace_root
        .read()
        .clone()
        .ok_or(AppError::NoWorkspace)?;
    // `starts_with` in the impl is lexical (`root/../x` passes): resolve first
    let paths = retain_authorized(&state, paths);
    blocking(move || Ok(read_file_entries_impl(paths, &root))).await
}

/// A new file at `path`, which must not exist, in the vault at `root`: a note is created stamped in
/// a vault that keeps the two keys (`vault_ops::create_note`).
pub fn create_file_in(root: Option<&Path>, path: &str) -> Result<FileContent, AppError> {
    create_file_with(root, path, "# ")
}

/// [`create_file_in`] with the text of the file.
fn create_file_with(root: Option<&Path>, path: &str, text: &str) -> Result<FileContent, AppError> {
    use crate::vault_ops;
    let file_path = PathBuf::from(path);
    // the path as the vault knows it (a folder reached through a link inside it)
    let resolved = vault_ops::resolve_lenient(&file_path).unwrap_or(file_path.clone());
    let in_vault = root.and_then(|r| Some((r, crate::vault_events::rel_of(r, &resolved)?)));
    let written = match in_vault {
        Some((root, rel)) => vault_ops::create_note(root, &rel, &file_path, text),
        None => vault_ops::create_bytes(&resolved, text.as_bytes())
            .map(|made| made.then(|| text.to_string())),
    };
    let content = written
        .map_err(|e| match e {
            // a folder that went away is a failed write, as any other
            vault_ops::VaultOpError::NotFound(m) => AppError::Io(m),
            e => crate::commands::vault_edit::op_err(e),
        })?
        .ok_or_else(|| AppError::AlreadyExists(path.to_string()))?;
    crate::telemetry::track("file_created");
    Ok(FileContent {
        path: path.to_string(),
        content,
        modified_at: modified_time(&file_path),
    })
}

#[tauri::command]
pub async fn create_file<R: Runtime>(
    path: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<FileContent, AppError> {
    let state = authorized_state(&app, &webview, &[&path])?;
    let root = state
        .workspace_root
        .read()
        .as_deref()
        .and_then(|r| r.canonicalize().ok());
    let window = WindowCreates::of(&app, webview.label());
    blocking(move || {
        let made = create_file_in(root.as_deref(), &path)?;
        window.made(Path::new(&made.path), None);
        Ok(made)
    })
    .await
}

/// `content` in a new file beside `source`: `note copy.md`, or the first of `note copy 2.md`,
/// `note copy 3.md`… that is free.
fn duplicate_file_in(
    root: Option<&Path>,
    source: &Path,
    content: &str,
) -> Result<FileContent, AppError> {
    let part = |p: Option<&std::ffi::OsStr>| p.map(|p| p.to_string_lossy().into_owned());
    let stem = part(source.file_stem())
        .ok_or_else(|| AppError::InvalidPath(source.to_string_lossy().into_owned()))?;
    let suffix = part(source.extension()).map_or(String::new(), |ext| format!(".{ext}"));
    let base = format!("{stem} copy");
    crate::vault_ops::first_free(&base, crate::vault_ops::Numbering::FromTwo, |name| {
        let target = source.with_file_name(format!("{name}{suffix}"));
        match create_file_with(root, &target.to_string_lossy(), content) {
            Err(AppError::AlreadyExists(_)) => Ok(None),
            made => made.map(Some),
        }
    })
}

/// "Duplicate": `content` (what the user sees of the file at `path`, saved or not) as a new file
/// beside it, never over another. Answers the new file's path.
#[tauri::command]
pub async fn duplicate_file<R: Runtime>(
    path: String,
    content: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<String, AppError> {
    // the folder too: the copy goes there, and a single-file window reaches only its own file
    let folder = Path::new(&path)
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let state = authorized_state(&app, &webview, &[&path, &folder])?;
    let root = state
        .workspace_root
        .read()
        .as_deref()
        .and_then(|r| r.canonicalize().ok());
    let window = WindowCreates::of(&app, webview.label());
    blocking(move || {
        let made = duplicate_file_in(root.as_deref(), Path::new(&path), &content)?;
        window.made(Path::new(&made.path), None);
        Ok(made.path)
    })
    .await
}

pub fn create_directory_impl(path: &str) -> Result<DirEntry, AppError> {
    let dir_path = PathBuf::from(path);
    if let Some(parent) = dir_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir(&dir_path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::AlreadyExists {
            AppError::AlreadyExists(path.to_string())
        } else {
            AppError::Io(error.to_string())
        }
    })?;
    let name = dir_path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    crate::telemetry::track("folder_created");
    Ok(DirEntry {
        name,
        path: path.to_string(),
        is_dir: true,
        is_markdown: false,
        modified_at: modified_time(&dir_path),
        created_at: created_time(&dir_path),
        title: None,
        symlink_target: None,
    })
}

#[tauri::command]
pub async fn create_directory(
    path: String,
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<DirEntry, AppError> {
    authorized_state(&app, &webview, &[&path])?;
    blocking(move || create_directory_impl(&path)).await
}

macro_rules! sidebar_entry_kinds {
    ($( $variant:ident => $wire:literal ),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, Deserialize, Serialize)]
        pub enum SidebarEntryKind {
            $(#[serde(rename = $wire)] $variant),+
        }

        impl SidebarEntryKind {
            #[cfg(test)]
            const ALL: &'static [Self] = &[$(Self::$variant),+];
        }
    };
}

sidebar_entry_kinds!(File => "file", Folder => "folder");

fn create_sidebar_candidate(
    root: &Path,
    candidate: &Path,
    kind: SidebarEntryKind,
) -> Result<DirEntry, AppError> {
    match kind {
        SidebarEntryKind::File => create_file_in(Some(root), &candidate.to_string_lossy())
            .and_then(|_| {
                markdown_file_entry(candidate)
                    .ok_or_else(|| AppError::Io("Created Markdown file is unreadable".into()))
            }),
        SidebarEntryKind::Folder => create_directory_impl(&candidate.to_string_lossy()),
    }
}

fn create_sidebar_entry_with(
    parent_path: &Path,
    workspace_root: &Path,
    kind: SidebarEntryKind,
    mut create_candidate: impl FnMut(&Path, SidebarEntryKind) -> Result<DirEntry, AppError>,
) -> Result<DirEntry, AppError> {
    let root = workspace_root
        .canonicalize()
        .map_err(|error| AppError::Io(error.to_string()))?;
    let parent = parent_path
        .canonicalize()
        .map_err(|_| AppError::NotFound(parent_path.to_string_lossy().to_string()))?;
    if !parent.is_dir() || !parent.starts_with(&root) {
        return Err(AppError::InvalidPath(
            parent_path.to_string_lossy().to_string(),
        ));
    }

    let (base, suffix) = match kind {
        SidebarEntryKind::File => ("Untitled", ".md"),
        SidebarEntryKind::Folder => ("Untitled Folder", ""),
    };
    crate::vault_ops::first_free(base, crate::vault_ops::Numbering::FromTwo, |name| {
        match create_candidate(&parent.join(format!("{name}{suffix}")), kind) {
            Ok(mut entry) => {
                // Created through a symlinked folder: the entry belongs to the path the user
                // opened (`.agents/skills/x`), not to the real folder it was written into.
                if parent != parent_path && parent_path.starts_with(&root) {
                    entry.path = parent_path.join(&entry.name).to_string_lossy().into_owned();
                }
                Ok(Some(entry))
            }
            Err(AppError::AlreadyExists(_)) => Ok(None),
            Err(error) => Err(error),
        }
    })
}

#[cfg(test)]
pub fn create_sidebar_entry_impl(
    parent_path: &Path,
    workspace_root: &Path,
    kind: SidebarEntryKind,
) -> Result<DirEntry, AppError> {
    create_sidebar_entry_with(parent_path, workspace_root, kind, |candidate, kind| {
        create_sidebar_candidate(workspace_root, candidate, kind)
    })
}

fn create_sidebar_entry_for_snapshot(
    state: &WorkspaceState,
    parent_path: &Path,
    workspace_root: &Path,
    workspace_epoch: u64,
    kind: SidebarEntryKind,
) -> Result<DirEntry, AppError> {
    create_sidebar_entry_with(parent_path, workspace_root, kind, |candidate, kind| {
        state
            .with_workspace_snapshot(workspace_root, workspace_epoch, || {
                let live_root = workspace_root
                    .canonicalize()
                    .map_err(|error| AppError::Io(error.to_string()))?;
                if live_root != workspace_root {
                    return Err(AppError::InvalidPath(
                        "Workspace folder changed before the sidebar entry could be created".into(),
                    ));
                }
                let live_parent = parent_path
                    .canonicalize()
                    .map_err(|_| AppError::NotFound(parent_path.to_string_lossy().into_owned()))?;
                if !live_parent.is_dir() || !live_parent.starts_with(&live_root) {
                    return Err(AppError::InvalidPath(
                        parent_path.to_string_lossy().into_owned(),
                    ));
                }
                let file_name = candidate.file_name().ok_or_else(|| {
                    AppError::InvalidPath(candidate.to_string_lossy().into_owned())
                })?;
                create_sidebar_candidate(&live_root, &live_parent.join(file_name), kind)
            })
            .ok_or_else(|| {
                AppError::InvalidPath(
                    "Workspace changed before the sidebar entry could be created".into(),
                )
            })?
    })
}

#[tauri::command]
pub async fn create_sidebar_entry<R: Runtime>(
    parent_path: String,
    kind: SidebarEntryKind,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<DirEntry, AppError> {
    let state = app.state::<AppState>().get_or_create(webview.label());
    let (root, epoch) = state.workspace_snapshot().ok_or(AppError::NoWorkspace)?;
    let window = WindowCreates::of(&app, webview.label());
    blocking(move || {
        let parent = Path::new(&parent_path);
        let entry = create_sidebar_entry_for_snapshot(&state, parent, &root, epoch, kind)?;
        // the watcher tells of a new folder
        if !entry.is_dir {
            window.made(Path::new(&entry.path), None);
        }
        Ok(entry)
    })
    .await
}

/// What [`relocate_entry`] did to the links of the vault.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RelocateResult {
    /// Links rewritten across the vault.
    pub links: usize,
    /// Files in which links were rewritten.
    pub files: usize,
    /// Links to the file that could not be rewritten automatically.
    pub skipped: usize,
    /// Files whose kind could not read them (a damaged drawing): kept as they are, links not updated.
    pub unreadable: usize,
    /// Chat notes owned by another device whose links to the file were not rewritten (read-only
    /// on this device; reported so a rename never looks clean while such links stay broken).
    pub foreign: usize,
    /// False when the vault index was still building: the file was moved but
    /// links were not updated (a partial link graph would miss referrers).
    pub links_updated: bool,
}

fn vault_err(e: crate::vault_ops::VaultOpError) -> AppError {
    use crate::vault_ops::VaultOpError as V;
    match e {
        V::NotFound(m) => AppError::NotFound(m),
        V::Invalid(m) if m.ends_with("already exists") => AppError::AlreadyExists(m),
        V::Invalid(m) => AppError::InvalidPath(m),
        V::Refused(m) => AppError::Refused(m),
        other => AppError::Io(other.to_string()),
    }
}

/// The one rename or move of a vault file or folder, for a caller that holds the vault (and its
/// index, when it has one): `relocate::move_path`, the code behind `writer move`, with the links
/// to what moves rewritten whenever the index is ready. A symbolic link itself is refused, and
/// what the window authorized in a protected or hidden folder moves with no link pass.
pub(crate) fn relocate_in(
    root: &Path,
    index: Option<&crate::index::Index>,
    old_path: &str,
    new_path: &str,
    device: Option<&str>,
) -> Result<RelocateResult, AppError> {
    relocate_in_filtered(
        root,
        index,
        old_path,
        new_path,
        crate::relocate::LinkEdits::All(device),
    )
}

/// This device's id resolved from the app data folder (minted once, rotated when the host name
/// changed): the one identity the link-rewriting commands act as.
fn local_device_id<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Option<String> {
    app.path()
        .app_data_dir()
        .ok()
        .and_then(|dir| crate::device::desktop_id(&dir))
}

/// [`relocate_in`] with the link pass admitting `edits`: production callers pass the acting
/// device (`LinkEdits::All(device)`); `LinkEdits::ExceptChatNotes` is the test-only skip-all
/// policy that leaves every chat-note referrer untouched.
pub(crate) fn relocate_in_filtered(
    root: &Path,
    index: Option<&crate::index::Index>,
    old_path: &str,
    new_path: &str,
    edits: crate::relocate::LinkEdits<'_>,
) -> Result<RelocateResult, AppError> {
    let root = &root
        .canonicalize()
        .map_err(|e| AppError::Io(e.to_string()))?;
    for p in [old_path, new_path] {
        let lexical = crate::vault_ops::lexical_rel(root, p).map_err(vault_err)?;
        let resolved = crate::vault_ops::confine_unprotected(root, p).map_err(vault_err)?;
        if crate::agent::chat_store::is_chat_shaped_path(&lexical)
            || crate::agent::chat_store::is_chat_shaped_path(&resolved.rel)
        {
            if let Some(link) = crate::fs_entry::symlink_in_path(root, Path::new(&lexical)) {
                return Err(vault_err(crate::vault_ops::VaultOpError::Invalid(format!(
                    "{p} goes through the link {}, which Writer does not write through",
                    link.display()
                ))));
            }
        }
    }
    let scope = crate::relocate::MoveScope::Authorized;
    let moved = crate::relocate::move_path_filtered(root, index, scope, old_path, new_path, edits)
        .map_err(vault_err)?;
    Ok(RelocateResult {
        links: moved.links,
        files: moved.files,
        skipped: moved.skipped,
        unreadable: moved.unreadable,
        foreign: moved.foreign,
        links_updated: moved.links_updated,
    })
}

/// Rename or move one file or folder and rewrite every link to it, using the same `relocate`
/// plan/apply as `writer move` ([`relocate_in`]).
#[tauri::command]
pub async fn relocate_entry(
    old_path: String,
    new_path: String,
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<RelocateResult, AppError> {
    let state = authorized_state(&app, &webview, &[&old_path, &new_path])?;
    blocking(move || {
        let index = crate::commands::index::window_index(&app, &webview).map(|(_, i)| i);
        let device = local_device_id(&app);
        relocate_window(&state, index, &old_path, &new_path, device.as_deref())
    })
    .await
}

/// [`relocate_in`] for a window: with its index when it has one, and without it (the move is done
/// alone, no link is rewritten) when the index cannot be had, so a caller such as the Obsidian
/// host's `adapter.rename` never fails for want of one.
pub(crate) fn relocate_window(
    state: &WorkspaceState,
    index: Result<Arc<crate::index::Index>, AppError>,
    old_path: &str,
    new_path: &str,
    device: Option<&str>,
) -> Result<RelocateResult, AppError> {
    let index = index.ok();
    let root = match &index {
        Some(i) => i.root().to_path_buf(),
        None => state
            .workspace_root
            .read()
            .clone()
            .ok_or(AppError::NoWorkspace)?,
    };
    relocate_in(&root, index.as_deref(), old_path, new_path, device)
}

/// What [`retitle_note`] did (or, for a dry run, would do).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RetitleResult {
    /// The display title before (`None`: the note showed its file name) and after.
    pub old: Option<String>,
    pub new: Option<String>,
    /// Alias links (`[[File|Old title]]`) rewritten across the vault, and the notes holding them.
    pub links: usize,
    pub files: usize,
    /// False when the index was still building: only the note's frontmatter changed.
    pub links_updated: bool,
    /// Something is (or would be) written.
    pub changed: bool,
}

/// Set (`title`) or clear (`None`) a note's display title, the frontmatter `title` property, and
/// optionally rewrite links that show the old title as their alias. Same plan/apply, dry run
/// and rollback as [`relocate_entry`] (`relocate::retitle`); the file is never renamed.
#[tauri::command]
pub async fn retitle_note(
    path: String,
    title: Option<String>,
    update_links: bool,
    dry_run: bool,
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<RetitleResult, AppError> {
    authorized_state(&app, &webview, &[&path])?;
    blocking(move || {
        let (_, index) = crate::commands::index::window_index(&app, &webview)?;
        let links_updated = update_links && index.is_ready();
        let root = index.root().canonicalize()?;
        let device = local_device_id(&app);
        let r = crate::relocate::retitle::plan(
            &root,
            &index,
            &path,
            title.as_deref(),
            links_updated,
            device.as_deref(),
        )
        .map_err(vault_err)?;
        let changed = !r.plan.edits.is_empty();
        if changed && !dry_run {
            crate::relocate::apply(&r.plan).map_err(|e| AppError::Io(e.to_string()))?;
        }
        let (links, files) = r.link_counts();
        Ok(RetitleResult {
            old: r.old,
            new: r.new,
            links,
            files,
            links_updated,
            changed,
        })
    })
    .await
}

/// [`delete_resolved`] of a path whose folder may be reached through links (the sidebar shows a
/// linked folder's files at the link's path).
pub fn delete_entry_with(root: &Path, path: &str, permanent: bool) -> Result<(), AppError> {
    let entry = Path::new(path);
    let missing = || AppError::NotFound(path.to_string());
    let (dir, name) = entry.parent().zip(entry.file_name()).ok_or_else(missing)?;
    let dir = dir.canonicalize().map_err(|_| missing())?;
    delete_resolved(root, &dir.join(name), permanent)
}

/// Deletes the file or folder at `entry`, a path whose folder's links are resolved: a link that
/// appears on the way since is an error (`open_folder`), and a link at the name goes itself.
///
/// On the desktop `permanent` deletes for good. Plugins that churn temp files use it: the system
/// trash goes through Finder, which plays its trash sound for every move. On a headless host
/// nothing is deleted for good: both ways rename the entry into `root`'s `.writer/trash`.
pub fn delete_resolved(root: &Path, entry: &Path, permanent: bool) -> Result<(), AppError> {
    if !entry.exists() {
        return Err(AppError::NotFound(entry.display().to_string()));
    }
    let host = crate::features::HostKind::running() == crate::features::HostKind::Host;
    if !permanent || host {
        return crate::open_folder::trash_in(root, entry).map_err(|e| {
            if host {
                AppError::Io(format!("Couldn't move to the trash: {e}."))
            } else {
                trash_failure(&e)
            }
        });
    }
    Ok(crate::open_folder::remove_tree(entry)?)
}

/// A failed move to the trash, in words that name the likely cause: on Linux a mount (an external
/// or network drive) without a trash folder cannot take the file, and the OS error alone does not say so.
fn trash_failure(reason: &str) -> AppError {
    AppError::Io(format!(
        "Couldn't move to the trash: {reason}. The drive may have no trash folder; delete permanently instead."
    ))
}

#[tauri::command]
pub async fn delete_entry(
    path: String,
    permanent: Option<bool>,
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<(), AppError> {
    let state = authorized_state(&app, &webview, &[&path])?;
    let root = state
        .workspace_root
        .read()
        .clone()
        .ok_or_else(|| AppError::Io("no vault is open".into()))?;
    blocking(move || {
        delete_entry_with(&root, &path, permanent.unwrap_or(false))?;
        crate::vault_events::deleted_abs(&root, Path::new(&path));
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn file_exists(path: String, webview: tauri::Webview, app: tauri::AppHandle) -> bool {
    // A path outside this window's reach answers `false` exactly like a
    // missing one, so existence outside the workspace does not leak.
    let state = app.state::<AppState>().get_or_create(webview.label());
    let Ok(resolved) = state.authorize_probe(Path::new(&path)) else {
        return false;
    };
    tauri::async_runtime::spawn_blocking(move || resolved.exists())
        .await
        .unwrap_or(false)
}

/// Select `target` with `reveal`; when that fails (no FileManager1 on the session bus, a file manager
/// without it), log why and open the containing folder with `open_dir` instead.
#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
fn reveal_or_open_parent(
    target: &Path,
    reveal: impl FnOnce(&Path) -> Result<(), String>,
    open_dir: impl FnOnce(&Path) -> Result<(), AppError>,
) -> Result<(), AppError> {
    match reveal(target) {
        Ok(()) => Ok(()),
        Err(reason) => {
            log::warn!("reveal through the file manager failed, opening the folder: {reason}");
            open_dir(target.parent().unwrap_or(target))
        }
    }
}

pub fn reveal_in_file_manager_impl(path: &str) -> Result<(), AppError> {
    let target = PathBuf::from(path);
    if !target.exists() {
        return Err(AppError::NotFound(path.to_string()));
    }

    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg("-R")
            .arg(&target)
            .spawn()
            .map_err(|e| AppError::Io(e.to_string()))?;
    }

    #[cfg(target_os = "windows")]
    {
        // `explorer /select,<path>` selects the file inside its parent. The
        // comma must be part of the same argument or Windows parses it as a
        // separator.
        std::process::Command::new("explorer")
            .arg(format!("/select,{}", target.display()))
            .spawn()
            .map_err(|e| AppError::Io(e.to_string()))?;
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        // Linux: the opener selects the file through the file manager's D-Bus interface
        // (org.freedesktop.FileManager1); without it, open the folder.
        reveal_or_open_parent(
            &target,
            |path| tauri_plugin_opener::reveal_item_in_dir(path).map_err(|e| e.to_string()),
            |dir| crate::system_open::open_path(dir).map_err(AppError::Io),
        )?;
    }

    Ok(())
}

#[tauri::command]
pub async fn reveal_in_file_manager(
    path: String,
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<(), AppError> {
    authorized_state(&app, &webview, &[&path])?;
    blocking(move || reveal_in_file_manager_impl(&path)).await
}

/// A file in the OS default app (a link's file, the image and PDF viewers' fallback, the off
/// page's button). The path must be one this window may reach (`authorize_path`: the workspace,
/// or a single-file window's own file) and never something the system would run
/// (`plugin_env::refuse_launchable`).
pub fn openable_in_window(state: &WorkspaceState, path: &str) -> Result<PathBuf, AppError> {
    let resolved = state.authorize_path(Path::new(path))?;
    if !resolved.exists() {
        return Err(AppError::NotFound(path.to_string()));
    }
    crate::plugin_env::refuse_launchable(&resolved).map_err(AppError::InvalidPath)?;
    Ok(resolved)
}

#[tauri::command]
pub async fn open_file_in_default_app(
    path: String,
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<(), AppError> {
    let state = app.state::<AppState>().get_or_create(webview.label());
    blocking(move || {
        let target = openable_in_window(&state, &path)?;
        crate::system_open::open_path(&target).map_err(AppError::Io)
    })
    .await
}

/// A link's URL in the system browser: http, https and mailto only (the shared
/// `external-protocols.json`, `plugin_env::openable_url`). The webview never calls the opener
/// plugin's `openUrl` itself, so the AppImage's environment cannot reach the browser (issue #4).
#[tauri::command]
pub async fn open_external_url(url: String) -> Result<(), AppError> {
    let url = crate::plugin_env::openable_url(&url)
        .map_err(AppError::InvalidPath)?
        .to_string();
    blocking(move || crate::system_open::open_url(&url).map_err(AppError::Io)).await
}

/// The bytes of a document file (a PDF) for the reader: read-only, a document type of
/// `shared/attachments.json` only, never past `documentMaxBytes`. Binary over the IPC (no base64),
/// confined to the window's roots like every path command; hidden folders inside the vault (a
/// chat's pasted PDF) are reachable this way without any asset-protocol grant.
pub fn read_document_impl(path: &str) -> Result<Vec<u8>, AppError> {
    if !crate::attachments::is_document_name(path) {
        return Err(AppError::Io("Only PDF files open this way".into()));
    }
    let file_path = Path::new(path);
    let meta = fs::metadata(file_path).map_err(|_| AppError::NotFound(path.to_string()))?;
    if !meta.is_file() {
        return Err(AppError::NotFound(path.to_string()));
    }
    if meta.len() > crate::attachments::document_max_bytes() {
        return Err(AppError::Io("This file is too large to open here".into()));
    }
    Ok(fs::read(file_path)?)
}

#[tauri::command]
pub async fn read_document(
    path: String,
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<tauri::ipc::Response, AppError> {
    authorized_state(&app, &webview, &[&path])?;
    blocking(move || read_document_impl(&path).map(tauri::ipc::Response::new)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[cfg(unix)]
    #[test]
    fn a_file_opens_in_the_default_app_only_when_the_window_may_reach_it_and_it_is_not_launchable()
    {
        let dir = TempDir::new().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let vault = base.join("vault");
        std::fs::create_dir_all(&vault).unwrap();
        let image = base.join("photo.png");
        let desktop = vault.join("run.desktop");
        let note = vault.join("a.md");
        let outside = base.join("outside.md");
        for f in [&image, &desktop, &note, &outside] {
            std::fs::write(f, "x").unwrap();
        }
        let app_state = AppState::new();

        // a standalone (single-file) window reaches its own file only
        let single = app_state.get_or_create("single");
        *single.standalone_file.write() = Some(image.clone());
        assert_eq!(
            openable_in_window(&single, &image.to_string_lossy()).unwrap(),
            image
        );
        assert!(openable_in_window(&single, &outside.to_string_lossy()).is_err());

        // a workspace window: a note opens, a launcher and a path outside do not
        let window = app_state.get_or_create("w");
        *window.workspace_root.write() = Some(vault.clone());
        assert!(openable_in_window(&window, &note.to_string_lossy()).is_ok());
        assert!(openable_in_window(&window, &desktop.to_string_lossy()).is_err());
        assert!(openable_in_window(&window, &outside.to_string_lossy()).is_err());
        assert!(matches!(
            openable_in_window(&window, &vault.join("missing.md").to_string_lossy()),
            Err(AppError::NotFound(_))
        ));
    }

    #[test]
    fn trash_failure_names_the_cause_and_the_way_out() {
        let message = trash_failure("cross-device link").to_string();
        assert!(message.contains("cross-device link"));
        assert!(message.contains("no trash folder"));
        assert!(message.contains("delete permanently"));
    }

    #[test]
    fn reveal_selects_the_file_and_only_falls_back_to_the_folder_when_that_fails() {
        let target = Path::new("/vault/notes/a.md");
        let opened = std::cell::RefCell::new(None);
        reveal_or_open_parent(
            target,
            |path| {
                assert_eq!(path, target);
                Ok(())
            },
            |dir| {
                *opened.borrow_mut() = Some(dir.to_path_buf());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(*opened.borrow(), None, "a working reveal opens no folder");

        reveal_or_open_parent(
            target,
            |_| Err("no FileManager1 on the bus".into()),
            |dir| {
                *opened.borrow_mut() = Some(dir.to_path_buf());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(*opened.borrow(), Some(PathBuf::from("/vault/notes")));

        let failed = reveal_or_open_parent(
            target,
            |_| Err("x".into()),
            |_| Err(AppError::Io("xdg-open missing".into())),
        );
        assert!(failed.unwrap_err().to_string().contains("xdg-open missing"));
    }

    #[test]
    fn read_directory_without_titles_skips_the_file_opens() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("a.md"), "---\ntitle: Real\n---\nbody").unwrap();
        let with = read_directory_with(dir.path().to_str().unwrap(), None, true).unwrap();
        let without = read_directory_with(dir.path().to_str().unwrap(), None, false).unwrap();
        assert_eq!(with[0].title.as_deref(), Some("Real"));
        assert_eq!(without[0].title, None);
        assert_eq!(without[0].name, "a.md");
    }

    #[test]
    fn documents_are_read_as_bytes_only_for_the_document_types() {
        let dir = TempDir::new().unwrap();
        let hidden = dir.path().join(".writer/chats/assets");
        fs::create_dir_all(&hidden).unwrap();
        let pdf = hidden.join("a.PDF");
        fs::write(&pdf, b"%PDF-1.7\n\xff\x00bytes").unwrap();
        // binary-safe, and a hidden folder is fine (the caller confines the path)
        assert_eq!(
            read_document_impl(pdf.to_str().unwrap()).unwrap(),
            b"%PDF-1.7\n\xff\x00bytes"
        );
        // nothing else is served this way
        let note = dir.path().join("a.md");
        fs::write(&note, "secret").unwrap();
        assert!(read_document_impl(note.to_str().unwrap()).is_err());
        let png = dir.path().join("a.png");
        fs::write(&png, "x").unwrap();
        assert!(read_document_impl(png.to_str().unwrap()).is_err());
        // missing and directory named like a PDF
        assert!(matches!(
            read_document_impl(dir.path().join("gone.pdf").to_str().unwrap()),
            Err(AppError::NotFound(_))
        ));
        let folder = dir.path().join("dir.pdf");
        fs::create_dir(&folder).unwrap();
        assert!(matches!(
            read_document_impl(folder.to_str().unwrap()),
            Err(AppError::NotFound(_))
        ));
    }

    /// Synthetic perf probe: `cargo test --lib read_directory_titles_cost -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn read_directory_titles_cost() {
        let dir = TempDir::new().unwrap();
        for i in 0..2000 {
            fs::write(
                dir.path().join(format!("note-{i}.md")),
                format!("---\ntitle: Note {i}\n---\n{}", "body ".repeat(200)),
            )
            .unwrap();
        }
        let p = dir.path().to_str().unwrap();
        for titles in [true, false] {
            let t = std::time::Instant::now();
            let n = read_directory_with(p, None, titles).unwrap().len();
            println!(
                "read_directory titles={titles}: {n} entries in {:?}",
                t.elapsed()
            );
        }
    }

    #[test]
    fn retain_authorized_drops_dotdot_and_outside_paths() {
        let ws = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        fs::write(ws.path().join("in.md"), "x").unwrap();
        fs::write(outside.path().join("out.md"), "x").unwrap();
        let state = WorkspaceState::default();
        *state.workspace_root.write() = Some(ws.path().canonicalize().unwrap());
        let root = ws.path().canonicalize().unwrap();
        let sneaky = root
            .join("..")
            .join(outside.path().file_name().unwrap())
            .join("out.md");
        let kept = retain_authorized(
            &state,
            vec![
                root.join("in.md").to_string_lossy().into_owned(),
                sneaky.to_string_lossy().into_owned(),
                outside.path().join("out.md").to_string_lossy().into_owned(),
            ],
        );
        assert_eq!(
            kept,
            vec![root.join("in.md").to_string_lossy().into_owned()]
        );
    }

    fn setup_test_dir() -> TempDir {
        let dir = TempDir::new().unwrap();
        // Create some markdown files
        fs::write(dir.path().join("hello.md"), "# Hello").unwrap();
        fs::write(dir.path().join("world.md"), "# World").unwrap();
        // Create a non-markdown file (should be filtered)
        fs::write(dir.path().join("readme.bin"), "text").unwrap();
        // Create a subdirectory with markdown
        fs::create_dir(dir.path().join("notes")).unwrap();
        fs::write(dir.path().join("notes").join("note.md"), "# Note").unwrap();
        // Create a subdirectory without markdown (should be filtered)
        fs::create_dir(dir.path().join("empty")).unwrap();
        fs::write(dir.path().join("empty").join("data.bin"), "data").unwrap();
        dir
    }

    #[test]
    fn test_read_directory_sorts_dirs_first() {
        let dir = setup_test_dir();
        let result = read_directory_impl(&dir.path().to_string_lossy(), None).unwrap();

        // First entry should be the dir (notes), then files
        assert!(result[0].is_dir);
        assert_eq!(result[0].name, "notes");
        assert!(result[0].title.is_none());
        // Remaining should be files, sorted alphabetically
        assert!(!result[1].is_dir);
        assert_eq!(result[1].name, "hello.md");
        assert_eq!(result[1].title, None);
        assert!(!result[2].is_dir);
        assert_eq!(result[2].name, "world.md");
        assert_eq!(result[2].title, None);
    }

    #[test]
    fn test_read_directory_lists_base_files_but_not_other_types_or_hidden_dirs() {
        let dir = setup_test_dir();
        fs::write(
            dir.path().join("tasks.base"),
            "views:\n  - type: table\n    name: T\n",
        )
        .unwrap();
        fs::create_dir_all(dir.path().join("only-base")).unwrap();
        fs::write(
            dir.path().join("only-base").join("x.base"),
            "# not a title\n",
        )
        .unwrap();
        fs::create_dir_all(dir.path().join(".obsidian")).unwrap();
        fs::write(dir.path().join(".obsidian").join("y.base"), "").unwrap();
        let result = read_directory_impl(dir.path().to_str().unwrap(), None).unwrap();
        let names: Vec<&str> = result.iter().map(|e| e.name.as_str()).collect();
        assert!(names.contains(&"tasks.base"));
        assert!(names.contains(&"only-base"));
        assert!(!names.contains(&".obsidian"));
        let base = result.iter().find(|e| e.name == "tasks.base").unwrap();
        assert!(base.is_markdown && base.title.is_none());
        assert!(!names.contains(&"data.json"));
        assert!(markdown_file_entry(&dir.path().join("tasks.base")).is_some());
    }

    #[test]
    fn test_read_directory_includes_empty_folder_trees_but_filters_non_markdown_content() {
        let dir = setup_test_dir();
        fs::create_dir_all(dir.path().join("drafts").join("nested")).unwrap();
        fs::write(dir.path().join("drafts").join(".DS_Store"), "hidden").unwrap();
        let result = read_directory_impl(&dir.path().to_string_lossy(), None).unwrap();

        // `drafts/` is an empty folder tree and stays available for authoring.
        // `empty/` contains only a visible non-Markdown file and remains hidden.
        assert_eq!(result.len(), 4);
        assert!(result
            .iter()
            .any(|entry| entry.name == "drafts" && entry.is_dir));
        assert!(!result.iter().any(|entry| entry.name == "empty"));
        for entry in &result {
            assert!(entry.is_dir || entry.is_markdown);
        }
    }

    /// A `WorkspaceState` whose name mirror holds `rows` (vault-relative path,
    /// mtime ms) as a finished index would.
    fn state_with_names(root: &Path, rows: &[(&str, i64)]) -> WorkspaceState {
        let data = TempDir::new().unwrap();
        let vault_files: Vec<_> = rows.iter().map(|(p, _)| *p).collect();
        for p in &vault_files {
            let abs = root.join(p);
            fs::create_dir_all(abs.parent().unwrap()).unwrap();
            if !abs.exists() {
                fs::write(&abs, "# x").unwrap();
            }
        }
        let index = crate::index::Index::open(crate::index::OpenParams {
            root: root.to_path_buf(),
            app_data_dir: data.path().to_path_buf(),
            cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            on_change: None,
        })
        .unwrap();
        index.refresh_blocking().unwrap();
        let state = WorkspaceState::default();
        let generation = state.names.reset();
        state.names.bind(
            generation,
            index.root().to_path_buf(),
            index.db_path().to_path_buf(),
        );
        state.names.sync().unwrap();
        // The index (and its data dir) must outlive the mirror's reads only
        // until the rows are loaded; the mirror is in memory from here on.
        for (path, mtime_ms) in rows {
            let abs = index.root().join(path);
            state.names.touch(&abs, (*mtime_ms / 1000) as u64);
        }
        index.close();
        state
    }

    /// The reporter's bug: an agent wrote a note into a folder a moment ago; the watcher's
    /// directory event refreshes the parent before the index has indexed the note, so the name
    /// mirror still says "no listed file under this folder". The folder must come from disk, or
    /// it vanishes from the sidebar until something else refreshes its parent — search finds the
    /// note in the meantime because the index feed catches the directory's subtree.
    #[test]
    fn test_read_directory_keeps_a_folder_holding_a_note_the_index_has_not_seen() {
        let dir = setup_test_dir();
        let root = dir.path().canonicalize().unwrap();
        let state = state_with_names(&root, &[]);
        assert!(state.names.is_ready());

        // Fresh content, after the mirror was built from the index.
        fs::create_dir_all(root.join("fresh").join("deep")).unwrap();
        fs::write(root.join("fresh").join("SiloServer.md"), "# s").unwrap();
        fs::write(root.join("fresh").join("deep").join("nested.md"), "# n").unwrap();

        let result = read_directory_impl(&dir.path().to_string_lossy(), Some(&state)).unwrap();
        assert!(
            result
                .iter()
                .any(|entry| entry.name == "fresh" && entry.is_dir),
            "{:?}",
            result.iter().map(|entry| &entry.name).collect::<Vec<_>>()
        );
        // A folder holding only unlisted files is still hidden.
        assert!(!result.iter().any(|entry| entry.name == "empty"));
    }

    #[test]
    fn test_read_directory_uses_index_when_ready() {
        let dir = setup_test_dir();
        fs::create_dir_all(dir.path().join("drafts").join("nested")).unwrap();
        let root = dir.path().canonicalize().unwrap();
        let state = state_with_names(&root, &[]);
        assert!(state.names.is_ready());

        let result = read_directory_impl(&dir.path().to_string_lossy(), Some(&state)).unwrap();

        assert_eq!(result.len(), 4);
        assert!(result
            .iter()
            .any(|entry| entry.name == "drafts" && entry.is_dir));
        assert!(!result.iter().any(|entry| entry.name == "empty"));
        assert!(result[0].is_dir);
    }

    /// The user's real layout, built under a symlinked parent (macOS `/var` -> `/private/var`):
    /// `.agents/skills` and `.claude/skills` are relative links to `LLM-Agents/skills`.
    #[cfg(unix)]
    fn agents_vault() -> ((TempDir, TempDir), PathBuf, PathBuf) {
        use std::os::unix::fs::symlink;
        let real_parent = TempDir::new().unwrap();
        let alias = TempDir::new().unwrap();
        let link_parent = alias.path().join("via-link");
        symlink(real_parent.path(), &link_parent).unwrap();
        let raw_root = link_parent.join("PersonalVault");
        let skill = raw_root.join("LLM-Agents/skills/pdf");
        fs::create_dir_all(skill.join("scripts")).unwrap();
        fs::write(skill.join("SKILL.md"), "# pdf").unwrap();
        fs::write(skill.join("scripts/run.py"), "print(1)").unwrap();
        fs::create_dir_all(raw_root.join(".agents")).unwrap();
        fs::create_dir_all(raw_root.join(".claude")).unwrap();
        fs::write(raw_root.join(".claude/settings.local.json"), "{}").unwrap();
        symlink("../LLM-Agents/skills", raw_root.join(".agents/skills")).unwrap();
        symlink("../LLM-Agents/skills", raw_root.join(".claude/skills")).unwrap();
        fs::write(raw_root.join(".gitignore"), "ignored-thing/\n").unwrap();
        fs::write(raw_root.join("note.md"), "# n").unwrap();
        (
            (alias, real_parent),
            raw_root.clone(),
            raw_root.canonicalize().unwrap(),
        )
    }

    /// The names the sidebar lists for `dir` through the real command path: the path is
    /// authorized lexically, then listed.
    #[cfg(unix)]
    fn listed(state: &WorkspaceState, dir: &Path) -> Vec<String> {
        state.authorize_path(dir).unwrap();
        read_directory_impl(&dir.to_string_lossy(), Some(state))
            .unwrap()
            .into_iter()
            .map(|e| e.name)
            .collect()
    }

    #[cfg(unix)]
    fn assert_agents_vault_lists(state: &WorkspaceState, root: &Path) {
        let top = listed(state, root);
        assert!(top.contains(&".agents".to_string()), "{top:?}");
        assert!(top.contains(&".claude".to_string()), "{top:?}");
        for agent in [".agents", ".claude"] {
            assert_eq!(listed(state, &root.join(agent)), ["skills"], "{agent}");
            assert_eq!(
                listed(state, &root.join(agent).join("skills")),
                ["pdf"],
                "{agent}"
            );
            let skill = root.join(agent).join("skills/pdf");
            assert_eq!(listed(state, &skill), ["scripts", "SKILL.md"], "{agent}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_agent_skills_list_their_children_whatever_the_root_spelling_or_index() {
        let (_keep, raw_root, canonical) = agents_vault();
        for root in [&canonical, &raw_root] {
            // index not ready
            let state = WorkspaceState::default();
            state.replace_workspace_root(root.clone());
            assert_agents_vault_lists(&state, root);
            // index ready
            let state = state_with_names(&canonical, &[]);
            state.replace_workspace_root(root.clone());
            assert!(state.names.is_ready());
            assert_agents_vault_lists(&state, root);
        }
    }

    /// A project's agent folders: `P/.claude` holds settings and skills, `P/.agents` only an
    /// `other` folder, `Q/.claude` only settings. Links `notes/cfg -> ../P/.claude` and
    /// `notes/rootcfg -> ../.claude` lead to a folder whose settings must stay hidden.
    #[cfg(unix)]
    fn project_agents_vault() -> (TempDir, PathBuf) {
        use std::os::unix::fs::symlink;
        let dir = TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for d in [
            "P/.claude/skills/x",
            "P/.agents/other",
            "Q/.claude",
            "notes",
            ".claude/skills/y",
        ] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        fs::write(root.join("P/.claude/skills/x/SKILL.md"), "# x").unwrap();
        fs::write(root.join("P/.claude/settings.local.json"), "{}").unwrap();
        fs::write(root.join("P/.agents/other/a.md"), "# a").unwrap();
        fs::write(root.join("Q/.claude/settings.json"), "{}").unwrap();
        fs::write(root.join(".claude/skills/y/SKILL.md"), "# y").unwrap();
        fs::write(root.join(".claude/settings.local.json"), "{}").unwrap();
        symlink("../P/.claude", root.join("notes/cfg")).unwrap();
        symlink("../.claude", root.join("notes/rootcfg")).unwrap();
        symlink("../Q/.claude", root.join("notes/qcfg")).unwrap();
        (dir, root)
    }

    #[cfg(unix)]
    fn each_state(root: &Path, check: impl Fn(&WorkspaceState)) {
        let state = WorkspaceState::default();
        state.replace_workspace_root(root.to_path_buf());
        check(&state);
        let state = state_with_names(root, &[]);
        state.replace_workspace_root(root.to_path_buf());
        check(&state);
    }

    #[cfg(unix)]
    #[test]
    fn a_projects_agent_folder_shows_only_when_it_holds_skills() {
        let (_keep, root) = project_agents_vault();
        each_state(&root, |state| {
            assert_eq!(listed(state, &root.join("P")), [".claude"]);
            assert_eq!(listed(state, &root.join("P/.claude")), ["skills"]);
            assert_eq!(listed(state, &root.join("P/.claude/skills")), ["x"]);
            // settings-only `.claude`, and an `.agents` without `skills`, never appear
            assert!(listed(state, &root.join("Q")).is_empty());
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_an_agent_folder_lists_only_its_skills() {
        let (_keep, root) = project_agents_vault();
        each_state(&root, |state| {
            for link in ["notes/cfg", "notes/rootcfg"] {
                assert_eq!(listed(state, &root.join(link)), ["skills"], "{link}");
            }
            // a link to a settings-only `.claude` is not listed
            assert_eq!(listed(state, &root.join("notes")), ["cfg", "rootcfg"]);
        });
    }

    #[test]
    fn test_directory_visibility_surfaces_read_errors() {
        let dir = TempDir::new().unwrap();
        let missing = dir.path().join("missing");

        assert!(matches!(
            directory_is_sidebar_visible(&missing, None).unwrap_err(),
            AppError::Io(_)
        ));
    }

    #[test]
    fn test_read_recent_files_sorts_by_index_mtime_and_pages() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let state = state_with_names(
            &root,
            &[("old.md", 1000), ("new.md", 3000), ("middle.md", 2000)],
        );

        let first_page = read_recent_files_impl(&state, 2, 0).unwrap();
        assert_eq!(
            first_page
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["new.md", "middle.md"]
        );

        let second_page = read_recent_files_impl(&state, 2, 2).unwrap();
        assert_eq!(
            second_page
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["old.md"]
        );
    }

    #[test]
    fn test_read_recent_files_reorders_when_a_file_is_saved() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let state = state_with_names(&root, &[("old.md", 1000), ("new.md", 2000)]);

        let before = read_recent_files_impl(&state, 1, 0).unwrap();
        assert_eq!(before[0].name, "new.md");

        state.update_index_modified_at(&root.join("old.md"), 5);

        let after = read_recent_files_impl(&state, 1, 0).unwrap();
        assert_eq!(after[0].name, "old.md");
    }

    #[test]
    fn test_read_file_entries_filters_missing_non_markdown_and_outside_root() {
        let dir = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let kept = dir.path().join("kept.md");
        fs::write(&kept, "# Kept").unwrap();
        fs::write(dir.path().join("note.bin"), "not markdown").unwrap();
        fs::write(outside.path().join("outside.md"), "# Outside").unwrap();

        let entries = read_file_entries_impl(
            vec![
                kept.to_string_lossy().to_string(),
                dir.path().join("missing.md").to_string_lossy().to_string(),
                dir.path().join("note.bin").to_string_lossy().to_string(),
                outside
                    .path()
                    .join("outside.md")
                    .to_string_lossy()
                    .to_string(),
            ],
            dir.path(),
        );

        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "kept.md");
    }

    #[test]
    fn test_read_file_returns_content() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("test.md");
        fs::write(&path, "# Test Content").unwrap();

        let result = read_file_impl(&path.to_string_lossy()).unwrap();
        assert_eq!(result.content, "# Test Content");
    }

    #[test]
    fn test_read_file_not_found() {
        let result = read_file_impl("/nonexistent/file.md");
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), AppError::NotFound(_)));
    }

    /// A vault that keeps the two keys (its own config switch) with a note in it.
    fn stamping_vault(note: &str) -> (TempDir, PathBuf, PathBuf) {
        let dir = TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir_all(root.join(".writer")).unwrap();
        fs::write(
            root.join(".writer/config"),
            "workspace.note-timestamps = true\n",
        )
        .unwrap();
        let path = root.join("n.md");
        fs::write(&path, note).unwrap();
        (dir, root, path)
    }

    #[test]
    fn a_save_in_a_vault_that_keeps_the_keys_answers_with_the_stamped_text() {
        let (_d, root, path) = stamping_vault("---\nupdated_at: 2026-01-01T00:00:00Z\n---\nold\n");
        let sent = "---\nupdated_at: 2026-01-01T00:00:00Z\n---\nnew\n";
        let result = save_file_impl(Some(&root), &path, &path.to_string_lossy(), sent).unwrap();
        let written = result.written.clone().expect("the stamped text comes back");
        assert_ne!(written, sent);
        assert_eq!(fs::read_to_string(&path).unwrap(), written);
        assert!(written.ends_with("---\nnew\n"));
        assert!(!written.contains("2026-01-01"));
        // the event for the sidebar never carries the note's text
        assert!(!serde_json::to_string(&WriteResult {
            written: None,
            ..result.clone()
        })
        .unwrap()
        .contains("written"));
        // what the editor sends back once it holds the values is written as it is
        let again = save_file_impl(Some(&root), &path, &path.to_string_lossy(), &written).unwrap();
        assert_eq!(again.written, None);
    }

    #[cfg(unix)]
    #[test]
    fn a_save_goes_to_the_authorised_path_not_to_its_normalised_name() {
        // one file name on Unix; read as a path it would climb out of the vault
        let (_d, root, _path) = stamping_vault("x\n");
        // the bytes are compared: the vault does not keep the two keys
        crate::vault_ops::keep_off_for_test(&root);
        fs::create_dir_all(root.join("draft")).unwrap();
        let odd = root.join("draft\\..\\..\\victim-save.md");
        fs::write(&odd, "old\n").unwrap();
        let victim = root.parent().unwrap().join("victim-save.md");
        save_file_impl(Some(&root), &odd, &odd.to_string_lossy(), "new\n").unwrap();
        assert_eq!(fs::read_to_string(&odd).unwrap(), "new\n");
        assert!(!victim.exists(), "a save wrote outside the vault");
    }

    #[test]
    fn a_save_is_written_as_sent_when_the_vault_does_not_keep_the_keys_or_there_is_no_vault() {
        let (_d, root, path) = stamping_vault("old\n");
        fs::write(
            root.join(".writer/config"),
            "workspace.note-timestamps = false\n",
        )
        .unwrap();
        let off = save_file_impl(Some(&root), &path, &path.to_string_lossy(), "new\n").unwrap();
        assert_eq!(off.written, None);
        assert_eq!(fs::read_to_string(&path).unwrap(), "new\n");
        // no workspace (a standalone window's file) and a file outside the vault
        let alone = save_file_impl(None, &path, &path.to_string_lossy(), "alone\n").unwrap();
        assert_eq!(alone.written, None);
        let other = TempDir::new().unwrap();
        let outside = other.path().join("o.md");
        fs::write(&outside, "o").unwrap();
        fs::write(
            root.join(".writer/config"),
            "workspace.note-timestamps = true\n",
        )
        .unwrap();
        let res =
            save_file_impl(Some(&root), &outside, &outside.to_string_lossy(), "o2\n").unwrap();
        assert_eq!(res.written, None);
        assert_eq!(fs::read_to_string(&outside).unwrap(), "o2\n");
    }

    #[test]
    fn a_new_note_is_created_stamped_in_a_vault_that_keeps_the_keys() {
        let (_d, root, _path) = stamping_vault("x");
        let target = root.join("sub/new.md");
        let created = create_file_in(Some(&root), &target.to_string_lossy()).unwrap();
        assert!(created.content.starts_with("---\ncreated_at: 20"));
        assert!(created.content.ends_with("---\n# "));
        assert_eq!(fs::read_to_string(&target).unwrap(), created.content);
        // a vault that does not keep them, and no vault, create the bare note
        fs::write(
            root.join(".writer/config"),
            "workspace.note-timestamps = false\n",
        )
        .unwrap();
        let plain = create_file_in(Some(&root), &root.join("plain.md").to_string_lossy()).unwrap();
        assert_eq!(plain.content, "# ");
        assert_eq!(
            create_file_in(None, &root.join("p2.md").to_string_lossy())
                .unwrap()
                .content,
            "# "
        );
        // the sidebar's new note takes the same path
        fs::write(
            root.join(".writer/config"),
            "workspace.note-timestamps = true\n",
        )
        .unwrap();
        let entry = create_sidebar_entry_impl(&root, &root, SidebarEntryKind::File).unwrap();
        assert!(fs::read_to_string(&entry.path)
            .unwrap()
            .starts_with("---\ncreated_at: 20"));
    }

    #[test]
    fn a_failed_save_reads_as_a_failed_plain_write_and_a_refusal_as_it_stands() {
        let (_d, root, _path) = stamping_vault("x");
        let missing = root.join("no/such/dir/n.md");
        let p = missing.to_string_lossy();
        let plain = write_file_impl(&p, "x").unwrap_err().to_string();
        let saved = save_file_impl(Some(&root), &missing, &p, "x")
            .unwrap_err()
            .to_string();
        assert_eq!(saved, plain);
        assert_eq!(saved.matches("IO error").count(), 1, "{saved}");
        let refused = crate::commands::vault_edit::op_err(crate::vault_ops::VaultOpError::Refused(
            "Writer keeps updated_at".into(),
        ));
        assert_eq!(refused.to_string(), "Writer keeps updated_at");
    }

    #[test]
    fn a_save_of_a_skill_file_is_never_stamped_and_records_the_bytes_on_disk_for_its_trust() {
        let (_d, root, _path) = stamping_vault("x");
        // a project's skill: a `.agents` folder holds no notes of the vault's own, at any depth
        let skill = root.join("Projects/p/.agents/skills/s/SKILL.md");
        fs::create_dir_all(skill.parent().unwrap()).unwrap();
        fs::write(&skill, "old\n").unwrap();
        let state = WorkspaceState::default();
        let p = skill.to_string_lossy().into_owned();
        let result = save_recording(&state, Some(&root), &skill, &p, "new\n").unwrap();
        assert!(result.written.is_none(), "a skill file is not stamped");
        let on_disk = fs::read(&skill).unwrap();
        assert_eq!(on_disk, b"new\n");
        let own = crate::watcher::own_write(&state, &skill).unwrap();
        assert_eq!(own.written, crate::plugin_store::digest32(&on_disk));
        assert_eq!(own.before, Some(crate::plugin_store::digest32(b"old\n")));
    }

    #[test]
    fn a_skill_save_records_its_digest_before_the_file_is_replaced() {
        let (_d, root, _path) = stamping_vault("x");
        let skill = root.join("Projects/p/.agents/skills/s/SKILL.md");
        fs::create_dir_all(skill.parent().unwrap()).unwrap();
        fs::write(&skill, "old\n").unwrap();
        let state = std::sync::Arc::new(WorkspaceState::default());
        let p = skill.to_string_lossy().into_owned();
        let hook_state = state.clone();
        let hook_path = skill.clone();
        let seen = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen_hook = seen.clone();
        BEFORE_RENAME.with(|h| {
            *h.borrow_mut() = Some(Box::new(move |path: &std::path::Path| {
                if path != hook_path.as_path() {
                    return;
                }
                let own = crate::watcher::own_write(&hook_state, &hook_path)
                    .expect("the digest is recorded before the rename");
                assert_eq!(
                    fs::read(&hook_path).unwrap(),
                    b"old\n",
                    "the rename has not happened yet"
                );
                assert_eq!(own.written, crate::plugin_store::digest32(b"new\n"));
                assert_eq!(own.before, Some(crate::plugin_store::digest32(b"old\n")));
                seen_hook.store(true, std::sync::atomic::Ordering::SeqCst);
            }));
        });
        let result = save_recording(&state, Some(&root), &skill, &p, "new\n").unwrap();
        BEFORE_RENAME.with(|h| *h.borrow_mut() = None);
        assert!(seen.load(std::sync::atomic::Ordering::SeqCst), "hook ran");
        assert!(result.written.is_none(), "a skill file is not stamped");
        let on_disk = fs::read(&skill).unwrap();
        let own = crate::watcher::own_write(&state, &skill).unwrap();
        assert_eq!(own.written, crate::plugin_store::digest32(&on_disk));
        assert_eq!(own.before, Some(crate::plugin_store::digest32(b"old\n")));
    }

    #[test]
    fn test_write_file_atomic() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("output.md");
        fs::write(&path, "old").unwrap();

        let result = write_file_impl(&path.to_string_lossy(), "new content").unwrap();
        assert_eq!(result.path, path.to_string_lossy().to_string());

        let content = fs::read_to_string(&path).unwrap();
        assert_eq!(content, "new content");
    }

    #[test]
    fn test_create_file_already_exists() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("exists.md");
        fs::write(&path, "do not overwrite").unwrap();

        let result = create_file_in(None, &path.to_string_lossy());
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), AppError::AlreadyExists(_)));
        assert_eq!(fs::read_to_string(path).unwrap(), "do not overwrite");
    }

    /// The new file is never seen empty at its name, and one another program makes there first stays.
    #[test]
    fn a_created_file_appears_whole_and_never_replaces_one_made_meanwhile() {
        use crate::cli::testkit::while_another_program_saves;
        let (_d, root, _path) = stamping_vault("x");
        for vault in [Some(root.as_path()), None] {
            let path = root.join("raced.md");
            let p = path.to_string_lossy().into_owned();
            let locked = std::rc::Rc::new(std::cell::Cell::new(None));
            let (seen, at) = (locked.clone(), path.clone());
            before_rename_hook(Some(Box::new(move |target| {
                if target == at {
                    seen.set(Some((at.exists(), crate::vault_ops::note_writes_free())));
                }
            })));
            let made = create_file_in(vault, &p);
            before_rename_hook(None);
            assert!(fs::read_to_string(&path).unwrap() == made.unwrap().content);
            let (existed, free) = locked.get().expect("committed from a temporary file");
            assert!(!existed, "seen before it was whole");
            assert!(
                vault.is_none() || !free,
                "stamped under the note-write lock"
            );
            fs::remove_file(&path).unwrap();

            let raced =
                while_another_program_saves(path.clone(), "theirs", || create_file_in(vault, &p));
            assert!(matches!(raced, Err(AppError::AlreadyExists(said)) if said == p));
            assert_eq!(fs::read_to_string(&path).unwrap(), "theirs");
            fs::remove_file(&path).unwrap();
        }
        // the sidebar takes the next name
        let entry = while_another_program_saves(root.join("Untitled.md"), "theirs", || {
            create_sidebar_entry_impl(&root, &root, SidebarEntryKind::File).unwrap()
        });
        assert_eq!(entry.name, "Untitled 2.md");
        let left = fs::read_dir(&root).unwrap().flatten();
        assert!(!left
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .any(|n| n.starts_with(".~")));
    }

    #[test]
    fn a_duplicate_takes_the_next_free_name_and_never_replaces_a_file() {
        use crate::cli::testkit::while_another_program_saves;
        let dir = TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap();
        crate::vault_ops::keep_off_for_test(&root);
        let copy = |name: &str| {
            let made = duplicate_file_in(Some(&root), &root.join(name), "text").unwrap();
            assert_eq!(fs::read_to_string(&made.path).unwrap(), "text");
            made.path
        };
        let at = |name: &str| root.join(name).to_string_lossy().into_owned();
        assert_eq!(copy("Plan.md"), at("Plan copy.md"));
        assert_eq!(copy("v1.2 notes.txt"), at("v1.2 notes copy.txt"));
        assert_eq!(copy("Makefile"), at("Makefile copy"));
        let raced = root.join("Plan copy 2.md");
        let made = while_another_program_saves(raced.clone(), "theirs", || copy("Plan.md"));
        assert_eq!(made, at("Plan copy 3.md"));
        assert_eq!(fs::read_to_string(raced).unwrap(), "theirs");
        #[cfg(unix)]
        {
            // a link to nothing holds its name
            let link = root.join("Plan copy 4.md");
            std::os::unix::fs::symlink(root.join("gone.md"), &link).unwrap();
            assert_eq!(copy("Plan.md"), at("Plan copy 5.md"));
            assert!(link.is_symlink() && !root.join("gone.md").exists());
        }
    }

    #[test]
    fn test_create_directory_already_exists() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("exists");
        fs::create_dir(&path).unwrap();

        let result = create_directory_impl(&path.to_string_lossy());
        assert!(matches!(result.unwrap_err(), AppError::AlreadyExists(_)));
    }

    #[test]
    fn test_create_sidebar_entry_retries_collisions_without_overwriting() {
        let dir = TempDir::new().unwrap();
        crate::vault_ops::keep_off_for_test(dir.path());
        let existing = dir.path().join("Untitled.md");
        fs::write(&existing, "existing content").unwrap();

        let created =
            create_sidebar_entry_impl(dir.path(), dir.path(), SidebarEntryKind::File).unwrap();

        assert_eq!(created.name, "Untitled 2.md");
        assert_eq!(fs::read_to_string(existing).unwrap(), "existing content");
        assert_eq!(fs::read_to_string(created.path).unwrap(), "# ");
    }

    #[test]
    fn test_create_sidebar_entry_has_no_999_name_ceiling() {
        let dir = TempDir::new().unwrap();
        for suffix in 1..1000 {
            let name = if suffix == 1 {
                "Untitled.md".to_string()
            } else {
                format!("Untitled {suffix}.md")
            };
            fs::write(dir.path().join(name), "occupied").unwrap();
        }

        let created =
            create_sidebar_entry_impl(dir.path(), dir.path(), SidebarEntryKind::File).unwrap();

        assert_eq!(created.name, "Untitled 1000.md");
    }

    #[test]
    fn test_create_sidebar_folder_retries_collisions() {
        let dir = TempDir::new().unwrap();
        fs::create_dir(dir.path().join("Untitled Folder")).unwrap();

        let created =
            create_sidebar_entry_impl(dir.path(), dir.path(), SidebarEntryKind::Folder).unwrap();

        assert_eq!(created.name, "Untitled Folder 2");
    }

    #[test]
    fn test_create_sidebar_entry_rejects_parent_outside_workspace() {
        let workspace = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();

        let result =
            create_sidebar_entry_impl(outside.path(), workspace.path(), SidebarEntryKind::Folder);

        assert!(result.is_err());
    }

    #[test]
    fn sidebar_entry_kind_serialization_matches_the_shared_contract() {
        let contract: std::collections::HashMap<String, bool> =
            serde_json::from_str(include_str!("../../../shared/sidebar-entry-kinds.json")).unwrap();
        let serialized = SidebarEntryKind::ALL
            .iter()
            .copied()
            .map(|kind| {
                serde_json::to_value(kind)
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect::<std::collections::HashSet<_>>();

        assert_eq!(
            serialized,
            contract
                .into_keys()
                .collect::<std::collections::HashSet<_>>()
        );
    }

    #[test]
    fn create_sidebar_entry_rejects_stale_workspace_before_mutation() {
        let workspace = TempDir::new().unwrap();
        let replacement = TempDir::new().unwrap();
        let root = workspace.path().canonicalize().unwrap();
        let state = WorkspaceState::default();
        let epoch = state.replace_workspace_root(root.clone());
        state.replace_workspace_root(replacement.path().canonicalize().unwrap());

        assert!(matches!(
            create_sidebar_entry_for_snapshot(&state, &root, &root, epoch, SidebarEntryKind::File,)
                .unwrap_err(),
            AppError::InvalidPath(_)
        ));
        assert!(!root.join("Untitled.md").exists());
    }

    #[cfg(unix)]
    #[test]
    fn create_sidebar_entry_rejects_a_replaced_workspace_root() {
        use std::os::unix::fs::symlink;

        let parent = TempDir::new().unwrap();
        let workspace_path = parent.path().join("workspace");
        fs::create_dir(&workspace_path).unwrap();
        let root = workspace_path.canonicalize().unwrap();
        let state = WorkspaceState::default();
        let epoch = state.replace_workspace_root(root.clone());

        fs::rename(&workspace_path, parent.path().join("moved-workspace")).unwrap();
        let outside = TempDir::new().unwrap();
        symlink(outside.path(), &workspace_path).unwrap();

        assert!(matches!(
            create_sidebar_entry_for_snapshot(
                &state,
                &workspace_path,
                &root,
                epoch,
                SidebarEntryKind::File,
            )
            .unwrap_err(),
            AppError::InvalidPath(_)
        ));
        assert!(!outside.path().join("Untitled.md").exists());
    }

    #[test]
    fn test_delete_entry_moves_to_trash() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("to_delete.md");
        fs::write(&path, "delete me").unwrap();
        assert!(path.exists());

        delete_entry_with(dir.path(), &path.to_string_lossy(), false).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn permanent_deletes_to_the_vault_trash_on_a_host() {
        let _host = crate::features::HostGuard::host();
        let dir = TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir_all(root.join(".writer")).unwrap();
        let path = root.join("gone.md");
        fs::write(&path, "keep").unwrap();
        delete_resolved(&root, &path, true).unwrap();
        assert!(!path.exists());
        let kept: Vec<String> = fs::read_dir(root.join(".writer/trash"))
            .unwrap()
            .flat_map(|run| fs::read_dir(run.unwrap().path()).unwrap())
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(kept, ["gone.md"]);
    }

    #[test]
    fn permanent_still_deletes_for_good_on_the_desktop() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir_all(root.join(".writer")).unwrap();
        let path = root.join("gone.md");
        fs::write(&path, "secret").unwrap();
        delete_resolved(&root, &path, true).unwrap();
        assert!(!path.exists());
        assert!(fs::read_dir(root.join(".writer")).unwrap().next().is_none());
    }

    /// The folder was resolved, then became a link: nothing behind it goes, by either way.
    #[cfg(unix)]
    #[test]
    fn a_resolved_path_whose_folder_became_a_link_deletes_nothing() {
        use std::os::unix::fs::symlink;
        let dir = TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("private/sub")).unwrap();
        fs::write(root.join("private/a.md"), "a").unwrap();
        symlink(root.join("private"), root.join("notes")).unwrap();
        for name in ["a.md", "sub"] {
            for permanent in [true, false] {
                assert!(delete_resolved(&root, &root.join("notes").join(name), permanent).is_err());
                assert!(root.join("private").join(name).exists());
            }
        }
        // the sidebar's path through a link is resolved first, and a link itself goes alone
        let shown = root.join("notes/a.md");
        delete_entry_with(&root, &shown.to_string_lossy(), true).unwrap();
        assert!(!root.join("private/a.md").exists());
        delete_entry_with(&root, &root.join("notes").to_string_lossy(), true).unwrap();
        assert!(!root.join("notes").is_symlink() && root.join("private/sub").exists());
    }

    #[test]
    fn test_rename_entry() {
        let dir = TempDir::new().unwrap();
        let old_path = dir.path().join("old.md");
        let new_path = dir.path().join("new.md");
        fs::write(&old_path, "content").unwrap();

        relocate_in(
            dir.path(),
            None,
            &old_path.to_string_lossy(),
            &new_path.to_string_lossy(),
            None,
        )
        .unwrap();

        assert!(!old_path.exists());
        assert!(new_path.exists());
        assert_eq!(fs::read_to_string(&new_path).unwrap(), "content");
    }

    #[test]
    fn relocate_in_moves_what_the_window_authorized_in_a_protected_folder_or_with_an_odd_name() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir_all(root.join(".obsidian/plugins/x")).unwrap();
        fs::write(root.join(".obsidian/plugins/x/data.tmp"), "{}").unwrap();
        fs::write(root.join("a#b.png"), "png").unwrap();
        let p = |rel: &str| root.join(rel).to_string_lossy().into_owned();
        // a plugin's own data file, as the Obsidian host's `adapter.rename` does it
        relocate_in(
            &root,
            None,
            &p(".obsidian/plugins/x/data.tmp"),
            &p(".obsidian/plugins/x/data.json"),
            None,
        )
        .unwrap();
        assert!(root.join(".obsidian/plugins/x/data.json").is_file());
        relocate_in(&root, None, &p("a#b.png"), &p("c#d.png"), None).unwrap();
        assert!(root.join("c#d.png").is_file() && !root.join("a#b.png").exists());
    }

    #[test]
    fn a_window_without_an_index_still_moves_the_file() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::write(root.join("a.md"), "x").unwrap();
        let state = WorkspaceState::default();
        // no workspace and no index: nothing to move in
        let none = relocate_window(
            &state,
            Err(AppError::NoWorkspace),
            &root.join("a.md").to_string_lossy(),
            &root.join("b.md").to_string_lossy(),
            None,
        );
        assert!(matches!(none, Err(AppError::NoWorkspace)));
        *state.workspace_root.write() = Some(root.clone());
        let r = relocate_window(
            &state,
            Err(AppError::Io("the index failed".into())),
            &root.join("a.md").to_string_lossy(),
            &root.join("b.md").to_string_lossy(),
            None,
        )
        .unwrap();
        assert!(!r.links_updated);
        assert!(root.join("b.md").is_file() && !root.join("a.md").exists());
    }

    #[test]
    fn test_rename_entry_not_found() {
        let dir = TempDir::new().unwrap();
        let result = relocate_in(
            dir.path(),
            None,
            &dir.path().join("old.md").to_string_lossy(),
            &dir.path().join("new.md").to_string_lossy(),
            None,
        );
        assert!(matches!(result.unwrap_err(), AppError::NotFound(_)));
    }

    #[test]
    fn test_rename_entry_already_exists() {
        let dir = TempDir::new().unwrap();
        let old_path = dir.path().join("old.md");
        let new_path = dir.path().join("new.md");
        fs::write(&old_path, "old").unwrap();
        fs::write(&new_path, "new").unwrap();

        let result = relocate_in(
            dir.path(),
            None,
            &old_path.to_string_lossy(),
            &new_path.to_string_lossy(),
            None,
        );
        assert!(matches!(result.unwrap_err(), AppError::AlreadyExists(_)));
    }

    #[test]
    fn test_error_serializes() {
        let err = AppError::Io("test error".to_string());
        let json = serde_json::to_string(&err).unwrap();
        assert_eq!(json, "\"IO error: test error\"");

        let err = AppError::NotFound("file.md".to_string());
        let json = serde_json::to_string(&err).unwrap();
        assert_eq!(json, "\"Not found: file.md\"");

        let err = AppError::NoWorkspace;
        let json = serde_json::to_string(&err).unwrap();
        assert_eq!(json, "\"No workspace is open\"");
    }

    #[test]
    fn heading_is_never_a_title() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("doc.md");
        fs::write(&path, "# My Document\n\nSome content").unwrap();
        assert_eq!(extract_title(&path), None);
        fs::write(&path, "---\ndate: 2025-01-01\n---\n\n# Fallback Heading").unwrap();
        assert_eq!(extract_title(&path), None);
    }

    #[test]
    fn frontmatter_title_is_the_override() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("doc.md");
        fs::write(&path, "---\ntitle: Front Title\n---\n\n# Heading").unwrap();
        assert_eq!(extract_title(&path).as_deref(), Some("Front Title"));
        fs::write(&path, "---\ntitle: \"Quoted Title\"\n---\n\nBody").unwrap();
        assert_eq!(extract_title(&path).as_deref(), Some("Quoted Title"));
        fs::write(&path, "---\r\ntitle: Crlf\r\n---\r\nBody").unwrap();
        assert_eq!(extract_title(&path).as_deref(), Some("Crlf"));
    }

    #[test]
    fn empty_or_nested_title_is_not_an_override() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("doc.md");
        fs::write(&path, "---\ntitle:\n---\nBody").unwrap();
        assert_eq!(extract_title(&path), None);
        fs::write(&path, "---\nmeta:\n  title: nested\n---\nBody").unwrap();
        assert_eq!(extract_title(&path), None);
        fs::write(&path, "").unwrap();
        assert_eq!(extract_title(&path), None);
    }

    /// A folder `X` holding `X.md` (first H1 `# Overview`) and `X/Notes/note.md` (H1 `# Description`):
    /// no entry takes a title from a heading or from a neighbouring note.
    #[test]
    fn folder_note_overview_heading_does_not_label_other_notes() {
        let dir = TempDir::new().unwrap();
        let x = dir.path().join("Daniel");
        fs::create_dir_all(x.join("Notes")).unwrap();
        fs::write(x.join("Daniel.md"), "# Overview\n").unwrap();
        fs::write(
            x.join("Notes").join("2026-08-31 - Spec.md"),
            "---\ntags:\n  - employee-note\n---\n# Description\nbody\n",
        )
        .unwrap();
        for d in [x.clone(), x.join("Notes")] {
            for e in read_directory_impl(d.to_str().unwrap(), None).unwrap() {
                assert_eq!(e.title, None, "{}", e.name);
            }
        }
    }

    #[test]
    fn test_workspace_state_default() {
        let state = WorkspaceState::default();
        assert!(state.workspace_root.read().is_none());
        assert!(!state.names.is_bound());
        assert!(!state.names.is_ready());
        assert!(state.watcher_handle.read().is_none());
    }
}
