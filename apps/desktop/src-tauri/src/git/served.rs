//! What a headless host reads in a vault for its history, without gix. The agent writes the vault as
//! another user, and gix opens a rule file (`.gitignore`, `.gitattributes`), a tracked file and a
//! clone's own `HEAD`, refs and config by path and waits for them: a pipe put at one of those names
//! would hold the thread, and the repository's lock with it, for ever. A check before gix would race
//! with the agent, so of a vault a host serves gix opens nothing. Everything here is reached with no
//! link followed, is a regular file or nothing, and is read up to a cap (`open_folder`).
//!
//! - [`Ignores`]: the ignore rules, from the `.gitignore` files of the folders a path is in;
//! - [`Attributes`]: the attribute rules, from the `.gitattributes` files of the folders of the files
//!   the caller names;
//! - [`walk`]: every file of the vault that is in no version yet and may be, and how many notes the
//!   rules or a nested repository keep out;
//! - [`clone_remote`]: the branch and the remote a clone in the vault names.
//!
//! A rule file that is a link or no file holds no rules, as for git, which follows no link there. One
//! over [`MAX_RULES`] is an error: without its rules, what the user keeps out would go into a version.

use super::ignore;
use super::lfs::ATTRIBUTES_FILE;
use crate::open_folder::{self, Folder};
use gix::bstr::{BStr, ByteSlice};
use gix::glob::pattern::Case;
use std::collections::BTreeSet;
use std::io::{self, ErrorKind};
use std::path::Path;
use std::time::{Duration, Instant};

/// Larger than any rule file or git config somebody wrote; a bigger one is not read.
pub(super) const MAX_RULES: u64 = 1024 * 1024;
/// A whole look at the vault ends by then: nothing in it waits, but the agent can make a vault of any
/// size, and the repository's lock is held meanwhile.
const WALK_LIMIT: Duration = Duration::from_secs(60);

#[cfg(test)]
thread_local! {
    /// [`WALK_LIMIT`] of this thread.
    pub(super) static LIMIT: std::cell::Cell<Duration> = const { std::cell::Cell::new(WALK_LIMIT) };
}

fn limit() -> Duration {
    #[cfg(test)]
    return LIMIT.with(|l| l.get());
    #[cfg(not(test))]
    WALK_LIMIT
}

/// Is `e` what opening a path says when nothing is there, or a link or another kind of thing is?
fn nothing_there(e: &io::Error) -> bool {
    use ErrorKind::{InvalidInput, NotADirectory, NotFound};
    matches!(e.kind(), NotFound | NotADirectory | InvalidInput) || no_file(e)
}

/// A link, or a socket, which cannot be opened.
#[cfg(unix)]
fn no_file(e: &io::Error) -> bool {
    [libc::ELOOP, libc::ENXIO, libc::EOPNOTSUPP]
        .iter()
        .any(|code| e.raw_os_error() == Some(*code))
}

#[cfg(not(unix))]
fn no_file(_: &io::Error) -> bool {
    false
}

/// The rule file at `path`: empty when there is none.
pub(super) fn rules_at(path: &Path) -> io::Result<Vec<u8>> {
    match open_folder::read_capped(path, MAX_RULES) {
        Ok(bytes) if bytes.len() as u64 > MAX_RULES => Err(ErrorKind::FileTooLarge.into()),
        Err(e) if nothing_there(&e) => Ok(Vec::new()),
        read => read,
    }
}

/// What is at `path`, reached through no link: `None` when nothing is. An error says that nobody
/// knows, which is never "it was deleted".
pub(super) fn look(path: &Path) -> io::Result<Option<std::fs::Metadata>> {
    match Folder::of(path).and_then(|_| std::fs::symlink_metadata(path)) {
        Ok(meta) => Ok(Some(meta)),
        Err(e) if nothing_there(&e) => Ok(None),
        Err(e) => Err(e),
    }
}

fn denied(e: &io::Error) -> bool {
    e.kind() == ErrorKind::PermissionDenied
}

/// Is there something at `path` that may not be read: the agent can make a file, or a folder on the way
/// to it, that only its own user may open? Nobody knows what it holds, so it is neither an edit nor a
/// delete.
pub(super) fn closed(path: &Path) -> bool {
    open_folder::open(path).is_err_and(|e| denied(&e))
}

