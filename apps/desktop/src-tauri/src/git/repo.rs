//! The repository, through `gix`: open, init, status, commit of a set of paths and the history of
//! a path. The only file that opens a `gix::Repository` (`config_write` edits the config of one).
//!
//! A repository is reopened for each operation (cheap) instead of kept, so a commit made by the
//! user's own `git` between two calls is always seen and nothing here is shared between threads.
//!
//! Commits are written the way `git` would: blobs, a tree edited from HEAD's, the commit on
//! `HEAD`, then the index updated for the committed paths (with their stat data, so the next
//! status does not rehash the vault). Only the paths given are committed; everything else in the
//! index and the working tree stays as it was.

use super::lfs::{self, Lfs, Pointer};
use super::location::{self, Kind, Location};
use super::message::{self, Change, Message};
use super::served::{self, Hidden};
use super::signing::{self, Signing};
use super::transport::Exec;
use crate::features::HostKind;
use gix::bstr::{BStr, BString, ByteSlice};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("not a git repository")]
    NotARepo,
    /// No name and email resolved the way `git commit` resolves them: nothing is guessed.
    #[error("Set your git name and email: git config --global user.name \"Your Name\" and git config --global user.email you@example.com")]
    NoIdentity,
    /// The same of a server's repository, where git's own advice names the wrong machine.
    #[error("Set a name and email for the server's versions")]
    NoServerIdentity,
    /// A merge, rebase, cherry-pick, revert or bisect is in progress, or HEAD is detached: Writer
    /// never commits then (its commit would land in the middle of the user's operation).
    #[error("Version history is paused: {0}")]
    Operation(String),
    #[error("{0}")]
    Git(String),
    /// Commits are signed (the configuration says so) and could not be: no commit is made.
    /// `details` is the signer's sanitized message, for the log and "Details".
    #[error("Signing failed: unlock your key")]
    Signing { details: String },
    /// The commit's time budget ran out before it was made: nothing was committed and no signer
    /// was asked. Not a failure of the signer.
    #[error("The save ran out of time")]
    OutOfTime,
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// A signing failure as the engine's error.
fn sign_error(e: signing::SignError) -> Error {
    Error::Signing { details: e.details }
}

/// An error of gix. On a headless host its words are not passed on: they can quote the file gix
/// read, which the agent may have made a link to one of the host's own.
pub(super) fn git<E: std::fmt::Display>(e: E) -> Error {
    if HostKind::running() == HostKind::Host {
        return Error::Git("the repository could not be read".into());
    }
    Error::Git(e.to_string())
}

/// What is said of a vault's rule file that is too large to read ([`rules_too_large`]).
pub const RULES_TOO_LARGE: &str =
    "A .gitignore or .gitattributes in the vault is too large to read: nothing is saved until it is smaller";

/// Is `e` that of a rule file over the limit (`served::rules_at`)?
pub fn rules_too_large(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::FileTooLarge
}

pub type Result<T> = std::result::Result<T, Error>;

/// Why a folder git does not trust gets no commit.
const UNTRUSTED: &str = "This folder is not trusted by git (safe.directory)";

/// A resolved author or committer, as `git var GIT_AUTHOR_IDENT` names it (without the date).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub name: String,
    pub email: String,
}

/// The author and committer a commit would get.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identities {
    pub author: Identity,
    pub committer: Identity,
}

/// What [`Repo::baselines_at`] can vouch for about one path of a commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BaselineAt {
    /// The file's bytes there (never more than the reader's cap; the reader decides whether they
    /// are text).
    Bytes(Vec<u8>),
    /// The commit has no such file, under any spelling of its name, and git does not ignore it.
    Absent,
    /// Anything else: a folder, a link, over the cap, an LFS object not here, a conversion between
    /// blob and file, a path git ignores or does not version.
    Unknown,
}

/// A name as a case-insensitive or normalizing file system would compare it.
pub(crate) fn fold_name(name: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    name.nfc().collect::<String>().to_lowercase()
}

/// Is `rel`, or a folder above it, excluded by the ignore rules? An error reads as ignored.
fn ignored(stack: &mut gix::AttributeStack<'_>, rel: &str) -> bool {
    let parts: Vec<&str> = rel.split('/').collect();
    (1..=parts.len()).any(|n| {
        let mode = if n == parts.len() {
            gix::index::entry::Mode::FILE
        } else {
            gix::index::entry::Mode::DIR
        };
        match stack.at_entry(parts[..n].join("/").as_str(), Some(mode)) {
            Ok(platform) => platform.is_excluded(),
            Err(_) => true,
        }
    })
}

/// What one pass over the working tree found, against a commit.
struct Scan {
    changes: Vec<Change>,
    /// Over the size limit, not versioned.
    too_large: Vec<String>,
    /// Entries on disk that are not regular files (a symlink).
    non_files: Vec<String>,
    /// LFS-covered files that are still a pointer on disk.
    pointers: Vec<String>,
    /// Files a host may not read ([`served::closed`]): in no change, whatever they hold.
    closed: Vec<String>,
    /// What a host's scan met that no version will hold.
    hidden: Hidden,
}

/// Is a versioned file one only the user (or their agent) makes: a note, a chat, a setting of
/// Obsidian's? Not the rule files and what else Writer writes into a vault by itself, which would be in
/// an empty one again.
fn of_the_user(rel: &str) -> bool {
    let top = rel.split('/').next().unwrap_or(rel);
    let writers = [
        super::ignore::FILE,
        lfs::ATTRIBUTES_FILE,
        ".writer",
        ".agents",
        ".claude",
    ];
    message::is_chat_note(rel) || !(writers.contains(&top) || super::ignore::device_local(rel))
}

/// How much of a version [`Repo::is_there`] asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Share {
    One,
    Half,
}

/// One commit of the history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEntry {
    pub id: String,
    /// Seconds since the epoch (the committer time).
    pub time: i64,
    pub message: message::Parsed,
}

/// What a commit did to one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionKind {
    Add,
    Edit,
    Delete,
    /// Moved (and maybe edited) from another path.
    Move,
}

/// One version of a file: a commit that changed it, the blobs on either side by id (read them
/// with [`Repo::blob`]). Newer commits come first in a list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub id: String,
    pub time: i64,
    pub message: message::Parsed,
    /// The file's path in this commit (the new path of a move; the path a delete removed).
    pub path: String,
    /// A move's old path.
    pub from: Option<String>,
    pub kind: VersionKind,
    pub before: Option<String>,
    pub after: Option<String>,
}

/// A file that was removed from the vault and is not there now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deleted {
    pub path: String,
    /// The commit that removed it.
    pub id: String,
    pub time: i64,
}

/// How a file goes into a commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Via {
    Plain,
    /// As an LFS pointer; `needs_line`: no attribute rule covers it yet, the managed block of
    /// `.gitattributes` gets a line for it in the same commit.
    Pointer {
        needs_line: bool,
    },
}

#[cfg(test)]
thread_local! {
    /// The files this thread hashed to compare them with a blob.
    pub(super) static HASHED: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub struct Repo {
    root: PathBuf,
    repo: gix::Repository,
    /// The LFS settings this operation runs under ([`Repo::with_lfs`]; off unless set).
    lfs: Lfs,
    /// Does any `.gitattributes` name the LFS filter? Looked up once, forgotten when Writer
    /// rewrites the managed block.
    lfs_rules: std::cell::Cell<Option<bool>>,
    /// Where git children run for signing ([`Repo::with_exec`]); a short-lived runner with no scope
    /// of its own when unset, like the identity lookup.
    exec: Option<Exec>,
}

/// The attribute rules of the vault's `.gitattributes` files.
enum Rules<'r> {
    /// Every file git reads, through gix: the root and nested ones, `info/attributes`, the global.
    Gix(Box<gix::AttributeStack<'r>>),
    /// A served vault's, read without gix.
    Served(served::Attributes),
}

impl Rules<'_> {
    /// Does `hit` hold for one of the attributes `wanted` as the rules set them for `rel`? `None` when
    /// they cannot be read.
    fn any(
        &mut self,
        rel: &str,
        wanted: &[&str],
        hit: impl Fn(&str, gix::attrs::StateRef<'_>) -> bool,
    ) -> Option<bool> {
        let out = match self {
            Rules::Served(rules) => rules.of(rel, wanted),
            Rules::Gix(stack) => {
                let mut out = stack.selected_attribute_matches(wanted.iter().copied());
                stack
                    .at_entry(rel, Some(gix::index::entry::Mode::FILE))
                    .ok()?
                    .matching_attributes(&mut out);
                out
            }
        };
        let found = out
            .iter_selected()
            .any(|m| hit(m.assignment.name.as_str(), m.assignment.state));
        Some(found)
    }

    /// Does an attribute rule send `rel` through the `lfs` filter?
    fn covers(&mut self, rel: &str) -> bool {
        self.any(rel, &["filter"], |_, state| {
            state.as_bstr().is_some_and(|v| v == "lfs")
        })
        .unwrap_or(false)
    }

    /// Does git convert the file at `rel` between the blob and the working tree: `text`, `eol`,
    /// `crlf`, `ident`, `working-tree-encoding` set to anything but off, or a `filter` that is not
    /// `lfs` (an LFS file is handled by its pointer)?
    fn converts(&mut self, rel: &str) -> bool {
        use gix::attrs::StateRef;
        let wanted = [
            "text",
            "eol",
            "crlf",
            "ident",
            "working-tree-encoding",
            "filter",
        ];
        self.any(rel, &wanted, |name, state| match (name, state) {
            (_, StateRef::Unspecified | StateRef::Unset) => false,
            ("filter", StateRef::Value(v)) => v.as_bstr() != "lfs",
            _ => true,
        })
        .unwrap_or(true)
    }
}

/// How many commits of the branch are looked at for a signature (the suggestion to sign).
const SIGNED_LOOKBACK: usize = 20;

#[cfg(test)]
thread_local! {
    /// The one seam of where the engine reads git's global and system config in a test build:
    /// on by default, so a test reads only the repository's own config, never the user's (`HOME`,
    /// `XDG_CONFIG_HOME`, the system config, `GIT_*`) and never signs through their agent. Off
    /// only in a hermetic child process ([`super::test_child`]), whose own environment is a
    /// temporary `HOME`. A thread-local, so a test that sets it affects no other.
    pub(crate) static ISOLATED: std::cell::Cell<bool> =
        std::cell::Cell::new(super::test_child::arg().is_none());
    /// The runner a repository without its own signs through in a test (a temporary `HOME`, a fake
    /// signer on `PATH`): isolated repositories otherwise never ask the installed git.
    pub(crate) static TEST_EXEC: std::cell::RefCell<Option<Exec>> = const { std::cell::RefCell::new(None) };
}

/// A git installation's config file and which source of git's config it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum InstallConfig {
    /// A Homebrew `<prefix>/etc/gitconfig`: that installation's *system* config (git built with
    /// `--sysconfdir=<prefix>/etc` never reads `/etc/gitconfig`), so it replaces the system path.
    System(PathBuf),
    /// Apple's `<developer>/usr/share/git-core/gitconfig`: the installation's own config, read
    /// beside (before) the system one.
    Installation(PathBuf),
}

#[cfg(test)]
thread_local! {
    /// Tests never look for the machine's git installation config (it would leak into them): only
    /// the one a test names.
    pub(crate) static INSTALL_CONFIG: std::cell::RefCell<Option<InstallConfig>> = const { std::cell::RefCell::new(None) };
}

/// Where the config of a git installation lives (Homebrew's `etc/gitconfig`, Apple's
/// `share/git-core/gitconfig`), worked out from the path of the program alone: gix runs no
/// `git` to find it (a Dock-launched app has `/usr/bin` first on its `PATH`, and Apple's shim
/// there opens an install dialog when the developer tools are missing).
///
/// `found` is the program as looked up, `resolved` the same with its symlinks followed,
/// `selected` the developer directory `xcode-select` points at (`None`: the Command Line Tools). A
/// Homebrew `bin/git` resolves into `<prefix>/Cellar/git/<version>/bin/git`, whose config is
/// `<prefix>/etc/gitconfig`, its system config ([`InstallConfig::System`]); an Apple one is
/// `<developer>/usr/bin/git` with `<developer>/usr/share/git-core/gitconfig`
/// ([`InstallConfig::Installation`]); the macOS `/usr/bin/git` shim runs whatever developer
/// directory is selected, so it stands for that one. Linux's `/usr/bin/git` has none of its own
/// (`/etc/gitconfig` is the system config, read as such). The caller checks that the file exists.
pub(super) fn installation_config_of(
    found: &Path,
    resolved: &Path,
    macos: bool,
    selected: Option<&Path>,
) -> Option<InstallConfig> {
    const APPLE: &str = "usr/share/git-core/gitconfig";
    if macos && found == Path::new("/usr/bin/git") {
        let developer = selected.unwrap_or(Path::new("/Library/Developer/CommandLineTools"));
        return Some(InstallConfig::Installation(developer.join(APPLE)));
    }
    let parts: Vec<_> = resolved.components().collect();
    if let Some(at) = parts.iter().position(|c| c.as_os_str() == "Cellar") {
        let prefix: PathBuf = parts[..at].iter().collect();
        return Some(InstallConfig::System(prefix.join("etc/gitconfig")));
    }
    // `.../<Developer or CommandLineTools>/usr/bin/git`
    let n = parts.len();
    if n >= 4
        && parts[n - 2].as_os_str() == "bin"
        && parts[n - 3].as_os_str() == "usr"
        && matches!(
            parts[n - 4].as_os_str().to_str(),
            Some("Developer" | "CommandLineTools")
        )
    {
        let developer: PathBuf = parts[..n - 3].iter().collect();
        return Some(InstallConfig::Installation(developer.join(APPLE)));
    }
    None
}

