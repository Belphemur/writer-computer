//! Tauri-free vault file operations shared by the Tauri commands
//! (`commands/bases.rs`) and the `writer` CLI (`cli/`): path confinement and
//! the one write path for property edits (consolidation: one function, two
//! front ends).
//!
//! Nothing here writes to `.git` (in any spelling), follows a symlink out of the vault, or edits
//! a non-markdown file's properties; [`confine`] also refuses `.obsidian`, and on a server Claude's
//! settings ([`is_unattended_protected`]), [`confine_with`] (the
//! writes of a sync or a merge) refuses device-local prefixes instead and never writes through a
//! link.

use crate::features::HostKind;
use crate::index::patch::{self, PatchError, ValueType};
use crate::note_stamp;
use crate::note_stamp::Stamping;
use crate::open_folder::{self, Folder};
use serde_json::Value as Json;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum VaultOpError {
    #[error("{0}")]
    Io(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("{0}")]
    Invalid(String),
    /// A refusal the user reads as it stands (Writer keeps this value), not a bad path.
    #[error("{0}")]
    Refused(String),
    #[error("{0}")]
    Patch(#[from] PatchError),
}

impl From<std::io::Error> for VaultOpError {
    fn from(e: std::io::Error) -> Self {
        if e.kind() == std::io::ErrorKind::NotFound {
            VaultOpError::NotFound(e.to_string())
        } else {
            VaultOpError::Io(e.to_string())
        }
    }
}

/// Directories nothing may be read or written through these helpers.
pub(crate) const PROTECTED: [&str; 2] = [".obsidian", ".git"];

/// Does one path component name the folder `name` (lowercase, like `.obsidian`) on some file
/// system: any case (APFS, NTFS), with the code points HFS+ ignores, trailing dots or spaces
/// (NTFS)? The one folding every protected folder goes through.
pub fn names_protected(component: &str, name: &str) -> bool {
    fold_component(component) == name
}

fn fold_component(component: &str) -> String {
    let folded: String = component
        .chars()
        .filter(|c| {
            !matches!(
                *c as u32,
                0x200B..=0x200F | 0x202A..=0x202E | 0x206A..=0x206F | 0xFEFF
            )
        })
        .collect::<String>()
        .to_lowercase();
    folded.trim_end_matches(['.', ' ']).to_string()
}

/// Does one path component name a `.git` folder: [`names_protected`], or as the 8.3 short name
/// `git~1`? git refuses all of these spellings for the same reason (`is_hfs_dotgit`,
/// `is_ntfs_dotgit`).
pub fn names_dot_git(component: &str) -> bool {
    names_protected(component, ".git") || fold_component(component) == "git~1"
}

/// Is a vault-relative path inside a folder nothing reads or writes (`.obsidian`, `.git`)?
pub fn is_protected_rel(rel: &str) -> bool {
    rel.split('/').any(is_protected_name)
}

/// Does one path component name such a folder, in any spelling a file system reads as it?
pub fn is_protected_name(component: &str) -> bool {
    names_dot_git(component) || names_protected(component, ".obsidian")
}

/// Claude Code's settings of a folder: who writes them allows itself tools and runs commands as
/// hooks. Only an unattended chat is kept from them ([`is_unattended_protected`]): Writer and the
/// user's own chats on the desktop read and write them.
pub(crate) const CLAUDE_SETTINGS: [&str; 2] =
    [".claude/settings.json", ".claude/settings.local.json"];

/// The one list of what a chat with nobody at the app (a server's) does not write, for the edit
/// tools, Writer's own tools ([`confine`]), the gateway's cards and the shell's words:
/// [`is_protected_rel`] and [`CLAUDE_SETTINGS`] of any folder, in any spelling.
pub fn is_unattended_protected(rel: &str) -> bool {
    // as it is written and as a file system reads its `..`: the words of a shell line are no one path
    let written: Vec<&str> = rel.split('/').filter(|p| !["", "."].contains(p)).collect();
    let mut read: Vec<&str> = Vec::new();
    for part in &written {
        match *part {
            ".." => drop(read.pop()),
            part => read.push(part),
        }
    }
    let settings = |parts: &[&str]| {
        CLAUDE_SETTINGS.iter().any(|file| {
            let names: Vec<&str> = file.split('/').collect();
            parts
                .windows(names.len())
                .any(|at| at.iter().zip(&names).all(|(p, n)| names_protected(p, n)))
        })
    };
    is_protected_rel(rel) || settings(&written) || settings(&read)
}

/// Would a write to `path` (relative to `cwd`, or absolute) of an unattended chat land in one of them
/// ([`is_unattended_protected`]): by its own words or through a link? One that cannot be resolved
/// counts as if it did, a link to a file that is not there yet included.
pub fn writes_protected(root: &Path, cwd: &Path, path: &str) -> bool {
    let target = cwd.join(path);
    let below = |p: &Path| {
        // the folders above the vault are not its configuration
        is_unattended_protected(&p.strip_prefix(root).unwrap_or(p).to_string_lossy())
    };
    below(&target)
        || target.ancestors().any(|p| p.is_symlink() && !p.exists())
        || resolve_lenient(&target).map_or(true, |resolved| below(&resolved))
}

/// A path accepted by [`confine`]: the resolved absolute path and the
/// vault-relative form with forward slashes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Confined {
    pub abs: PathBuf,
    pub rel: String,
}

/// Canonicalise `path`, tolerating a tail that does not exist yet (the nearest
/// existing ancestor is canonicalised and the rest re-attached).
pub(crate) fn resolve_lenient(path: &Path) -> Result<PathBuf, VaultOpError> {
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = path.to_path_buf();
    loop {
        match cur.canonicalize() {
            Ok(mut resolved) => {
                for part in missing.iter().rev() {
                    resolved.push(part);
                }
                return Ok(resolved);
            }
            Err(_) => {
                let name = cur
                    .file_name()
                    .ok_or_else(|| {
                        VaultOpError::Invalid(format!("invalid path: {}", path.display()))
                    })?
                    .to_os_string();
                missing.push(name);
                if !cur.pop() {
                    return Err(VaultOpError::Invalid(format!(
                        "invalid path: {}",
                        path.display()
                    )));
                }
            }
        }
    }
}

/// The rules one confinement applies besides staying inside the vault.
struct Rules<'a> {
    /// Folders refused at any depth, any case (`.git` always is, see [`names_dot_git`]).
    anywhere: &'a [&'a str],
    /// Vault-relative prefixes refused, any case (`.writer/git`).
    prefixes: &'a [&'a str],
    /// The prefixes also match below any folder (a project's `.agents/skills`), not only from the
    /// vault root.
    nested: bool,
    /// Refuse a path that goes through a symlink, the last component included (git never writes
    /// beyond a link either), instead of following one that stays inside the vault.
    no_links: bool,
}

impl Rules<'_> {
    fn refusal(&self, parts: &[&str]) -> Option<String> {
        for name in parts {
            if names_dot_git(name)
                || self
                    .anywhere
                    .iter()
                    .any(|a| names_protected(name, &a.to_lowercase()))
            {
                return Some((*name).to_string());
            }
        }
        let starts = if self.nested { parts.len() } else { 1 };
        (0..starts).find_map(|i| {
            let parts = &parts[i..];
            self.prefixes.iter().find_map(|prefix| {
                let want: Vec<&str> = prefix.split('/').collect();
                (parts.len() >= want.len()
                    && want
                        .iter()
                        .zip(parts)
                        .all(|(w, p)| w.eq_ignore_ascii_case(p)))
                .then(|| (*prefix).to_string())
            })
        })
    }
}

/// The lexical half of a confinement: a relative path of plain components only.
fn plain_parts<'a>(input: &str, p: &'a Path) -> Result<Vec<&'a str>, VaultOpError> {
    p.components()
        .map(|c| match c {
            Component::Normal(n) => n
                .to_str()
                .ok_or_else(|| VaultOpError::Invalid(format!("{input} is not valid UTF-8"))),
            Component::ParentDir => Err(VaultOpError::Invalid(format!(
                "{input} has ..: paths are relative to the vault root, never the working directory"
            ))),
            _ => Err(VaultOpError::Invalid(format!(
                "{input} must stay inside the vault"
            ))),
        })
        .collect()
}

fn confine_by(root: &Path, input: &str, rules: &Rules<'_>) -> Result<Confined, VaultOpError> {
    let input = input.trim();
    if input.is_empty() {
        return Err(VaultOpError::Invalid("empty path".into()));
    }
    let p = Path::new(input);
    let candidate: PathBuf = if p.is_absolute() {
        p.to_path_buf()
    } else {
        let parts = plain_parts(input, p)?;
        if let Some(name) = rules.refusal(&parts) {
            return Err(protected(input, &name));
        }
        if rules.no_links {
            if let Some(link) = crate::fs_entry::symlink_in_path(root, p) {
                return Err(VaultOpError::Invalid(format!(
                    "{input} goes through the link {}, which Writer does not write through",
                    link.display()
                )));
            }
        }
        root.join(p)
    };
    let resolved = resolve_lenient(&candidate)?;
    let rel = resolved
        .strip_prefix(root)
        .map_err(|_| VaultOpError::Invalid(format!("{input} is outside the vault")))?;
    let parts = plain_parts(input, rel)?;
    // checked again after canonicalisation: a link inside the vault may lead into `.git`
    if let Some(name) = rules.refusal(&parts) {
        return Err(protected(input, &name));
    }
    if parts.is_empty() {
        return Err(VaultOpError::Invalid(format!(
            "{input} is the vault root, not a file"
        )));
    }
    Ok(Confined {
        abs: resolved.clone(),
        rel: parts.join("/"),
    })
}

/// The lexical (before any symlink resolution) vault-relative form of `input`: `/`-separated
/// plain components, refusing `..`, absolute paths outside `root` and the vault root itself.
/// `root` must be canonical for absolute inputs using its real spelling.
pub fn lexical_rel(root: &Path, input: &str) -> Result<String, VaultOpError> {
    let input = input.trim();
    if input.is_empty() {
        return Err(VaultOpError::Invalid("empty path".into()));
    }
    let p = Path::new(input);
    let owned: PathBuf;
    let rel: &Path = if p.is_absolute() {
        if let Ok(rel) = p.strip_prefix(root) {
            owned = rel.to_path_buf();
        } else {
            let canon = root
                .canonicalize()
                .map_err(|e| VaultOpError::Io(e.to_string()))?;
            if let Ok(rel) = p.strip_prefix(&canon) {
                owned = rel.to_path_buf();
            } else {
                // An absolute path spelled through a symlinked ancestor (macOS `/tmp` →
                // `/private/tmp`, a vault reached through an alias): the outermost ancestor
                // whose canonical form is the canonical root keeps the spelling's relative
                // part. `..` is refused first, and the vault-relative result is validated by
                // `plain_parts`.
                if p.components()
                    .any(|c| matches!(c, std::path::Component::ParentDir))
                {
                    return Err(VaultOpError::Invalid(format!(
                        "{input} has ..: paths are relative to the vault root, never the working directory"
                    )));
                }
                let mut matched: Option<PathBuf> = None;
                for anc in p.ancestors().skip(1) {
                    if anc.canonicalize().ok().as_deref() == Some(canon.as_path()) {
                        matched = Some(p.strip_prefix(anc).unwrap_or(p).to_path_buf());
                    }
                }
                match matched {
                    Some(rel) => owned = rel,
                    None => {
                        return Err(VaultOpError::Invalid(format!(
                            "{input} is outside the vault"
                        )))
                    }
                }
            }
        }
        &owned
    } else {
        p
    };
    let parts = plain_parts(input, rel)?;
    if parts.is_empty() {
        return Err(VaultOpError::Invalid(format!(
            "{input} is the vault root, not a file"
        )));
    }
    Ok(parts.join("/"))
}

fn protected(input: &str, name: &str) -> VaultOpError {
    VaultOpError::Invalid(format!(
        "{input} is inside {name}, which Writer never reads or writes"
    ))
}

/// Confine `input` (vault-relative, or absolute inside the vault) to `root`,
/// which must be canonical. Rejects `..`, absolute paths outside the vault,
/// symlinks that resolve outside it and protected folders (any case).
///
/// On a server the callers are the tools of chats nobody is at the app for, so it also rejects what
/// those do not write ([`is_unattended_protected`]), as typed and as resolved: a tool gets it here,
/// whatever it calls its arguments.
pub fn confine(root: &Path, input: &str) -> Result<Confined, VaultOpError> {
    let at = confine_by(
        root,
        input,
        &Rules {
            anywhere: &PROTECTED,
            prefixes: &[],
            no_links: false,
            nested: false,
        },
    )?;
    let typed = Path::new(input.trim());
    let typed = typed.strip_prefix(root).unwrap_or(typed).to_string_lossy();
    if HostKind::running() == HostKind::Host
        && [&*typed, &at.rel].into_iter().any(is_unattended_protected)
    {
        return Err(VaultOpError::Invalid(format!(
            "{input} holds the agent's own permissions, which a chat on a server never reads or writes"
        )));
    }
    Ok(at)
}

/// A vault-relative path with a dot segment or `node_modules`: Writer's index, sidebar and the
/// `writer` CLI skip it, so a folder meant to be listed (a project, the archive) cannot be there.
pub fn has_hidden_segment(rel: &str) -> bool {
    rel.split('/').any(is_hidden_name)
}

/// One path segment Writer hides: a dot name or `node_modules` (the per-name form of
/// [`has_hidden_segment`], for directory walks).
pub fn is_hidden_name(name: &str) -> bool {
    name.starts_with('.') || name == "node_modules"
}

/// [`confine`] without the protected folders (`.obsidian`): for a caller that has already
/// authorized the path (`authorize_path`) and moves a file there on purpose, such as a plugin's
/// own data file. Still refuses `..`, a path outside the vault, a link out of it and `.git`.
pub fn confine_unprotected(root: &Path, input: &str) -> Result<Confined, VaultOpError> {
    confine_by(
        root,
        input,
        &Rules {
            anywhere: &[],
            prefixes: &[],
            no_links: false,
            nested: false,
        },
    )
}

/// The confinement of a write that comes from outside the app (a synced tree, a merge result):
/// `root` must be canonical and `input` vault-relative. `.git` is refused in any spelling and at
/// any depth, `protected` adds vault-relative prefixes (any case), and nothing is written through a
/// symlink, not even one that stays inside the vault. `.obsidian` is allowed.
pub fn confine_with(
    root: &Path,
    input: &str,
    protected: &[&str],
) -> Result<Confined, VaultOpError> {
    confine_protected(root, input, protected, false)
}

/// [`confine_with`] where `protected` also matches below any folder (`Projects/p/.agents/skills`):
/// the rule of a script's view of the vault and of its copy-back.
pub fn confine_with_nested(
    root: &Path,
    input: &str,
    protected: &[&str],
) -> Result<Confined, VaultOpError> {
    confine_protected(root, input, protected, true)
}

fn confine_protected(
    root: &Path,
    input: &str,
    protected: &[&str],
    nested: bool,
) -> Result<Confined, VaultOpError> {
    if Path::new(input.trim()).is_absolute() {
        return Err(VaultOpError::Invalid(format!(
            "{input} must be relative to the vault"
        )));
    }
    confine_by(
        root,
        input,
        &Rules {
            anywhere: &[],
            prefixes: protected,
            no_links: true,
            nested,
        },
    )
}

/// The lexical check of [`confine_with`] (no disk access): a path a tree may hold for this vault.
pub fn rel_allowed(rel: &str, protected: &[&str]) -> bool {
    rel_allowed_by(rel, protected, false)
}

/// The lexical check of [`confine_with_nested`].
pub fn rel_allowed_nested(rel: &str, protected: &[&str]) -> bool {
    rel_allowed_by(rel, protected, true)
}

fn rel_allowed_by(rel: &str, protected: &[&str], nested: bool) -> bool {
    let p = Path::new(rel);
    !rel.trim().is_empty()
        && !p.is_absolute()
        && plain_parts(rel, p).is_ok_and(|parts| {
            Rules {
                anywhere: &[],
                prefixes: protected,
                no_links: true,
                nested,
            }
            .refusal(&parts)
            .is_none()
        })
}

pub fn is_markdown_rel(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    lower.ends_with(".md") || lower.ends_with(".markdown")
}

/// [`confine`] plus the markdown requirement of property edits.
pub fn confine_markdown(root: &Path, input: &str) -> Result<Confined, VaultOpError> {
    let c = confine(root, input)?;
    if !is_markdown_rel(&c.rel) {
        return Err(VaultOpError::Invalid(format!(
            "{} is not a markdown note; properties live in markdown frontmatter",
            c.rel
        )));
    }
    Ok(c)
}

/// The bytes of the file at `abs`, read whole. On a headless host an agent writes the vault and the
/// host reads it, so a file over the size code files are opened at (`code_files::max_read_bytes`) is
/// refused there: a sparse one would take the host's memory. On the desktop the user's own long
/// note, or a drawing with its pictures in it, is read whatever its size.
fn read_whole(abs: &Path) -> Result<Vec<u8>, VaultOpError> {
    if HostKind::running() == HostKind::Desktop {
        return Ok(open_folder::read(abs)?);
    }
    let cap = crate::code_files::max_read_bytes();
    let bytes = open_folder::read_capped(abs, cap)?;
    if bytes.len() as u64 > cap {
        return Err(VaultOpError::Invalid(format!(
            "{} is larger than {} MiB",
            abs.file_name().unwrap_or_default().display(),
            cap / (1024 * 1024)
        )));
    }
    Ok(bytes)
}