/// The ignore rules in force in the folder [`Ignores::enter`] went to last.
pub(super) struct Ignores<'r> {
    root: &'r Path,
    case: Case,
    search: gix::ignore::Search,
}

impl<'r> Ignores<'r> {
    /// In no folder yet. `git_dir` is the host's own (its `info/exclude`).
    pub fn new(root: &'r Path, git_dir: &Path, case: Case) -> io::Result<Ignores<'r>> {
        let search =
            gix::ignore::Search::from_git_dir(git_dir, None, &mut Vec::new(), Default::default())?;
        Ok(Ignores { root, case, search })
    }

    /// Goes into the folder `dir` (vault-relative, `""` for the vault) of the one it is in.
    fn enter(&mut self, dir: &str) -> io::Result<()> {
        let file = self.root.join(dir).join(ignore::FILE);
        let bytes = rules_at(&file)?;
        self.search
            .add_patterns_buffer(&bytes, file, Some(self.root), Default::default())
    }

    fn leave(&mut self) {
        self.search.patterns.pop();
    }

    /// Do the rules of the folder it is in, and of those above, leave `rel` out?
    fn excluded(&self, rel: &str, is_dir: bool) -> bool {
        let path: &BStr = rel.into();
        self.search
            .pattern_matching_relative_path(path, Some(is_dir), self.case)
            .is_some_and(|m| !m.pattern.is_negative())
    }

    /// Would a new file at `rel` be left out, by a rule for it or for a folder it is in?
    pub fn ignored(mut self, rel: &str) -> io::Result<bool> {
        self.enter("")?;
        for (end, _) in rel.match_indices('/') {
            if self.excluded(&rel[..end], true) {
                return Ok(true);
            }
            self.enter(&rel[..end])?;
        }
        Ok(self.excluded(rel, false))
    }
}

/// The attribute rules in force for the files given to [`Attributes::read`].
pub(super) struct Attributes {
    case: Case,
    search: gix::attrs::Search,
    names: gix::attrs::search::MetadataCollection,
}

impl Attributes {
    /// The rules of the `.gitattributes` on disk in the vault and in every folder one of `files`
    /// (vault-relative) is in, whether a version holds them or not: as git reads them for a commit.
    pub fn read<'f>(
        root: &Path,
        files: impl Iterator<Item = &'f str>,
        case: Case,
    ) -> io::Result<Attributes> {
        let mut names = Default::default();
        let global: [std::path::PathBuf; 0] = [];
        let mut search = gix::attrs::Search::new_globals(global, &mut Vec::new(), &mut names)?;
        // sorted, a folder comes after those above it: its rules win over theirs
        let mut folders = BTreeSet::from([""]);
        for rel in files {
            for (end, _) in rel.rmatch_indices('/') {
                if !folders.insert(&rel[..end]) {
                    // those above it are in too
                    break;
                }
            }
        }
        for dir in folders {
            let file = root.join(dir).join(ATTRIBUTES_FILE);
            let bytes = match rules_at(&file) {
                // it is in no version either ([`closed`]), so nobody else has its rules
                Err(e) if denied(&e) => continue,
                read => read?,
            };
            if bytes.is_empty() {
                continue;
            }
            let macros = dir.is_empty();
            search.add_patterns_buffer(&bytes, file, Some(root), &mut names, macros)?;
        }
        Ok(Attributes {
            case,
            search,
            names,
        })
    }

    /// What the rules say of the attributes `wanted` for the file `rel`.
    pub fn of(&self, rel: &str, wanted: &[&str]) -> gix::attrs::search::Outcome {
        let mut out = gix::attrs::search::Outcome::default();
        out.initialize_with_selection(&self.names, wanted);
        self.search
            .pattern_matching_relative_path(rel.into(), self.case, Some(false), &mut out);
        out
    }
}

/// The notes of the vault that are in no version and will be in none: the user should hear of them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Hidden {
    /// Ignored.
    pub by_rules: usize,
    /// In a folder with a `.git` of its own.
    pub nested: usize,
    /// The files, not only notes, and the folders the host may not read.
    pub closed: usize,
}