/// The installation config of the `git` Writer finds (`plugin_env::which`, the login shell's
/// `PATH` and the standard dirs), `None` when there is none to read. Asked once. The selected
/// developer directory is read from the `xcode-select` link, never by starting a process.
fn installation_config() -> Option<InstallConfig> {
    #[cfg(test)]
    return INSTALL_CONFIG.with(|c| c.borrow().clone());
    #[cfg(not(test))]
    {
        static FOUND: std::sync::OnceLock<Option<InstallConfig>> = std::sync::OnceLock::new();
        FOUND
            .get_or_init(|| {
                let found = crate::plugin_env::which("git").ok().flatten()?;
                let resolved = found.canonicalize().unwrap_or_else(|_| found.clone());
                let selected = std::fs::read_link("/var/db/xcode_select_link").ok();
                let config = installation_config_of(
                    &found,
                    &resolved,
                    cfg!(target_os = "macos"),
                    selected.as_deref(),
                )?;
                let (InstallConfig::System(p) | InstallConfig::Installation(p)) = &config;
                p.is_file().then_some(config)
            })
            .clone()
    }
}

/// How every repository of the engine is opened: gix's defaults plus the installation config when
/// there is one, as an explicit path (so gix never runs `git` to look for it); one option set for
/// the identity, the config writes and the status reads.
///
/// On a headless host ([`Kind::ReadOnly`]) no config names a program (`filter.<name>.clean`, a signer, an external diff):
/// the repository's own is the agent's to write, so gix trusts no section of it
/// ([`of_the_machine`]), and an attribute the agent writes would call up a filter the machine
/// defines (`filter=lfs`), so the machine's (the system's, the user's, the environment's) is not
/// read at all. What it holds is for commits, and none is made there ([`Location::writable`]).
///
/// A host's own repository ([`Kind::Private`]) holds what Writer wrote and nothing else, so its config
/// is the one that counts, and the machine's still is not read. Trust is stated, not asked: gix
/// lowers it for a work tree of another user (a mounted vault), drops `core.worktree` with the rest of
/// the config, and would take the folder beside the git dir for the work tree. Who may write the git
/// dir is checked before ([`Location::check_private`]), and that the work tree is the vault after
/// ([`open_gix`]).
fn open_options(kind: Kind) -> gix::open::Options {
    match kind {
        Kind::Vault => machine_options(),
        Kind::ReadOnly => gix::open::Options::isolated().filter_config_section(of_the_machine),
        Kind::Private => {
            gix::open::Options::isolated().with_enforced_trust(Some(gix::sec::Trust::Full))
        }
    }
}

/// Does a config section come from this machine (the system's, the user's, the environment's) and
/// not from the repository (`.git/config`, `config.worktree`)?
fn of_the_machine(meta: &gix::config::file::Metadata) -> bool {
    meta.source.kind() != gix::config::source::Kind::Repository
}

fn machine_options() -> gix::open::Options {
    #[cfg(test)]
    if ISOLATED.with(|i| i.get()) {
        return gix::open::Options::isolated();
    }
    let mut options = gix::open::Options::default();
    match installation_config() {
        Some(InstallConfig::System(path)) => options = options.system_config_path(path),
        Some(InstallConfig::Installation(path)) => {
            let mut permissions = gix::open::Permissions::default();
            // the source is only read when this is set; with a path given it never runs git
            permissions.config.git_binary = true;
            options = options
                .permissions(permissions)
                .git_installation_config_path(path);
        }
        None => {}
    }
    options
}

/// On a headless host the repository must be a plain one: `.git` is a folder of the vault, not a
/// link or a file that names another place, it names no other common folder and no other object store,
/// and the files gix reads whole are files. gix opens them by path and would read whatever a link
/// leads to.
fn plain_repository(dir: &Path) -> Result<()> {
    let refused =
        || Error::Git("this repository is not a plain one; Writer does not open it".into());
    crate::open_folder::Folder::open(dir).map_err(|_| refused())?;
    let kind = |name: &str| std::fs::symlink_metadata(dir.join(name)).ok();
    let plain = ["HEAD", "config", "config.worktree", "index", "packed-refs"]
        .iter()
        .all(|name| kind(name).is_none_or(|m| m.is_file()))
        && ["objects", "refs", "logs", "info"]
            .iter()
            .all(|name| kind(name).is_none_or(|m| m.is_dir()));
    let elsewhere = ["commondir", "objects/info/alternates"];
    if plain && elsewhere.iter().all(|name| kind(name).is_none()) {
        Ok(())
    } else {
        Err(refused())
    }
}

/// The one place a repository is opened: every read and write of the engine goes through it (and
/// [`Repo::init`], which makes one first).
pub(super) fn open_gix(root: &Path) -> Result<gix::Repository> {
    let at = location::of(root);
    let repo = match at.kind {
        Kind::Private => return open_private(root, &at),
        Kind::ReadOnly => {
            plain_repository(&at.git_dir)?;
            gix::open_opts(root, open_options(at.kind)).map_err(git)?
        }
        Kind::Vault => gix::open_opts(root, open_options(at.kind)).map_err(git)?,
    };
    #[cfg(test)]
    let repo = if ISOLATED.with(|i| i.get()) {
        with_test_global(repo)
    } else {
        repo
    };
    Ok(repo)
}

/// A host's own repository of the vault at `root`. It must say that its work tree is that vault: one
/// that says anything else (or nothing: gix then takes the folder the git dir is in) would have
/// Writer compare, commit and write another folder.
fn open_private(root: &Path, at: &Location) -> Result<gix::Repository> {
    at.check_private()?;
    let repo = gix::open_opts(at.git_dir.as_path(), open_options(at.kind)).map_err(git)?;
    let tree = root.canonicalize()?;
    if repo.workdir().is_none_or(|dir| dir != tree) {
        return Err(Error::Git(
            "the server's own repository is not of this vault".into(),
        ));
    }
    Ok(repo)
}

/// Makes the host's own repository of the vault at `root`: made whole beside its place and given it
/// by one rename, so a start that is cut short leaves none.
fn init_private(root: &Path, at: &Location) -> Result<()> {
    let base = at.private().ok_or(Error::NotARepo)?;
    let fresh = base.join(Location::fresh_name());
    crate::open_folder::create_dir(&fresh)?;
    let made = (|| -> Result<()> {
        let repo: gix::Repository = gix::ThreadSafeRepository::init_opts(
            &fresh,
            gix::create::Kind::WithWorktree,
            Default::default(),
            open_options(at.kind),
        )
        .map_err(git)?
        .into();
        let path = repo.config_path(gix::config::Source::Local).map_err(git)?;
        let mut config = repo.config_file_mut(path).map_err(git)?;
        let mut core = config
            .section_mut_or_create_new("core", None)
            .map_err(git)?;
        let tree = root.canonicalize()?;
        core.set("bare", "false").map_err(git)?;
        let tree = gix::path::into_bstr(tree).map_err(git)?;
        core.set("worktree", tree).map_err(git)?;
        config.commit().map_err(git)?;
        crate::open_folder::rename(&Location::made_in(&fresh), &at.git_dir)?;
        Ok(())
    })();
    let _ = crate::open_folder::remove_tree(&fresh);
    made
}

/// Test-only: a test's global git config (`GIT_CONFIG_GLOBAL` of its runner), which an isolated
/// open does not read, appended to the repository's configuration. Not a faithful copy of gix's
/// loading: no includes, and the last value of a key only. Production opens through
/// [`open_options`], which reads the system and global files.
#[cfg(test)]
fn with_test_global(mut repo: gix::Repository) -> gix::Repository {
    let global = TEST_EXEC.with(|e| e.borrow().as_ref().and_then(|x| x.var("GIT_CONFIG_GLOBAL")));
    let Some(path) = global else { return repo };
    let file = gix::config::File::from_path_no_includes(path.into(), gix::config::Source::User)
        .expect("a readable test config");
    let mut lines = Vec::new();
    for section in file.sections() {
        let header = section.header();
        let mut name = header.name().to_string();
        if let Some(sub) = header.subsection_name() {
            name = format!("{name}.{sub}");
        }
        for key in section.body().value_names() {
            let value = section.body().value(key.as_str()).expect("a value");
            lines.push(format!("{name}.{key}={value}"));
        }
    }
    let mut snapshot = repo.config_snapshot_mut();
    snapshot
        .append_config(lines, gix::config::Source::User)
        .expect("valid test config");
    snapshot.commit().expect("applied");
    repo
}

fn identity<E: std::fmt::Display>(
    sig: Option<std::result::Result<gix::actor::SignatureRef<'_>, E>>,
) -> Result<Identity> {
    match sig {
        Some(Ok(s)) if !s.name.is_empty() && !s.email.is_empty() => Ok(Identity {
            name: s.name.to_str_lossy().into_owned(),
            email: s.email.to_str_lossy().into_owned(),
        }),
        Some(Err(e)) => Err(git(e)),
        _ => Err(Error::NoIdentity),
    }
}

fn rel_of(p: &BStr) -> String {
    p.to_str_lossy().into_owned()
}

/// Who commits outside of any repository: the user's own configuration, without what only holds for
/// one folder (`includeIf`). `None` when it does not say.
pub fn global_identity() -> Option<Identity> {
    let config = global_config()?;
    let text = |keys: [&str; 2]| {
        let found = keys.into_iter().find_map(|key| config.string(key));
        found
            .map(|v| v.to_str_lossy().trim().to_string())
            .filter(|v| !v.is_empty())
    };
    Some(Identity {
        name: text(["author.name", "user.name"])?,
        email: text(["author.email", "user.email"])?,
    })
}

fn global_config() -> Option<gix::config::File> {
    // (a test reads the file it names, never the user's: as for a repository)
    #[cfg(test)]
    if ISOLATED.with(|i| i.get()) {
        let global =
            TEST_EXEC.with(|e| e.borrow().as_ref().and_then(|x| x.var("GIT_CONFIG_GLOBAL")));
        let source = gix::config::Source::User;
        return gix::config::File::from_path_no_includes(global?.into(), source).ok();
    }
    gix::config::File::from_globals().ok()
}

impl Repo {
    /// The repository whose working tree is exactly `root` (never one above it), if there is one.
    pub fn open(root: &Path) -> Result<Option<Repo>> {
        let at = location::of(root);
        // one that is only shown is read as data (`served::clone_remote`): gix would open what the
        // agent put in it
        if !at.exists() || at.only_shown() {
            return Ok(None);
        }
        let repo = open_gix(root)?;
        Ok(Some(Repo {
            root: root.to_path_buf(),
            repo,
            lfs: Lfs::OFF.of(at.kind),
            lfs_rules: Default::default(),
            exec: None,
        }))
    }

    /// [`Repo::open`] under these LFS settings.
    pub fn open_with(root: &Path, lfs: Lfs) -> Result<Option<Repo>> {
        Ok(Repo::open(root)?.map(|r| r.with_lfs(lfs)))
    }

    /// `git init` in `root` (through gix: no `git` binary needed), or the repository already there.
    pub fn init(root: &Path) -> Result<Repo> {
        if let Some(repo) = Repo::open(root)? {
            return Ok(repo);
        }
        let at = location::of(root);
        at.writable()?;
        if at.kind == Kind::Private {
            init_private(root, &at)?;
        } else {
            // through the one option set, so init reads the same global and system config as every
            // open
            gix::ThreadSafeRepository::init_opts(
                root,
                gix::create::Kind::WithWorktree,
                Default::default(),
                open_options(at.kind),
            )
            .map_err(git)?;
        }
        Ok(Repo {
            root: root.to_path_buf(),
            repo: open_gix(root)?,
            lfs: Lfs::OFF.of(at.kind),
            lfs_rules: Default::default(),
            exec: None,
        })
    }

    /// The same repository under these LFS settings: files above the threshold are committed as
    /// pointers (enabled), or not versioned at all (disabled; a file already in LFS stays there
    /// either way). The settings are the caller's, never read here.
    pub fn with_lfs(mut self, lfs: Lfs) -> Repo {
        self.lfs = lfs.of(location::of(&self.root).kind);
        self
    }

    /// The same repository whose children (the signer, a default key command) run through `exec`: the sync passes its
    /// scope's runner, tests a temporary `HOME`.
    pub fn with_exec(mut self, exec: Exec) -> Repo {
        self.exec = Some(exec);
        self
    }

    /// Where a git child runs: the runner given, else one with no scope; none in a test that
    /// isolated the repository from the user's configuration (as for [`Repo::identities`]).
    pub(super) fn git_exec(&self) -> Option<Exec> {
        if let Some(exec) = &self.exec {
            return Some(exec.clone());
        }
        #[cfg(test)]
        if let Some(exec) = TEST_EXEC.with(|e| e.borrow().clone()) {
            return Some(exec);
        }
        #[cfg(test)]
        if ISOLATED.with(|i| i.get()) {
            return None;
        }
        Some(Exec::new(crate::features::scope::Spawner::detached()))
    }