/// The text of the file at `abs`, a path whose links are resolved ([`Confined::abs`]): a link that
/// appears on the way since is an error, never followed (`open_folder`). The size is
/// [`read_whole`]'s.
pub fn read_text(abs: &Path) -> Result<String, VaultOpError> {
    String::from_utf8(read_whole(abs)?)
        .map_err(|_| VaultOpError::Invalid(format!("{} is not valid UTF-8 text", abs.display())))
}

/// `path` of the vault `root` with its links resolved and still inside the vault: what a caller
/// that did not confine it gives the file operations here, which follow no link.
pub(crate) fn settle(root: &Path, path: &Path) -> Result<PathBuf, VaultOpError> {
    let resolved = resolve_lenient(&crate::fs_entry::write_target(path)?)?;
    if resolved.starts_with(root.canonicalize()?) {
        return Ok(resolved);
    }
    Err(VaultOpError::Invalid(format!(
        "{} is outside the vault",
        path.display()
    )))
}

/// [`read_text`] of a path in the vault `root` that was not confined.
pub fn read_text_in(root: &Path, path: &Path) -> Result<String, VaultOpError> {
    read_text(&settle(root, path)?)
}

/// The bytes of [`read_text_in`], for a file that need not be text.
pub fn read_bytes_in(root: &Path, path: &Path) -> Result<Vec<u8>, VaultOpError> {
    read_whole(&settle(root, path)?)
}

/// May a link in the vault that leads out of it be followed to one of the user's own files (a
/// settings file, a rule file of git, the store of large files)? The one place that decides. On the
/// desktop the user put it there (settings kept in a dotfiles folder) and it is followed, to read
/// and to write. On a headless host the agent can have put it there to reach what only Writer may
/// read, and it is refused.
pub(crate) fn follows_own_links() -> bool {
    HostKind::running() == HostKind::Desktop
}

/// The path of the user's own file `rel` of the vault `root` with its links resolved, by the rule of
/// [`follows_own_links`]. A refusal names the file in the vault only: these errors reach the log.
pub(crate) fn settle_own(root: &Path, rel: &str) -> Result<PathBuf, VaultOpError> {
    let path = root.join(rel);
    if follows_own_links() {
        return resolve_lenient(&crate::fs_entry::write_target(&path)?);
    }
    settle(root, &path).map_err(|e| match e {
        VaultOpError::Invalid(_) => {
            VaultOpError::Invalid(format!("{rel} is a link that leads out of the vault"))
        }
        other => other,
    })
}

/// The text of a settings file of the vault `root` (`rel`: Writer's own under `.writer`, or one of
/// Obsidian's, read only), `None` when there is none. Links as [`settle_own`] says. A file that is
/// there and cannot be read (refused, not a regular file, over `max` bytes, not text) is an error,
/// never `None`: the caller must not take it for the defaults.
pub fn read_settings(root: &Path, rel: &str, max: u64) -> Result<Option<String>, VaultOpError> {
    let read = || -> Result<String, VaultOpError> {
        let file = open_folder::open(&settle_own(root, rel)?)?;
        let mut bytes = Vec::new();
        file.take(max.saturating_add(1)).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > max {
            return Err(VaultOpError::Invalid(format!(
                "{rel} is larger than {} KB",
                max / 1024
            )));
        }
        String::from_utf8(bytes)
            .map_err(|_| VaultOpError::Invalid(format!("{rel} is not valid UTF-8 text")))
    };
    match read() {
        Ok(text) => Ok(Some(text)),
        // a link to a file that is not there (a drive that is not mounted) is not "no settings"
        Err(VaultOpError::NotFound(_)) if taken(&root.join(rel)) => Err(VaultOpError::Invalid(
            format!("{rel} is a link to a file that is not there"),
        )),
        Err(VaultOpError::NotFound(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

/// [`read_settings`] of a JSON file. One that is not JSON, or not of the shape `T`, is as unknown as
/// one that cannot be read: an error, never `None`. (The error says where, never what is there: it
/// reaches the log.)
pub fn read_json_settings<T: serde::de::DeserializeOwned>(
    root: &Path,
    rel: &str,
    max: u64,
) -> Result<Option<T>, VaultOpError> {
    read_settings(root, rel, max)?
        .map(|text| {
            serde_json::from_str(&text).map_err(|e| {
                VaultOpError::Invalid(format!(
                    "{rel} is not valid JSON (line {}, column {})",
                    e.line(),
                    e.column()
                ))
            })
        })
        .transpose()
}

/// Replaces the settings file `rel` of the vault `root` atomically, its folder made when missing.
/// Links as in [`read_settings`]: a link that is followed stays, the file it leads to is written.
pub fn write_settings(root: &Path, rel: &str, bytes: &[u8]) -> Result<(), VaultOpError> {
    write_bytes_creating(&settle_own(root, rel)?, bytes)
}

/// The app's one atomic write (temp file + rename, `commands::fs`).
pub fn write_text(abs: &Path, text: &str) -> Result<(), VaultOpError> {
    write_bytes(abs, text.as_bytes())
}

fn abs_str(abs: &Path) -> Result<&str, VaultOpError> {
    abs.to_str()
        .ok_or_else(|| VaultOpError::Invalid("path is not valid UTF-8".into()))
}

/// Makes the folder `abs` goes into where it is missing, through no link.
pub fn create_parent(abs: &Path) -> Result<(), VaultOpError> {
    Ok(open_folder::make_parent(abs)?)
}

/// The folder `abs` goes into, which must be there.
fn existing_parent(abs: &Path) -> Result<&Path, VaultOpError> {
    let dir = abs
        .parent()
        .ok_or_else(|| VaultOpError::Invalid("no parent folder".into()))?;
    if dir.is_dir() {
        return Ok(dir);
    }
    let name = dir.file_name().unwrap_or_default().to_string_lossy();
    Err(VaultOpError::NotFound(format!("the folder {name}")))
}

/// [`write_text`] for bytes (an exported image). `abs` is a path whose links are resolved: a link
/// that appears at the name since is replaced, never written through, and one in a folder above it
/// is an error.
pub fn write_bytes(abs: &Path, bytes: &[u8]) -> Result<(), VaultOpError> {
    let s = abs_str(abs)?;
    crate::commands::fs::write_bytes_impl_no_follow(s, bytes)
        .map(|_| ())
        .map_err(from_app)
}

/// An error of the app's atomic write as a vault operation's, keeping the inner message: the
/// command that answers wraps it once (`commands::vault_edit::op_err`), never twice.
fn from_app(e: crate::error::AppError) -> VaultOpError {
    use crate::error::AppError;
    match e {
        AppError::Io(m) => VaultOpError::Io(m),
        AppError::NotFound(m) => VaultOpError::NotFound(m),
        other => VaultOpError::Io(other.to_string()),
    }
}

/// What a file was when it was read: how a rewrite tells that another program wrote it since. Its
/// size and modified time, and on Unix its inode, which a save by rename (Writer's own are) changes
/// also when the size and the time stay. Taken before the read, so a write during the read counts
/// too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seen {
    size: u64,
    mtime_ms: i64,
    #[cfg(unix)]
    inode: u64,
}

impl Seen {
    /// The file at `abs` as it is now, never through a link (`abs` is a confined path, whose links
    /// are resolved).
    pub fn of(abs: &Path) -> Result<Seen, VaultOpError> {
        Seen::in_metadata(&std::fs::symlink_metadata(abs)?)
            .ok_or_else(|| VaultOpError::Io("the file has no modified time".into()))
    }

    fn in_metadata(m: &std::fs::Metadata) -> Option<Seen> {
        Some(Seen {
            size: m.len(),
            mtime_ms: crate::index::ms(m.modified())?,
            #[cfg(unix)]
            inode: std::os::unix::fs::MetadataExt::ino(m),
        })
    }

    /// Is the file at `abs` still the one seen?
    fn holds(&self, abs: &Path) -> bool {
        Seen::of(abs).is_ok_and(|now| now == *self)
    }
}

/// Replaces the file at `abs` only while it is as `seen`, asked right before the rename: `false`
/// when another program wrote it since, whose bytes stay. A link planted at `abs` is not followed.
pub fn write_bytes_if_unchanged(
    abs: &Path,
    bytes: &[u8],
    seen: &Seen,
) -> Result<bool, VaultOpError> {
    let s = abs_str(abs)?;
    crate::commands::fs::write_bytes_impl_no_follow_gated(s, bytes, &|| seen.holds(abs))
        .map(|r| r.is_some())
        .map_err(from_app)
}

/// Does anything hold the name `at`? A link counts wherever it leads, also to nothing.
pub fn taken(at: &Path) -> bool {
    std::fs::symlink_metadata(at).is_ok()
}

/// Creates a file that must not exist from bytes in memory (its folder is made when missing); a note
/// goes through [`create_note`], which ends here. A temporary file is linked to `abs`, which fails
/// when anything is there, so the file appears whole and one another program made meanwhile is never
/// replaced. `false` when something was there. On a file system without hard links the file is
/// created at `abs` and written there: still never over another, but it can be seen half written.
pub fn create_bytes(abs: &Path, bytes: &[u8]) -> Result<bool, VaultOpError> {
    create_parent(abs)?;
    create_bytes_in_place(abs, bytes)
}

/// [`create_bytes`] into a folder that must be there: one that is gone is told, never made again.
pub fn create_bytes_in_place(abs: &Path, bytes: &[u8]) -> Result<bool, VaultOpError> {
    // the usual refusal costs no temporary file (a name that is numbered until one is free); the
    // link below decides
    if taken(abs) {
        return Ok(false);
    }
    create_from(abs, &mut &*bytes, None)
}

/// The commit of every create here: `from` goes into a temporary file of the folder of `abs`, which
/// must be there, and that file is given the name.
fn create_from(
    abs: &Path,
    from: &mut dyn std::io::Read,
    permissions: Option<std::fs::Permissions>,
) -> Result<bool, VaultOpError> {
    existing_parent(abs)?;
    let (folder, name) = Folder::of(abs)?;
    let tmp = temp_name();
    write_new(&folder, &tmp, from, permissions)?.sync_all().ok();
    #[cfg(test)]
    crate::commands::fs::run_before_rename(abs);
    Ok(commit(&folder, &tmp, &folder, name)?)
}

/// [`create_bytes_in_place`] with the content of the file `from`, copied as a stream: a large file is
/// never held in memory.
pub fn create_copy_in_place(abs: &Path, from: &Path) -> Result<bool, VaultOpError> {
    if taken(abs) {
        return Ok(false);
    }
    let (folder, name) = Folder::of(from)?;
    let mut from = folder.open_file(name)?;
    let permissions = from.metadata()?.permissions();
    create_from(abs, &mut from, Some(permissions))
}

/// The name of a temporary file beside the one it becomes.
pub(crate) fn temp_name() -> std::ffi::OsString {
    format!("{TEMP_PREFIX}{}", uuid::Uuid::new_v4()).into()
}

const TEMP_PREFIX: &str = ".~";

/// Is `name` one [`temp_name`] gives (left behind by a write that was cut short)?
pub(crate) fn is_temp_name(name: &str) -> bool {
    name.strip_prefix(TEMP_PREFIX)
        .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok())
}

/// Writes the file `name` of `folder`, which must not exist, removed again when it could not be
/// written whole.
pub(crate) fn write_new(
    folder: &Folder,
    name: &std::ffi::OsStr,
    from: &mut dyn std::io::Read,
    permissions: Option<std::fs::Permissions>,
) -> std::io::Result<std::fs::File> {
    let mut f = folder.create_file(name)?;
    if let Err(e) = std::io::copy(from, &mut f) {
        let _ = folder.remove(name);
        return Err(e);
    }
    if let Some(p) = permissions {
        let _ = f.set_permissions(p);
    }
    Ok(f)
}

/// Commits the complete temporary file `tmp` as the new file `abs`, never over anything (`false`
/// when something is there), and removes `tmp` whatever happened. The one commit of every create here and of a
/// restored large file (`git::lfs`); attachments and the memory import, which copy a file from
/// outside, keep their own exclusive create.
pub(crate) fn commit_new(tmp: &Path, abs: &Path) -> std::io::Result<bool> {
    let (from, tmp) = Folder::of(tmp)?;
    #[cfg(test)]
    crate::commands::fs::run_before_rename(abs);
    match Folder::of(abs) {
        Ok((folder, name)) => commit(&from, tmp, &folder, name),
        Err(e) => {
            let _ = from.remove(tmp);
            Err(e)
        }
    }
}

/// [`commit_new`] of the file `tmp` of the folder `from` as `name` of `folder`.
fn commit(
    from: &Folder,
    tmp: &std::ffi::OsStr,
    folder: &Folder,
    name: &std::ffi::OsStr,
) -> std::io::Result<bool> {
    let made = give_name(from, tmp, folder, name);
    let _ = from.remove(tmp);
    made
}

/// Gives the content of the file `tmp` of the folder `from` the name `name` of `folder`, never over
/// anything (`false` when something is there). `tmp` stays.
fn give_name(
    from: &Folder,
    tmp: &std::ffi::OsStr,
    folder: &Folder,
    name: &std::ffi::OsStr,
) -> std::io::Result<bool> {
    use std::io::ErrorKind;
    let made = match link(from, tmp, folder, name) {
        // no hard links on this file system: an exclusive create
        Err(e) if e.kind() != ErrorKind::AlreadyExists => from
            .open_file(tmp)
            .and_then(|mut data| write_new(folder, name, &mut data, from.permissions(tmp)))
            .map(|made| {
                made.sync_all().ok();
            }),
        other => other,
    };
    match made {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e),
    }
}

/// Gives the file at `from` the path `to`, never over anything (`false` when something is there, and
/// the file stays): the content has the new name before it loses the old one.
pub(crate) fn rename_new(from: &Path, to: &Path) -> std::io::Result<bool> {
    let ((folder, name), (into, as_name)) = (Folder::of(from)?, Folder::of(to)?);
    if !give_name(&folder, name, &into, as_name)? {
        return Ok(false);
    }
    folder.remove(name)?;
    Ok(true)
}

/// How a new entry is named when its plain name is taken: the value is the first number it gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Numbering {
    /// `Untitled`, `Untitled 1`, `Untitled 2`…: a note the CLI names (parity with Obsidian's,
    /// `SPECs/writer-cli-spec.md`) and a repeated attachment.
    FromOne = 1,
    /// `Untitled`, `Untitled 2`, `Untitled 3`…: a new entry of the app.
    FromTwo = 2,
}

impl Numbering {
    /// The name after `taken` others of `base`.
    fn name(self, base: &str, taken: u64) -> String {
        match taken {
            0 => base.to_string(),
            taken => format!("{base} {}", taken - 1 + self as u64),
        }
    }
}

/// Offers `create` the names of a new entry of `base` in order (`numbering`) until one is made
/// (`Some`). `None` is a name that was taken: the create itself tells (a rename, which would replace,
/// can only look right before). Any other failure is an error, or this never ends.
pub fn first_free<T, E>(
    base: &str,
    numbering: Numbering,
    mut create: impl FnMut(&str) -> Result<Option<T>, E>,
) -> Result<T, E> {
    let mut taken = 0;
    loop {
        if let Some(made) = create(&numbering.name(base, taken))? {
            return Ok(made);
        }
        taken += 1;
    }
}

/// A new file for the user, never over another: `<base><suffix>` in `folder` (vault-relative, empty
/// for the vault itself), or the first of `<base> 2`, `<base> 3`… that is free. The folder must be
/// there. `rel` of the answer is below `folder` as it was named, also when that is a link.
pub fn create_numbered(
    root: &Path,
    folder: &str,
    base: &str,
    suffix: &str,
    bytes: &[u8],
) -> Result<Confined, VaultOpError> {
    let folder = folder.trim_end_matches('/');
    first_free(base, Numbering::FromTwo, |name| {
        let rel = match folder {
            "" => format!("{name}{suffix}"),
            folder => format!("{folder}/{name}{suffix}"),
        };
        // before the confinement, which refuses a name held by a link that leads out of the vault
        if taken(&root.join(&rel)) {
            return Ok(None);
        }
        let abs = confine(root, &rel)?.abs;
        Ok(create_bytes_in_place(&abs, bytes)?.then_some(Confined { abs, rel }))
    })
}

/// [`create_numbered`] in the folder of a note: what "Convert to Base" makes of a block of `note`.
pub fn create_beside(
    root: &Path,
    note: &Confined,
    base: &str,
    suffix: &str,
    bytes: &[u8],
) -> Result<Confined, VaultOpError> {
    let folder = note.rel.rsplit_once('/').map_or("", |(folder, _)| folder);
    create_numbered(root, folder, base, suffix, bytes)
}

fn link(
    from: &Folder,
    tmp: &std::ffi::OsStr,
    folder: &Folder,
    name: &std::ffi::OsStr,
) -> std::io::Result<()> {
    #[cfg(test)]
    if NO_HARD_LINKS.get() {
        return Err(std::io::ErrorKind::Unsupported.into());
    }
    from.link(tmp, folder, name)
}