/// What a [`walk`] found.
#[derive(Debug, Default)]
pub(super) struct Walk {
    /// What is there, may be in a version and is in none: vault-relative, no folders.
    pub new: Vec<String>,
    /// The folders that may not be read.
    pub closed: Vec<String>,
    pub hidden: Hidden,
}

/// Why nothing new in a folder goes into a version.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Out {
    No,
    Ignored,
    Nested,
}

enum Step {
    Enter { dir: String, out: Out },
    Leave,
}

/// Looks at the whole vault. `known` says what the last version holds.
pub(super) fn walk(
    root: &Path,
    mut ignores: Ignores<'_>,
    known: &dyn Fn(&str) -> bool,
) -> io::Result<Walk> {
    let (started, limit) = (Instant::now(), limit());
    let mut found = Walk::default();
    let top = Step::Enter {
        dir: String::new(),
        out: Out::No,
    };
    let mut steps = vec![top];
    while let Some(step) = steps.pop() {
        let Step::Enter { dir, out } = step else {
            ignores.leave();
            continue;
        };
        if started.elapsed() >= limit {
            return Err(ErrorKind::TimedOut.into());
        }
        let abs = root.join(&dir);
        let names = match Folder::open(&abs).and_then(|f| f.names()) {
            Ok(names) => names,
            // it went, or became something else, since its name was read
            Err(e) if !dir.is_empty() && nothing_there(&e) => continue,
            // closed to the host: it can take nothing new from there, and what the last version holds
            // of it stays. (`lost+found` is the system's, of a new volume.)
            Err(e) if !dir.is_empty() && denied(&e) => {
                if out == Out::No && dir != "lost+found" {
                    found.closed.push(dir);
                }
                continue;
            }
            Err(e) => return Err(e),
        };
        let nested = !dir.is_empty() && names.iter().any(|n| n == ".git");
        let above = if nested { Out::Nested } else { out };
        if above == Out::No {
            match ignores.enter(&dir) {
                // what its rules keep out is not known, so nothing new of it goes in
                Err(e) if !dir.is_empty() && denied(&e) => {
                    found.closed.push(dir);
                    continue;
                }
                entered => entered?,
            }
            steps.push(Step::Leave);
        }
        for name in &names {
            // a name that is no text is not versioned (`rel_of`)
            let Some(name) = name.to_str() else { continue };
            if name.eq_ignore_ascii_case(".git") || name == "node_modules" {
                continue;
            }
            let rel = match dir.as_str() {
                "" => name.to_string(),
                dir => format!("{dir}/{name}"),
            };
            let Some(meta) = look(&abs.join(name))? else {
                continue;
            };
            let out = match above {
                Out::No if ignores.excluded(&rel, meta.is_dir()) => Out::Ignored,
                above => above,
            };
            // of what stays out only the notes count that the user sees
            if out != Out::No && rel.split('/').any(|part| part.starts_with('.')) {
                continue;
            }
            if meta.is_dir() {
                steps.push(Step::Enter { dir: rel, out });
            } else if !known(&rel) {
                let note = usize::from(meta.is_file() && is_note(name));
                match out {
                    Out::No => found.new.push(rel),
                    Out::Ignored => found.hidden.by_rules += note,
                    Out::Nested => found.hidden.nested += note,
                }
            }
        }
    }
    Ok(found)
}

fn is_note(name: &str) -> bool {
    Path::new(name)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("md"))
}

/// The remote `name` and the branch of the clone whose git dir is `git_dir`, as its files say.
pub(super) fn clone_remote(git_dir: &Path, name: &str) -> (Option<String>, Option<String>) {
    let branch = rules_at(&git_dir.join("HEAD")).ok().and_then(|head| {
        let head = head.to_str().ok()?.trim();
        head.strip_prefix("ref: refs/heads/").map(String::from)
    });
    let url = rules_at(&git_dir.join("config")).ok().and_then(|text| {
        let source = gix::config::file::Metadata::from(gix::config::Source::Local);
        // `include` names files; none is opened
        let config =
            gix::config::File::from_bytes_no_includes(&text, source, Default::default()).ok()?;
        let url = config.string(format!("remote.{name}.url").as_str())?;
        Some(url.to_str_lossy().into_owned())
    });
    (url, branch)
}

#[cfg(all(test, unix))]
#[path = "served_tests.rs"]
pub(crate) mod tests;