    /// Whether the configuration says commits are signed (`commit.gpgSign`), failing closed:
    /// unset is off; a value that is not a boolean, or a repository git does not fully trust (not
    /// owned by the current user, no `safe.directory`: gix then leaves the repository's own
    /// configuration out, and `commit.gpgSign` set there would read as unset), is an error and
    /// the caller makes no commit (never an unsigned one because the question could not be
    /// answered).
    fn signing_on(&self) -> std::result::Result<bool, signing::SignError> {
        if !self.trusted() {
            return Err(signing::SignError::new(UNTRUSTED));
        }
        self.commit_gpgsign()
    }

    /// Whether a commit here would run a signer: signing on, or not knowable (which a commit
    /// refuses, so it counts as on).
    pub fn signs_commits(&self) -> bool {
        self.signing_on().unwrap_or(true)
    }

    fn trusted(&self) -> bool {
        self.repo.git_dir_trust() == gix::sec::Trust::Full
    }

    /// `commit.gpgSign`, trust already checked by the caller.
    fn commit_gpgsign(&self) -> std::result::Result<bool, signing::SignError> {
        match self.repo.config_snapshot().try_boolean("commit.gpgSign") {
            Ok(on) => Ok(on.unwrap_or(false)),
            Err(_) => Err(signing::SignError::new("unreadable commit.gpgsign")),
        }
    }

    /// The settings a signing key resolves from: pure reads, nothing runs (`gpg.format`,
    /// `user.signingkey`, `gpg.ssh.defaultKeyCommand`; never `commit_signing_options`, which
    /// runs a default key command).
    fn key_settings(&self) -> signing::KeySettings {
        signing::KeySettings {
            format: self.config_string("gpg.format"),
            key: self.config_string("user.signingkey"),
            key_command: self.config_command("gpg.ssh.defaultKeyCommand"),
        }
    }

    /// Whether a signing key resolves here ([`signing::KeySettings::resolves`]).
    pub fn signing_key_resolves(&self) -> bool {
        self.key_settings().resolves()
    }

    /// The signer, as gix resolves it from the configuration (the options of
    /// `Commit::sign`). gix never runs a `gpg.ssh.defaultKeyCommand` here: when an ssh signer has
    /// no key and the command is set, Writer runs it through `exec` (bounded, cancelable) and gix
    /// is given its first line as `user.signingkey`, in memory.
    pub(crate) fn signer_spec(
        &self,
        exec: &Exec,
    ) -> std::result::Result<signing::Signer, signing::SignError> {
        use gix::objs::signature::Format;
        // trust was checked once, by `signer()`, whose runner this is
        let mut repo = self.repo.clone();
        let settings = self.key_settings();
        let ssh = settings.format.as_deref() == Some("ssh");
        let no_key = settings.key.as_deref().is_none_or(str::is_empty);
        if let (true, true, Some(command)) = (ssh, no_key, settings.key_command.as_deref()) {
            let key = signing::default_key(exec, &self.root, command)?;
            if gix::objs::signature::sign::is_literal_ssh_key(key.as_bytes()).is_none() {
                return Err(signing::SignError::new(
                    "The default key command did not print a public key",
                ));
            }
            let mut snapshot = repo.config_snapshot_mut();
            // the typed key, not config text: a `#`, `;` or `"` in the key's comment is not syntax
            snapshot
                .set_value(&gix::config::tree::User::SIGNING_KEY, key.as_str())
                .map_err(|e| signing::SignError::from_text(&e.to_string(), &self.root))?;
            snapshot
                .commit()
                .map_err(|e| signing::SignError::from_text(&e.to_string(), &self.root))?;
        }
        let options = repo
            .commit_signing_options()
            .map_err(|e| signing::SignError::from_text(&e.to_string(), &self.root))?;
        let literal = options
            .signing_key
            .to_str()
            .and_then(|k| gix::objs::signature::sign::is_literal_ssh_key(k.as_bytes()));
        let key = match (options.format, literal) {
            (Format::Ssh, Some(bytes)) => signing::Key::Literal(bytes.to_vec()),
            _ => signing::Key::Id(options.signing_key.clone()),
        };
        Ok(signing::Signer {
            format: match options.format {
                Format::OpenPgp => signing::Format::OpenPgp,
                Format::X509 => signing::Format::X509,
                Format::Ssh => signing::Format::Ssh,
            },
            program: options.program,
            args: options.program_arguments,
            key,
            env: options.environment,
        })
    }

    /// The runner commits are signed through, `None` when the configuration says they are not:
    /// the unsigned path is unchanged then. Fails closed: a folder git does not trust is
    /// [`Error::Operation`] (the repository's own configuration would be ignored, so "signing
    /// off" could not be believed), and an unreadable `commit.gpgSign` or signing on with no
    /// runner is [`Error::Signing`]. Asked once per commit, and once per replay.
    pub(crate) fn signer(&self) -> Result<Option<Exec>> {
        if !self.trusted() {
            return Err(Error::Operation(UNTRUSTED.into()));
        }
        if !self.commit_gpgsign().map_err(sign_error)? {
            return Ok(None);
        }
        match self.git_exec() {
            Some(exec) => Ok(Some(exec)),
            None => Err(sign_error(signing::SignError::new(
                "no runner for the signer",
            ))),
        }
    }

    /// What the configuration says about signing here, and whether recent commits are signed.
    pub fn signing(&self) -> Signing {
        Signing {
            on: self.signing_on().unwrap_or(false),
            key: self.signing_key_resolves(),
            signed_history: self.signed_among_recent(SIGNED_LOOKBACK),
        }
    }

    /// `commit` with its signature header: the commit's bytes without one are signed by the
    /// configured signer through `exec` ([`signing::sign`]) and the signature is inserted after
    /// the committer (`gpgsig`, `gpgsig-sha256` for sha256), replacing any other. The name and
    /// email are checked first: refused, never cleaned.
    pub(crate) fn sign_commit(
        &self,
        exec: &Exec,
        mut commit: gix::objs::Commit,
    ) -> Result<gix::objs::Commit> {
        use gix::objs::WriteTo;
        let signer = self.signer_spec(exec).map_err(sign_error)?;
        let field = gix::objs::commit::signature_field_name(commit.tree.kind());
        commit.extra_headers.retain(|(name, _)| name != field);
        let mut payload = Vec::new();
        // gix refuses a name or email with `<`, `>` or a line break: refused, never cleaned
        commit
            .write_to(&mut payload)
            .map_err(|e| sign_error(signing::SignError::from_text(&e.to_string(), &self.root)))?;
        let signature = signing::sign(exec, &self.root, &signer, &payload).map_err(sign_error)?;
        commit.extra_headers.push((field.into(), signature.into()));
        Ok(commit)
    }

    /// Whether commit `id` carries a signature (`gpgsig`, or `gpgsig-sha256`).
    pub fn is_signed(&self, id: &str) -> bool {
        let Ok(id) = gix::ObjectId::from_hex(id.as_bytes()) else {
            return false;
        };
        self.repo
            .find_commit(id)
            .ok()
            .and_then(|c| {
                c.decode().ok().map(|d| {
                    d.extra_headers
                        .iter()
                        .any(|(k, _)| *k == "gpgsig" || *k == "gpgsig-sha256")
                })
            })
            .unwrap_or(false)
    }

    /// Whether any of the last `n` commits on HEAD's first-parent line carries a signature.
    fn signed_among_recent(&self, n: usize) -> bool {
        let Ok(head) = self.repo.head_id() else {
            return false;
        };
        let mut id = head.detach();
        for _ in 0..n {
            if self.is_signed(&id.to_string()) {
                return true;
            }
            let Ok(commit) = self.repo.find_commit(id) else {
                return false;
            };
            let Ok(decoded) = commit.decode() else {
                return false;
            };
            let next = decoded.parents().next();
            match next {
                Some(parent) => id = parent,
                None => return false,
            }
        }
        false
    }

    /// The repository's common git directory (`.git`, or the main repository's for a linked
    /// worktree): where `lfs/` lives.
    pub fn common_dir(&self) -> &Path {
        self.repo.common_dir()
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Author and committer as `git commit` resolves them, through gix (no `git` binary): the
    /// environment, the repository's config with `include` and `includeIf`, the global, XDG and
    /// system config. `None` for either is [`Error::NoIdentity`]: nothing is invented (gix never
    /// guesses a name from the system user and the host).
    pub fn identities(&self) -> Result<Identities> {
        self.identities_via_gix().map_err(|e| match e {
            Error::NoIdentity if location::hosted(&self.root) => Error::NoServerIdentity,
            e => e,
        })
    }

    /// git matches `includeIf "gitdir:"` against the resolved path of the repository, gix against
    /// the path as given: so the resolved path is tried first and the given one second, which
    /// agrees with git through a symlink.
    pub(crate) fn identities_via_gix(&self) -> Result<Identities> {
        let of = |repo: &gix::Repository| -> Result<Identities> {
            Ok(Identities {
                author: identity(repo.author())?,
                committer: identity(repo.committer())?,
            })
        };
        if let Ok(real) = self.root.canonicalize() {
            if real != self.root {
                if let Ok(repo) = open_gix(&real) {
                    if let Ok(ids) = of(&repo) {
                        return Ok(ids);
                    }
                }
            }
        }
        of(&self.repo)
    }

    pub fn has_commits(&self) -> bool {
        self.repo.head_id().is_ok()
    }

    /// The committer time of HEAD, `None` with no commit.
    pub fn last_commit_time(&self) -> Option<i64> {
        self.repo.head_commit().ok()?.time().ok().map(|t| t.seconds)
    }

    fn head_tree(&self) -> Option<gix::Tree<'_>> {
        self.repo.head_commit().ok()?.tree().ok()
    }

    fn head_blob(&self, tree: Option<&gix::Tree<'_>>, rel: &str) -> Option<gix::ObjectId> {
        let entry = tree?.lookup_entry_by_path(rel).ok()??;
        entry.mode().is_blob().then(|| entry.object_id())
    }

    /// Is this blob an LFS pointer? Only a small blob is read.
    fn pointer_in(&self, id: gix::ObjectId) -> Option<Pointer> {
        let header = self.repo.find_header(id).ok()?;
        if header.size() > 1024 {
            return None;
        }
        Pointer::parse(&self.repo.find_object(id).ok()?.data)
    }

    /// Does any `.gitattributes` name the LFS filter at all? (The root file, nested ones in the
    /// index, `info/attributes`.) Cheap, and what keeps a vault without LFS from building an
    /// attribute stack.
    fn lfs_attributes_present(&self) -> bool {
        if let Some(known) = self.lfs_rules.get() {
            return known;
        }
        let names = |t: &str| t.contains("filter=lfs");
        let read = |rel: &str| super::read_rules(&self.root, rel).is_ok_and(|t| names(&t));
        let info = self.common_dir().join("info").join("attributes");
        let mut found =
            // only whether it has the words is kept, never what it says
            read(lfs::ATTRIBUTES_FILE) || std::fs::read_to_string(info).is_ok_and(|t| names(&t));
        if !found {
            if let Ok(index) = self.repo.index_or_empty() {
                found = index.entries().iter().any(|e| {
                    let path = e.path(&index);
                    path.ends_with(lfs::ATTRIBUTES_FILE.as_bytes()) && read(&rel_of(path))
                });
            }
        }
        self.lfs_rules.set(Some(found));
        found
    }