#[cfg(test)]
thread_local! {
    /// A test's file system without hard links.
    static NO_HARD_LINKS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// [`write_bytes`] into a folder that is made first when missing.
pub fn write_bytes_creating(abs: &Path, bytes: &[u8]) -> Result<(), VaultOpError> {
    create_parent(abs)?;
    write_bytes(abs, bytes)
}

/// Sets or clears the executable bits of a file (git's `100755` / `100644`); a no-op off Unix. The
/// file is opened through no link and changed by that handle, so one swapped in meanwhile is not.
pub fn set_executable(abs: &Path, executable: bool) -> Result<(), VaultOpError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let file = open_folder::open(abs)?;
        let mode = file.metadata()?.permissions().mode();
        let bits = if executable {
            mode | ((mode & 0o444) >> 2)
        } else {
            mode & !0o111
        };
        if bits != mode {
            file.set_permissions(std::fs::Permissions::from_mode(bits))?;
        }
    }
    #[cfg(not(unix))]
    let _ = (abs, executable);
    Ok(())
}

/// Removes the file at `abs`, a path whose links are resolved; one that is already gone is fine.
pub fn remove_file(abs: &Path) -> Result<(), VaultOpError> {
    match open_folder::remove(abs) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// Removes the file at `abs` only while it is as `seen`: `false` when another program wrote it since,
/// whose bytes stay. No system removes a file on a condition, so the file is first given a name nobody
/// knows and looked at there: what a save put at `abs` a moment ago gets its name back, or a numbered
/// one beside it when another save has the name by then. It is only ever removed once it has one.
pub fn remove_file_if_unchanged(abs: &Path, seen: &Seen) -> Result<bool, VaultOpError> {
    // one change, whatever steps it takes: a file that got its name back was not removed
    let removed = |r: &Result<bool, VaultOpError>| !matches!(r, Ok(false));
    crate::vault_writes::changing_when(abs, || remove_unchanged(abs, seen), removed)
}

fn remove_unchanged(abs: &Path, seen: &Seen) -> Result<bool, VaultOpError> {
    if !seen.holds(abs) {
        return Ok(false);
    }
    abs_str(abs)?;
    let (folder, name) = Folder::of(abs)?;
    let aside = temp_name();
    let at = abs.with_file_name(&aside);
    #[cfg(test)]
    crate::commands::fs::run_before_rename(abs);
    folder.rename(name, &folder, &aside)?;
    if seen.holds(&at) {
        folder.remove(&aside)?;
        return Ok(true);
    }
    #[cfg(test)]
    crate::commands::fs::run_before_rename(&at);
    if folder.permissions(&aside).is_none() && !taken(abs) {
        // a folder or a link: there is no text to give a name
        folder.rename(&aside, &folder, name)?;
        return Ok(false);
    }
    let [base, end] =
        [abs.file_stem(), abs.extension()].map(|part| part.unwrap_or_default().to_string_lossy());
    first_free(&base, Numbering::FromTwo, |base| {
        let name = match &*end {
            "" => base.to_string(),
            end => format!("{base}.{end}"),
        };
        let given = give_name(&folder, &aside, &folder, name.as_ref())?;
        Ok::<_, VaultOpError>(given.then_some(()))
    })?;
    folder.remove(&aside)?;
    Ok(false)
}

/// Test fixture: the vault's own config says the keys are not kept, for the tests of something
/// else that compare a note's bytes (the switch is on by default).
#[cfg(test)]
pub(crate) fn keep_off_for_test(root: &Path) {
    let path = crate::config::workspace_config_path(root);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        format!("{} = false\n", crate::note_stamp::SETTING_KEY),
    )
    .unwrap();
    crate::note_stamp::forget_switch(root);
}

/// Why Writer writes a note (`SPECs/note-timestamps-spec.md`, rule 4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// Writer's own edit (a save, a property edit, the CLI, an agent tool, a new note): stamps
    /// `created_at` and `updated_at` in a vault that keeps them ([`note_stamp::stamp`]).
    Edit,
    /// A write that is not an update of the note: a link rewrite, a move, a sync or merge, a
    /// restore from history, the agent's Undo, the migration. The text is written as given.
    /// Phase 4 makes this the one place that leaves the content-addressed exemption the watcher's
    /// stamper reads (ADR section 5); until then nothing is recorded, as nothing reads it.
    Mechanical,
}

/// Does `root` keep the two stamp keys for the note at `rel` (eligible and the vault's switch on)?
/// The one predicate of the stamping switch for an eligible note.
pub fn keeps_note(root: &Path, rel: &str) -> bool {
    note_stamp::eligible(rel) && note_stamp::keeps(root)
}

/// The system clock and zone when the note at `rel` is [`note_stamp::eligible`] and the vault at
/// `root` keeps the two keys, else `None`: what an [`Origin::Edit`] write stamps with. Eligibility
/// is asked first, so a plugin's data or a `.base` never costs a read of the vault's config.
pub fn stamping_for(root: &Path, rel: &str) -> Option<Stamping> {
    keeps_note(root, rel).then(Stamping::system)
}

/// [`stamping_for`] a note given by its absolute path (`None` for one outside the vault).
fn stamping_at(root: &Path, abs: &Path) -> Option<Stamping> {
    stamping_for(root, &crate::vault_events::rel_of(root, abs)?)
}

/// The one write of a note: `text` at `rel` of the vault `root`, atomically (`write_text`).
///
/// With [`Origin::Edit`] in a vault that keeps the two keys, an eligible note that is not
/// conflicted or read-only is written as [`note_stamp::stamp`] makes it; the answer is that text
/// when it is not the one given (what the editor's buffer must take in, `WriteResult.written`).
/// Anything else is written as given and the answer is `None`.
pub fn write_note(
    root: &Path,
    rel: &str,
    text: &str,
    origin: Origin,
) -> Result<Option<String>, VaultOpError> {
    let stamping = (origin == Origin::Edit)
        .then(|| stamping_for(root, rel))
        .flatten();
    write_note_with(root, rel, text, origin, stamping.as_ref())
}

/// [`write_note`] with [`Origin::Edit`] for a note that must not exist: `rel` says which note it is
/// (what is stamped), `dest` is where it goes (its folder is made when missing). Stamped as the same
/// write would, under the same lock, and committed by [`create_bytes`]. The answer is the text
/// written, always (unlike [`write_note`]'s); `None` when something is there, also when it appeared
/// since the caller looked, and that file stays.
pub fn create_note(
    root: &Path,
    rel: &str,
    dest: &Path,
    text: &str,
) -> Result<Option<String>, VaultOpError> {
    create_note_shaped(root, rel, dest, text, None)
}

/// [`create_note`] with a `shape` of the final text, as in [`write_note_over_with`]. It is not asked
/// when the name is taken.
pub fn create_note_shaped(
    root: &Path,
    rel: &str,
    dest: &Path,
    text: &str,
    shape: Option<&mut dyn FnMut(String) -> Result<String, VaultOpError>>,
) -> Result<Option<String>, VaultOpError> {
    let _held = hold_note_writes(root);
    let stamped = stamping_for(root, rel)
        .and_then(|s| stamped_text(root, rel, dest, text, &s))
        .unwrap_or_else(|| text.to_string());
    // a link that holds the name is a name that is taken: nothing is made where it leads
    if taken(dest) {
        return Ok(None);
    }
    let (text, _) = shape_text(text, stamped, shape)?;
    Ok(create_bytes(&settle(root, dest)?, text.as_bytes())?.then_some(text))
}

/// [`write_note`] with the clock and zone given (`None`: the vault does not keep the keys), so a
/// test or a caller that writes several notes reads the system once.
pub fn write_note_with(
    root: &Path,
    rel: &str,
    text: &str,
    origin: Origin,
    stamping: Option<&Stamping>,
) -> Result<Option<String>, VaultOpError> {
    write_note_over(root, rel, &root.join(rel), text, origin, stamping)
}

/// [`write_note`] for a caller that holds the absolute path (a confined one, or a note found by
/// walking the vault): a path outside `root` is no note of the vault and is written as given.
pub fn write_note_at(
    root: &Path,
    abs: &Path,
    text: &str,
    origin: Origin,
) -> Result<Option<String>, VaultOpError> {
    let stamping = (origin == Origin::Edit)
        .then(|| stamping_at(root, abs))
        .flatten();
    write_note_at_with(root, abs, text, origin, stamping.as_ref())
}

/// [`write_note_at`] with the clock and zone given.
pub fn write_note_at_with(
    root: &Path,
    abs: &Path,
    text: &str,
    origin: Origin,
    stamping: Option<&Stamping>,
) -> Result<Option<String>, VaultOpError> {
    write_note_at_with_shape(root, abs, text, origin, stamping, None)
}

/// [`write_note_at`] with a shape of the final text before it is committed (the chat note's size
/// bound, after the stamp added its keys), called under the write lock with the stamped text.
pub fn write_note_at_shaped(
    root: &Path,
    abs: &Path,
    text: &str,
    origin: Origin,
    shape: &mut dyn FnMut(String) -> Result<String, VaultOpError>,
) -> Result<Option<String>, VaultOpError> {
    let stamping = (origin == Origin::Edit)
        .then(|| stamping_at(root, abs))
        .flatten();
    write_note_at_with_shape(root, abs, text, origin, stamping.as_ref(), Some(shape))
}

fn write_note_at_with_shape(
    root: &Path,
    abs: &Path,
    text: &str,
    origin: Origin,
    stamping: Option<&Stamping>,
    shape: Option<&mut dyn FnMut(String) -> Result<String, VaultOpError>>,
) -> Result<Option<String>, VaultOpError> {
    match crate::vault_events::rel_of(root, abs) {
        Some(rel) => write_note_over_with(root, &rel, abs, text, origin, stamping, shape),
        None => {
            let (final_text, written) = shape_text(text, text.to_string(), shape)?;
            write_text(&resolve_lenient(abs)?, &final_text)?;
            Ok(written)
        }
    }
}

/// Serialises the read of a note, its stamp and its replacement across the app's threads (two
/// windows, the agent, the CLI's in-app calls), so a save that read the note before another one
/// committed cannot put its older `updated_at` over the newer one. It cannot order another
/// process (the `writer` CLI run from a shell): that stays last writer wins, as note text always
/// was.
///
/// **Lock order** (one, never reversed): the repository's write lock (`features/git`
/// `Vaults::write_lock`, held by a sync, a commit, a restore, the stamper's pass) -> this lock ->
/// the exemption table's connection (`index::exempt`) -> the SQLite write lock. The index's writer
/// thread takes only the last, so it never waits on the others. The windows' map (`Vaults.inner`)
/// is taken before the stamper registry and never while any of these is held.
static STAMPED_WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The lock every write of a note takes where the vault keeps the two keys, the stamper's, the
/// agent's turn-end pass and a restore, an Undo, a merge result or a link rewrite alike: the
/// stamper reads a note and renames its text over it, and a write that landed between its read
/// and its rename would be lost. With the switch off nothing stamps in the background, so
/// nothing is taken and a write costs what it always did. Held by the caller for the whole of a
/// write (or of a staged commit, `relocate::apply`); never taken twice by one thread.
pub fn hold_note_writes(root: &Path) -> Option<std::sync::MutexGuard<'static, ()>> {
    note_stamp::keeps(root).then(|| STAMPED_WRITE.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Is the note-write lock free (tests: a staged commit of `relocate` runs under it).
#[cfg(test)]
pub(crate) fn note_writes_free() -> bool {
    STAMPED_WRITE.try_lock().is_ok()
}

// Between the stamper's read of a note and its rename a test runs this (to land another write
// there).
/// A test's hook between the read and the write of a rewrite (a program saving, a link planted).
#[cfg(test)]
pub(crate) fn after_rewrite_read(hook: Option<Box<dyn FnMut()>>) {
    AFTER_STAMPER_READ.with(|h| *h.borrow_mut() = hook);
}

#[cfg(test)]
thread_local! {
    static AFTER_STAMPER_READ: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
        const { std::cell::RefCell::new(None) };
}

/// The one write behind every `write_note*`: `rel` says which note it is (eligibility, conflicts),
/// `dest` is where the bytes go, exactly the path the caller was authorised for. `rel` is a
/// normalised name (`rel_of` reads a backslash as a separator), never the destination: on Unix a
/// file named `a\b.md` is not `a/b.md`.
pub fn write_note_over(
    root: &Path,
    rel: &str,
    dest: &Path,
    text: &str,
    origin: Origin,
    stamping: Option<&Stamping>,
) -> Result<Option<String>, VaultOpError> {
    write_note_over_with(root, rel, dest, text, origin, stamping, None)
}

/// [`write_note_over`] with a `shape` of the text committed to disk, after the stamp and under the
/// same lock: it receives the final text (never a caller's idea of it) and returns the text to
/// write. Used before the rename, so a bookkeeping hook (the skill trust digest) or a size bound
/// sees what actually reaches the disk.
pub fn write_note_over_with(
    root: &Path,
    rel: &str,
    dest: &Path,
    text: &str,
    origin: Origin,
    stamping: Option<&Stamping>,
    shape: Option<&mut dyn FnMut(String) -> Result<String, VaultOpError>>,
) -> Result<Option<String>, VaultOpError> {
    let stamping = stamping.filter(|_| origin == Origin::Edit && note_stamp::eligible(rel));
    // a link inside the vault is written through to the file it names, never replaced
    let dest = &settle(root, dest)?;
    let _held = hold_note_writes(root);
    match stamping {
        Some(s) => {
            let base = stamped_text(root, rel, dest, text, s).unwrap_or_else(|| text.to_string());
            commit_text(dest, text, base, shape, None)
        }
        None => commit_text(
            dest,
            text,
            text.to_string(),
            shape,
            (origin == Origin::Mechanical).then_some((root, rel)),
        ),
    }
}

/// Apply the optional shape to a write's final text and answer what to commit and the
/// `WriteResult.written` answer (the final text when it differs from what was sent).
pub(crate) fn shape_text(
    sent: &str,
    base: String,
    shape: Option<&mut dyn FnMut(String) -> Result<String, VaultOpError>>,
) -> Result<(String, Option<String>), VaultOpError> {
    let final_text = match shape {
        Some(f) => f(base)?,
        None => base,
    };
    let written = (final_text != sent).then(|| final_text.clone());
    Ok((final_text, written))
}

/// `exempt`: the vault and note of a [`Origin::Mechanical`] write, whose exemption is recorded
/// from the final text before it is written.
fn commit_text(
    dest: &Path,
    sent: &str,
    base: String,
    shape: Option<&mut dyn FnMut(String) -> Result<String, VaultOpError>>,
    exempt: Option<(&Path, &str)>,
) -> Result<Option<String>, VaultOpError> {
    let (final_text, written) = shape_text(sent, base, shape)?;
    if let Some((root, rel)) = exempt {
        exempt_note(root, rel, &final_text);
        if let Err(e) = write_text(dest, &final_text) {
            // nothing was written: the exemption must not excuse a later edit of that content
            forget_exemption(root, rel, &final_text);
            return Err(e);
        }
        return Ok(written);
    }
    write_text(dest, &final_text)?;
    Ok(written)
}

/// Records, for the stamper, that the eligible note at `rel` is about to hold `text` by a write
/// that is not an edit of it (an [`Origin::Mechanical`] one): the one place that decides whether a
/// mechanical write leaves an exemption (`index::exempt`, spec rule 6). Nothing when the note is
/// not eligible or the vault does not keep the two keys, so with the switch off a mechanical write
/// costs the one cached [`note_stamp::keeps`] and nothing else.
pub fn exempt_note(root: &Path, rel: &str, text: &str) {
    if keeps_note(root, rel) {
        crate::index::exempt::record(root, rel, text);
    }
}

/// Takes back [`exempt_note`]'s entry after a write that failed (only where it was recorded).
fn forget_exemption(root: &Path, rel: &str, text: &str) {
    if keeps_note(root, rel) {
        crate::index::exempt::forget(root, rel, text);
    }
}

/// [`write_bytes`] (or [`write_bytes_creating`]) for a caller that is not editing the note at
/// `rel` of the vault `root`: a sync writing the other side's tree, a merge result, a restore from
/// history. A note's exemption is recorded first ([`exempt_note`]); any other file is written as it
/// always was.
pub fn write_bytes_mechanical(
    root: &Path,
    rel: &str,
    abs: &Path,
    bytes: &[u8],
    creating: bool,
) -> Result<(), VaultOpError> {
    exempting(root, rel, std::str::from_utf8(bytes).ok(), || {
        if creating {
            write_bytes_creating(abs, bytes)?;
        } else {
            write_bytes(abs, bytes)?;
        }
        Ok(true)
    })
    .map(|_| ())
}

/// [`write_bytes_mechanical`] for a file that must not exist, committed by [`create_bytes`]: `false`
/// when something is there, and that file stays.
pub fn create_bytes_mechanical(
    root: &Path,
    rel: &str,
    abs: &Path,
    bytes: &[u8],
) -> Result<bool, VaultOpError> {
    exempting_create(root, rel, abs, std::str::from_utf8(bytes).ok(), || {
        create_bytes(abs, bytes)
    })
}

/// Runs a mechanical `write` of `text` (`None`: not text) to the file at `rel` under the note-write
/// lock, its exemption recorded first and taken back when nothing was written (`false`, an error).
pub(crate) fn exempting<E>(
    root: &Path,
    rel: &str,
    text: Option<&str>,
    write: impl FnOnce() -> Result<bool, E>,
) -> Result<bool, E> {
    let _held = hold_note_writes(root);
    exempting_held(root, rel, text, write)
}

/// [`exempting`] for a `create` of the file `abs`, which must not exist: `false` when something is
/// there, told before anything is recorded. The file there can be another mechanical write's with
/// the same text, whose exemption is the same entry and must stay.
pub(crate) fn exempting_create<E>(
    root: &Path,
    rel: &str,
    abs: &Path,
    text: Option<&str>,
    create: impl FnOnce() -> Result<bool, E>,
) -> Result<bool, E> {
    let _held = hold_note_writes(root);
    if taken(abs) {
        return Ok(false);
    }
    exempting_held(root, rel, text, create)
}

/// [`exempting`] for a caller that holds the note-write lock.
fn exempting_held<E>(
    root: &Path,
    rel: &str,
    text: Option<&str>,
    write: impl FnOnce() -> Result<bool, E>,
) -> Result<bool, E> {
    if let Some(text) = text {
        exempt_note(root, rel, text);
    }
    let done = write();
    if let (Some(text), Ok(false) | Err(_)) = (text, &done) {
        forget_exemption(root, rel, text);
    }
    done
}

/// What an [`Origin::Edit`] write of `bytes` to the file at `rel` leaves on disk, for a caller that
/// writes bytes itself (the sandbox's copy-back, which keeps its no-follow write): the stamped text
/// when the file is a note of a vault that keeps the keys and the bytes are text, else `bytes`.
pub fn edit_bytes<'a>(root: &Path, rel: &str, bytes: &'a [u8]) -> std::borrow::Cow<'a, [u8]> {
    let stamped = stamping_for(root, rel).zip(std::str::from_utf8(bytes).ok());
    match stamped.and_then(|(s, text)| stamped_text(root, rel, &root.join(rel), text, &s)) {
        Some(text) => std::borrow::Cow::Owned(text.into_bytes()),
        None => std::borrow::Cow::Borrowed(bytes),
    }
}