    /// The attribute rules, only when some `.gitattributes` names the LFS filter. `new`: files that
    /// are asked about and may be in no version yet.
    fn lfs_rules(&self, new: &[&str]) -> Result<Option<Rules<'_>>> {
        // (a served vault's rules are cheap to read, and a file in no version may name the filter)
        if !self.lfs.by_rule || !(self.private() || self.lfs_attributes_present()) {
            return Ok(None);
        }
        self.attribute_rules(new).map(Some)
    }

    /// The attribute rules of every `.gitattributes` git reads (one stack, shared by the LFS
    /// checks and the baseline's conversion check). `new` as in [`Self::lfs_rules`].
    fn attribute_rules(&self, new: &[&str]) -> Result<Rules<'_>> {
        let index = self.repo.index_or_empty().map_err(git)?;
        if self.private() {
            let known: Vec<String> = index
                .entries()
                .iter()
                .map(|e| rel_of(e.path(&index)))
                .collect();
            let files = known.iter().map(String::as_str).chain(new.iter().copied());
            let rules = served::Attributes::read(&self.root, files, self.case())?;
            return Ok(Rules::Served(rules));
        }
        let stack = self
            .repo
            .attributes_only(
                &index,
                gix::worktree::stack::state::attributes::Source::WorktreeThenIdMapping,
            )
            .map_err(git)?;
        Ok(Rules::Gix(Box::new(stack)))
    }

    /// Is this a host's own repository, whose vault gix opens nothing of ([`served`])?
    fn private(&self) -> bool {
        location::of(&self.root).kind == Kind::Private
    }

    /// How names compare here (`core.ignoreCase`).
    fn case(&self) -> gix::glob::pattern::Case {
        match self.repo.config_snapshot().boolean("core.ignoreCase") {
            Some(true) => gix::glob::pattern::Case::Fold,
            _ => gix::glob::pattern::Case::Sensitive,
        }
    }

    /// Does the file at `rel` go into a commit as an LFS pointer, and does the managed block need
    /// a line for it? In order: a file on disk that is itself a pointer (never downloaded) is
    /// committed as it is; a file whose version in `head` is a pointer stays in LFS (whatever the
    /// setting: LFS off never rewrites what is there, and a moved file takes its source's
    /// version as `head`); a file an attribute rule covers (the user's own `*.psd filter=lfs`, or
    /// Writer's block) is a pointer whatever its size, so git's own clean filter agrees; any
    /// other file is one when LFS is enabled and it is above the threshold (and the block gets
    /// its line).
    fn via(
        &self,
        rules: &mut Option<Rules<'_>>,
        rel: &str,
        path: &Path,
        size: u64,
        head: Option<gix::ObjectId>,
    ) -> Via {
        if lfs::file_is_pointer(path) {
            return Via::Plain;
        }
        let covered = |rules: &mut Option<Rules<'_>>| rules.as_mut().is_some_and(|r| r.covers(rel));
        if head.is_some_and(|h| self.pointer_in(h).is_some()) {
            return Via::Pointer {
                needs_line: !covered(rules),
            };
        }
        if covered(rules) {
            return Via::Pointer { needs_line: false };
        }
        if self.lfs.enabled && size > self.lfs.threshold {
            return Via::Pointer { needs_line: true };
        }
        Via::Plain
    }

    /// A file Writer does not version: above the threshold while LFS is off, with no pointer in
    /// HEAD and no rule that sends it to LFS. Where rules do not count ([`Lfs::by_rule`]) the size is
    /// asked first: of a file in LFS only what its pointer says may be there.
    fn too_large(
        &self,
        rules: &mut Option<Rules<'_>>,
        rel: &str,
        size: u64,
        head: Option<gix::ObjectId>,
    ) -> bool {
        size > self.lfs.threshold
            && !self.lfs.enabled
            && !head
                .and_then(|h| self.pointer_in(h))
                .is_some_and(|p| self.lfs.by_rule || p.size == size)
            && !rules.as_mut().is_some_and(|r| r.covers(rel))
    }

    /// Does the file at `path` hold the bytes of the blob `id`? The size is asked first, and a file is
    /// hashed as a stream: one that grew past any limit costs neither a read nor memory.
    fn is_blob(&self, path: &Path, id: gix::ObjectId) -> bool {
        let Ok(mut file) = crate::open_folder::open(path) else {
            return false;
        };
        let Ok(size) = file.metadata().map(|m| m.len()) else {
            return false;
        };
        // (a blob a partial clone does not hold has no size to ask)
        if self.repo.find_header(id).is_ok_and(|h| h.size() != size) {
            return false;
        }
        #[cfg(test)]
        HASHED.with_borrow_mut(|h| h.push(path.to_path_buf()));
        gix::objs::compute_stream_hash(
            self.repo.object_hash(),
            gix::object::Kind::Blob,
            &mut file,
            size,
            &mut gix::progress::Discard,
            &std::sync::atomic::AtomicBool::new(false),
        )
        .is_ok_and(|found| found == id)
    }

    /// Does the file on disk differ from HEAD's version `head`? An LFS file is compared with its
    /// pointer, size first: only a file of the same size is hashed.
    fn differs(
        &self,
        rules: &mut Option<Rules<'_>>,
        rel: &str,
        path: &Path,
        size: u64,
        head: gix::ObjectId,
    ) -> bool {
        match self.via(rules, rel, path, size, Some(head)) {
            Via::Plain => !self.is_blob(path, head),
            Via::Pointer { .. } => match self.pointer_in(head) {
                Some(p) => p.size != size || lfs::pointer_of_file(path).ok().as_ref() != Some(&p),
                None => true,
            },
        }
    }

    /// The pointer HEAD holds for `rel`, if its version there is an LFS pointer.
    pub fn head_pointer(&self, rel: &str) -> Option<Pointer> {
        let id = self.head_blob(self.head_tree().as_ref(), rel)?;
        self.pointer_in(id)
    }

    /// The size of a blob, from its header (nothing is read).
    pub fn blob_size(&self, id: &str) -> Option<u64> {
        let id = gix::ObjectId::from_hex(id.as_bytes()).ok()?;
        Some(self.repo.find_header(id).ok()?.size())
    }

    /// Would Writer version a file of this size at `rel`? `false` for one over the threshold
    /// while LFS is off that no pointer in HEAD and no LFS rule covers (it is "Not versioned").
    pub fn can_version(&self, rel: &str, size: u64) -> bool {
        let mut rules = self.lfs_rules(&[rel]).ok().flatten();
        let head = self.head_blob(self.head_tree().as_ref(), rel);
        !self.too_large(&mut rules, rel, size, head)
    }

    /// The pointer a blob holds, `None` when it is not a pointer file.
    pub fn pointer_of_blob(&self, id: &str) -> Option<Pointer> {
        self.pointer_in(gix::ObjectId::from_hex(id.as_bytes()).ok()?)
    }

    /// Files Writer's managed `.gitattributes` block tracks whose version in HEAD is a pointer:
    /// what the panel counts as "in LFS".
    pub fn lfs_files(&self) -> Vec<String> {
        let text = super::read_rules(&self.root, lfs::ATTRIBUTES_FILE).unwrap_or_default();
        lfs::tracked(&text)
            .into_iter()
            .filter(|rel| self.head_pointer(rel).is_some())
            .collect()
    }

    /// What is at `path`, a link itself and not what it leads to. In a vault a host serves, one that is
    /// reached through a link is not there, as for git: the agent could have linked the folder to one of
    /// the host's own.
    fn look(&self, path: &Path) -> Option<std::fs::Metadata> {
        if location::served(&self.root) {
            crate::open_folder::Folder::of(path).ok()?;
        }
        std::fs::symlink_metadata(path).ok()
    }

    /// The vault's changes against HEAD, files only: what the worktree and the index differ in,
    /// classified by comparing the file with HEAD's version. A delete and an add of the same
    /// content are one move. Sorted by path. Untracked files count unless ignored.
    pub fn changes(&self) -> Result<Vec<Change>> {
        Ok(self.changes_and_skipped()?.0)
    }

    /// [`Repo::changes`], plus the files Writer does not version: over the LFS threshold while LFS
    /// is off (a file in LFS, or one an LFS rule covers, is versioned regardless), anywhere under
    /// a `node_modules` folder, or inside a nested repository (a folder with a `.git` of its own
    /// is that repository's, never walked into). The skipped large files are listed
    /// (vault-relative) so the panel can say so.
    pub fn changes_and_skipped(&self) -> Result<(Vec<Change>, Vec<String>)> {
        let scan = self.scan(None)?;
        Ok((scan.changes, scan.too_large))
    }

    /// The paths gix's status finds the working tree and the index to differ from commit `head` in,
    /// `in_lfs` aside.
    fn differing_by_gix(
        &self,
        head: Option<&gix::Commit<'_>>,
        in_lfs: &[(String, gix::index::entry::Stat)],
    ) -> Result<BTreeSet<String>> {
        // `top`: the paths are the vault's, whatever directory the process is in
        let skip_in_gix: Vec<BString> = in_lfs
            .iter()
            .map(|(rel, _)| BString::from(format!(":(top,literal,exclude){rel}")))
            .collect();
        let mut platform = self.repo.status(gix::progress::Discard).map_err(git)?;
        if let Some(commit) = head {
            platform = platform.head_tree(commit.tree_id().map_err(git)?.detach());
        }
        let items = platform
            .untracked_files(gix::status::UntrackedFiles::Files)
            .index_worktree_rewrites(None)
            .tree_index_track_renames(gix::status::tree_index::TrackRenames::Disabled)
            .into_iter(skip_in_gix)
            .map_err(git)?;
        let mut candidates = BTreeSet::new();
        for item in items {
            let item = item.map_err(git)?;
            candidates.insert(rel_of(item.location()));
        }
        Ok(candidates)
    }

    /// The same of a served vault, by a look of Writer's own ([`served`]): what the version `head`
    /// (HEAD when `None`) holds and is not there with the stat the index took of it, and what is new.
    /// The walk that is answered too has its new files moved out.
    fn differing_without_gix(
        &self,
        head: Option<&str>,
    ) -> Result<(BTreeSet<String>, served::Walk)> {
        use gix::index::entry::{stat, Stat};
        let index = self.repo.index_or_empty().map_err(git)?;
        let (written, options) = (index.timestamp(), stat::Options::default());
        let files = self.files_at(head)?;
        let mut out = BTreeSet::new();
        for (rel, id) in &files {
            let meta = match served::look(&self.root.join(rel)) {
                // the scan says of it that it is closed
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => None,
                found => found?,
            };
            let Some(meta) = meta else {
                out.insert(rel.clone());
                continue;
            };
            let unchanged = || {
                let known = index.entry_by_path(rel.as_str().into())?;
                let now = gix::index::fs::Metadata::from_path_no_follow(&self.root.join(rel));
                let now = Stat::from_fs(&now.ok()?).ok()?;
                let same = known.id == *id
                    && !known.stat.is_racy(written, options)
                    && known.stat.matches(&now, options);
                same.then_some(())
            };
            if !meta.is_file() || unchanged().is_none() {
                out.insert(rel.clone());
            }
        }
        let case = self.case();
        let named = |rel: &str| match case {
            gix::glob::pattern::Case::Fold => fold_name(rel),
            gix::glob::pattern::Case::Sensitive => rel.to_string(),
        };
        let known: std::collections::HashSet<String> =
            files.iter().map(|(rel, _)| named(rel)).collect();
        let mut walk = served::walk(&self.root, self.served_ignores()?, &|rel| {
            known.contains(&named(rel))
        })?;
        out.extend(std::mem::take(&mut walk.new));
        Ok((out, walk))
    }

    fn served_ignores(&self) -> Result<served::Ignores<'_>> {
        let dir = self.common_dir();
        Ok(served::Ignores::new(&self.root, dir, self.case())?)
    }

    /// Every file and link of the version `rev` (HEAD's when `None`; nothing without one).
    fn files_at(&self, rev: Option<&str>) -> Result<Vec<(String, gix::ObjectId)>> {
        let Some(rev) = rev.map(String::from).or_else(|| self.head_id_string()) else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for file in self.tree_changes(None, Some(&rev))? {
            if let Some(entry) = file.after {
                let id = gix::ObjectId::from_hex(entry.id.as_bytes()).map_err(git)?;
                out.push((file.path, id));
            }
        }
        Ok(out)
    }

    /// Of the user's files ([`of_the_user`]) in the version `rev` (HEAD's when `None`): is at least the
    /// share `least` of them, and one, on disk? Yes when it holds none.
    pub(super) fn is_there(&self, rev: Option<&str>, least: Share) -> Result<bool> {
        let files = self.files_at(rev)?;
        let seen: Vec<_> = files.iter().filter(|(rel, _)| of_the_user(rel)).collect();
        let mut wanted = match least {
            Share::One => seen.len().min(1),
            Share::Half => seen.len().div_ceil(2),
        };
        let mut unknown = None;
        for (rel, _) in seen {
            if wanted == 0 {
                break;
            }
            match served::look(&self.root.join(rel)) {
                Ok(there) => wanted -= usize::from(there.is_some()),
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => unknown = Some(e),
                Err(e) => return Err(e.into()),
            }
        }
        match unknown {
            Some(e) if wanted > 0 => Err(e.into()),
            _ => Ok(wanted == 0),
        }
    }

    /// What the last look at the vault found that no version will hold, and its changes.
    pub(super) fn changes_and_hidden(&self) -> Result<(Vec<Change>, Hidden)> {
        let scan = self.scan(None)?;
        Ok((scan.changes, scan.hidden))
    }

    /// [`Repo::changes_and_skipped`] against commit `head` (HEAD when `None`: one id read once by
    /// a caller that needs the commit and the status to agree), with the other things a caller
    /// that wants to know what is *not* different has to know about.
    fn scan(&self, head: Option<&str>) -> Result<Scan> {
        let mut rules = self.lfs_rules(&[])?;
        let head_commit = head.map(|h| self.find(h)).transpose()?;
        let mut pointers: Vec<String> = Vec::new();
        // Files an LFS rule covers are kept out of gix's status: it would run the repository's
        // `filter.lfs` driver (a `git-lfs` child gix starts itself, outside the feature's scope)
        // to compare them. They are compared here instead, against their pointer.
        let mut in_lfs: Vec<(String, gix::index::entry::Stat)> = Vec::new();
        if let Some(r) = rules.as_mut() {
            let index = self.repo.index_or_empty().map_err(git)?;
            for entry in index.entries() {
                if !matches!(
                    entry.mode,
                    gix::index::entry::Mode::FILE | gix::index::entry::Mode::FILE_EXECUTABLE
                ) {
                    continue;
                }
                let rel = rel_of(entry.path(&index));
                if r.covers(&rel) {
                    if lfs::file_is_pointer(&self.root.join(&rel)) {
                        pointers.push(rel.clone());
                    }
                    in_lfs.push((rel, entry.stat));
                }
            }
        }
        let private = self.private();
        let (mut candidates, walk) = match private {
            true => self.differing_without_gix(head)?,
            false => (
                self.differing_by_gix(head_commit.as_ref(), &in_lfs)?,
                served::Walk::default(),
            ),
        };
        for (rel, stat) in &in_lfs {
            let fresh = gix::index::fs::Metadata::from_path_no_follow(&self.root.join(rel))
                .ok()
                .and_then(|m| gix::index::entry::Stat::from_fs(&m).ok())
                .is_some_and(|now| now.size == stat.size && now.mtime == stat.mtime);
            if !fresh {
                candidates.insert(rel.clone());
            }
        }
        let tree = match &head_commit {
            Some(c) => c.tree().ok(),
            None => self.head_tree(),
        };
        let mut non_files: Vec<String> = Vec::new();
        // (path, size) of files not in HEAD; (path, HEAD blob) of files gone from disk
        let mut adds: Vec<(String, u64)> = Vec::new();
        let mut deletes: Vec<(String, gix::ObjectId)> = Vec::new();
        let mut out: Vec<Change> = Vec::new();
        let mut too_large: Vec<String> = Vec::new();
        let mut closed: Vec<String> = Vec::new();
        for rel in candidates {
            let head = self.head_blob(tree.as_ref(), &rel);
            if self.left_out(&rel, head.is_some()) {
                continue;
            }
            let path = self.root.join(&rel);
            if private && served::closed(&path) {
                closed.push(rel);
                continue;
            }
            let there = self.look(&path);
            let is_dir = there.is_some() && path.is_dir();
            let meta = there.clone().filter(|m| m.is_file());
            if meta.is_none() && there.is_some() && !is_dir {
                non_files.push(rel.clone());
            }
            match (head, meta) {
                (Some(h), Some(m)) => {
                    if self.too_large(&mut rules, &rel, m.len(), head) {
                        too_large.push(rel);
                    } else if self.differs(&mut rules, &rel, &path, m.len(), h) {
                        out.push(Change::Edit(rel));
                    }
                }
                (None, Some(m)) => adds.push((rel, m.len())),
                (Some(h), None) if !is_dir => deletes.push((rel, h)),
                _ => {}
            }
        }
        // A delete and an add of the same content are one move, settled before the size limit
        // is asked: a file in LFS that was renamed stays in LFS whatever the setting. Cheap
        // first: an add is compared only with deletes of its own size (a pointer's, or the
        // blob's from its header), and read only then.
        for (to, size) in adds {
            let path = self.root.join(&to);
            let same = deletes.iter().position(|(_, h)| {
                let ptr = self.pointer_in(*h);
                let theirs = match &ptr {
                    Some(p) => Some(p.size),
                    None => self.repo.find_header(*h).ok().map(|x| x.size()),
                };
                theirs == Some(size)
                    && match &ptr {
                        Some(p) => lfs::pointer_of_file(&path).ok().as_ref() == Some(p),
                        None => self.is_blob(&path, *h),
                    }
            });
            match same {
                Some(i) => {
                    let (from, _) = deletes.remove(i);
                    out.push(Change::Move { from, to });
                }
                None if self.too_large(&mut rules, &to, size, None) => too_large.push(to),
                None => out.push(Change::Add(to)),
            }
        }
        out.extend(deletes.into_iter().map(|(rel, _)| Change::Delete(rel)));
        out.sort_by(|a, b| a.path().cmp(b.path()));
        // (a folder counts once, with what a version holds of it)
        let in_folder = |rel: &str| {
            let below = |dir: &String| rel.strip_prefix(dir.as_str());
            walk.closed
                .iter()
                .any(|dir| below(dir).is_some_and(|r| r.starts_with('/')))
        };
        let alone = closed.iter().filter(|rel| !in_folder(rel)).count();
        let hidden = Hidden {
            closed: walk.closed.len() + alone,
            ..walk.hidden
        };
        Ok(Scan {
            changes: out,
            too_large,
            non_files,
            pointers,
            closed,
            hidden,
        })
    }

    /// Every path the working tree differs from commit `head` in, or that Writer does not version
    /// or cannot compare: what [`Repo::scan`] finds (changes, a move's old path, files over the
    /// size limit), the entries on disk that are not regular files (a symlink hides what it points
    /// at), files a host may not read, LFS files that are still pointers on disk, and the index
    /// entries git is told not to look at (skip-worktree, assume-unchanged). Vault-relative. After a commit it is what the
    /// commit could not take; a path outside it is, as far as git's own comparison goes, what
    /// `head` holds.
    pub fn uncommitted_at(&self, head: &str) -> Result<BTreeSet<String>> {
        let scan = self.scan(Some(head))?;
        let mut out: BTreeSet<String> = scan.too_large.into_iter().collect();
        out.extend(scan.non_files);
        out.extend(scan.pointers);
        out.extend(scan.closed);
        for c in &scan.changes {
            out.insert(c.path().to_string());
            if let Change::Move { from, .. } = c {
                out.insert(from.clone());
            }
        }
        let index = self.repo.index_or_empty().map_err(git)?;
        for entry in index.entries() {
            if entry.flags.intersects(
                gix::index::entry::Flags::SKIP_WORKTREE | gix::index::entry::Flags::ASSUME_VALID,
            ) {
                out.insert(rel_of(entry.path(&index)));
            }
        }
        Ok(out)
    }

    /// What the history can say about each of `paths` as commit `rev` holds them, for a reader
    /// capped at `max_bytes` (see [`BaselineAt`]); the answer is positional. The attribute and
    /// ignore rules are built once for the batch. A conversion git applies between the blob and the
    /// file (line endings, `ident`, an encoding, a filter other than LFS) makes the blob not the
    /// bytes that were on disk: such a path gets [`BaselineAt::Unknown`], and every path does while
    /// `core.autocrlf` is on.
    pub fn baselines_at(&self, rev: &str, paths: &[&str], max_bytes: u64) -> Vec<BaselineAt> {
        let unknown = || vec![BaselineAt::Unknown; paths.len()];
        let Ok(commit) = self.find(rev) else {
            return unknown();
        };
        let autocrlf = self
            .config_string("core.autocrlf")
            .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "true" | "input"));
        if autocrlf {
            return unknown();
        }
        // a host writes every file as its blob holds it: nothing is converted there
        let mut rules = match self.private() {
            true => None,
            false => match self.attribute_rules(&[]) {
                Ok(rules) => Some(rules),
                Err(_) => return unknown(),
            },
        };
        let tree = commit.tree().ok();
        // built when the first missing path needs it
        let mut excludes: Option<Option<gix::AttributeStack<'_>>> = None;
        paths
            .iter()
            .map(|rel| {
                let known = self.head_blob(tree.as_ref(), rel).is_some();
                let converts = rules.as_mut().is_some_and(|r| r.converts(rel));
                if self.left_out(rel, known) || converts {
                    return BaselineAt::Unknown;
                }
                self.baseline_of(&commit, rel, max_bytes, &mut excludes)
            })
            .collect()
    }

    fn baseline_of<'r>(
        &'r self,
        commit: &gix::Commit<'_>,
        rel: &str,
        max_bytes: u64,
        excludes: &mut Option<Option<gix::AttributeStack<'r>>>,
    ) -> BaselineAt {
        let Ok(tree) = commit.tree() else {
            return BaselineAt::Unknown;
        };
        let Ok(entry) = tree.lookup_entry_by_path(rel) else {
            return BaselineAt::Unknown;
        };
        let Some(entry) = entry else {
            // not there under this exact name: a name that differs only by case or Unicode
            // normalization is the same file on a case-insensitive or normalizing file system
            if self.has_name_variant(&tree, rel) {
                return BaselineAt::Unknown;
            }
            let out = match self.private() {
                true => self.ignores(rel),
                false => excludes
                    .get_or_insert_with(|| self.excludes_stack())
                    .as_mut()
                    .is_none_or(|stack| ignored(stack, rel)),
            };
            return match out {
                true => BaselineAt::Unknown,
                false => BaselineAt::Absent,
            };
        };
        if !entry.mode().is_blob() {
            return BaselineAt::Unknown;
        }
        let id = entry.object_id();
        let Ok(header) = self.repo.find_header(id) else {
            return BaselineAt::Unknown;
        };
        let bytes = match self.pointer_in(id) {
            Some(p) if p.size > max_bytes => return BaselineAt::Unknown,
            Some(_) => self.content(&id.to_string()),
            None if header.size() > max_bytes => return BaselineAt::Unknown,
            None => self.blob(&id.to_string()),
        };
        match bytes {
            // an LFS object that is not here stays a pointer: not the file's content
            Ok(bytes) if bytes.len() as u64 <= max_bytes && !lfs::is_pointer(&bytes) => {
                BaselineAt::Bytes(bytes)
            }
            _ => BaselineAt::Unknown,
        }
    }

    /// Does a folder along `rel` hold a name that is not `rel`'s but folds to it (case,
    /// NFC/NFD), at the first component the tree lacks exactly? Anything unreadable says yes.
    fn has_name_variant(&self, tree: &gix::Tree<'_>, rel: &str) -> bool {
        let mut tree = tree.clone();
        let parts: Vec<&str> = rel.split('/').collect();
        for (i, part) in parts.iter().enumerate() {
            let mut exact = None;
            let mut folded = false;
            for entry in tree.iter() {
                let Ok(entry) = entry else { return true };
                let name = entry.filename().to_str_lossy();
                if name == *part {
                    exact = Some((entry.mode(), entry.oid().to_owned()));
                    break;
                }
                folded |= fold_name(&name) == fold_name(part);
            }
            match exact {
                None => return folded,
                Some(_) if i + 1 == parts.len() => return false,
                Some((mode, id)) if mode.is_tree() => match self.repo.find_tree(id) {
                    Ok(next) => tree = next,
                    Err(_) => return true,
                },
                Some(_) => return true,
            }
        }
        false
    }

    /// The ignore rules (the vault's `.gitignore` files, `info/exclude`, the user's global file).
    fn excludes_stack(&self) -> Option<gix::AttributeStack<'_>> {
        let index = self.repo.index_or_empty().ok()?;
        self.repo
            .excludes(
                &index,
                None,
                gix::worktree::stack::state::ignore::Source::WorktreeThenIdMappingIfNotSkipped,
            )
            .ok()
    }

    /// Would a new file at `rel` be left out by the ignore rules? An error reads as yes.
    pub(super) fn ignores(&self, rel: &str) -> bool {
        if self.private() {
            let rules = self.served_ignores();
            return rules.map_or(true, |rules| rules.ignored(rel).unwrap_or(true));
        }
        self.excludes_stack()
            .is_none_or(|mut stack| ignored(&mut stack, rel))
    }

    /// Those of `files` that are on disk, in no version, and would be in none: ignored, or in a
    /// folder that is not the vault's to version.
    pub(super) fn unversioned<'f>(&self, files: &'f [String]) -> Vec<&'f str> {
        let tree = self.head_tree();
        files
            .iter()
            .map(String::as_str)
            .filter(|rel| {
                let known = self.head_blob(tree.as_ref(), rel).is_some();
                self.look(&self.root.join(rel)).is_some_and(|m| m.is_file())
                    && (self.left_out(rel, known) || (!known && self.ignores(rel)))
            })
            .collect()
    }

    /// Did any version hold a file of the user's ([`of_the_user`]), also one deleted since?
    pub(super) fn ever_held_files(&self) -> Result<bool> {
        let Ok(head) = self.repo.head_id() else {
            return Ok(false);
        };
        for info in self.repo.rev_walk([head.detach()]).all().map_err(git)? {
            let id = info.map_err(git)?.id.to_string();
            if self
                .files_at(Some(&id))?
                .iter()
                .any(|(rel, _)| of_the_user(rel))
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Names the branch the first version of a new repository will be on.
    pub(super) fn start_branch(&self, name: &str) -> Result<()> {
        use gix::refs::transaction::{Change, LogChange, PreviousValue, RefEdit};
        location::of(&self.root).writable()?;
        let branch: gix::refs::FullName = format!("refs/heads/{name}").try_into().map_err(git)?;
        self.repo
            .edit_reference(RefEdit {
                change: Change::Update {
                    log: LogChange::default(),
                    expected: PreviousValue::Any,
                    new: gix::refs::Target::Symbolic(branch),
                },
                name: "HEAD".try_into().map_err(git)?,
                deref: false,
            })
            .map_err(git)?;
        Ok(())
    }

    /// Under `node_modules`, or inside a folder that is a repository of its own: Writer never
    /// versions it, so a commit says nothing about it. In a vault a host serves the agent can make any
    /// folder one with a `.git` in it, so there it ends the history of no file that has one (`known`:
    /// the version holds it).
    fn left_out(&self, rel: &str, known: bool) -> bool {
        let parts: Vec<&str> = rel.split('/').collect();
        if parts.contains(&"node_modules") {
            return true;
        }
        let nested = |n: usize| self.root.join(parts[..n].join("/")).join(".git").exists();
        !(known && self.private()) && (1..parts.len()).any(nested)
    }

    /// Everything that stops a commit before it writes anything: a merge, rebase or the like under
    /// way, a sync that was interrupted, signing on with a signer that cannot be set up, no git
    /// identity. The one list `commit` asks and a caller that does work first (the note timestamps
    /// migration) asks before it does any.
    pub fn commit_blockers(&self) -> Result<()> {
        self.commit_prerequisites().map(|_| ())
    }

    fn commit_prerequisites(&self) -> Result<(Option<Exec>, Identities)> {
        location::of(&self.root).writable()?;
        if let Some(op) = super::operation(&self.root) {
            return Err(Error::Operation(op.label().into()));
        }
        // a sync that moved the branch and was interrupted is finished first (`sync::recover`):
        // committing now would record the files it had not written yet at their old version
        if super::sync::interrupted(&self.root) {
            return Err(Error::Operation(super::sync::INTERRUPTED.into()));
        }
        // asked before anything is written: signing on and git unable to sign makes no commit.
        // Before the identity too: an untrusted folder's own config (its user.name) is ignored, so
        // asking the identity first would report a missing identity instead of the real cause.
        let signer = self.signer()?;
        // and resolved now, not at the signing: an ssh signer with no key runs its default key
        // command, which can fail after a caller has done its work
        if let Some(exec) = &signer {
            self.signer_spec(exec).map_err(sign_error)?;
        }
        let ids = self.identities()?;
        Ok((signer, ids))
    }

    /// Commits `changes` (their files as they are on disk now) with `message`, on HEAD. Returns the
    /// commit id. Fails with [`Error::NoIdentity`] before touching anything when git has no
    /// identity for us.
    pub fn commit(&self, changes: &[Change], message: &Message) -> Result<String> {
        let (signer, ids) = self.commit_prerequisites()?;
        let repo = &self.repo;
        let now = gix::date::Time::now_local_or_utc();
        let sig_of = |who: &Identity| Sig {
            name: who.name.clone(),
            email: who.email.clone(),
            seconds: now.seconds,
            offset: now.offset,
        };
        let signature = |who: &Identity| gix::actor::Signature {
            name: who.name.as_str().into(),
            email: who.email.as_str().into(),
            time: now,
        };
        let (committer, author) = (signature(&ids.committer), signature(&ids.author));
        let (mut committer_time, mut author_time) = (Default::default(), Default::default());
        let parent = repo.head_id().ok().map(|id| id.detach());
        let base = match &parent {
            Some(_) => repo.head_tree_id().map_err(git)?.detach(),
            None => repo.empty_tree().id,
        };
        let mut editor = repo.edit_tree(base).map_err(git)?;
        let skip: Vec<&str> = changes
            .iter()
            .flat_map(|c| match c {
                Change::Move { from, to } => [Some(from.as_str()), Some(to.as_str())],
                other => [Some(other.path()), None],
            })
            .flatten()
            .collect();
        let mut index_file = self.staged_index(&skip, |index, rules| {
            let drop_from_index = |rel: &str, index: &mut gix::index::State| {
                index.remove_entries(|_, path, _| path == rel.as_bytes());
            };
            // files that go into LFS and no rule covers yet: the managed block gets a line each
            let mut lines: BTreeSet<String> = BTreeSet::new();
            for change in changes {
                let (rel, from) = match change {
                    Change::Delete(rel) => {
                        editor.remove(rel.as_str()).map_err(git)?;
                        drop_from_index(rel, index);
                        continue;
                    }
                    Change::Move { from, to } => {
                        editor.remove(from.as_str()).map_err(git)?;
                        drop_from_index(from, index);
                        (to, Some(from.as_str()))
                    }
                    Change::Add(rel) | Change::Edit(rel) => (rel, None),
                };
                if self.stage(rules, &mut editor, index, rel, from)?
                    == (Via::Pointer { needs_line: true })
                {
                    lines.insert(rel.clone());
                }
            }
            if !lines.is_empty() {
                let included = changes.iter().any(|c| c.path() == lfs::ATTRIBUTES_FILE);
                self.track_in_attributes(&mut editor, index, &lines, included)?;
            }
            Ok(())
        })?;
        let tree = editor.write().map_err(git)?;
        // asked here, after every file was read: a budget the reading spent (or left too little
        // of to sign in) is not a signer that failed, and what was read after a cutoff is not
        // committed
        if signer.as_ref().is_some_and(Exec::too_short_to_sign)
            || self.exec.as_ref().is_some_and(Exec::past_cutoff)
        {
            return Err(Error::OutOfTime);
        }
        let id = match signer {
            // the signed commit object is written whole; the branch then moves only if nobody
            // moved it
            Some(exec) => {
                let parents: Vec<String> = parent.iter().map(|p| p.to_string()).collect();
                let id = self.write_commit(
                    Some(&exec),
                    &tree.to_string(),
                    &parents,
                    message.render().as_bytes(),
                    &sig_of(&ids.author),
                    &sig_of(&ids.committer),
                )?;
                self.move_head_as(&id, parents.first().map(String::as_str), "commit")?;
                id
            }
            None => repo
                .commit_as(
                    committer.to_ref(&mut committer_time),
                    author.to_ref(&mut author_time),
                    "HEAD",
                    message.render(),
                    tree.detach(),
                    parent,
                )
                .map_err(git)?
                .to_string(),
        };
        index_file
            .write(
                gix::index::write::Options::default(),
                // `core.sharedRepository` unset: the umask decides, as before 0.91 (the type is
                // not nameable without gix's `unstable` feature, its default is that policy).
                Default::default(),
            )
            .map_err(git)?;
        Ok(id)
    }

    /// Writes the managed `.gitattributes` block so it tracks `lines` besides what it tracked, and
    /// stages the change in the same commit. A line stays while its file exists or its pointer
    /// is still in HEAD. The committed file is the version in this commit (HEAD's, or the
    /// user's own edit when `included`) plus the block change only: other edits to the file on
    /// disk stay pending.
    fn track_in_attributes(
        &self,
        editor: &mut gix::object::tree::Editor<'_>,
        index: &mut gix::index::State,
        lines: &BTreeSet<String>,
        included: bool,
    ) -> Result<()> {
        let file = self.root.join(lfs::ATTRIBUTES_FILE);
        let on_disk = super::read_rules(&self.root, lfs::ATTRIBUTES_FILE)?;
        let committed = if included {
            on_disk.clone()
        } else {
            self.head_blob(self.head_tree().as_ref(), lfs::ATTRIBUTES_FILE)
                .and_then(|id| self.blob(&id.to_string()).ok())
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default()
        };
        let mut paths = lfs::tracked(&committed);
        paths.extend(lines.iter().cloned());
        paths.retain(|p| {
            std::fs::symlink_metadata(self.root.join(p)).is_ok() || self.head_pointer(p).is_some()
        });
        let for_commit = lfs::apply(&committed, &paths);
        let for_disk = lfs::apply(&on_disk, &paths);
        if for_disk != on_disk {
            super::write_rules(&self.root, lfs::ATTRIBUTES_FILE, &for_disk)?;
        }
        self.lfs_rules.set(None);
        let id = self
            .repo
            .write_blob(for_commit.as_bytes())
            .map_err(git)?
            .detach();
        if for_commit == for_disk {
            let meta = gix::index::fs::Metadata::from_path_no_follow(&file)?;
            self.push_entry(editor, index, lfs::ATTRIBUTES_FILE, id, &file, &meta)
        } else {
            // the file on disk holds more than the commit: the index entry is left stale on
            // purpose, so the next status finds the rest pending
            self.push_entry_with(
                editor,
                index,
                lfs::ATTRIBUTES_FILE,
                id,
                false,
                Default::default(),
            )
        }
    }

    fn stage(
        &self,
        rules: &mut Option<Rules<'_>>,
        editor: &mut gix::object::tree::Editor<'_>,
        index: &mut gix::index::State,
        rel: &str,
        from: Option<&str>,
    ) -> Result<Via> {
        let path = self.root.join(rel);
        let size = std::fs::symlink_metadata(&path).map_or(0, |m| m.len());
        let tree = self.head_tree();
        let head = self.head_blob(tree.as_ref(), from.unwrap_or(rel));
        let via = self.via(rules, rel, &path, size, head);
        if via == Via::Plain {
            self.stage_plain(editor, index, rel)?;
            return Ok(via);
        }
        // stat first, then the bytes go to the store: the same order as a plain file's
        let meta = gix::index::fs::Metadata::from_path_no_follow(&path)?;
        let pointer = lfs::store_file(self.common_dir(), &path)?;
        let id = self
            .repo
            .write_blob(pointer.text().as_bytes())
            .map_err(git)?
            .detach();
        self.push_entry(editor, index, rel, id, &path, &meta)?;
        Ok(via)
    }

    fn stage_plain(
        &self,
        editor: &mut gix::object::tree::Editor<'_>,
        index: &mut gix::index::State,
        rel: &str,
    ) -> Result<()> {
        let path = self.root.join(rel);
        let (bytes, meta) = read_after_stat(&path, || {})?;
        let id = self.repo.write_blob(&bytes).map_err(git)?.detach();
        self.push_entry(editor, index, rel, id, &path, &meta)
    }

    fn push_entry(
        &self,
        editor: &mut gix::object::tree::Editor<'_>,
        index: &mut gix::index::State,
        rel: &str,
        id: gix::ObjectId,
        path: &Path,
        meta: &gix::index::fs::Metadata,
    ) -> Result<()> {
        let stat = gix::index::entry::Stat::from_fs(meta).map_err(git)?;
        self.push_entry_with(editor, index, rel, id, is_executable(path), stat)
    }

    fn push_entry_with(
        &self,
        editor: &mut gix::object::tree::Editor<'_>,
        index: &mut gix::index::State,
        rel: &str,
        id: gix::ObjectId,
        executable: bool,
        stat: gix::index::entry::Stat,
    ) -> Result<()> {
        let (kind, mode) = if executable {
            (
                gix::object::tree::EntryKind::BlobExecutable,
                gix::index::entry::Mode::FILE_EXECUTABLE,
            )
        } else {
            (
                gix::object::tree::EntryKind::Blob,
                gix::index::entry::Mode::FILE,
            )
        };
        editor.upsert(rel, kind, id).map_err(git)?;
        index.remove_entries(|_, p, _| p == rel.as_bytes());
        index.dangerously_push_entry(
            stat,
            id,
            gix::index::entry::Flags::empty(),
            mode,
            rel.as_bytes().as_bstr(),
        );
        Ok(())
    }

    /// The commits, newest first, that changed `path` (every commit with `None`), at most `limit`.
    pub fn log(&self, path: Option<&str>, limit: usize) -> Result<Vec<LogEntry>> {
        let Ok(head) = self.repo.head_id() else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        let walk = head.ancestors().all().map_err(git)?;
        for info in walk {
            if out.len() >= limit {
                break;
            }
            let info = info.map_err(git)?;
            let commit = info.object().map_err(git)?;
            if let Some(path) = path {
                let here = commit_blob(&commit, path);
                let before = match commit.parent_ids().next() {
                    Some(p) => {
                        let parent = self.repo.find_commit(p).map_err(git)?;
                        commit_blob(&parent, path)
                    }
                    None => None,
                };
                if here == before {
                    continue;
                }
            }
            let time = commit.time().map_err(git)?.seconds;
            let text = commit.message_raw_sloppy().to_str_lossy().into_owned();
            out.push(LogEntry {
                id: commit.id.to_string(),
                time,
                message: message::parse(&text),
            });
        }
        Ok(out)
    }
}

impl Repo {
    fn find(&self, id: &str) -> Result<gix::Commit<'_>> {
        let id = gix::ObjectId::from_hex(id.as_bytes()).map_err(git)?;
        self.repo.find_commit(id).map_err(git)
    }

    /// The full id of `rev`: a full id, or a prefix (4 characters or more) of one commit of the
    /// history.
    pub fn resolve(&self, rev: &str) -> Result<String> {
        let rev = rev.trim();
        if rev.len() == 40 && self.find(rev).is_ok() {
            return Ok(rev.to_ascii_lowercase());
        }
        if rev.len() < 4 || !rev.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::Git(format!("unknown version {rev}")));
        }
        let rev = rev.to_ascii_lowercase();
        // ids only: no commit message is read or parsed
        let Ok(head) = self.repo.head_id() else {
            return Err(Error::Git(format!("unknown version {rev}")));
        };
        let mut found: Option<String> = None;
        for info in head.ancestors().all().map_err(git)?.take(10_000) {
            let id = info.map_err(git)?.id.to_string();
            if id.starts_with(&rev) {
                if found.is_some() {
                    return Err(Error::Git(format!("version {rev} is ambiguous")));
                }
                found = Some(id);
            }
        }
        found.ok_or_else(|| Error::Git(format!("unknown version {rev}")))
    }

    /// The first parent of a commit, if it has one.
    pub fn parent_of(&self, rev: &str) -> Result<Option<String>> {
        Ok(self.find(rev)?.parent_ids().next().map(|p| p.to_string()))
    }

    /// The bytes of a blob by id.
    pub fn blob(&self, id: &str) -> Result<Vec<u8>> {
        let id = gix::ObjectId::from_hex(id.as_bytes()).map_err(git)?;
        Ok(self.repo.find_object(id).map_err(git)?.detach().data)
    }

    /// A blob as its reader wants it: an LFS pointer whose object is in the local store is the
    /// object (history, diffs and Restore show the real file); a pointer not fetched stays a
    /// pointer (see [`lfs::is_pointer`]). Sync and merge read [`Repo::blob`], the raw bytes.
    pub fn content(&self, id: &str) -> Result<Vec<u8>> {
        Ok(lfs::resolve(self.common_dir(), self.blob(id)?))
    }

    /// The file at `path` in commit `rev`: its blob id, `None` when it was not there.
    pub fn blob_id_at(&self, rev: &str, path: &str) -> Result<Option<String>> {
        Ok(commit_blob(&self.find(rev)?, path).map(|i| i.to_string()))
    }

    /// Exact content renames and (by similarity) edited ones between a commit and its parent, the
    /// way git detects them: `(from, to)` of every moved file.
    fn renames_in(&self, commit: &gix::Commit<'_>) -> Result<Vec<(String, String)>> {
        let new_tree = commit.tree().map_err(git)?;
        let old_tree = match commit.parent_ids().next() {
            Some(p) => self.repo.find_commit(p).map_err(git)?.tree().map_err(git)?,
            None => self.repo.empty_tree(),
        };
        let changes = self
            .repo
            .diff_tree_to_tree(&old_tree, &new_tree, Option::<gix::diff::Options>::None)
            .map_err(git)?;
        Ok(changes
            .into_iter()
            .filter_map(|c| match c {
                gix::object::tree::diff::ChangeDetached::Rewrite {
                    source_location,
                    location,
                    copy: false,
                    ..
                } => Some((rel_of(source_location.as_ref()), rel_of(location.as_ref()))),
                _ => None,
            })
            .collect())
    }

    /// What `commit` did to the file at `current` (`here` and `before` are its blob ids in the
    /// commit and in its first parent, already known to differ): the version, with the old path
    /// of a move.
    fn version_of(
        &self,
        commit: &gix::Commit<'_>,
        parent: Option<&gix::Commit<'_>>,
        current: &str,
        here: Option<gix::ObjectId>,
        before: Option<gix::ObjectId>,
    ) -> Result<Version> {
        let text = commit.message_raw_sloppy().to_str_lossy().into_owned();
        let mut version = Version {
            id: commit.id.to_string(),
            time: commit.time().map_err(git)?.seconds,
            path: current.to_string(),
            from: None,
            kind: VersionKind::Edit,
            before: before.map(|i| i.to_string()),
            after: here.map(|i| i.to_string()),
            message: message::parse(&text),
        };
        match (here, before) {
            (Some(_), None) => {
                let source = version
                    .message
                    .moves
                    .iter()
                    .find(|(_, to)| to == current)
                    .map(|(from, _)| from.clone())
                    .filter(|from| parent.is_some_and(|p| commit_blob(p, from).is_some()))
                    .or_else(|| {
                        self.renames_in(commit)
                            .ok()?
                            .into_iter()
                            .find(|(_, to)| to == current)
                            .map(|(from, _)| from)
                    });
                match source {
                    Some(from) => {
                        version.kind = VersionKind::Move;
                        version.before = parent
                            .and_then(|p| commit_blob(p, &from))
                            .map(|i| i.to_string());
                        version.from = Some(from);
                    }
                    None => version.kind = VersionKind::Add,
                }
            }
            (None, Some(_)) => version.kind = VersionKind::Delete,
            _ => {}
        }
        Ok(version)
    }

    /// The version commit `rev` made of the file at `path` (its path in that commit): one commit
    /// is looked at, not the file's history. `None` when the commit did not change that path.
    pub fn version_in_commit(&self, rev: &str, path: &str) -> Result<Option<Version>> {
        let commit = self.find(rev)?;
        let parent = match commit.parent_ids().next() {
            Some(p) => Some(self.repo.find_commit(p).map_err(git)?),
            None => None,
        };
        let here = commit_blob(&commit, path);
        let before = parent.as_ref().and_then(|p| commit_blob(p, path));
        if here == before {
            return Ok(None);
        }
        self.version_of(&commit, parent.as_ref(), path, here, before)
            .map(Some)
    }

    /// The id of HEAD, `None` with no commit: what a cache of histories is keyed on.
    pub fn head_id_string(&self) -> Option<String> {
        self.repo.head_id().ok().map(|i| i.to_string())
    }

    /// The versions of a file, newest first, at most `limit`, following renames: Writer's own
    /// (`Writer-Move` trailers of its commits) first, git's rename detection for the rest. Older
    /// entries carry the old path. A commit's blob is looked up once and reused as the next
    /// commit's "before", and the walk stops at `limit`.
    pub fn file_versions(&self, path: &str, limit: usize) -> Result<Vec<Version>> {
        let Ok(head) = self.repo.head_id() else {
            return Ok(Vec::new());
        };
        let mut current = path.to_string();
        let mut out = Vec::new();
        // the file's blob in a commit, for `current`; dropped when `current` changes
        let mut memo: BTreeMap<gix::ObjectId, Option<gix::ObjectId>> = BTreeMap::new();
        for info in head.ancestors().all().map_err(git)? {
            if out.len() >= limit {
                break;
            }
            let commit = info.map_err(git)?.object().map_err(git)?;
            let parent = match commit.parent_ids().next() {
                Some(p) => Some(self.repo.find_commit(p).map_err(git)?),
                None => None,
            };
            let here = *memo
                .entry(commit.id)
                .or_insert_with(|| commit_blob(&commit, &current));
            let before = match &parent {
                Some(p) => *memo.entry(p.id).or_insert_with(|| commit_blob(p, &current)),
                None => None,
            };
            if here == before {
                continue;
            }
            let version = self.version_of(&commit, parent.as_ref(), &current, here, before)?;
            if let Some(from) = &version.from {
                current = from.clone();
                memo.clear();
            }
            out.push(version);
        }
        Ok(out)
    }

    /// Files removed from the vault and absent now, newest removal first (a rename is not a
    /// removal). Looks at most `max_commits` back.
    pub fn deleted_files(&self, max_commits: usize) -> Result<Vec<Deleted>> {
        let Ok(head) = self.repo.head_id() else {
            return Ok(Vec::new());
        };
        let head_tree = self.head_tree();
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for (n, info) in head.ancestors().all().map_err(git)?.enumerate() {
            if n >= max_commits {
                break;
            }
            let commit = info.map_err(git)?.object().map_err(git)?;
            let new_tree = commit.tree().map_err(git)?;
            let old_tree = match commit.parent_ids().next() {
                Some(p) => self.repo.find_commit(p).map_err(git)?.tree().map_err(git)?,
                None => break,
            };
            let changes = self
                .repo
                .diff_tree_to_tree(&old_tree, &new_tree, Option::<gix::diff::Options>::None)
                .map_err(git)?;
            let time = commit.time().map_err(git)?.seconds;
            for change in changes {
                let gix::object::tree::diff::ChangeDetached::Deletion {
                    location,
                    entry_mode,
                    ..
                } = change
                else {
                    continue;
                };
                let path = rel_of(location.as_ref());
                if !entry_mode.is_blob()
                    || super::ignore::device_local(&path)
                    || crate::vault_ops::is_protected_rel(&path)
                    || path.split('/').any(|p| p == "node_modules")
                    || self.head_blob(head_tree.as_ref(), &path).is_some()
                    || !seen.insert(path.clone())
                {
                    continue;
                }
                out.push(Deleted {
                    path,
                    id: commit.id.to_string(),
                    time,
                });
            }
        }
        Ok(out)
    }
}

// ---- what a sync needs ----------------------------------------------------------------------

/// An author or committer with the time as git stores it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sig {
    pub name: String,
    pub email: String,
    pub seconds: i64,
    /// Seconds east of UTC.
    pub offset: i32,
}

/// A commit as the replay copies it: message bytes and both signatures exactly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitData {
    pub id: String,
    pub parents: Vec<String>,
    pub author: Sig,
    pub committer: Sig,
    pub message: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Blob,
    Exec,
    Link,
}

/// A file (or link) of a tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub mode: Mode,
}

/// What differs at one path between two commits' trees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeChange {
    pub path: String,
    pub before: Option<Entry>,
    pub after: Option<Entry>,
}

pub enum TreeEdit {
    Upsert { path: String, entry: Entry },
    Remove { path: String },
}

fn sig_of(sig: gix::actor::SignatureRef<'_>) -> Result<Sig> {
    let time = sig.time().map_err(git)?;
    Ok(Sig {
        name: sig.name.to_str_lossy().into_owned(),
        email: sig.email.to_str_lossy().into_owned(),
        seconds: time.seconds,
        offset: time.offset,
    })
}

fn entry_of(mode: gix::object::tree::EntryMode, id: gix::ObjectId) -> Option<Entry> {
    use gix::object::tree::EntryKind;
    let mode = match mode.kind() {
        EntryKind::Blob => Mode::Blob,
        EntryKind::BlobExecutable => Mode::Exec,
        EntryKind::Link => Mode::Link,
        EntryKind::Tree | EntryKind::Commit => return None,
    };
    Some(Entry {
        id: id.to_string(),
        mode,
    })
}