/// The one definition of "this note may be rewritten": what is on disk at `abs` for the note `rel`
/// of the vault `root`. `None`: the note is conflicted (until its conflict is resolved), is not a
/// regular writable file, or does not hold UTF-8, so nobody stamps it. `follow_leaf`: a save
/// writes through a link at the leaf (`write_target`), so it reads through it; the stamper and the
/// turn-end pass never follow one.
fn rewritable(root: &Path, rel: &str, abs: &Path, follow_leaf: bool) -> Option<OnDisk> {
    rewritable_why(root, rel, abs, follow_leaf).ok()
}

/// Why a note may not be rewritten ([`rewritable`]): what a migration lists beside the note it
/// leaves alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Unwritable {
    /// Unresolved Git conflict.
    Conflicted,
    /// The file is a link (never followed).
    Symlink,
    ReadOnly,
    /// Not UTF-8.
    NotText,
    /// Not a regular file.
    NotAFile,
    /// Could not be read.
    Unreadable,
    /// The file is gone.
    Gone,
}

/// [`rewritable`] with the reason it is not.
fn rewritable_why(
    root: &Path,
    rel: &str,
    abs: &Path,
    follow_leaf: bool,
) -> Result<OnDisk, Unwritable> {
    if note_stamp::is_conflicted(root, rel) {
        return Err(Unwritable::Conflicted);
    }
    let meta = if follow_leaf {
        std::fs::metadata(abs)
    } else {
        std::fs::symlink_metadata(abs)
    };
    match meta {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(OnDisk::Absent),
        Err(_) => Err(Unwritable::Unreadable),
        Ok(m) if m.file_type().is_symlink() => Err(Unwritable::Symlink),
        Ok(m) if !m.is_file() => Err(Unwritable::NotAFile),
        Ok(m) if m.permissions().readonly() => Err(Unwritable::ReadOnly),
        Ok(m) => {
            let text = read_text_in(root, abs).map_err(|e| match e {
                VaultOpError::Invalid(_) => Unwritable::NotText,
                _ => Unwritable::Unreadable,
            })?;
            Ok(OnDisk::Text {
                text,
                seen: Seen::in_metadata(&m).ok_or(Unwritable::Unreadable)?,
            })
        }
    }
}

/// The text of the note at `rel` as a migration reads it, or why the note may not be rewritten
/// (the same definition as every background rewrite: [`rewritable`], a link never followed).
pub fn read_rewritable(root: &Path, rel: &str) -> Result<String, Unwritable> {
    match rewritable_why(root, rel, &root.join(rel), false)? {
        OnDisk::Text { text, .. } => Ok(text),
        OnDisk::Absent => Err(Unwritable::Gone),
    }
}

/// What [`rewrite_checked`] did.
pub(crate) enum Rewrote<S> {
    Wrote,
    /// The caller's decision said no (its reason).
    Skipped(S),
    /// The file is not the one read ([`Seen`]): a program is writing it. Nothing was written. The
    /// values are those read.
    Moved {
        mtime_ms: i64,
        size: u64,
    },
    /// The note may not be rewritten: nothing was written.
    Unwritable(Unwritable),
}

/// The one "read a note again and rewrite it" that every background rewrite uses (the stamper's,
/// a turn end's, the migration's), so none can differ in what it guards. Under the note-write lock
/// it reads the note at `abs` (the confined path of `rel`; never through a link, not conflicted,
/// writable, UTF-8: [`rewritable`]), asks `decide` for the new text from what it read (its text,
/// modified time, size), records the exemption first when `exempt` (a mechanical write), checks
/// the file is still the one it read ([`Seen`]; the recording can take seconds), and writes without following a link. Another process's rename cannot be compared
/// atomically: the window is that last check and the rename.
pub(crate) fn rewrite_checked<S>(
    root: &Path,
    rel: &str,
    abs: &Path,
    exempt: bool,
    decide: impl FnOnce(&str, i64, u64) -> Result<String, S>,
) -> Result<Rewrote<S>, VaultOpError> {
    let _held = hold_note_writes(root);
    // `abs` is the confined path, which follows a link: the note itself must not be one, or the
    // text decided for this note would be written into the note the link points at
    if std::fs::symlink_metadata(root.join(rel)).is_ok_and(|m| m.file_type().is_symlink()) {
        return Ok(Rewrote::Unwritable(Unwritable::Symlink));
    }
    let (text, seen) = match rewritable_why(root, rel, abs, false) {
        Err(why) => return Ok(Rewrote::Unwritable(why)),
        Ok(OnDisk::Absent) => return Ok(Rewrote::Unwritable(Unwritable::Gone)),
        Ok(OnDisk::Text { text, seen }) => (text, seen),
    };
    let Seen { mtime_ms, size, .. } = seen;
    #[cfg(test)]
    AFTER_STAMPER_READ.with(|h| h.borrow_mut().as_mut().map(|f| f()));
    let out = match decide(&text, mtime_ms, size) {
        Ok(out) => out,
        Err(why) => return Ok(Rewrote::Skipped(why)),
    };
    if exempt {
        exempt_note(root, rel, &out);
    }
    // another program saved since the read: its text is not the one worked from, wait for its own
    // event
    if !seen.holds(abs) {
        if exempt {
            forget_exemption(root, rel, &out);
        }
        return Ok(Rewrote::Moved { mtime_ms, size });
    }
    // never through a link planted since the check, and checked again right before the rename
    // (after the temporary file is written, which is the long part)
    match write_bytes_if_unchanged(abs, out.as_bytes(), &seen) {
        Ok(true) => Ok(Rewrote::Wrote),
        Ok(false) => {
            if exempt {
                forget_exemption(root, rel, &out);
            }
            Ok(Rewrote::Moved { mtime_ms, size })
        }
        Err(e) => {
            if exempt {
                forget_exemption(root, rel, &out);
            }
            Err(e)
        }
    }
}

/// What [`rewritable`] found.
enum OnDisk {
    Absent,
    Text { text: String, seen: Seen },
}

/// What [`note_stamp::stamp`] makes of `text` over the file at `abs`, `None` when the note is not
/// stamped ([`rewritable`] says no, or the stamp leaves the text as it is). The caller holds the
/// write lock ([`hold_note_writes`]).
fn stamped_text(root: &Path, rel: &str, abs: &Path, text: &str, s: &Stamping) -> Option<String> {
    let old = match rewritable(root, rel, abs, true)? {
        OnDisk::Absent => None,
        OnDisk::Text { text, .. } => Some(text),
    };
    let out = note_stamp::stamp(old.as_deref(), text, s.now_ms, s.zone);
    (out != text).then_some(out)
}

/// What [`stamp_outside_edit`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutsideStamp {
    /// `updated_at` was written.
    Stamped,
    /// Nothing was written: the note is no longer what the stamper observed, or must not be
    /// stamped (not stampable, conflicted, read-only, a front matter that cannot be patched).
    Dropped,
    /// The file's modified time or size is not what was observed: a program is still writing it.
    /// Nothing was written; the stamper waits a new quiet period with the file as it is now.
    Moving { mtime_ms: i64, size: u64 },
}

/// Stamps an edit another program made to the note `candidate.rel` of the vault `root`
/// ([`note_stamp::stamper`]): `updated_at` becomes the file's modified time (never later than
/// `now_ms`), and nothing else in the note changes by a byte. Under the same lock as every stamped
/// write, the note is read again and nothing is written unless it still hashes and reads as the
/// stamper observed it, so a note edited since (by anyone, the app's save included) is left alone
/// and its own event brings a new candidate.
pub fn stamp_outside_edit(
    root: &Path,
    candidate: &note_stamp::stamper::Candidate,
    now_ms: i64,
    zone: Option<crate::local_time::Zone>,
) -> OutsideStamp {
    let rel = candidate.rel.as_str();
    if !note_stamp::stampable_in_background(rel) || !note_stamp::keeps(root) {
        return OutsideStamp::Dropped;
    }
    let Ok(at) = confine(root, rel) else {
        return OutsideStamp::Dropped;
    };
    let decide = |text: &str, mtime_ms: i64, size: u64| {
        let facts = note_stamp::facts(rel, text, zone);
        if facts.stamp_hash != Some(candidate.stamp_hash)
            || facts.updated_at != candidate.updated_at
        {
            return Err(OutsideStamp::Dropped);
        }
        // a program that is still writing moves the file under the stamper: it waits a new quiet
        // period rather than being raced
        if mtime_ms != candidate.mtime_ms || size != candidate.size {
            return Err(OutsideStamp::Moving { mtime_ms, size });
        }
        note_stamp::stamp_in_place(text, mtime_ms.min(now_ms), now_ms, zone)
            .filter(|out| out != text)
            .ok_or(OutsideStamp::Dropped)
    };
    match rewrite_checked(root, rel, &at.abs, false, decide) {
        Ok(Rewrote::Wrote) => OutsideStamp::Stamped,
        Ok(Rewrote::Skipped(outcome)) => outcome,
        Ok(Rewrote::Moved { mtime_ms, size }) => OutsideStamp::Moving { mtime_ms, size },
        Ok(Rewrote::Unwritable(_)) => OutsideStamp::Dropped,
        Err(e) => {
            log::warn!("note timestamps: could not stamp a note: {e}");
            OutsideStamp::Dropped
        }
    }
}

/// An agent turn's end: stamps the note at `rel` (`abs`) the turn changed, as an
/// [`Origin::Edit`] over the text the turn found (`pre`, `None` when the turn created it), before
/// the turn's end images are read. `true` when it wrote. Nothing for a note that is not stampable
/// in the background (not eligible, an agent memory file), in a vault that does not keep the keys,
/// conflicted, read-only or deleted.
pub fn stamp_turn_note(root: &Path, rel: &str, pre: &TurnPre, end: Option<&str>) -> bool {
    if !note_stamp::stampable_in_background(rel) {
        return false;
    }
    let Some(s) = stamping_for(root, rel) else {
        return false;
    };
    // the path is confined again here: a parent replaced by a link since the turn captured the
    // file must not redirect the write out of the vault
    let Ok(at) = confine(root, rel) else {
        return false;
    };
    let decide = |text: &str, _: i64, _: u64| {
        // the end image the turn's ledger holds is the text it can vouch for: a note saved by
        // someone else since is not the turn's, and is left as it is
        if end.is_some_and(|e| e != text) {
            return Err(());
        }
        // a rewrite Writer itself made (a link rewrite of `writer move` run by the turn's shell,
        // and already consumed by the index) is no edit of the turn: the recorded product is
        // skipped
        if crate::index::exempt::covers(root, rel, text) {
            return Err(());
        }
        // a file the turn made that says when it was created is not made now (one moved here, or a
        // copy): that is set once
        let dated = || note_stamp::facts(rel, text, s.zone).created_at.is_some();
        let pre = match pre {
            TurnPre::Text(None) if dated() => &TurnPre::Changed,
            pre => pre,
        };
        let out = match pre {
            TurnPre::Text(old) => note_stamp::stamp(old.as_deref(), text, s.now_ms, s.zone),
            // no earlier text to keep `created_at` from: only `updated_at` moves, as for any
            // outside edit
            TurnPre::Changed => note_stamp::stamp_in_place(text, s.now_ms, s.now_ms, s.zone)
                .unwrap_or_else(|| text.to_string()),
        };
        if out == text {
            Err(())
        } else {
            Ok(out)
        }
    };
    matches!(
        rewrite_checked(root, rel, &at.abs, false, decide),
        Ok(Rewrote::Wrote)
    )
}

/// What an agent turn knows of a note it changed ([`stamp_turn_note`]).
pub enum TurnPre {
    /// The text the turn found; `None` when the turn created the note.
    Text(Option<String>),
    /// Only that the turn changed it (a shell command that left no earlier text).
    Changed,
}

/// Writer keeps `name` in the note at `rel`, so it cannot be set or removed by hand (the refusal
/// of `property:set`, `property:remove` and the Bases cells): the two keys of an eligible note in
/// a vault that keeps them (`stamping`), whatever they hold now. A hand edit would be discarded
/// by the stamp (a write that only sets them changes nothing), so it is refused rather than
/// reported as done. The properties panel shows a row as read-only only when its value is a date
/// (`lib/note-timestamps.ts`): an empty or garbled one looks editable and the refusal says why it
/// is not.
fn refuse_owned(
    rel: Option<&str>,
    target: &str,
    stamping: Option<&Stamping>,
) -> Result<(), VaultOpError> {
    if rel.is_some_and(note_stamp::eligible)
        && stamping.is_some()
        && note_stamp::is_stamp_key(target)
    {
        return Err(VaultOpError::Refused(format!(
            "Writer keeps {target}: it is set when the note changes and cannot be edited"
        )));
    }
    Ok(())
}

/// Read, patch and atomically rewrite the note at `abs` (under the vault `root`) through
/// [`write_note`] ([`Origin::Edit`]). Returns `false` (and writes nothing) when the patch leaves
/// the text unchanged.
pub fn edit_note<E: Into<VaultOpError>>(
    root: &Path,
    abs: &Path,
    f: impl FnOnce(&str) -> Result<String, E>,
) -> Result<bool, VaultOpError> {
    edit_note_with(root, abs, Origin::Edit, f, stamping_at(root, abs).as_ref())
}

/// [`edit_note`] for a rewrite that is not an update of the note ([`Origin::Mechanical`]: a link
/// kept in step with a rename).
pub fn rewrite_note<E: Into<VaultOpError>>(
    root: &Path,
    abs: &Path,
    f: impl FnOnce(&str) -> Result<String, E>,
) -> Result<bool, VaultOpError> {
    edit_note_with(root, abs, Origin::Mechanical, f, None)
}

/// [`edit_note`] with the origin, the clock and zone given.
pub fn edit_note_with<E: Into<VaultOpError>>(
    root: &Path,
    abs: &Path,
    origin: Origin,
    f: impl FnOnce(&str) -> Result<String, E>,
    stamping: Option<&Stamping>,
) -> Result<bool, VaultOpError> {
    let old = read_text(abs)?;
    let new = f(&old).map_err(|e| -> VaultOpError { e.into() })?;
    if new == old {
        return Ok(false);
    }
    write_note_at_with(root, abs, &new, origin, stamping)?;
    Ok(true)
}

pub fn set_property_file(
    root: &Path,
    abs: &Path,
    name: &str,
    value: &Json,
    hint: Option<ValueType>,
) -> Result<bool, VaultOpError> {
    set_property_file_with(
        root,
        abs,
        name,
        value,
        hint,
        stamping_at(root, abs).as_ref(),
    )
}

/// [`set_property_file`] with the clock and zone given. Refuses the two keys Writer keeps.
pub fn set_property_file_with(
    root: &Path,
    abs: &Path,
    name: &str,
    value: &Json,
    hint: Option<ValueType>,
    stamping: Option<&Stamping>,
) -> Result<bool, VaultOpError> {
    let rel = crate::vault_events::rel_of(root, abs);
    edit_note_with(
        root,
        abs,
        Origin::Edit,
        |t| {
            let target = patch::target_root(t, name);
            refuse_owned(rel.as_deref(), &target, stamping)?;
            Ok::<_, VaultOpError>(patch::set_property(t, name, value, hint)?)
        },
        stamping,
    )
}

pub fn remove_property_file(root: &Path, abs: &Path, name: &str) -> Result<bool, VaultOpError> {
    remove_property_file_with(root, abs, name, stamping_at(root, abs).as_ref())
}