impl Repo {
    /// The short name of the branch HEAD is on (an unborn branch included), `None` when detached.
    pub fn head_branch(&self) -> Option<String> {
        let name = self.repo.head_name().ok()??;
        Some(name.shorten().to_str_lossy().into_owned())
    }

    /// A config value of the repository (`remote.origin.url`), as text to show or compare. A value
    /// that names a program is asked with [`Repo::config_command`].
    pub fn config_string(&self, key: &str) -> Option<String> {
        let value = self.repo.config_snapshot().string(key)?;
        Some(value.to_str_lossy().into_owned())
    }

    /// [`Repo::config_string`] of a key whose value Writer would run: on a headless host never the
    /// repository's own (gix filters what it uses itself, not what is asked of the snapshot).
    fn config_command(&self, key: &str) -> Option<String> {
        if !location::hosted(&self.root) {
            return self.config_string(key);
        }
        let config = self.repo.config_snapshot();
        let value = config.plumbing().string_filter(key, of_the_machine)?;
        Some(value.to_str_lossy().into_owned())
    }

    /// The commit a reference points at (`refs/remotes/origin/main`).
    pub fn ref_id(&self, name: &str) -> Option<String> {
        let reference = self.repo.try_find_reference(name).ok()??;
        Some(reference.id().to_string())
    }

    pub fn commit_data(&self, rev: &str) -> Result<CommitData> {
        let commit = self.find(rev)?;
        Ok(CommitData {
            id: commit.id.to_string(),
            parents: commit.parent_ids().map(|p| p.to_string()).collect(),
            author: sig_of(commit.author().map_err(git)?)?,
            committer: sig_of(commit.committer().map_err(git)?)?,
            message: commit.message_raw_sloppy().to_vec(),
        })
    }

    /// The commits reachable from `tip` and not from `hide`, newest first along the first-parent
    /// chain from `tip`; and whether any of them is a merge commit.
    pub fn first_parent_not_in(
        &self,
        tip: &str,
        hide: Option<&str>,
    ) -> Result<(Vec<String>, bool)> {
        let tip_id = gix::ObjectId::from_hex(tip.as_bytes()).map_err(git)?;
        let mut platform = self.repo.rev_walk([tip_id]);
        if let Some(h) = hide {
            platform = platform.with_hidden([gix::ObjectId::from_hex(h.as_bytes()).map_err(git)?]);
        }
        let mut set = BTreeSet::new();
        let mut merge = false;
        for info in platform.all().map_err(git)? {
            let info = info.map_err(git)?;
            merge |= info.parent_ids.len() > 1;
            set.insert(info.id.to_string());
        }
        let mut chain = Vec::new();
        let mut cur = Some(tip.to_string());
        while let Some(id) = cur.filter(|id| set.contains(id)) {
            cur = self.parent_of(&id)?;
            chain.push(id);
        }
        Ok((chain, merge))
    }

    /// `(ahead, behind)` of `head` against `remote`.
    pub fn ahead_behind(&self, head: &str, remote: &str) -> Result<(usize, usize)> {
        let count = |tip: &str, hide: &str| -> Result<usize> {
            let tip = gix::ObjectId::from_hex(tip.as_bytes()).map_err(git)?;
            let hide = gix::ObjectId::from_hex(hide.as_bytes()).map_err(git)?;
            let walk = self
                .repo
                .rev_walk([tip])
                .with_hidden([hide])
                .all()
                .map_err(git)?;
            let mut n = 0;
            for info in walk {
                info.map_err(git)?;
                n += 1;
            }
            Ok(n)
        };
        Ok((count(head, remote)?, count(remote, head)?))
    }