/// [`remove_property_file`] with the clock and zone given. Refuses the two keys Writer keeps.
pub fn remove_property_file_with(
    root: &Path,
    abs: &Path,
    name: &str,
    stamping: Option<&Stamping>,
) -> Result<bool, VaultOpError> {
    let rel = crate::vault_events::rel_of(root, abs);
    edit_note_with(
        root,
        abs,
        Origin::Edit,
        |t| {
            let target = patch::target_root(t, name);
            refuse_owned(rel.as_deref(), &target, stamping)?;
            Ok::<_, VaultOpError>(patch::remove_property(t, name)?)
        },
        stamping,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    fn root() -> (TempDir, PathBuf) {
        let d = TempDir::new().unwrap();
        let r = d.path().canonicalize().unwrap();
        keep_off_for_test(&r);
        std::fs::create_dir_all(r.join("a/b")).unwrap();
        std::fs::create_dir_all(r.join(".obsidian")).unwrap();
        std::fs::write(r.join("a/n.md"), "---\nk: 1\n---\nx\n").unwrap();
        std::fs::write(r.join("a/pic.png"), "x").unwrap();
        (d, r)
    }

    #[test]
    fn the_names_after_a_taken_one_count_from_one_or_from_two() {
        let tried = |numbering: Numbering| {
            let mut names = Vec::new();
            let made = first_free("Untitled", numbering, |name| {
                names.push(name.to_string());
                Ok::<_, ()>((names.len() == 4).then(|| name.to_string()))
            });
            assert_eq!(made.as_ref(), Ok(&names[3]));
            names
        };
        assert_eq!(
            tried(Numbering::FromOne),
            ["Untitled", "Untitled 1", "Untitled 2", "Untitled 3"]
        );
        assert_eq!(
            tried(Numbering::FromTwo),
            ["Untitled", "Untitled 2", "Untitled 3", "Untitled 4"]
        );
        let failed = first_free("Untitled", Numbering::FromTwo, |_| {
            Err::<Option<()>, _>("disk")
        });
        assert_eq!(failed, Err("disk"), "a failure ends it");
    }

    #[test]
    fn a_new_file_takes_the_first_free_name_in_a_folder_that_is_there() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let new = |folder: &str| create_numbered(&root, folder, "Sketch", ".pic", b"new");
        let read = |rel: &str| std::fs::read_to_string(root.join(rel)).unwrap();
        assert_eq!(new("").unwrap().rel, "Sketch.pic");
        std::fs::write(root.join("Sketch 2.pic"), "mine").unwrap();
        assert_eq!(new("").unwrap().rel, "Sketch 3.pic");
        std::fs::create_dir(root.join("Notes")).unwrap();
        assert_eq!(new("Notes/").unwrap().rel, "Notes/Sketch.pic");
        // one that appears between the look and the write is kept, and the next name is taken
        let made = crate::cli::testkit::while_another_program_saves(
            root.join("Notes/Sketch 2.pic"),
            "theirs",
            || new("Notes").unwrap(),
        );
        assert_eq!(made.rel, "Notes/Sketch 3.pic");
        let kept = ["Sketch 2.pic", "Notes/Sketch 2.pic", "Notes/Sketch 3.pic"].map(read);
        assert_eq!(kept, ["mine", "theirs", "new"]);
        #[cfg(unix)]
        {
            // a link that leads out of the vault holds its name
            let outside = tempfile::tempdir().unwrap();
            let theirs = outside.path().join("theirs");
            std::fs::write(&theirs, "theirs").unwrap();
            std::os::unix::fs::symlink(&theirs, root.join("Sketch 4.pic")).unwrap();
            assert_eq!(new("").unwrap().rel, "Sketch 5.pic");
            assert_eq!(std::fs::read(theirs).unwrap(), b"theirs");
        }
        for gone in ["Nowhere", "../out", ".obsidian"] {
            assert!(new(gone).is_err(), "{gone}");
        }
        assert!(!root.join("Nowhere").exists());
    }

    #[test]
    fn a_settings_file_is_read_and_written_whole_under_its_cap() {
        let (_d, r) = root();
        std::fs::remove_dir_all(r.join(".writer")).unwrap();
        assert_eq!(read_settings(&r, ".writer/x.json", 4).unwrap(), None);
        assert!(!r.join(".writer").exists(), "a read makes nothing");
        write_settings(&r, ".writer/x.json", b"1234").unwrap();
        assert_eq!(
            read_settings(&r, ".writer/x.json", 4).unwrap().as_deref(),
            Some("1234")
        );
        let over = read_settings(&r, ".writer/x.json", 3);
        assert!(matches!(over, Err(VaultOpError::Invalid(_))), "{over:?}");
        std::fs::create_dir(r.join(".writer/dir")).unwrap();
        assert!(read_settings(&r, ".writer/dir", 4).is_err());
        #[cfg(unix)]
        {
            let link = r.join(".writer/away.json");
            std::os::unix::fs::symlink(r.join("not mounted"), link).unwrap();
            let away = read_settings(&r, ".writer/away.json", 4);
            assert!(matches!(away, Err(VaultOpError::Invalid(_))), "{away:?}");
        }
    }

    /// The bits go to the file that was opened, never to what a link put at its name leads to.
    #[cfg(unix)]
    #[test]
    fn the_executable_bits_are_set_through_no_link() {
        use std::os::unix::fs::PermissionsExt;
        let (_d, r) = root();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let outside = tempfile::tempdir().unwrap();
        let theirs = outside.path().join("secrets");
        std::fs::write(&theirs, "x").unwrap();
        std::fs::write(r.join("run.sh"), "x").unwrap();
        for p in [&theirs, &r.join("run.sh")] {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        set_executable(&r.join("run.sh"), true).unwrap();
        assert_eq!(mode(&r.join("run.sh")), 0o755);
        set_executable(&r.join("run.sh"), false).unwrap();
        assert_eq!(mode(&r.join("run.sh")), 0o644);
        std::os::unix::fs::symlink(&theirs, r.join("planted")).unwrap();
        std::os::unix::fs::symlink(outside.path(), r.join("dir")).unwrap();
        for at in ["planted", "dir/secrets"] {
            assert!(set_executable(&r.join(at), true).is_err(), "{at}");
        }
        assert_eq!(mode(&theirs), 0o644);
    }

    #[test]
    fn create_bytes_makes_the_folder_and_never_replaces_anything() {
        let dir = tempfile::TempDir::new().unwrap();
        let abs = dir.path().join("a/b/new.txt");
        assert!(create_bytes(&abs, b"one").unwrap());
        assert!(!create_bytes(&abs, b"two").unwrap());
        assert_eq!(std::fs::read(&abs).unwrap(), b"one");
        assert!(!create_bytes(&dir.path().join("a/b"), b"x").unwrap());
        #[cfg(unix)]
        {
            let link = dir.path().join("a/b/link");
            std::os::unix::fs::symlink(dir.path().join("gone"), &link).unwrap();
            assert!(!create_bytes(&link, b"x").unwrap(), "a dangling link");
            assert!(!dir.path().join("gone").exists());
            std::fs::remove_file(link).unwrap();
        }
        assert_eq!(std::fs::read_dir(abs.parent().unwrap()).unwrap().count(), 1);
        // a name that is taken is told without a temporary file
        crate::commands::fs::before_rename_hook(Some(Box::new(|_| panic!("wrote a file"))));
        let taken = create_bytes(&abs, b"two");
        crate::commands::fs::before_rename_hook(None);
        assert!(!taken.unwrap());
    }

    #[test]
    fn without_hard_links_a_file_is_still_created_and_never_replaced() {
        use crate::cli::testkit::while_another_program_saves;
        NO_HARD_LINKS.set(true);
        let dir = tempfile::TempDir::new().unwrap();
        let (abs, raced) = (dir.path().join("a/new.txt"), dir.path().join("a/raced.txt"));
        let made = create_bytes(&abs, b"one");
        let late =
            while_another_program_saves(raced.clone(), "theirs", || create_bytes(&raced, b"two"));
        NO_HARD_LINKS.set(false);
        assert!(made.unwrap() && !late.unwrap());
        assert_eq!(std::fs::read(&abs).unwrap(), b"one");
        assert_eq!(std::fs::read(&raced).unwrap(), b"theirs");
        let left = std::fs::read_dir(abs.parent().unwrap()).unwrap().count();
        assert_eq!(left, 2, "no temporary file");
    }

    /// Two saves land while a file is being removed: one before it is set aside, one after.
    #[test]
    fn a_removal_loses_no_save_with_or_without_hard_links() {
        use crate::commands::fs::before_rename_hook;
        for no_links in [false, true] {
            let dir = tempfile::TempDir::new().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let abs = root.join("Plan.md");
            std::fs::write(&abs, "clone").unwrap();
            let seen = Seen::of(&abs).unwrap();
            let (save, at) = (root.join("save"), abs.clone());
            before_rename_hook(Some(Box::new(move |path| {
                let text = if path == at { "first" } else { "later" };
                std::fs::write(&save, text).unwrap();
                std::fs::rename(&save, &at).unwrap();
            })));
            NO_HARD_LINKS.set(no_links);
            let removed = remove_file_if_unchanged(&abs, &seen);
            NO_HARD_LINKS.set(false);
            before_rename_hook(None);
            assert!(!removed.unwrap(), "{no_links}");
            assert_eq!(std::fs::read(&abs).unwrap(), b"later", "{no_links}");
            let other = root.join("Plan 2.md");
            assert_eq!(std::fs::read(other).unwrap(), b"first", "{no_links}");
            let left = std::fs::read_dir(&root).unwrap().count();
            assert_eq!(left, 2, "nothing set aside is left");
        }
    }

    #[test]
    fn a_file_written_or_removed_since_it_was_seen_is_not_replaced() {
        let dir = tempfile::TempDir::new().unwrap();
        let abs = dir.path().join("f.txt");
        std::fs::write(&abs, "one").unwrap();
        let seen = Seen::of(&abs).unwrap();
        assert!(write_bytes_if_unchanged(&abs, b"two!", &seen).unwrap());
        assert!(!write_bytes_if_unchanged(&abs, b"three", &seen).unwrap());
        assert_eq!(std::fs::read(&abs).unwrap(), b"two!");
        let seen = Seen::of(&abs).unwrap();
        std::fs::remove_file(&abs).unwrap();
        assert!(!write_bytes_if_unchanged(&abs, b"three", &seen).unwrap());
        assert!(!abs.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_file_replaced_by_rename_with_the_same_size_and_time_is_not_replaced() {
        let dir = tempfile::TempDir::new().unwrap();
        let (abs, other) = (dir.path().join("f.txt"), dir.path().join("other"));
        std::fs::write(&abs, "one").unwrap();
        let seen = Seen::of(&abs).unwrap();
        let at = std::fs::metadata(&abs).unwrap().modified().unwrap();
        // made while the first one is there, so it cannot be given its inode
        std::fs::write(&other, "two").unwrap();
        let file = std::fs::File::options().write(true).open(&other).unwrap();
        file.set_modified(at).unwrap();
        std::fs::rename(&other, &abs).unwrap();
        assert!(!write_bytes_if_unchanged(&abs, b"three", &seen).unwrap());
        assert_eq!(std::fs::read(&abs).unwrap(), b"two");
    }

    #[cfg(unix)]
    #[test]
    fn lexical_rel_strips_an_absolute_alias_ancestor_and_refuses_dot_dot() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let root = base.join("real/vault");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("Home.md"), "x").unwrap();
        let alias = base.join("alias");
        std::os::unix::fs::symlink(&root, &alias).unwrap();
        // absolute path spelled through the alias resolves to the same vault-relative path
        assert_eq!(
            lexical_rel(&root, alias.join("Home.md").to_str().unwrap()).unwrap(),
            "Home.md"
        );
        // `..` in the alias spelling is refused, never resolved
        let traversal = format!("{}/../vault/Home.md", alias.display());
        assert!(lexical_rel(&root, &traversal).is_err());
        // outside the vault is still refused
        assert!(lexical_rel(&root, base.join("elsewhere.md").to_str().unwrap()).is_err());
    }

    #[test]
    fn accepts_relative_and_absolute_inside() {
        let (_d, r) = root();
        let c = confine(&r, "a/n.md").unwrap();
        assert_eq!(c.rel, "a/n.md");
        assert_eq!(c.abs, r.join("a/n.md"));
        let c = confine(&r, r.join("a/n.md").to_str().unwrap()).unwrap();
        assert_eq!(c.rel, "a/n.md");
        // a file that does not exist yet, in a folder that does not either
        let c = confine(&r, "new/dir/x.md").unwrap();
        assert_eq!(c.rel, "new/dir/x.md");
    }

    #[test]
    fn rejects_escapes_and_protected_dirs() {
        let (d, r) = root();
        for bad in [
            "../x.md",
            "a/../../x.md",
            "",
            "   ",
            ".obsidian/app.json",
            "a/../.obsidian/x.md",
            ".git/config",
            "/etc/passwd",
        ] {
            assert!(confine(&r, bad).is_err(), "{bad:?} must be rejected");
        }
        let outside = TempDir::new().unwrap();
        let abs_out = outside.path().join("o.md");
        assert!(confine(&r, abs_out.to_str().unwrap()).is_err());
        assert!(confine(&r, r.to_str().unwrap()).is_err());
        drop(d);
    }

    /// A `..` refusal must say the rule (paths are vault-root-relative), not just "inside the
    /// vault": the agent that wrote it was working from its project folder and reads the error.
    #[test]
    fn a_dot_dot_refusal_says_paths_are_vault_root_relative() {
        let (_d, r) = root();
        for bad in ["../x.md", "a/../../x.md"] {
            let err = confine(&r, bad).unwrap_err().to_string();
            assert!(err.contains(".."), "{bad:?}: {err}");
            assert!(err.contains("vault root"), "{bad:?}: {err}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_escapes() {
        let (_d, r) = root();
        let outside = TempDir::new().unwrap();
        std::fs::write(outside.path().join("secret.md"), "s").unwrap();
        std::os::unix::fs::symlink(outside.path(), r.join("a/link")).unwrap();
        assert!(confine(&r, "a/link/secret.md").is_err());
        assert!(confine(&r, "a/link/new.md").is_err());
        std::os::unix::fs::symlink(outside.path().join("secret.md"), r.join("a/s.md")).unwrap();
        assert!(confine(&r, "a/s.md").is_err());
        // a symlink that stays inside is fine and resolves to its target
        std::os::unix::fs::symlink(r.join("a/n.md"), r.join("a/alias.md")).unwrap();
        assert_eq!(confine(&r, "a/alias.md").unwrap().rel, "a/n.md");
    }

    #[test]
    fn every_spelling_of_dot_git_is_dot_git() {
        for name in [
            ".git",
            ".GIT",
            ".Git",
            ".git.",
            ".git ",
            ".g\u{200c}it",
            "GIT~1",
            ".git\u{feff}",
        ] {
            assert!(names_dot_git(name), "{name:?}");
        }
        for name in [".github", ".gitignore", "git", ".gitx"] {
            assert!(!names_dot_git(name), "{name:?}");
        }
    }

    #[test]
    fn every_spelling_of_obsidian_is_protected_in_a_path_and_in_confine() {
        for rel in [
            ".obsidian/x.json",
            ".OBSIDIAN/x.json",
            ".obsidian\u{200C}/x.json",
            ".obsidian./x",
            ".obsidian /x",
            "a/.Obsidian/x",
            "a/.git/x",
        ] {
            assert!(is_protected_rel(rel), "{rel:?}");
        }
        for rel in [".obsidianx/x", "obsidian/x", "a/.obsidian-old/x"] {
            assert!(!is_protected_rel(rel), "{rel:?}");
        }
        let (_d, r) = root();
        for bad in [".obsidian\u{200C}/x.json", ".obsidian./x"] {
            assert!(confine(&r, bad).is_err(), "{bad:?}");
        }
    }

    /// Claude's settings are kept from an unattended chat alone: the confinement of Writer's tools
    /// takes them on the desktop and refuses them on a server.
    #[test]
    fn an_unattended_chat_does_not_write_claudes_settings() {
        for rel in [
            ".claude/settings.json",
            "P/q/.claude/settings.local.json",
            ".Claude/Settings.Local.json",
            ".claude./settings.json ",
            ".claude/./settings.json",
            ".claude//settings.json",
            ".claude/skills/../settings.local.json",
            "x/../.claude/settings.json",
            // as written too: what a shell line names beside it does not hide it
            ".claude/settings.json/../x",
            ".obsidian/app.json",
            "a/.git/x",
        ] {
            assert!(is_unattended_protected(rel), "{rel:?}");
        }
        let notes = [
            ".claude/skills/tidy/SKILL.md",
            ".claude",
            "settings.json",
            "claude/settings.json",
            ".claude/old/settings.json",
            ".claude/../settings.json",
            ".claude/settings.json.md",
        ];
        for rel in notes {
            assert!(!is_unattended_protected(rel), "{rel:?}");
        }
        let (_d, r) = root();
        for file in CLAUDE_SETTINGS {
            assert!(!is_protected_rel(file));
            assert!(confine(&r, file).is_ok());
        }
        let _host = crate::features::HostGuard::host();
        for file in CLAUDE_SETTINGS {
            let nested = format!("P/{file}");
            let whole = r.join(file);
            for typed in [file, &nested, whole.to_str().unwrap()] {
                assert!(confine(&r, typed).is_err(), "{typed}");
            }
        }
        assert!(confine(&r, ".claude/skills/tidy/SKILL.md").is_ok());
        #[cfg(unix)]
        {
            std::fs::create_dir_all(r.join("agents")).unwrap();
            std::fs::create_dir_all(r.join("P/.claude")).unwrap();
            std::os::unix::fs::symlink("agents", r.join(".claude")).unwrap();
            std::os::unix::fs::symlink("P/.claude", r.join("plain")).unwrap();
            // by its own words, and where a link leads
            assert!(confine(&r, ".claude/settings.json").is_err());
            assert!(confine(&r, "plain/settings.json").is_err());
            assert!(confine(&r, "agents/settings.json").is_ok());
        }
    }

    #[test]
    fn confine_with_refuses_git_device_local_prefixes_and_links_but_allows_obsidian() {
        let (_d, r) = root();
        let local = [".writer/git"];
        for bad in [
            ".GIT/hooks/pre-push",
            "a/.Git/config",
            ".writer/git/plugin-scan.json",
            ".Writer/GIT/conflicts.json",
            "../x.md",
            "/etc/passwd",
            r.join("a/n.md").to_str().unwrap(),
        ] {
            assert!(confine_with(&r, bad, &local).is_err(), "{bad:?}");
            assert!(!rel_allowed(bad, &local), "{bad:?}");
        }
        assert_eq!(
            confine_with(&r, ".obsidian/plugins/p/data.json", &local)
                .unwrap()
                .rel,
            ".obsidian/plugins/p/data.json"
        );
        assert!(rel_allowed(".writer/icons.json", &local));
        assert!(confine_with(&r, ".writer/icons.json", &local).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn confine_with_never_writes_through_a_link() {
        let (_d, r) = root();
        let outside = TempDir::new().unwrap();
        std::os::unix::fs::symlink(outside.path(), r.join("Shared")).unwrap();
        std::os::unix::fs::symlink(r.join("a"), r.join("inside")).unwrap();
        std::os::unix::fs::symlink(r.join(".git"), r.join("g")).unwrap();
        for bad in ["Shared/a.md", "inside/n.md", "g/hooks/x"] {
            assert!(confine_with(&r, bad, &[]).is_err(), "{bad:?}");
        }
        // the lexical check alone cannot see links; the disk check does
        assert!(rel_allowed("Shared/a.md", &[]));
        // nested: the prefixes match below any folder too, any case
        let agents = [".agents/skills", ".claude"];
        assert!(rel_allowed("P/.agents/skills/x/SKILL.md", &agents));
        assert!(!rel_allowed_nested("P/.agents/skills/x/SKILL.md", &agents));
        assert!(!rel_allowed_nested("a/b/.Claude/skills/y", &agents));
        assert!(!rel_allowed_nested(".agents/skills", &agents));
        assert!(rel_allowed_nested("P/.agents/notes.md", &agents));
        assert!(rel_allowed_nested("P/skills/.agents", &agents));
        assert!(confine_with_nested(&r, "P/.agents/skills/x/a.md", &agents).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_write_replaces_a_leaf_link_and_never_writes_through_it() {
        let (_d, r) = root();
        let outside = TempDir::new().unwrap();
        let target = outside.path().join("target.md");
        std::fs::write(&target, "old").unwrap();
        let link = r.join("a/leaf.md");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        write_bytes(&link, b"replaced").unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "old");
        assert_eq!(std::fs::read_to_string(&link).unwrap(), "replaced");
        assert!(!std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[test]
    fn write_bytes_creating_makes_the_folders() {
        let (_d, r) = root();
        let abs = r.join("new/nested/x.md");
        assert!(!r.join("new").exists());
        write_bytes_creating(&abs, b"x").unwrap();
        assert!(r.join("new/nested").is_dir());
        assert_eq!(std::fs::read_to_string(&abs).unwrap(), "x");
    }

    /// A link the user made inside the vault still works for what does not confine its path; one
    /// that leads out does not.
    #[cfg(unix)]
    #[test]
    fn a_link_inside_the_vault_is_settled_before_the_strict_read_and_write() {
        use std::os::unix::fs::symlink;
        let (_d, r) = root();
        std::fs::create_dir_all(r.join("store")).unwrap();
        std::fs::write(r.join("store/project.md"), "text").unwrap();
        std::fs::create_dir_all(r.join(".writer")).unwrap();
        symlink(r.join("store"), r.join(".writer/git")).unwrap();
        symlink(r.join("store/project.md"), r.join("project.md")).unwrap();
        assert_eq!(read_text_in(&r, &r.join("project.md")).unwrap(), "text");
        crate::git::write_local(&r, "state.json", "{}").unwrap();
        assert!(r.join("store/state.json").is_file());

        let outside = TempDir::new().unwrap();
        std::fs::write(outside.path().join("x"), "private").unwrap();
        symlink(outside.path().join("x"), r.join("out.md")).unwrap();
        assert!(read_text_in(&r, &r.join("out.md")).is_err());
    }

    /// P5-N3: between the check of a path and its use the agent can swap the file, or a folder
    /// above it, for a link into what only Writer may read. No read and no write follows it.
    #[cfg(unix)]
    #[test]
    fn a_link_swapped_in_after_confine_is_not_followed() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let private = dir.path().join("writer");
        std::fs::create_dir_all(dir.path().join("vault/sub")).unwrap();
        std::fs::create_dir_all(&private).unwrap();
        let root = dir.path().join("vault").canonicalize().unwrap();
        let secrets = private.join("secrets.json");
        std::fs::write(&secrets, "host secret").unwrap();

        std::fs::write(root.join("x.md"), "note").unwrap();
        let leaf = confine(&root, "x.md").unwrap();
        std::fs::remove_file(root.join("x.md")).unwrap();
        symlink(&secrets, root.join("x.md")).unwrap();
        assert!(read_text(&leaf.abs).is_err());
        assert!(!create_bytes(&leaf.abs, b"planted").unwrap());
        assert!(write_note(&root, &leaf.rel, "planted", Origin::Edit).is_err());
        assert!(write_note(&root, &leaf.rel, "planted", Origin::Mechanical).is_err());

        std::fs::write(root.join("sub/secrets.json"), "note").unwrap();
        let below = confine(&root, "sub/secrets.json").unwrap();
        let fresh = confine(&root, "sub/deep/new.json").unwrap();
        std::fs::rename(root.join("sub"), root.join("old")).unwrap();
        symlink(&private, root.join("sub")).unwrap();
        assert!(read_text(&below.abs).is_err());
        assert!(write_bytes(&below.abs, b"planted").is_err());
        assert!(write_bytes_creating(&fresh.abs, b"planted").is_err());
        assert!(create_bytes(&fresh.abs, b"planted").is_err());
        assert!(create_copy_in_place(&root.join("copy"), &below.abs).is_err());
        assert!(write_note(&root, &below.rel, "planted", Origin::Edit).is_err());

        assert_eq!(std::fs::read_to_string(&secrets).unwrap(), "host secret");
        assert_eq!(std::fs::read_dir(&private).unwrap().count(), 1);
    }

    /// The swap in the middle of a write, after its folder was opened: the file is committed in
    /// that folder, and nothing appears behind the link.
    #[cfg(unix)]
    #[test]
    fn a_folder_swapped_during_a_write_does_not_move_the_write() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let (sub, private) = (base.join("sub"), base.join("writer"));
        std::fs::create_dir(&private).unwrap();
        for create in [false, true] {
            std::fs::create_dir(&sub).unwrap();
            let (from, to, old) = (sub.clone(), private.clone(), base.join("old"));
            crate::commands::fs::before_rename_hook(Some(Box::new(move |_| {
                std::fs::rename(&from, &old).unwrap();
                std::os::unix::fs::symlink(&to, &from).unwrap();
            })));
            let written = if create {
                create_bytes(&sub.join("f"), b"x").map(|_| ())
            } else {
                write_bytes(&sub.join("f"), b"x")
            };
            crate::commands::fs::before_rename_hook(None);
            written.unwrap();
            assert_eq!(std::fs::read_dir(&private).unwrap().count(), 0);
            assert_eq!(std::fs::read(base.join("old/f")).unwrap(), b"x");
            std::fs::remove_file(&sub).unwrap();
            std::fs::remove_dir_all(base.join("old")).unwrap();
        }
    }

    #[test]
    fn property_edits_need_markdown() {
        let (_d, r) = root();
        assert!(confine_markdown(&r, "a/n.md").is_ok());
        assert!(confine_markdown(&r, "a/pic.png").is_err());
        assert!(confine_markdown(&r, "a/x.base").is_err());
    }

    #[test]
    fn a_dotted_name_edits_a_key_inside_a_map_on_disk() {
        let (_d, r) = root();
        let abs = r.join("a/n.md");
        std::fs::write(&abs, "---\nk: 1\nmeta:\n  v: 1\n  w: x\n---\nbody\n").unwrap();
        assert!(set_property_file(&r, &abs, "meta.v", &json!(2), None).unwrap());
        assert_eq!(
            std::fs::read_to_string(&abs).unwrap(),
            "---\nk: 1\nmeta:\n  v: 2\n  w: x\n---\nbody\n"
        );
        assert!(remove_property_file(&r, &abs, "meta.w").unwrap());
        assert!(remove_property_file(&r, &abs, "meta.v").unwrap());
        assert_eq!(
            std::fs::read_to_string(&abs).unwrap(),
            "---\nk: 1\nmeta: {}\n---\nbody\n"
        );
        // a flow map is refused and the file is untouched
        std::fs::write(&abs, "---\nmeta: {v: 1}\n---\nbody\n").unwrap();
        assert!(set_property_file(&r, &abs, "meta.v", &json!(2), None).is_err());
        assert_eq!(
            std::fs::read_to_string(&abs).unwrap(),
            "---\nmeta: {v: 1}\n---\nbody\n"
        );
    }

    #[test]
    fn set_and_remove_round_trip_on_disk() {
        let (_d, r) = root();
        let abs = r.join("a/n.md");
        assert!(set_property_file(&r, &abs, "tags", &json!(["x", "y"]), None).unwrap());
        // `y` as a value is a YAML 1.1 boolean, so it is quoted (`patch::reserved_word`)
        assert_eq!(
            std::fs::read_to_string(&abs).unwrap(),
            "---\nk: 1\ntags:\n  - x\n  - \"y\"\n---\nx\n"
        );
        // no-op writes nothing
        assert!(!set_property_file(&r, &abs, "k", &json!(1), None).unwrap());
        assert!(remove_property_file(&r, &abs, "tags").unwrap());
        assert_eq!(
            std::fs::read_to_string(&abs).unwrap(),
            "---\nk: 1\n---\nx\n"
        );
        assert!(matches!(
            remove_property_file(&r, &abs, "nope"),
            Err(VaultOpError::Patch(PatchError::NotFound(_)))
        ));
        // unparsable frontmatter: file untouched
        std::fs::write(&abs, "---\nk: [oops\n---\nbody\n").unwrap();
        assert!(set_property_file(&r, &abs, "a", &json!(1), None).is_err());
        assert_eq!(
            std::fs::read_to_string(&abs).unwrap(),
            "---\nk: [oops\n---\nbody\n"
        );
    }

    // ---- the one note write -------------------------------------------------------------------

    const T: &Stamping = &Stamping::TEST;
    const NOW_TEXT: &str = "2026-12-18T12:00:00Z";
    const OLD: &str = "---\ntitle: A\ncreated_at: 2026-12-01T10:00:00Z\nupdated_at: 2026-12-10T09:00:00Z\n---\nBody\n";

    fn stamped(body: &str) -> String {
        format!(
            "---\ntitle: A\ncreated_at: 2026-12-01T10:00:00Z\nupdated_at: {NOW_TEXT}\n---\n{body}"
        )
    }

    fn put(r: &Path, rel: &str, text: &str) {
        let abs = r.join(rel);
        std::fs::create_dir_all(abs.parent().unwrap()).unwrap();
        std::fs::write(abs, text).unwrap();
    }

    fn get(r: &Path, rel: &str) -> String {
        std::fs::read_to_string(r.join(rel)).unwrap()
    }

    #[test]
    fn an_edit_is_stamped_and_the_answer_is_the_text_that_reached_the_disk() {
        let (_d, r) = root();
        put(&r, "a/s.md", OLD);
        let new = OLD.replace("Body", "More");
        let written = write_note_with(&r, "a/s.md", &new, Origin::Edit, Some(T)).unwrap();
        assert_eq!(written.as_deref(), Some(stamped("More\n").as_str()));
        assert_eq!(get(&r, "a/s.md"), stamped("More\n"));
        // a write that changes nothing but the keys changes nothing and says what is on disk
        let habit = stamped("More\n").replace(NOW_TEXT, "2030-01-01");
        let again = write_note_with(&r, "a/s.md", &habit, Origin::Edit, Some(T)).unwrap();
        assert_eq!(again.as_deref(), Some(stamped("More\n").as_str()));
        assert_eq!(get(&r, "a/s.md"), stamped("More\n"));
        // the text the editor holds after it took the values in is written as it is
        let same = stamped("More\n");
        assert_eq!(
            write_note_with(&r, "a/s.md", &same, Origin::Edit, Some(T)).unwrap(),
            None
        );
    }

    #[test]
    fn a_new_note_gets_both_keys() {
        let (_d, r) = root();
        let w = write_note_with(&r, "a/new.md", "# T\n", Origin::Edit, Some(T)).unwrap();
        let want = format!("---\ncreated_at: {NOW_TEXT}\nupdated_at: {NOW_TEXT}\n---\n# T\n");
        assert_eq!(w.as_deref(), Some(want.as_str()));
        assert_eq!(get(&r, "a/new.md"), want);
    }

    #[test]
    fn a_mechanical_write_is_written_as_given() {
        let (_d, r) = root();
        put(&r, "a/s.md", OLD);
        let new = OLD.replace("Body", "Rewritten link");
        let w = write_note_with(&r, "a/s.md", &new, Origin::Mechanical, Some(T)).unwrap();
        assert_eq!(w, None);
        assert_eq!(get(&r, "a/s.md"), new);
        // a note created that way carries no stamp either
        write_note_with(&r, "a/m.md", "# T\n", Origin::Mechanical, Some(T)).unwrap();
        assert_eq!(get(&r, "a/m.md"), "# T\n");
    }

    #[test]
    fn nothing_is_stamped_where_the_vault_does_not_keep_the_keys() {
        let (_d, r) = root();
        put(&r, "a/s.md", OLD);
        let new = OLD.replace("Body", "More");
        assert_eq!(
            write_note_with(&r, "a/s.md", &new, Origin::Edit, None).unwrap(),
            None
        );
        assert_eq!(get(&r, "a/s.md"), new);
        // the public write reads the vault's own switch: this fixture's vault says off, and on when it says so
        let new2 = new.replace("More", "Again");
        assert_eq!(write_note(&r, "a/s.md", &new2, Origin::Edit).unwrap(), None);
        assert_eq!(get(&r, "a/s.md"), new2);
        put(&r, ".writer/config", "workspace.note-timestamps = true\n");
        let new3 = new2.replace("Again", "On");
        let w = write_note(&r, "a/s.md", &new3, Origin::Edit)
            .unwrap()
            .unwrap();
        assert_ne!(w, new3);
        assert!(get(&r, "a/s.md").contains("updated_at: 20"));
        assert_ne!(get(&r, "a/s.md"), new3);
        // and a property edit follows the same switch
        put(&r, ".writer/config", "workspace.note-timestamps = false\n");
        let before = get(&r, "a/s.md");
        assert!(set_property_file(&r, &r.join("a/s.md"), "k", &json!(2), None).unwrap());
        assert_eq!(
            get(&r, "a/s.md"),
            before.replace("\n---\nOn", "\nk: 2\n---\nOn")
        );
    }

    #[test]
    fn a_note_that_is_not_eligible_is_written_as_given() {
        let (_d, r) = root();
        for rel in ["a/d.excalidraw.md", ".agents/skills/x/SKILL.md", "a/t.txt"] {
            put(&r, rel, "old\n");
            let w = write_note_with(&r, rel, "new\n", Origin::Edit, Some(T)).unwrap();
            assert_eq!(w, None, "{rel}");
            assert_eq!(get(&r, rel), "new\n");
        }
    }

    #[test]
    fn a_conflicted_note_is_not_stamped_until_its_conflict_is_settled() {
        // the Git feature answers which notes are conflicted (installed here as its `start` does)
        note_stamp::provide_conflicts(Some(crate::git::conflicts::is_conflicted));
        let (_d, r) = root();
        put(&r, "a/s.md", OLD);
        crate::git::conflicts::write(
            &r,
            &crate::git::conflicts::Book {
                files: vec![crate::git::conflicts::Record {
                    path: "a/s.md".into(),
                    hunks: 1,
                    properties: vec![],
                    base: None,
                    theirs_path: None,
                }],
                ..Default::default()
            },
        )
        .unwrap();
        let new = OLD.replace("Body", "More");
        assert_eq!(
            write_note_with(&r, "a/s.md", &new, Origin::Edit, Some(T)).unwrap(),
            None
        );
        assert_eq!(get(&r, "a/s.md"), new);
        crate::git::conflicts::clear(&r, "a/s.md").unwrap();
        assert!(write_note_with(
            &r,
            "a/s.md",
            &new.replace("More", "Settled"),
            Origin::Edit,
            Some(T)
        )
        .unwrap()
        .is_some());
    }

    #[cfg(unix)]
    #[test]
    fn a_read_only_note_is_written_as_given() {
        use std::os::unix::fs::PermissionsExt;
        let (_d, r) = root();
        put(&r, "a/s.md", OLD);
        std::fs::set_permissions(r.join("a/s.md"), std::fs::Permissions::from_mode(0o444)).unwrap();
        let new = OLD.replace("Body", "More");
        assert_eq!(
            write_note_with(&r, "a/s.md", &new, Origin::Edit, Some(T)).unwrap(),
            None
        );
        assert_eq!(get(&r, "a/s.md"), new);
    }

    #[test]
    fn a_note_whose_front_matter_cannot_be_patched_is_written_as_given() {
        let (_d, r) = root();
        put(&r, "a/s.md", OLD);
        let broken = "---\ntitle: [oops\n---\nMore\n";
        assert_eq!(
            write_note_with(&r, "a/s.md", broken, Origin::Edit, Some(T)).unwrap(),
            None
        );
        assert_eq!(get(&r, "a/s.md"), broken);
    }

    #[test]
    fn a_property_edit_stamps_the_note_once() {
        let (_d, r) = root();
        put(&r, "a/s.md", OLD);
        let abs = r.join("a/s.md");
        assert!(set_property_file_with(&r, &abs, "k", &json!(1), None, Some(T)).unwrap());
        assert_eq!(
            get(&r, "a/s.md"),
            format!("---\ntitle: A\ncreated_at: 2026-12-01T10:00:00Z\nupdated_at: {NOW_TEXT}\nk: 1\n---\nBody\n")
        );
        // a second edit moves it on by a second, never behind
        assert!(remove_property_file_with(&r, &abs, "k", Some(T)).unwrap());
        assert_eq!(
            get(&r, "a/s.md"),
            stamped("Body\n").replace(NOW_TEXT, "2026-12-18T12:00:01Z")
        );
        // an edit that changes nothing writes nothing
        assert!(!set_property_file_with(&r, &abs, "title", &json!("A"), None, Some(T)).unwrap());
    }

    #[test]
    fn a_rewrite_of_a_link_is_not_an_update() {
        let (_d, r) = root();
        put(&r, "a/s.md", OLD);
        assert!(edit_note_with(
            &r,
            &r.join("a/s.md"),
            Origin::Mechanical,
            |t| Ok::<_, PatchError>(t.replace("Body", "[[Renamed]]")),
            Some(T)
        )
        .unwrap());
        assert_eq!(get(&r, "a/s.md"), OLD.replace("Body", "[[Renamed]]"));
        assert!(rewrite_note(&r, &r.join("a/s.md"), |t| Ok::<_, PatchError>(
            t.replace("[[Renamed]]", "[[Again]]")
        ))
        .unwrap());
        assert_eq!(get(&r, "a/s.md"), OLD.replace("Body", "[[Again]]"));
    }

    #[test]
    fn the_two_keys_cannot_be_set_or_removed_by_hand() {
        let (_d, r) = root();
        put(&r, "a/s.md", OLD);
        let abs = r.join("a/s.md");
        for key in ["updated_at", "created_at"] {
            let e = set_property_file_with(&r, &abs, key, &json!("2030-01-01"), None, Some(T))
                .unwrap_err();
            assert!(e.to_string().contains("Writer keeps"), "{e}");
            assert!(e.to_string().contains(key), "{e}");
            let e = remove_property_file_with(&r, &abs, key, Some(T)).unwrap_err();
            assert!(e.to_string().contains("Writer keeps"), "{e}");
        }
        assert_eq!(get(&r, "a/s.md"), OLD);
    }

    #[test]
    fn the_two_keys_are_refused_in_an_eligible_note_whatever_they_hold_and_nowhere_else() {
        let (_d, r) = root();
        let set = |rel: &str, key: &str| {
            set_property_file_with(&r, &r.join(rel), key, &json!("2030-01-01"), None, Some(T))
        };
        // an empty, garbled or missing value is refused too, never reported as set: the stamp
        // would discard it
        for (rel, text) in [
            ("a/e.md", "---\nupdated_at:\n---\nBody\n"),
            ("a/g.md", "---\nupdated_at: soon\n---\nBody\n"),
            ("a/n.md", "---\nk: 1\n---\nBody\n"),
        ] {
            put(&r, rel, text);
            let e = set(rel, "updated_at").unwrap_err();
            assert!(e.to_string().contains("Writer keeps"), "{rel}: {e}");
            assert!(remove_property_file_with(&r, &r.join(rel), "updated_at", Some(T)).is_err());
            assert_eq!(get(&r, rel), text, "{rel}");
        }
        // another case of the name is an ordinary property
        put(&r, "a/c.md", "---\nUpdated_At: 2026-12-10\n---\nBody\n");
        assert!(set("a/c.md", "Updated_At").unwrap());
        // a note that is not eligible keeps no key
        put(
            &r,
            ".agents/skills/s/SKILL.md",
            "---\nupdated_at: 2026-12-10\n---\nBody\n",
        );
        assert!(set(".agents/skills/s/SKILL.md", "updated_at").unwrap());
        // a vault that does not keep the keys has nothing Writer keeps
        let abs = r.join("a/s.md");
        put(&r, "a/s.md", OLD);
        assert!(
            set_property_file_with(&r, &abs, "updated_at", &json!("2030-01-01"), None, None)
                .unwrap()
        );
    }

    #[test]
    fn nested_fields_of_the_owned_keys_are_refused_and_a_literal_dotted_name_is_not_owned() {
        let (_d, r) = root();
        let mapped =
            "---\ncreated_at:\n  source: imported\nupdated_at:\n  source: imported\n---\nBody\n";
        put(&r, "a/m.md", mapped);
        let abs = r.join("a/m.md");
        for key in ["created_at.source", "updated_at.source"] {
            let e =
                set_property_file_with(&r, &abs, key, &json!("new"), None, Some(T)).unwrap_err();
            assert!(e.to_string().contains("Writer keeps"), "{key}: {e}");
            assert!(
                remove_property_file_with(&r, &abs, key, Some(T))
                    .unwrap_err()
                    .to_string()
                    .contains("Writer keeps"),
                "{key}"
            );
            assert_eq!(get(&r, "a/m.md"), mapped, "{key}");
        }
        // a genuine top-level property named created_at.source is its own, editable property
        let literal = "---\ncreated_at.source: old\nupdated_at: 2026-12-10T09:00:00Z\n---\nBody\n";
        put(&r, "a/lit.md", literal);
        let lit = r.join("a/lit.md");
        assert!(set_property_file_with(
            &r,
            &lit,
            "created_at.source",
            &json!("new"),
            Some(ValueType::Text),
            Some(T)
        )
        .unwrap());
        assert!(get(&r, "a/lit.md").contains("created_at.source: new"));
        assert!(remove_property_file_with(&r, &lit, "created_at.source", Some(T)).unwrap());
        assert!(!get(&r, "a/lit.md").contains("created_at.source"));
        // an exact top-level key wins over the map the dotted name could address
        let both = "---\ncreated_at:\n  source: map\ncreated_at.source: literal\nupdated_at: 2026-12-10T09:00:00Z\n---\nBody\n";
        put(&r, "a/both.md", both);
        assert!(set_property_file_with(
            &r,
            &r.join("a/both.md"),
            "created_at.source",
            &json!("changed"),
            Some(ValueType::Text),
            Some(T)
        )
        .unwrap());
        let after = get(&r, "a/both.md");
        assert!(after.contains("created_at.source: changed"), "{after}");
        assert!(after.contains("  source: map"), "{after}");
    }

    #[test]
    fn a_memory_file_is_stamped_by_a_write_of_writers_own() {
        let (_d, r) = root();
        put(&r, ".writer/memory/user.md", "old\n");
        let w = write_note_with(&r, ".writer/memory/user.md", "new\n", Origin::Edit, Some(T))
            .unwrap()
            .unwrap();
        assert!(
            w.starts_with("---\nupdated_at: 2026-12-18T12:00:00Z\n---\nnew"),
            "{w}"
        );
    }

    #[test]
    fn bytes_a_caller_writes_itself_are_stamped_as_an_edit_would() {
        let (_d, r) = root();
        put(&r, ".writer/config", "workspace.note-timestamps = true\n");
        put(&r, "a/s.md", OLD);
        let new = OLD.replace("Body", "More");
        let out = edit_bytes(&r, "a/s.md", new.as_bytes());
        let text = String::from_utf8(out.into_owned()).unwrap();
        assert!(text.ends_with("More\n") && text != new, "{text}");
        // not text, not eligible, not kept: as given
        assert!(matches!(
            edit_bytes(&r, "a/s.md", &[0xff, 0xfe]),
            std::borrow::Cow::Borrowed(_)
        ));
        assert!(matches!(
            edit_bytes(&r, "a/t.txt", b"x"),
            std::borrow::Cow::Borrowed(_)
        ));
        put(&r, ".writer/config", "workspace.note-timestamps = false\n");
        assert!(matches!(
            edit_bytes(&r, "a/s.md", new.as_bytes()),
            std::borrow::Cow::Borrowed(_)
        ));
    }

    #[test]
    fn a_path_outside_the_vault_is_no_note_of_it() {
        let (_d, r) = root();
        let other = TempDir::new().unwrap();
        let abs = other.path().join("n.md");
        std::fs::write(&abs, "old\n").unwrap();
        assert_eq!(
            write_note_at_with(&r, &abs, "new\n", Origin::Edit, Some(T)).unwrap(),
            None
        );
        assert_eq!(std::fs::read_to_string(&abs).unwrap(), "new\n");
        assert_eq!(
            crate::vault_events::rel_of(&r, &r.join("a/n.md")).as_deref(),
            Some("a/n.md")
        );
        assert_eq!(crate::vault_events::rel_of(&r, &abs), None);
        assert_eq!(crate::vault_events::rel_of(&r, &r), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_name_with_a_backslash_is_written_where_it_is_not_where_its_normal_form_points() {
        let (_d, r) = root();
        // `draft\..\..\victim.md` is one file name on Unix; as a path it would be outside the vault
        std::fs::create_dir_all(r.join("draft")).unwrap();
        let odd = r.join("draft\\..\\..\\victim-ops.md");
        std::fs::write(&odd, "old\n").unwrap();
        let victim = r.parent().unwrap().join("victim-ops.md");
        assert!(!victim.exists());
        write_note_at(&r, &odd, "new\n", Origin::Edit).unwrap();
        assert_eq!(std::fs::read_to_string(&odd).unwrap(), "new\n");
        assert!(!victim.exists(), "wrote outside the vault");
        put(&r, ".writer/config", "workspace.note-timestamps = true\n");
        std::fs::write(r.join("a\\b.md"), "old\n").unwrap();
        std::fs::create_dir_all(r.join("a")).unwrap();
        std::fs::write(r.join("a/b.md"), "sibling\n").unwrap();
        let w = write_note_at(&r, &r.join("a\\b.md"), "new\n", Origin::Edit).unwrap();
        assert!(w.is_some());
        assert_eq!(
            std::fs::read_to_string(r.join("a/b.md")).unwrap(),
            "sibling\n"
        );
        assert!(std::fs::read_to_string(r.join("a\\b.md"))
            .unwrap()
            .ends_with("new\n"));
    }

    #[test]
    fn stamped_writes_from_many_threads_never_move_updated_at_back() {
        let (_d, r) = root();
        put(&r, ".writer/config", "workspace.note-timestamps = true\n");
        put(&r, "a/race.md", OLD);
        let base = Stamping::TEST.now_ms;
        let threads: Vec<_> = (0..8)
            .map(|t| {
                let r = r.clone();
                std::thread::spawn(move || {
                    for i in 0..25i64 {
                        // a clock that is older for the later threads: its stamp must still go on
                        let s = Stamping {
                            now_ms: base + (7 - t) * 1000,
                            ..Stamping::TEST
                        };
                        let text = OLD.replace("Body", &format!("t{t} i{i}"));
                        write_note_with(&r, "a/race.md", &text, Origin::Edit, Some(&s)).unwrap();
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        // 200 edits each at least a second past the one before: nothing was lost to a stale read
        let at = note_stamp::instant_of(
            &patch::read_properties(&get(&r, "a/race.md")).unwrap(),
            note_stamp::UPDATED_AT,
            None,
        )
        .unwrap();
        assert!(at >= base + 199 * 1000, "{at} vs {base}");
    }

    #[cfg(unix)]
    #[test]
    fn a_root_that_is_not_canonical_still_stamps_and_refuses() {
        let (_d, r) = root();
        let holder = TempDir::new().unwrap();
        let lexical = holder.path().join("lexical");
        std::os::unix::fs::symlink(&r, &lexical).unwrap();
        put(&r, ".writer/config", "workspace.note-timestamps = true\n");
        put(&r, "a/s.md", OLD);
        let abs = r.join("a/s.md");
        let w = write_note_at(&lexical, &abs, &OLD.replace("Body", "More"), Origin::Edit).unwrap();
        assert!(w.is_some_and(|t| t.contains("updated_at: 20") && !t.contains("2026-12-10")));
        let e = set_property_file(&lexical, &abs, "updated_at", &json!("2030-01-01"), None)
            .unwrap_err();
        assert!(e.to_string().contains("Writer keeps"), "{e}");
    }

    #[test]
    fn create_note_stamps_as_an_edit_does_and_leaves_what_is_there() {
        let (_d, r) = root();
        put(&r, ".writer/config", "workspace.note-timestamps = true\n");
        let create = |rel: &str| create_note(&r, rel, &r.join(rel), "# T\n").unwrap();
        let read = |rel: &str| std::fs::read_to_string(r.join(rel)).unwrap();
        let first = create("made/new.md").unwrap();
        assert!(first.starts_with("---\ncreated_at: 20") && first.ends_with("---\n# T\n"));
        assert_eq!(read("made/new.md"), first);
        assert_eq!(create("made/new.md"), None, "a note is there");
        assert_eq!(read("made/new.md"), first);
        let given = Some("# T\n".to_string());
        assert_eq!(create("made/new.txt"), given, "not a note: as given");
        assert_eq!(read("made/new.txt"), "# T\n");
        put(&r, ".writer/config", "workspace.note-timestamps = false\n");
        assert_eq!(create("made/bare.md"), given, "the vault keeps no keys");
    }

    // ---- Writer's background stamps (phase 4) -------------------------------------------------

    fn keep(r: &Path) {
        put(r, ".writer/config", "workspace.note-timestamps = true\n");
        note_stamp::forget_switch(r);
    }

    const EDITED: &str = "---\ntitle: A\ncreated_at: 2026-12-01T10:00:00Z\nupdated_at: 2026-12-10T09:00:00Z\n---\nBody, edited elsewhere\n";

    /// The candidate the index feed makes of the note as it is on disk now (`text`).
    fn candidate(r: &Path, rel: &str, text: &str) -> note_stamp::stamper::Candidate {
        let f = note_stamp::facts(rel, text, Some(crate::local_time::Zone::UTC));
        let meta = std::fs::metadata(r.join(rel)).unwrap();
        note_stamp::stamper::Candidate {
            rel: rel.to_string(),
            stamp_hash: f.stamp_hash.unwrap_or(1),
            updated_at: f.updated_at,
            mtime_ms: crate::index::ms(meta.modified()).unwrap(),
            size: meta.len(),
        }
    }

    #[test]
    fn an_outside_edit_is_stamped_with_the_files_mtime_and_nothing_else_changes() {
        let (_d, r) = root();
        keep(&r);
        put(&r, "a/o.md", EDITED);
        let mtime =
            crate::index::ms(std::fs::metadata(r.join("a/o.md")).unwrap().modified()).unwrap();
        let c = candidate(&r, "a/o.md", EDITED);
        let now = mtime + 60_000;
        assert_eq!(
            stamp_outside_edit(&r, &c, now, Some(crate::local_time::Zone::UTC)),
            OutsideStamp::Stamped
        );
        let want = EDITED.replace("2026-12-10T09:00:00Z", &note_stamp::format_instant(mtime));
        assert_eq!(get(&r, "a/o.md"), want);
        // stamped once: what it wrote no longer matches what was observed
        assert_eq!(
            stamp_outside_edit(&r, &c, now, Some(crate::local_time::Zone::UTC)),
            OutsideStamp::Dropped
        );
    }

    #[test]
    fn an_outside_stamp_never_writes_a_note_that_changed_since_it_was_observed() {
        let (_d, r) = root();
        keep(&r);
        put(&r, "a/o.md", EDITED);
        let c = candidate(&r, "a/o.md", EDITED);
        // an editor saved, or another program wrote again, between the observation and the stamp
        let later = EDITED.replace("elsewhere", "again");
        put(&r, "a/o.md", &later);
        let zone = Some(crate::local_time::Zone::UTC);
        assert_eq!(
            stamp_outside_edit(&r, &c, i64::MAX / 2, zone),
            OutsideStamp::Dropped
        );
        assert_eq!(get(&r, "a/o.md"), later);
        // another program set `updated_at` itself since: nothing to add
        let c = candidate(&r, "a/o.md", &later);
        let own = later.replace("2026-12-10T09:00:00Z", "2026-12-19T09:00:00Z");
        put(&r, "a/o.md", &own);
        assert_eq!(
            stamp_outside_edit(&r, &c, i64::MAX / 2, zone),
            OutsideStamp::Dropped
        );
        assert_eq!(get(&r, "a/o.md"), own);
    }

    #[test]
    fn an_outside_stamp_skips_what_must_not_be_stamped() {
        let zone = Some(crate::local_time::Zone::UTC);
        // the switch is off
        let (_d, r) = root();
        put(&r, "a/o.md", EDITED);
        let c = candidate(&r, "a/o.md", EDITED);
        assert_eq!(
            stamp_outside_edit(&r, &c, i64::MAX / 2, zone),
            OutsideStamp::Dropped
        );
        assert_eq!(get(&r, "a/o.md"), EDITED);
        keep(&r);
        // a conflicted note
        note_stamp::provide_conflicts(Some(crate::git::conflicts::is_conflicted));
        crate::git::conflicts::write(
            &r,
            &crate::git::conflicts::Book {
                files: vec![crate::git::conflicts::Record {
                    path: "a/o.md".into(),
                    hunks: 1,
                    properties: vec![],
                    base: None,
                    theirs_path: None,
                }],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            stamp_outside_edit(&r, &c, i64::MAX / 2, zone),
            OutsideStamp::Dropped
        );
        crate::git::conflicts::clear(&r, "a/o.md").unwrap();
        // an agent memory file, a file that is not a note, a read-only file, an unpatchable one
        let memory = format!("{}/user.md", crate::agent::memory::VAULT_MEMORY_REL);
        put(&r, &memory, EDITED);
        assert_eq!(
            stamp_outside_edit(&r, &candidate(&r, &memory, EDITED), i64::MAX / 2, zone),
            OutsideStamp::Dropped
        );
        put(&r, "a/x.txt", EDITED);
        let txt = candidate(&r, "a/x.txt", EDITED);
        assert_eq!(
            stamp_outside_edit(&r, &txt, i64::MAX / 2, zone),
            OutsideStamp::Dropped
        );
        let abs = r.join("a/o.md");
        let mut perms = std::fs::metadata(&abs).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&abs, perms.clone()).unwrap();
        assert_eq!(
            stamp_outside_edit(&r, &c, i64::MAX / 2, zone),
            OutsideStamp::Dropped
        );
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        std::fs::set_permissions(&abs, perms).unwrap();
        let twice = "---\nupdated_at: 1\nupdated_at: 2\n---\nBody\n";
        put(&r, "a/dup.md", twice);
        let dup = candidate(&r, "a/dup.md", twice);
        assert_eq!(
            stamp_outside_edit(&r, &dup, i64::MAX / 2, zone),
            OutsideStamp::Dropped
        );
        assert_eq!(get(&r, "a/dup.md"), twice);
    }

    #[test]
    fn a_write_that_lands_between_the_stampers_read_and_its_rename_is_not_overwritten() {
        let (_d, r) = root();
        keep(&r);
        put(&r, "a/o.md", EDITED);
        let c = candidate(&r, "a/o.md", EDITED);
        let restored = "---\ntitle: A\n---\nRestored from history\n";
        let joined: std::sync::Arc<std::sync::Mutex<Option<std::thread::JoinHandle<()>>>> =
            Default::default();
        let (slot, root2) = (joined.clone(), r.clone());
        AFTER_STAMPER_READ.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                let (root3, abs) = (root2.clone(), root2.join("a/o.md"));
                let handle = std::thread::spawn(move || {
                    write_bytes_mechanical(&root3, "a/o.md", &abs, restored.as_bytes(), false)
                        .unwrap();
                });
                *slot.lock().unwrap() = Some(handle);
                // long enough for an unlocked restore to finish inside the stamper's window
                std::thread::sleep(std::time::Duration::from_millis(300));
            }))
        });
        let zone = Some(crate::local_time::Zone::UTC);
        assert_eq!(
            stamp_outside_edit(&r, &c, i64::MAX / 2, zone),
            OutsideStamp::Stamped
        );
        AFTER_STAMPER_READ.with(|h| *h.borrow_mut() = None);
        joined.lock().unwrap().take().unwrap().join().unwrap();
        assert_eq!(get(&r, "a/o.md"), restored, "the restore is the last word");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_planted_after_the_stampers_check_is_replaced_not_written_through() {
        let (_d, r) = root();
        keep(&r);
        put(&r, "a/o.md", EDITED);
        put(&r, "outside.md", "secret\n");
        let c = candidate(&r, "a/o.md", EDITED);
        let (target, link) = (r.join("outside.md"), r.join("a/o.md"));
        AFTER_STAMPER_READ.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                std::fs::remove_file(&link).unwrap();
                std::os::unix::fs::symlink(&target, &link).unwrap();
            }))
        });
        let zone = Some(crate::local_time::Zone::UTC);
        let _ = stamp_outside_edit(&r, &c, i64::MAX / 2, zone);
        AFTER_STAMPER_READ.with(|h| *h.borrow_mut() = None);
        assert_eq!(
            get(&r, "outside.md"),
            "secret\n",
            "nothing went through the link"
        );
    }

    #[test]
    fn a_turns_changed_note_is_stamped_against_the_text_the_turn_found() {
        let (_d, r) = root();
        keep(&r);
        put(&r, "a/t.md", OLD);
        // the agent edited the body and, by the old habit, set `updated_at` itself
        let agent = OLD
            .replace("Body", "Body, by the agent")
            .replace("2026-12-10T09:00:00Z", "2026-12-18");
        put(&r, "a/t.md", &agent);
        assert!(stamp_turn_note(
            &r,
            "a/t.md",
            &TurnPre::Text(Some(OLD.into())),
            None
        ));
        let after = get(&r, "a/t.md");
        assert!(after.contains("Body, by the agent"));
        assert!(after.contains("created_at: 2026-12-01T10:00:00Z"));
        assert!(!after.contains("updated_at: 2026-12-18\n"), "{after}");
        assert!(after.contains("updated_at: 20"), "{after}");
        // a note the turn created gets both keys: what is no time is not a `created_at`
        for made in ["New\n", "---\ncreated_at: soon\n---\nNew\n"] {
            put(&r, "a/new.md", made);
            assert!(stamp_turn_note(&r, "a/new.md", &TurnPre::Text(None), None));
            let created = get(&r, "a/new.md");
            assert!(!created.contains("soon"), "{created}");
            assert!(created.contains("created_at: 20") && created.contains("updated_at: 20"));
        }
        // one that says when it was created was somewhere before (a move the turn did not see)
        put(&r, "a/new.md", "---\ncreated_at: 1999-01-01\n---\nNew\n");
        assert!(stamp_turn_note(&r, "a/new.md", &TurnPre::Text(None), None));
        let moved = get(&r, "a/new.md");
        assert!(moved.contains("created_at: 1999-01-01\n"), "{moved}");
        assert!(moved.contains("updated_at: 20"), "{moved}");
        // a body the turn left as it found it, and the keys the only difference: put back as found
        put(&r, "a/same.md", OLD);
        put(
            &r,
            "a/same.md",
            &OLD.replace("2026-12-10T09:00:00Z", "2026-12-19T00:00:00Z"),
        );
        assert!(stamp_turn_note(
            &r,
            "a/same.md",
            &TurnPre::Text(Some(OLD.into())),
            None
        ));
        assert_eq!(get(&r, "a/same.md"), OLD);
    }

    #[test]
    fn a_failed_mechanical_write_takes_its_exemption_back() {
        let (d, r) = root();
        keep(&r);
        let db = crate::index::exempt::testing::recording_db(d.path());
        // a directory where the note should go: the write fails
        std::fs::create_dir_all(r.join("d.md")).unwrap();
        let text = "---\ntitle: A\n---\nBody\n";
        assert!(
            write_bytes_mechanical(&r, "d.md", &r.join("d.md"), text.as_bytes(), false).is_err()
        );
        assert!(crate::index::exempt::testing::recorded(&db).is_empty());
        // a write that succeeds leaves its entry
        assert!(
            write_bytes_mechanical(&r, "ok.md", &r.join("ok.md"), text.as_bytes(), true).is_ok()
        );
        assert_eq!(
            crate::index::exempt::testing::recorded(&db),
            vec!["ok.md".to_string()]
        );
        crate::index::exempt::use_test_db(None);
    }

    #[test]
    fn a_write_that_lands_after_the_stampers_read_is_left_for_its_own_event() {
        let (_d, r) = root();
        keep(&r);
        put(&r, "a/o.md", EDITED);
        let c = candidate(&r, "a/o.md", EDITED);
        let theirs = "---\ntitle: A\n---\nSaved by another program meanwhile, longer than before\n";
        let (root2, abs) = (r.clone(), r.join("a/o.md"));
        AFTER_STAMPER_READ.with(|h| {
            *h.borrow_mut() = Some(Box::new(move || {
                let _ = &root2;
                std::fs::write(&abs, theirs).unwrap();
            }))
        });
        let zone = Some(crate::local_time::Zone::UTC);
        let out = stamp_outside_edit(&r, &c, i64::MAX / 2, zone);
        AFTER_STAMPER_READ.with(|h| *h.borrow_mut() = None);
        assert!(matches!(out, OutsideStamp::Moving { .. }), "{out:?}");
        assert_eq!(get(&r, "a/o.md"), theirs, "their save is not replaced");
    }

    #[cfg(unix)]
    #[test]
    fn a_turn_stamp_never_follows_a_parent_replaced_by_a_link() {
        let (_d, r) = root();
        keep(&r);
        let outside = TempDir::new().unwrap();
        let theirs = "---\ntitle: Out\n---\nOutside the vault\n";
        std::fs::write(outside.path().join("a.md"), theirs).unwrap();
        std::os::unix::fs::symlink(outside.path(), r.join("Notes")).unwrap();
        assert!(!stamp_turn_note(
            &r,
            "Notes/a.md",
            &TurnPre::Text(Some(theirs.into())),
            None
        ));
        assert!(!stamp_turn_note(&r, "Notes/a.md", &TurnPre::Changed, None));
        assert_eq!(
            std::fs::read_to_string(outside.path().join("a.md")).unwrap(),
            theirs
        );
    }

    #[test]
    fn a_turn_stamps_only_the_text_its_ledger_holds() {
        let (_d, r) = root();
        keep(&r);
        let ledger = "---\ntitle: A\n---\nWhat the turn wrote\n";
        put(
            &r,
            "a/t.md",
            "---\ntitle: A\n---\nSaved by someone else after\n",
        );
        assert!(!stamp_turn_note(
            &r,
            "a/t.md",
            &TurnPre::Changed,
            Some(ledger)
        ));
        put(&r, "a/t.md", ledger);
        assert!(stamp_turn_note(
            &r,
            "a/t.md",
            &TurnPre::Changed,
            Some(ledger)
        ));
    }

    #[test]
    fn a_turns_note_with_no_earlier_text_gets_only_updated_at_moved() {
        let (_d, r) = root();
        keep(&r);
        // a shell command rewrote it and no history vouches for what it was
        put(&r, "a/s.md", EDITED);
        assert!(stamp_turn_note(&r, "a/s.md", &TurnPre::Changed, None));
        let after = get(&r, "a/s.md");
        assert!(
            after.contains("created_at: 2026-12-01T10:00:00Z"),
            "{after}"
        );
        assert!(!after.contains("2026-12-10T09:00:00Z"), "{after}");
        assert!(after.ends_with("Body, edited elsewhere\n"));
        // a note with no front matter gets only the one key, never an invented creation time
        put(&r, "a/p.md", "Plain\n");
        assert!(stamp_turn_note(&r, "a/p.md", &TurnPre::Changed, None));
        let plain = get(&r, "a/p.md");
        assert!(
            plain.contains("updated_at: ") && !plain.contains("created_at"),
            "{plain}"
        );
    }

    #[test]
    fn a_turn_stamps_nothing_where_the_vault_does_not_keep_the_keys_or_the_note_is_not_stampable() {
        let (_d, r) = root();
        put(&r, "a/t.md", EDITED);
        // the switch is off
        assert!(!stamp_turn_note(
            &r,
            "a/t.md",
            &TurnPre::Text(Some(OLD.into())),
            None
        ));
        assert_eq!(get(&r, "a/t.md"), EDITED);
        keep(&r);
        let memory = format!("{}/user.md", crate::agent::memory::VAULT_MEMORY_REL);
        put(&r, &memory, EDITED);
        assert!(!stamp_turn_note(
            &r,
            &memory,
            &TurnPre::Text(Some(OLD.into())),
            None
        ));
        put(&r, "a/b.base", "views: []\n");
        assert!(!stamp_turn_note(&r, "a/b.base", &TurnPre::Text(None), None));
        put(
            &r,
            "Projects/P/.claude/skills/s/SKILL.md",
            "---\nname: s\n---\nx\n",
        );
        assert!(!stamp_turn_note(
            &r,
            "Projects/P/.claude/skills/s/SKILL.md",
            &TurnPre::Text(None),
            None
        ));
        assert_eq!(
            get(&r, "Projects/P/.claude/skills/s/SKILL.md"),
            "---\nname: s\n---\nx\n"
        );
    }

    /// Every call of the `vault_ops` write helpers (`write_text`, `write_bytes*`, `create_bytes`) outside this file
    /// is listed here with its reason: a new one fails this test, so it is looked at, and a note
    /// goes through [`write_note`]. It cannot see a write that does not use them: `relocate`'s
    /// staged rewrites (phase 4, `Mechanical`), `dropped.rs` and the config files, which are listed in
    /// the spec instead.
    #[test]
    fn no_other_code_writes_a_notes_bytes_through_vault_ops() {
        use std::collections::BTreeMap;
        // file -> (calls, why it is not a note write). A note's bytes go through `write_note`
        // (ADR "have Writer own created_at and updated_at", section 3); every other write names why.
        let allowed: BTreeMap<&str, (usize, &str)> = BTreeMap::from([
            ("telemetry.rs", (1, "app data: the consent record")),
            ("updater.rs", (1, "app data: the updater state")),
            ("logging.rs", (1, "app log folder: a pid file")),
            ("device_tabs.rs", (1, "this device's own list under `.writer/sessions`")),
            ("spellcheck/dictionaries.rs", (3, "app data: downloaded dictionaries")),
            ("commands/recents.rs", (1, "app data: the recents list")),
            ("commands/workspace.rs", (2, "app data: window and workspace state")),
            ("managed_skills/user_dir.rs", (1, "the session bundle's plugin manifest")),
            (
                "cli/mod.rs",
                (1, "`write_back`: a chart or a drawing, not eligible"),
            ),
            (
                "ipc/render.rs",
                (2, "an exported image beside a drawing or a chart"),
            ),
            (
                "commands/vault_edit.rs",
                (1, "`create_new_file`: a new chart or drawing, not a note"),
            ),
            ("agent/permission_rules.rs", (1, "a rules file, never a note")),
            ("agent/memory.rs", (1, "the memory import: a copy, kept as it is")),
            ("managed_skills/mod.rs", (1, "a file of a managed skill, not eligible")),
            ("managed_skills/claude_folder.rs", (1, "Writer's marker of the links it made")),
            ("skills_store.rs", (2, "a skill's file and its rollback, not eligible")),
            ("git/mod.rs", (1, "device-local git files under .writer/git, `.gitignore`, `.gitattributes`")),
            (
                "git/sync.rs",
                (1, "the conflict copy of a large file, never read whole"),
            ),
            (
                "relocate/mod.rs",
                (
                    1,
                    "the rollback of a link rewrite, its exemption recorded first (`exempt_note`)",
                ),
            ),
            (
                "pysandbox/writeback.rs",
                (
                    2,
                    "a script's change and its new file, stamped through `edit_bytes`",
                ),
            ),
            ("pysandbox/run.rs", (3, "the sandbox's own scratch folder")),
            ("pysandbox/stage.rs", (3, "copies into the sandbox's scratch folder")),
            (
                "commands/fs.rs",
                (
                    2,
                    "the plain file write itself (temp then rename) and its outside-the-vault fallback, and a new file outside a vault; a vault file goes through write_note or create_note first",
                ),
            ),
        ]);
        let found = counted(&WRITES);
        let allowed_features: BTreeMap<&str, (usize, &str)> = BTreeMap::from([
            (
                "features/dataview/rust/commands.rs",
                (1, "`create_beside`: a new `.base` file, not a note"),
            ),
            (
                "features/tasks/rust/commands.rs",
                (1, "`create_beside`: a new `.base` file, not a note"),
            ),
            (
                "features/charts/rust/cli.rs",
                (1, "a `.chart` file, not a note"),
            ),
            (
                "features/excalidraw/rust/cli.rs",
                (2, "a drawing, not eligible"),
            ),
        ]);
        for (file, n) in &found {
            let want = allowed
                .get(file.as_str())
                .or_else(|| allowed_features.get(file.as_str()))
                .map(|(n, _)| *n);
            assert_eq!(
                Some(*n),
                want,
                "{file}: {n} direct write(s) (vault_ops::write_text/write_bytes*/create_bytes, fs::write, write_file_impl); a note goes through write_note, anything else is listed with its reason"
            );
        }
        for file in allowed.keys().chain(allowed_features.keys()) {
            assert!(
                found.contains_key(*file),
                "{file} no longer writes: drop it from the list"
            );
        }
    }

    /// The system's trash takes a path, so it is asked in one place, right after that path was checked.
    #[test]
    fn only_open_folder_asks_the_trash() {
        let found = counted(&["trash::delete"]);
        assert_eq!(found, [("open_folder.rs".to_string(), 1)].into());
    }

    const WRITES: [&str; 8] = [
        "vault_ops::write_text(",
        "vault_ops::write_bytes",
        "vault_ops::create_bytes",
        "vault_ops::create_numbered(",
        "vault_ops::create_beside(",
        "vault_ops::create_copy_in_place(",
        "fs::write(",
        "write_file_impl(",
    ];

    /// How many lines of each file's live code have one of `calls`, this file left out.
    fn counted(calls: &[&str]) -> std::collections::BTreeMap<String, usize> {
        crate::path_inventory_tests::live_code()
            .into_iter()
            .filter(|(file, _)| file != "vault_ops.rs")
            .map(|(file, code)| {
                let n = code
                    .lines()
                    .filter(|l| !l.trim_start().starts_with("pub fn "))
                    // the sanctioned route of a write that is not an edit of a note (a sync, a merge
                    // result, a restore): it records the note's exemption first
                    .filter(|l| !l.contains("_bytes_mechanical("))
                    .filter(|l| calls.iter().any(|call| l.contains(call)))
                    .count();
                (file, n)
            })
            .filter(|(_, n)| *n > 0)
            .collect()
    }
}