    fn tree_of(&self, commit: Option<&str>) -> Result<gix::Tree<'_>> {
        match commit {
            Some(c) => self.find(c)?.tree().map_err(git),
            None => Ok(self.repo.empty_tree()),
        }
    }

    /// The files that differ between two commits (`None`: the empty tree), no rename detection.
    pub fn tree_changes(&self, from: Option<&str>, to: Option<&str>) -> Result<Vec<TreeChange>> {
        let (old, new) = (self.tree_of(from)?, self.tree_of(to)?);
        let changes = self
            .repo
            .diff_tree_to_tree(&old, &new, Some(gix::diff::Options::default()))
            .map_err(git)?;
        let mut out = Vec::new();
        for c in changes {
            use gix::object::tree::diff::ChangeDetached as C;
            let (path, before, after) = match c {
                C::Addition {
                    location,
                    entry_mode,
                    id,
                    ..
                } => (location, None, entry_of(entry_mode, id)),
                C::Deletion {
                    location,
                    entry_mode,
                    id,
                    ..
                } => (location, entry_of(entry_mode, id), None),
                C::Modification {
                    location,
                    previous_entry_mode,
                    previous_id,
                    entry_mode,
                    id,
                } => (
                    location,
                    entry_of(previous_entry_mode, previous_id),
                    entry_of(entry_mode, id),
                ),
                C::Rewrite { .. } => continue,
            };
            if before.is_none() && after.is_none() {
                continue;
            }
            out.push(TreeChange {
                path: rel_of(path.as_ref()),
                before,
                after,
            });
        }
        out.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(out)
    }

    /// The file at `path` in a commit (`None`: the empty tree).
    pub fn entry_at(&self, commit: Option<&str>, path: &str) -> Result<Option<Entry>> {
        let tree = self.tree_of(commit)?;
        Ok(tree
            .lookup_entry_by_path(path)
            .map_err(git)?
            .and_then(|e| entry_of(e.mode(), e.object_id())))
    }

    pub fn write_blob(&self, bytes: &[u8]) -> Result<String> {
        location::of(&self.root).writable()?;
        Ok(self.repo.write_blob(bytes).map_err(git)?.to_string())
    }

    /// A tree: the one of `base` (`None`: empty) with `edits` applied. Returns its id.
    pub fn write_tree(&self, base: Option<&str>, edits: &[TreeEdit]) -> Result<String> {
        use gix::object::tree::EntryKind;
        location::of(&self.root).writable()?;
        let tree = self.tree_of(base)?;
        let mut editor = self.repo.edit_tree(tree.id).map_err(git)?;
        for e in edits {
            match e {
                TreeEdit::Remove { path } => {
                    editor.remove(path.as_str()).map_err(git)?;
                }
                TreeEdit::Upsert { path, entry } => {
                    let id = gix::ObjectId::from_hex(entry.id.as_bytes()).map_err(git)?;
                    let kind = match entry.mode {
                        Mode::Blob => EntryKind::Blob,
                        Mode::Exec => EntryKind::BlobExecutable,
                        Mode::Link => EntryKind::Link,
                    };
                    editor.upsert(path.as_str(), kind, id).map_err(git)?;
                }
            }
        }
        Ok(editor.write().map_err(git)?.to_string())
    }

    /// A commit object (no reference moves): the replay's copy of a local commit, signed by
    /// `signer` when given (the replayed copy is signed again, as configured: its old signature
    /// does not hold for a commit with another parent and tree).
    pub fn write_commit(
        &self,
        signer: Option<&Exec>,
        tree: &str,
        parents: &[String],
        message: &[u8],
        author: &Sig,
        committer: &Sig,
    ) -> Result<String> {
        location::of(&self.root).writable()?;
        let mut commit = self.build_commit(tree, parents, message, author, committer)?;
        if let Some(exec) = signer {
            commit = self.sign_commit(exec, commit)?;
        }
        Ok(self.repo.write_object(&commit).map_err(git)?.to_string())
    }

    /// A commit of nothing, with no parent, that nothing refers to: what a check of the remote says it
    /// would push (`Transport::check_access`).
    pub fn write_empty_commit(&self) -> Result<String> {
        let nobody = Sig {
            name: "Writer".into(),
            email: "writer@localhost".into(),
            seconds: 0,
            offset: 0,
        };
        let tree = self.write_tree(None, &[])?;
        self.write_commit(None, &tree, &[], b"access check", &nobody, &nobody)
    }

    /// The unsigned commit object for `tree` with `parents`, as written to the object database.
    fn build_commit(
        &self,
        tree: &str,
        parents: &[String],
        message: &[u8],
        author: &Sig,
        committer: &Sig,
    ) -> Result<gix::objs::Commit> {
        let sig = |s: &Sig| gix::actor::Signature {
            name: s.name.as_str().into(),
            email: s.email.as_str().into(),
            time: gix::date::Time {
                seconds: s.seconds,
                offset: s.offset,
            },
        };
        if author.name.is_empty() || committer.name.is_empty() {
            return Err(Error::NoIdentity);
        }
        Ok(gix::objs::Commit {
            tree: gix::ObjectId::from_hex(tree.as_bytes()).map_err(git)?,
            parents: parents
                .iter()
                .map(|p| gix::ObjectId::from_hex(p.as_bytes()).map_err(git))
                .collect::<Result<_>>()?,
            author: sig(author),
            committer: sig(committer),
            encoding: None,
            message: message.into(),
            extra_headers: Vec::new(),
        })
    }

    /// Test seam: the ids of one commit signed by Writer's runner and by `Commit::sign` with the
    /// same resolved options.
    #[cfg(test)]
    pub(super) fn signed_both_ways(
        &self,
        exec: &Exec,
        tree: &str,
        parents: &[String],
        message: &[u8],
        author: &Sig,
        committer: &Sig,
    ) -> (String, String) {
        let plain = self
            .build_commit(tree, parents, message, author, committer)
            .unwrap();
        let ours = self.sign_commit(exec, plain.clone()).unwrap();
        let theirs = plain
            .sign(self.repo.commit_signing_options().unwrap())
            .unwrap();
        let id = |c: &gix::objs::Commit| self.repo.write_object(c).unwrap().to_string();
        (id(&ours), id(&theirs))
    }

    /// Test seam: the same repository opened with reduced trust (a folder another user owns).
    #[cfg(test)]
    pub(super) fn reduced_trust(mut self) -> Repo {
        let options = gix::open::Options::isolated().with_enforced_trust(gix::sec::Trust::Reduced);
        self.repo = with_test_global(gix::open_opts(&self.root, options).unwrap());
        self
    }

    /// Test seam: whether gix accepts the signature of commit `id`.
    #[cfg(test)]
    pub(super) fn gix_verifies(&self, id: &str) -> bool {
        let id = gix::ObjectId::from_hex(id.as_bytes()).unwrap();
        let commit = self.repo.find_commit(id).unwrap();
        commit
            .verify_signature()
            .unwrap()
            .is_some_and(|o| o.is_valid())
    }

    /// Moves the branch HEAD is on to `new` when it is still at `old` (`None`: not born yet).
    pub fn move_head(&self, new: &str, old: Option<&str>) -> Result<()> {
        self.move_head_as(new, old, "sync")
    }

    /// [`Repo::move_head`] with the reflog's reason (`writer: <what>`).
    fn move_head_as(&self, new: &str, old: Option<&str>, what: &str) -> Result<()> {
        use gix::refs::transaction::PreviousValue;
        location::of(&self.root).writable()?;
        let name = self
            .repo
            .head_name()
            .map_err(git)?
            .ok_or_else(|| Error::Operation("detached HEAD".into()))?;
        let new = gix::ObjectId::from_hex(new.as_bytes()).map_err(git)?;
        let constraint = match old {
            Some(o) => PreviousValue::MustExistAndMatch(gix::refs::Target::Object(
                gix::ObjectId::from_hex(o.as_bytes()).map_err(git)?,
            )),
            None => PreviousValue::MustNotExist,
        };
        self.repo
            .reference(name, new, constraint, format!("writer: {what}"))
            .map_err(git)?;
        Ok(())
    }

    /// The index to write: a clone of the loaded one with `edit` applied, its racy entries
    /// smudged and its earlier smudges healed. The one path every index rewrite takes (`commit`,
    /// `refresh_index`), so an entry it does not touch never turns clean by a stat that cannot be
    /// trusted. `skip` are the paths `edit` replaces. The caller writes the file.
    fn staged_index(
        &self,
        skip: &[&str],
        edit: impl FnOnce(&mut gix::index::State, &mut Option<Rules<'_>>) -> Result<()>,
    ) -> Result<gix::index::File> {
        location::of(&self.root).writable()?;
        let started_at = gix::date::Time::now_utc().seconds;
        let mut file: gix::index::File = (**self.repo.index_or_empty().map_err(git)?).clone();
        let loaded_at = file.timestamp().unix_seconds();
        let mut rules = self.lfs_rules(skip)?;
        // git's racy-clean rule: the file about to be written is newer than the stat of any
        // entry it still trusts, so an entry that was racy against the index we loaded must
        // not keep its stat (a same-size edit in the same second would read as unchanged)
        smudge_racy(&mut file, loaded_at);
        // a smudged entry whose second is over is trusted again on this very rewrite: its stat
        // is taken before its content is checked, and a later write gets a second of at least
        // `started_at`
        self.heal_smudged(&mut file, started_at, skip, &mut rules);
        edit(&mut file, &mut rules)?;
        // the entries just staged were stat'ed during this call: a file written again in the
        // same second may still match their stat
        smudge_racy(&mut file, started_at);
        file.sort_entries();
        Ok(file)
    }

    /// Gives a smudged entry (mtime 0) its stat back once it can be trusted: its file's mtime
    /// second is before `before` and its content is still the entry's. Without it a file
    /// committed in the second it was saved is rehashed by every status, and an LFS file (whose
    /// freshness check is its stat) is reread whole.
    fn heal_smudged(
        &self,
        index: &mut gix::index::State,
        before: i64,
        skip: &[&str],
        rules: &mut Option<Rules<'_>>,
    ) {
        let smudged: Vec<(usize, String, gix::ObjectId)> = index
            .entries()
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                e.stat.mtime.secs == 0
                    && e.mode.intersects(
                        gix::index::entry::Mode::FILE | gix::index::entry::Mode::FILE_EXECUTABLE,
                    )
            })
            .map(|(i, e)| (i, rel_of(e.path(index)), e.id))
            .filter(|(_, rel, _)| !skip.contains(&rel.as_str()))
            .collect();
        for (i, rel, id) in smudged {
            let path = self.root.join(&rel);
            // stat first, then the bytes: a write in between leaves the stat older than the content
            let Some((fresh, size)) = gix::index::fs::Metadata::from_path_no_follow(&path)
                .ok()
                .and_then(|m| Some((gix::index::entry::Stat::from_fs(&m).ok()?, m.len())))
            else {
                continue;
            };
            if fresh.mtime.secs == 0 || i64::from(fresh.mtime.secs) >= before {
                continue;
            }
            // (the size in the index is cut to 32 bits)
            if !self.differs(rules, &rel, &path, size, id) {
                index.entries_mut()[i].stat = fresh;
            }
        }
    }

    /// Re-stages `paths` from the working tree (their stat data too) or drops their entries when
    /// the file is gone, so the next status sees them as unchanged.
    pub fn refresh_index(&self, paths: &[String]) -> Result<()> {
        location::of(&self.root).writable()?;
        let tree = self.repo.empty_tree();
        let mut editor = self.repo.edit_tree(tree.id).map_err(git)?;
        let head = self.head_tree();
        let skip: Vec<&str> = paths.iter().map(String::as_str).collect();
        let mut index_file = self.staged_index(&skip, |index, rules| {
            for rel in paths {
                let path = self.root.join(rel);
                let Ok(meta) = gix::index::fs::Metadata::from_path_no_follow(&path) else {
                    index.remove_entries(|_, p, _| p == rel.as_bytes());
                    continue;
                };
                if !self.look(&path).is_some_and(|m| m.is_file()) {
                    index.remove_entries(|_, p, _| p == rel.as_bytes());
                    continue;
                }
                // a large file the sync just wrote from HEAD's pointer is that pointer: no hashing
                match self.head_blob(head.as_ref(), rel) {
                    Some(id) if self.pointer_in(id).is_some() && !lfs::file_is_pointer(&path) => {
                        self.push_entry(&mut editor, index, rel, id, &path, &meta)?;
                    }
                    _ => {
                        self.stage(rules, &mut editor, index, rel, None)?;
                    }
                }
            }
            Ok(())
        })?;
        index_file
            .write(
                gix::index::write::Options::default(),
                // `core.sharedRepository` unset: the umask decides, as before 0.91 (the type is
                // not nameable without gix's `unstable` feature, its default is that policy).
                Default::default(),
            )
            .map_err(git)?;
        Ok(())
    }
}

/// The file's stat data first, its bytes second: a write that lands in between makes the stat older
/// than the bytes, so the next status finds the file changed and hashes it again, instead of
/// trusting a stat that matches content the commit never saw. `between` runs after the stat (a
/// test writes there).
pub(crate) fn read_after_stat(
    path: &Path,
    between: impl FnOnce(),
) -> io::Result<(Vec<u8>, gix::index::fs::Metadata)> {
    let meta = gix::index::fs::Metadata::from_path_no_follow(path)?;
    between();
    Ok((crate::open_folder::read(path)?, meta))
}

/// Makes every entry whose mtime is at or after `since` (unix seconds, the second granularity
/// the stat match works in) fail its next stat match, so `status` compares its content. Git
/// does the same when it writes an index (`ce_smudge_racily_clean_entry`); it clears the size,
/// here the mtime is reset to 0 instead, so an empty file (whose size never differs) is covered
/// too. A smudged entry costs one content hash per status, and for an LFS file the freshness
/// check in `scan` (its stat) rereads the whole file: `Repo::heal_smudged` gives the stat back
/// once it is safe.
fn smudge_racy(index: &mut gix::index::State, since: i64) {
    for entry in index.entries_mut() {
        if i64::from(entry.stat.mtime.secs) >= since {
            entry.stat.mtime = gix::index::entry::stat::Time { secs: 0, nsecs: 0 };
        }
    }
}

fn commit_blob(commit: &gix::Commit<'_>, rel: &str) -> Option<gix::ObjectId> {
    let tree = commit.tree().ok()?;
    let entry = tree.lookup_entry_by_path(rel).ok()??;
    entry.mode().is_blob().then(|| entry.object_id())
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(_: &Path) -> bool {
    false
}

/// The local time, `2026-11-20 14:03:00 -0500`.
pub fn now_iso() -> String {
    gix::date::Time::now_local_or_utc()
        .format(gix::date::time::format::ISO8601)
        .unwrap_or_default()
}

/// `2026-11-19 14:03` for a commit time, in the machine's current local offset.
pub fn format_local(seconds: i64) -> String {
    let offset = gix::date::Time::now_local_or_utc().offset;
    gix::date::Time { seconds, offset }
        .format(gix::date::time::format::ISO8601)
        .unwrap_or_default()
        .chars()
        .take(16)
        .collect()
}
