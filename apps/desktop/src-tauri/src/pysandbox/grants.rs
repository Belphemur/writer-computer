//! Folder grants of a run (ADR 2026-12-04 "Grant a home folder to a Python or skill run on a card",
//! specs `SPECs/agent-python-sandbox-spec.md` "Folder grants" and `SPECs/agent-skills-spec.md`):
//! the one grammar, the one validator and the one table of what a granted folder sets.
//!
//! A grant line is `~/<folder under the home folder>`, optionally followed by ` rw` (read and
//! write; the default is read-only, ` ro` says so): `~/.aws`, `~/.aws/sso/cache rw`. A skill
//! declares them in `metadata.writer-files`, `run_python` takes them in `files=` next to the
//! vault's files (a line that starts with `~` is a grant, the others are vault files).
//!
//! Two steps, one rule set (`shared/sandbox-folders.json`, read here only):
//!
//! A line names a folder or one file (`~/.aws/config`): the same rules, binds and variables.
//!
//! 1. [`parse_line`] / [`parse_lines`] / [`split_files`]: the shape and the names, no disk. Only
//!    paths under the home folder, never the home folder itself, no `..`, nothing on the deny
//!    list (each with everything under it, and any folder that holds one, on a Unicode case
//!    fold). Used where a grant is declared (the skills validator) and by the CLI before the app
//!    is asked.
//! 2. [`Resolver::resolve`]: the folder as it is on disk, at card time and again just before the
//!    sandbox starts. The path is resolved once (links followed) and the real path must pass the
//!    same rules, and not be Writer's own folders or the vault. The sandbox binds the resolved
//!    path only, so a link inside a granted folder that leads out is never followed, for writes
//!    or reads. What is approved is that real folder ([`Folder`]).
//!
//! Credential files (the table's list, and any file whose name says it holds credentials) are never
//! granted and are hidden inside a granted folder; login-token folders are hidden unless granted
//! by their own path. A Writer secret is how a script gets a key.
//!
//! Write is an allow-list (the `writable` list of the table: caches a tool refreshes) that the
//! user extends, per folder, by a confirmed choice ([`Choices`], kept in the Keychain document):
//! a ` rw` line outside it is not refused, the card says "not allowed to write yet" and the run
//! does not start until it is. The same for unix sockets inside a granted folder, which a run
//! cannot open unless the user allowed them for that folder.
//!
//! What only the caller knows is handed in ([`Reading`], never looked up here): the home folder, so
//! a path in it written absolute is read as its `~/` form, and the one folder under a denied one a
//! chat's run reads, read-only and with no card: its agent's saved tool results, the run's fixed
//! reach ([`Resolver::results_reach`]), never a grant.
//!
//! Tauri-free. Nothing here logs: a path is never in a log line, only counts and modes.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use unicode_normalization::UnicodeNormalization;

/// What a granted folder may be used for. On the wire (`read`, `readWrite`) the cards render it.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, specta::Type,
)]
#[serde(rename_all = "camelCase")]
pub enum Mode {
    Read,
    ReadWrite,
}

impl Mode {
    /// The words a native dialog uses (the cards render the enum themselves, with the same words:
    /// a test ties `src/lib/secret-copy.ts` to these).
    pub fn label(self) -> &'static str {
        match self {
            Mode::Read => "read-only",
            Mode::ReadWrite => "read and write",
        }
    }
}

/// One grant as declared: a home-relative folder, `rel` as `~/a/b` (normalised, its own case) and
/// its mode. Nothing on disk was looked at.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct GrantLine {
    pub rel: String,
    pub mode: Mode,
}

impl GrantLine {
    /// The line as declared: `~/.aws` or `~/.aws rw`, `/tmp/out rw`, `Reports/ rw` (a vault line
    /// without its internal [`VAULT_PREFIX`]).
    pub fn text(&self) -> String {
        line_text(
            self.rel.strip_prefix(VAULT_PREFIX).unwrap_or(&self.rel),
            self.mode,
        )
    }

    pub fn root(&self) -> Root {
        root_of(&self.rel)
    }
}

/// Where a grant's path is rooted (ADR 2026-12-10): the user's home folder (bound in the
/// sandbox) or the vault (never bound: staged and copied back). Never `/tmp`: a run's `/tmp` is its
/// own for the run (`policy::TMP_BYTES`, `<run folder>/tmp`), not a grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Root {
    Home,
    Vault,
}

/// How a vault row is spelled in a [`Folder`] key and a [`GrantLine::rel`] (`vault:Reports/`): the
/// declared line has no prefix. `~/` rows are the home folder's.
pub const VAULT_PREFIX: &str = "vault:";

pub fn root_of(rel: &str) -> Root {
    if rel.starts_with(VAULT_PREFIX) {
        Root::Vault
    } else {
        Root::Home
    }
}

/// Prefixes a script never sees or writes, at the vault root and below any folder (a project's
/// `.agents/skills`, `vault_ops::rel_allowed_nested`), besides `.git` at any depth and every
/// hidden segment (which already covers most of them): the explicit list of the ADR.
pub const VAULT_PROTECTED: [&str; 4] = [".obsidian", ".writer", ".agents/skills", ".claude"];

fn line_text(rel: &str, mode: Mode) -> String {
    match mode {
        Mode::Read => rel.to_string(),
        Mode::ReadWrite => format!("{rel} rw"),
    }
}

/// A grant resolved on disk: the real folder the sandbox binds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    pub line: GrantLine,
    /// Canonical, absolute, a folder under the home folder.
    pub path: PathBuf,
    /// `path` home-relative, as `~/a/b` in the folder's own case: what is approved.
    pub real: String,
    /// Asked for read and write, and the real folder is not one a run may write (not on the
    /// table's `writable` list, not chosen by the user): the card says so and the run does not start.
    pub write_pending: bool,
    /// The user allowed unix sockets for the real folder.
    pub sockets: bool,
    /// A unix socket file is inside the folder (a bounded look): display only, it is what makes
    /// the card offer "Allow sockets".
    pub has_socket: bool,
    /// The line names one file (`~/.aws/config`), not a folder: bound as that file only.
    pub file: bool,
    /// What is inside the folder and hidden from the run: files that hold keys, and login-token
    /// folders reached through a parent (see [`Hidden`]). Empty for a file.
    pub hidden: Vec<Hidden>,
    /// The chat's saved tool results ([`Resolver::results_reach`]): bound read-only with no
    /// approval and never counted for the unix-socket filter (a reach that held a socket at the
    /// look is left out). Every grant of a line is `false`.
    pub reach: bool,
}

/// One thing inside a granted folder the run does not see: a macOS deny rule, a bubblewrap
/// overlay (an empty file or folder over it). The card names it (`name`, never a path).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hidden {
    pub path: PathBuf,
    pub dir: bool,
    /// A login-token folder (`~/.aws/sso/cache`): grantable only as its own path. Otherwise a
    /// credential file: a Writer secret is how a script gets it.
    pub token: bool,
}

impl Hidden {
    /// The name the card shows: the last component.
    pub fn name(&self) -> String {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}

/// How deep and how wide the look for hidden things goes inside a granted folder. A folder the
/// look cannot finish is refused (its credential files could be where it did not look).
const HIDE_DEPTH: usize = 6;
const HIDE_ENTRIES: usize = 20_000;
/// The bound of the look into a cache folder of the table (entry types only, no credential walk).
const CACHE_ENTRIES: usize = 1_000_000;

/// The refusal for a folder the look could not finish: too big, too deep or not readable.
const TOO_LARGE: &str = "too large to check for keys: name a narrower folder";

impl Grant {
    pub fn writable(&self) -> bool {
        self.line.mode == Mode::ReadWrite
    }

    pub fn root(&self) -> Root {
        self.line.root()
    }

    /// The row a card shows and an approval binds.
    pub fn folder(&self) -> Folder {
        Folder {
            folder: self.real.clone(),
            declared: (self.real != self.line.rel).then(|| self.line.rel.clone()),
            mode: self.line.mode,
            write_pending: self.write_pending,
            sockets: self.sockets,
            has_socket: self.has_socket,
            hidden: self
                .hidden
                .iter()
                .filter(|h| !h.token)
                .map(Hidden::name)
                .collect(),
            login_tokens: self
                .hidden
                .iter()
                .filter(|h| h.token)
                .map(Hidden::name)
                .collect(),
        }
    }
}

/// One folder of a run as an approval sees it (events, digests, chat keys, cards): the REAL
/// home-relative folder and its mode. `declared` is the name it was asked for when that was a
/// link to somewhere else, shown as "declared → real"; it is display only, never part of a key.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, specta::Type,
)]
#[serde(rename_all = "camelCase")]
pub struct Folder {
    pub folder: String,
    pub declared: Option<String>,
    pub mode: Mode,
    /// Read and write was asked for and is not allowed for this folder yet: the card offers
    /// "Allow writing here". Display only, never part of a key (allowing it changes nothing else).
    pub write_pending: bool,
    /// The user allowed unix sockets for this folder now (display, and what a record keeps as its
    /// snapshot): never part of the key.
    pub sockets: bool,
    /// A unix socket file is inside it (display only, never part of a key): the card offers
    /// "Allow sockets" for it.
    pub has_socket: bool,
    /// Names of credential files inside it that the run does not see ("`credentials` hidden: use
    /// a Writer secret"). Display only.
    pub hidden: Vec<String>,
    /// Names of login-token folders inside it that the run does not see (they are granted by
    /// their own path only). Display only.
    pub login_tokens: Vec<String>,
}

impl Folder {
    /// What an approval is keyed on: the real folder and the mode the agent asked for (`~/.aws`,
    /// `~/.aws/sso/cache rw`). What the user chooses (a stricter mode, writing, sockets) is not
    /// part of it: the ticket carries the choices, so the retry reuses the card. Sockets are
    /// recorded apart, as a snapshot of the folders that had them when the user approved
    /// ([`Folder::snapshot_key`], [`SOCKETS_AFTER_APPROVAL`]).
    pub fn key(&self) -> String {
        line_text(&self.folder, self.mode)
    }

    /// The key a record keeps: [`Folder::key`] and, for a folder that had unix sockets allowed
    /// when the user approved, `+sockets` (`~/.docker +sockets`).
    pub fn snapshot_key(&self) -> String {
        let line = self.key();
        if self.sockets {
            format!("{line} +sockets")
        } else {
            line
        }
    }

    /// How a native dialog says it: `~/.aws` (read-only), `~/.aws/sso/cache` (read and write).
    pub fn describe(&self) -> String {
        let sockets = if self.sockets {
            ", unix sockets allowed"
        } else {
            ""
        };
        let name = match root_of(&self.folder) {
            Root::Vault => format!(
                "the vault: {}",
                self.folder
                    .strip_prefix(VAULT_PREFIX)
                    .unwrap_or(&self.folder)
            ),
            _ => self.folder.clone(),
        };
        format!("{name} ({}{sockets})", self.mode.label())
    }

    /// The row of a key (`~/.aws`, `~/.aws/sso/cache rw`) a record kept: what Settings shows of an
    /// allowance. A key that no longer parses is a read-only row of its text, never dropped.
    pub fn from_key(key: &str) -> Folder {
        let (key, sockets) = match key.strip_suffix(" +sockets") {
            Some(rest) => (rest, true),
            None => (key, false),
        };
        let (folder, mode) = match key.strip_suffix(" rw") {
            Some(folder) => (folder, Mode::ReadWrite),
            None => (key, Mode::Read),
        };
        Folder {
            folder: folder.to_string(),
            declared: None,
            mode,
            write_pending: false,
            sockets,
            has_socket: false,
            hidden: Vec::new(),
            login_tokens: Vec::new(),
        }
    }

    /// The line to resolve again for this row: the name it was asked for, else the folder.
    pub fn line(&self) -> GrantLine {
        GrantLine {
            rel: self.declared.clone().unwrap_or_else(|| self.folder.clone()),
            mode: self.mode,
        }
    }

    /// The row without its display-only name: what a chat allowance stores and compares.
    pub fn approved(&self) -> Folder {
        Folder {
            declared: None,
            write_pending: false,
            sockets: false,
            has_socket: false,
            hidden: Vec::new(),
            login_tokens: Vec::new(),
            ..self.clone()
        }
    }
}

/// The words of the vault in every approval (`shared/vault-write-copy.json`, read by the cards too).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultCopy {
    /// The title of a card of a run that writes to the vault.
    pub card_title: String,
    /// What "Allow for this chat" reaches on the shell route, when the run uses secrets.
    pub shell_chat_note: String,
    /// The row of a run that reads the whole vault and can send data out, as a [`Folder`] key.
    pub whole_vault_row: String,
    /// What the card and the dialog say for it.
    pub whole_vault_text: String,
    /// What the native dialog says (`reach the whole vault`).
    pub whole_vault_dialog: String,
    /// The row a card shows when an online run also reads the chat's saved tool results (decided
    /// 2026-12-17), and its words: information only, never part of what is approved.
    pub saved_results_row: String,
    pub saved_results_text: String,
    /// The row of an online run that is also given the chat's temp folder (decided 2026-12-17, in
    /// the manner of the saved-results row): information only, so a card says what the run shares
    /// with the chat's other runs and its agent.
    pub chat_temp_row: String,
    pub chat_temp_text: String,
    /// The rule for the vault lines (` rw`), one sentence for the answer, the hint and the tool text.
    pub vault_line_rule: String,
}

pub fn vault_copy() -> &'static VaultCopy {
    static COPY: OnceLock<VaultCopy> = OnceLock::new();
    COPY.get_or_init(|| {
        serde_json::from_str(include_str!("../../../shared/vault-write-copy.json"))
            .expect("shared/vault-write-copy.json")
    })
}

/// The row an approval carries when the run reads the whole vault and can send data out (ADR
/// 2026-12-11, 6): part of the digest, the ticket, the chat allowance and a skill's record, so an
/// approval given without it never covers a run with it.
pub fn whole_vault_folder() -> Folder {
    Folder::from_key(&vault_copy().whole_vault_row)
}

pub fn is_whole_vault(f: &Folder) -> bool {
    f.folder == vault_copy().whole_vault_row
}

/// The row a card shows when an online run also reads the chat's saved tool results (decided
/// 2026-12-17): shown only, never in a digest, a ticket, an allowance or a key.
pub fn saved_results_folder() -> Folder {
    Folder::from_key(&vault_copy().saved_results_row)
}

/// The row a card shows when an online run is also given the chat's temp folder (decided
/// 2026-12-17, as the saved-results row): shown only, never in a digest, a ticket, an allowance or
/// a key, and never a reason for a card by itself.
pub fn chat_temp_folder() -> Folder {
    Folder::from_key(&vault_copy().chat_temp_row)
}

/// The information rows of an approval card: what the run is also given that the card says in one
/// line each and the approval never holds ([`saved_results_folder`], [`chat_temp_folder`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InfoRows {
    /// The run reads the chat's saved tool results.
    pub saved_results: bool,
    /// The run's temp is the chat's temp folder.
    pub chat_temp: bool,
}

impl InfoRows {
    /// The rows, in the order a card shows them.
    pub fn rows(self) -> Vec<Folder> {
        let mut rows = Vec::new();
        if self.saved_results {
            rows.push(saved_results_folder());
        }
        if self.chat_temp {
            rows.push(chat_temp_folder());
        }
        rows
    }
}

/// The rows of `grants`, sorted by key, one per folder.
pub fn folders(grants: &[Grant]) -> Vec<Folder> {
    let mut v: Vec<Folder> = grants.iter().map(Grant::folder).collect();
    v.sort_by_key(Folder::key);
    v.dedup_by_key(|f| f.key());
    v
}

/// What a run is told when a folder has sockets allowed that its approval did not know of.
pub const SOCKETS_AFTER_APPROVAL: &str = "sockets were allowed after this approval; ask again";

/// What a run is told when one folder has sockets allowed and another holds a socket that is not.
pub const MIXED_SOCKETS: &str = "a folder is allowed unix sockets and another holds a socket it is not allowed: grant them in separate runs";

/// Linux lifts the unix-socket filter for the whole run, never for one folder (macOS can), so a
/// run that has a folder allowed sockets and another that holds a socket and is not allowed cannot
/// be made safe: `Err` says so. The one rule, asked by the run before anything is installed and
/// by the bubblewrap backend as its backstop.
pub fn check_socket_mix(grants: &[Grant]) -> Result<(), &'static str> {
    if grants.iter().any(|g| g.sockets) && grants.iter().any(|g| g.has_socket && !g.sockets) {
        return Err(MIXED_SOCKETS);
    }
    Ok(())
}

/// The real folders of `rows` that have unix sockets allowed by `choices` right now: the snapshot
/// an approval keeps (read when the user answers, after the native dialog of "Allow sockets").
/// Sorted, without repeats.
pub fn sockets_among(choices: &Choices, rows: &[Folder]) -> Vec<String> {
    let allowed = chosen(&choices.sockets);
    let mut v: Vec<String> = rows
        .iter()
        .filter(|r| {
            let comps = table_components(&r.folder);
            allowed.iter().any(|s| starts(&comps, s))
        })
        .map(|r| r.folder.clone())
        .collect();
    v.sort();
    v.dedup();
    v
}

/// The folders of `sockets` that are rows of the card (a name that is none of them is dropped, so
/// a snapshot can only describe the request). Sorted, without repeats.
pub fn sockets_in(rows: &[Folder], sockets: &[String]) -> Vec<String> {
    let mut v: Vec<String> = rows
        .iter()
        .filter(|r| sockets.contains(&r.folder))
        .map(|r| r.folder.clone())
        .collect();
    v.sort();
    v.dedup();
    v
}

/// `rows` with `sockets` set for the folders in `snapshot`: how a native dialog and an allowance
/// line say what was approved.
pub fn with_sockets(rows: &[Folder], snapshot: &[String]) -> Vec<Folder> {
    rows.iter()
        .map(|r| Folder {
            sockets: snapshot.contains(&r.folder),
            ..r.clone()
        })
        .collect()
}

/// The keys of `rows` as a record keeps them: with `+sockets` for the folders in `sockets` (the
/// snapshot at approval).
pub fn snapshot_keys(rows: &[Folder], sockets: &[String]) -> Vec<String> {
    rows.iter()
        .map(|r| {
            Folder {
                sockets: sockets.contains(&r.folder),
                ..r.clone()
            }
            .snapshot_key()
        })
        .collect()
}

/// The real folders of `rows` that `chosen` makes read-only: only a folder of the request counts
/// and only a row that asked to write (the user can make a request stricter, never wider).
/// Sorted, without repeats. The one rule for the run card and the skill's card.
pub fn chosen_read_only(rows: &[Folder], chosen: &[String]) -> Vec<String> {
    let mut v: Vec<String> = rows
        .iter()
        .filter(|r| r.mode == Mode::ReadWrite && chosen.contains(&r.folder))
        .map(|r| r.folder.clone())
        .collect();
    v.sort();
    v.dedup();
    v
}

/// `rows` with the folders of `read_only` as read-only: what the user chose, as an allowance line,
/// a native dialog and a record show it.
pub fn with_read_only(rows: &[Folder], read_only: &[String]) -> Vec<Folder> {
    rows.iter()
        .map(|r| {
            let mut r = r.clone();
            if read_only.contains(&r.folder) {
                r.mode = Mode::Read;
                r.write_pending = false;
            }
            r
        })
        .collect()
}

/// The lines of a skill's `metadata.writer-files` with what the user chose on its card: a line that
/// asked to write and whose real folder (`rows`, resolved from the same lines) is in `read_only`
/// becomes read-only. Never wider than the lines were; a line no row names stays as it was. A vault
/// path has no read-only line (a vault path in `writer-files` is a write grant: what a skill only
/// reads is named in `files=` of the run), so one made read-only is left out, and a folder is the same
/// with or without its trailing slash. A vault row made read-only inside a folder that is still
/// declared for writing is an error: the exclusion cannot be written down, so the choice is refused.
pub fn downgraded_lines(
    lines: &[String],
    rows: &[Folder],
    read_only: &[String],
) -> Result<Vec<String>, String> {
    let same = |a: &str, b: &str| a.trim_end_matches('/') == b.trim_end_matches('/');
    let (mut kept, mut dropped) = (Vec::new(), Vec::new());
    for l in lines {
        match parse_line(l) {
            Ok(g) if g.mode == Mode::ReadWrite => {
                let chosen = rows
                    .iter()
                    .any(|r| same(&r.line().rel, &g.rel) && read_only.contains(&r.folder));
                if g.root() == Root::Vault {
                    if chosen {
                        dropped.push(g.rel.clone());
                    } else {
                        kept.push((Some(g.rel.clone()), l.clone()));
                    }
                } else {
                    let mode = if chosen { Mode::Read } else { g.mode };
                    kept.push((None, GrantLine { rel: g.rel, mode }.text()));
                }
            }
            _ => kept.push((None, l.clone())),
        }
    }
    // a dropped vault line inside a folder that is still declared would be written through that
    // folder on the next run, and there is no way to write the exclusion down: refuse the choice
    for d in &dropped {
        if let Some(parent) = kept.iter().filter_map(|(r, _)| r.as_deref()).find(|k| {
            k.ends_with('/')
                && d.starts_with(k)
                && k.trim_end_matches('/') != d.trim_end_matches('/')
        }) {
            return Err(format!(
                "{} is inside {} which is still declared for writing: make both read-only",
                d.trim_start_matches(VAULT_PREFIX),
                parent.trim_start_matches(VAULT_PREFIX)
            ));
        }
    }
    Ok(kept.into_iter().map(|(_, l)| l).collect())
}

/// Makes the grants whose real folder is in `real` read-only: what the user chose on the card
/// (stricter than the run asked). Only a grant that asked to write changes; a name that is none of
/// the grants does nothing, so the choice can never widen a run.
pub fn make_read_only(grants: &mut [Grant], real: &[String]) {
    for g in grants.iter_mut().filter(|g| real.contains(&g.real)) {
        g.line.mode = Mode::Read;
        g.write_pending = false;
    }
}

/// The sorted keys of `rows`, the form a digest takes.
pub fn keys(rows: &[Folder]) -> Vec<String> {
    let mut v: Vec<String> = rows.iter().map(Folder::key).collect();
    v.sort();
    v.dedup();
    v
}

/// The user's standing choices about folders (kept in the Keychain document, written only through
/// a native confirmation): the real folders (`~/a/b`, home-relative, each with everything under
/// it) a run may write beyond the table's `writable` list, and the ones where it may open unix
/// sockets.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct Choices {
    #[serde(default)]
    pub writable: Vec<String>,
    #[serde(default)]
    pub sockets: Vec<String>,
}

impl Choices {
    /// The most folders of each kind: the document is small.
    pub const MAX: usize = 64;
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Table {
    max_grants: usize,
    writable: Vec<String>,
    deny: Vec<String>,
    credential_files: Vec<String>,
    login_tokens: Vec<String>,
    vars: Vec<VarRow>,
}

#[derive(Deserialize)]
struct VarRow {
    folder: String,
    set: Vec<VarSet>,
}

#[derive(Deserialize)]
struct VarSet {
    name: String,
    path: String,
}

fn table() -> &'static Table {
    static T: OnceLock<Table> = OnceLock::new();
    T.get_or_init(|| {
        serde_json::from_str(include_str!("../../../shared/sandbox-folders.json"))
            .expect("shared/sandbox-folders.json")
    })
}

/// The comparison form of one folder name: NFC, then a case fold that also takes the characters
/// that only fold through the other case (`ſ` is `s`, the Kelvin sign is `k`), so `~/.ſsh` is
/// `.ssh`. The table is ASCII; what is not ASCII can only match it through these.
fn fold(name: &str) -> String {
    name.nfc()
        .flat_map(char::to_uppercase)
        .flat_map(char::to_lowercase)
        .collect()
}

/// The folders of a `~/...` entry of the table, folded (the comparison form).
fn table_components(entry: &str) -> Vec<String> {
    entry
        .strip_prefix("~/")
        .unwrap_or(entry)
        .split('/')
        .map(fold)
        .collect()
}

fn denied() -> &'static [Vec<String>] {
    static D: OnceLock<Vec<Vec<String>>> = OnceLock::new();
    D.get_or_init(|| table().deny.iter().map(|e| table_components(e)).collect())
}

fn credential_files() -> &'static [Vec<String>] {
    static C: OnceLock<Vec<Vec<String>>> = OnceLock::new();
    C.get_or_init(|| {
        table()
            .credential_files
            .iter()
            .map(|e| table_components(e))
            .collect()
    })
}

fn login_tokens() -> &'static [Vec<String>] {
    static T: OnceLock<Vec<Vec<String>>> = OnceLock::new();
    T.get_or_init(|| {
        table()
            .login_tokens
            .iter()
            .map(|e| table_components(e))
            .collect()
    })
}

fn writable_folders() -> &'static [Vec<String>] {
    static W: OnceLock<Vec<Vec<String>>> = OnceLock::new();
    W.get_or_init(|| {
        table()
            .writable
            .iter()
            .map(|e| table_components(e))
            .collect()
    })
}

/// The folders a run may write without asking (the table's caches), as `~/a/b`: what Settings shows
/// greyed next to the user's own list.
pub fn builtin_writable() -> Vec<String> {
    table().writable.clone()
}

/// The most grants one run may have.
pub fn max_grants() -> usize {
    table().max_grants
}

/// The names of the variables a granted folder sets: reserved, so a secret never overrides one
/// (`shared/secret-rules.json`, a test keeps the two in step).
pub fn variable_names() -> Vec<String> {
    table()
        .vars
        .iter()
        .flat_map(|r| r.set.iter().map(|s| s.name.clone()))
        .collect()
}

/// `a` begins with all of `b`, component by component.
fn starts(a: &[String], b: &[String]) -> bool {
    a.len() >= b.len() && a[..b.len()] == *b
}

/// Why `comps` (home-relative, folded) may not be granted: it is, is under, or holds a denied
/// folder. `None`: allowed.
fn deny_hit(comps: &[String]) -> Option<&'static str> {
    for d in denied() {
        if starts(comps, d) {
            return Some("it holds keys or settings Writer never shares with a script");
        }
        if starts(d, comps) {
            return Some("it holds a folder Writer never shares with a script");
        }
    }
    None
}

/// The refusal of a denied folder, by name: one text for the lexical and the on-disk check.
fn never_granted(rel: &str, why: &str) -> String {
    format!("{rel} is never granted: {why}")
}

/// What a caller knows when it reads a run's lines that the rules do not (handed in, never looked
/// up here): the home folder, so a path in it written absolute (`/Users/u/.aws`) is read as its
/// `~/` form, and the one folder under a denied one this run may read, read-only: the chat's
/// agent's saved tool results (`ChatHandle::agent_results`, Claude Code's
/// `~/.claude/projects/<key>/<session>/tool-results`). [`Reading::default`] knows neither: a
/// skill's lines, a folder choice, a call with no chat.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reading {
    home: Option<PathBuf>,
    /// The results folder exactly as the app handed it in, and its home-relative components in
    /// their own spelling (never folded: folding widens a refusal, never an exception); `None`
    /// when there is none or it is not under `home`.
    results: Option<(PathBuf, Vec<String>)>,
    /// The vault's root (canonical): an absolute path in it stays a vault file, as it always was
    /// (`vault_ops::confine` takes one), never a `~/` line.
    vault: Option<PathBuf>,
}

impl Reading {
    pub fn new(home: Option<&Path>, results: Option<&Path>) -> Reading {
        let home = home.map(Path::to_path_buf);
        let results = results.and_then(|r| {
            let rest = r.strip_prefix(home.as_deref()?).ok()?;
            let comps = rest
                .components()
                .map(|c| match c {
                    std::path::Component::Normal(n) => n.to_str().map(str::to_string),
                    _ => None,
                })
                .collect::<Option<Vec<String>>>()?;
            (!comps.is_empty()).then(|| (r.to_path_buf(), comps))
        });
        Reading {
            home,
            results,
            vault: None,
        }
    }

    /// The run's vault (canonical root): an absolute path in it is a vault file, not a grant.
    pub fn in_vault(mut self, vault: &Path) -> Reading {
        self.vault = Some(vault.to_path_buf());
        self
    }

    /// The chat's saved tool results are the run's fixed read-only reach (decided 2026-12-16):
    /// never a grant, so never on a card, a ticket, a key or an allowance. `lines` without those
    /// that name that folder or a file in it (the reach covers them), and whether any did
    /// (`Request::reach_named`). Lines already passed [`parse_line_with`] with this reading: a
    /// ` rw` one was refused there.
    pub fn outside_reach(&self, lines: Vec<GrantLine>) -> (Vec<GrantLine>, bool) {
        let Some((_, r)) = &self.results else {
            return (lines, false);
        };
        let (named, kept): (Vec<GrantLine>, Vec<GrantLine>) = lines.into_iter().partition(|l| {
            l.root() == Root::Home
                && components_of(l.rel.trim_start_matches('~')).is_ok_and(|c| starts(&c, r))
        });
        (kept, !named.is_empty())
    }

    /// `exact` (home-relative components in their own spelling) is the results folder or in it,
    /// compared exactly, and every denied folder it hits (on the fold, `comps`) is above it: the
    /// one exception to [`deny_hit`].
    fn excuses(&self, exact: &[String], comps: &[String]) -> bool {
        self.results.as_ref().is_some_and(|(_, r)| {
            starts(exact, r) && {
                let r = folded(r);
                denied()
                    .iter()
                    .filter(|d| starts(comps, d) || starts(d, comps))
                    .all(|d| starts(&r, d))
            }
        })
    }

    /// `path` (absolute) as its `~/` form when it is in the home folder and not in the vault: one
    /// rule for every home path.
    fn home_form(&self, path: &str) -> Option<String> {
        // a path in the vault, by the one rule that confines a vault file (links followed, a
        // missing tail kept), stays a vault file
        if self.vault.as_deref().is_some_and(|v| {
            crate::vault_ops::resolve_lenient(Path::new(path)).is_ok_and(|r| r.starts_with(v))
        }) {
            return None;
        }
        let rest = Path::new(path).strip_prefix(self.home.as_deref()?).ok()?;
        Some(if rest.as_os_str().is_empty() {
            "~".to_string()
        } else {
            format!("~/{}", rest.to_string_lossy())
        })
    }
}

/// Is `comps` (folded) a folder a run may write without asking: one of the table's, or under one.
fn writable_hit(comps: &[String]) -> bool {
    writable_folders().iter().any(|w| starts(comps, w))
}

/// `entries` (`~/a/b` keys of [`Choices`]) as folded components.
fn chosen(entries: &[String]) -> Vec<Vec<String>> {
    entries.iter().map(|e| table_components(e)).collect()
}

fn folded(comps: &[String]) -> Vec<String> {
    comps.iter().map(|c| fold(c)).collect()
}

/// The folders of `rest` (what follows `~`): empty and `.` parts dropped, `..` and NUL refused,
/// nothing left (the home folder itself) refused.
fn components_of(rest: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for part in rest.split('/') {
        match part {
            "" | "." => {}
            ".." => return Err("a folder grant has no `..`".into()),
            p if p.contains('\0') => return Err("a folder grant is plain text".into()),
            p => out.push(p.to_string()),
        }
    }
    if out.is_empty() {
        return Err("the home folder itself is never granted: name a folder in it".into());
    }
    Ok(out)
}

/// Is `line` a grant (`~` or `~/...`) rather than a vault file? A vault file whose name starts
/// with `~` and no slash (`~$draft.docx`) is a file.
pub fn is_grant_line(line: &str) -> bool {
    is_grant_line_with(line, &Reading::default())
}

/// [`is_grant_line`], where an absolute path in the home folder (`reading`) is a grant too.
fn is_grant_line_with(line: &str, reading: &Reading) -> bool {
    let t = line.trim();
    t == "~"
        || t.starts_with("~/")
        || t.starts_with("~ ")
        || ends_with_rw(t)
        || reading.home_form(split_mode(t).0).is_some()
}

/// A line that ends with whitespace and `rw`: a vault write grant (`Reports/ rw`), or a refused
/// absolute path.
fn ends_with_rw(t: &str) -> bool {
    matches!(t.rsplit_once(char::is_whitespace), Some((p, "rw")) if !p.trim().is_empty())
}

/// The path of a line and its mode: a trailing ` rw` or ` ro`, else read-only.
fn split_mode(t: &str) -> (&str, Mode) {
    match t.rsplit_once(char::is_whitespace) {
        Some((p, "rw")) => (p.trim_end(), Mode::ReadWrite),
        Some((p, "ro")) => (p.trim_end(), Mode::Read),
        _ => (t, Mode::Read),
    }
}

/// One grant line as declared: the shape and the lexical rules, no disk. `~/...` is the home
/// folder's, every other absolute path is refused (`/tmp` included: a run's `/tmp` is private, never
/// granted), and a relative
/// path is a vault write grant, which must say ` rw` (a vault file read-only is named in `files=`
/// without it).
pub fn parse_line(line: &str) -> Result<GrantLine, String> {
    parse_line_with(line, &Reading::default())
}

/// [`parse_line`] with what the caller knows ([`Reading`]): an absolute path in the home folder is
/// its `~/` form, and the chat's saved tool results may be read.
pub fn parse_line_with(line: &str, reading: &Reading) -> Result<GrantLine, String> {
    let (path, mode) = split_mode(line.trim());
    if path.starts_with('~') {
        parse_home(path, mode, reading)
    } else if let Some(home_path) = reading.home_form(path) {
        parse_home(&home_path, mode, reading)
    } else if path.starts_with('/') {
        Err("only the vault and ~/ can be granted: a vault path is relative, like Reports/ rw; a run's /tmp is its own".into())
    } else if mode != Mode::ReadWrite {
        Err(format!(
            "{path}: a vault path is granted with rw, like `Reports/ rw`; read-only files go in files= without it"
        ))
    } else {
        parse_vault(path, mode)
    }
}

/// [`parse_line`] for a line already in its internal form (`GrantLine::rel` and a mode): the one
/// a resolver and a re-check use, where a vault line may have been narrowed to read-only.
fn check_line(line: &GrantLine, reading: &Reading) -> Result<GrantLine, String> {
    match line.root() {
        Root::Home => parse_home(&line.rel, line.mode, reading),
        Root::Vault => parse_vault(
            line.rel.strip_prefix(VAULT_PREFIX).unwrap_or(&line.rel),
            line.mode,
        ),
    }
}

fn parse_home(path: &str, mode: Mode, reading: &Reading) -> Result<GrantLine, String> {
    let Some(rest) = path
        .strip_prefix('~')
        .filter(|r| r.is_empty() || r.starts_with('/'))
    else {
        return Err("a folder grant starts with ~/, like ~/.aws or ~/.aws/sso/cache rw".into());
    };
    let exact = components_of(rest)?;
    let rel = format!("~/{}", exact.join("/"));
    let comps = folded(&exact);
    if let Some(why) = deny_hit(&comps) {
        if !reading.excuses(&exact, &comps) {
            return Err(never_granted(&rel, why));
        }
        // the chat's saved tool results are read, never written, whatever is chosen later
        if mode == Mode::ReadWrite {
            return Err(format!(
                "{rel} is never granted for writing: name it without rw"
            ));
        }
    }
    if credential_files().iter().any(|c| starts(&comps, c)) {
        return Err(format!(
            "{rel} holds keys and is never granted: use a Writer secret"
        ));
    }
    Ok(GrantLine { rel, mode })
}

/// A character that would let a path read as another in a card or a dialog: controls (a newline, a
/// NUL) and the bidirectional marks and isolates.
pub(super) fn is_unsafe_char(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// A vault path: relative, plain components, nothing protected, hidden or secret-named, never the
/// vault itself. A trailing `/` says the path is a folder (kept, so a folder that does not exist
/// yet is created empty); without it a path that does not exist is a file to create.
fn parse_vault(path: &str, mode: Mode) -> Result<GrantLine, String> {
    let folder = path.ends_with('/');
    let mut comps: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => return Err(format!("{path}: a vault path has no `..`")),
            p if p.chars().any(is_unsafe_char) => {
                return Err("a vault path is plain text: no control or direction characters".into())
            }
            p => comps.push(p),
        }
    }
    if comps.is_empty() {
        return Err("the vault itself is never granted: name a folder or a file in it".into());
    }
    let rel = comps.join("/");
    let hidden = crate::vault_ops::has_hidden_segment(&rel)
        || comps.iter().any(|c| crate::code_files::is_secret_name(c));
    if hidden
        || !crate::vault_ops::rel_allowed_nested(&rel, &VAULT_PROTECTED)
        || crate::vault_ops::is_protected_rel(&rel)
    {
        return Err(format!(
            "{rel} is protected, hidden or secret-named: a script never writes there"
        ));
    }
    Ok(GrantLine {
        rel: format!("{VAULT_PREFIX}{rel}{}", if folder { "/" } else { "" }),
        mode,
    })
}

/// The lines of `text`, parsed: sorted, a folder named twice once (read and write wins), at most
/// [`max_grants`]. The first line that breaks a rule is the error.
pub fn parse_lines<'a>(lines: impl IntoIterator<Item = &'a str>) -> Result<Vec<GrantLine>, String> {
    parse_lines_with(lines, &Reading::default())
}

fn parse_lines_with<'a>(
    lines: impl IntoIterator<Item = &'a str>,
    reading: &Reading,
) -> Result<Vec<GrantLine>, String> {
    let mut out: Vec<GrantLine> = Vec::new();
    for line in lines.into_iter().map(str::trim).filter(|l| !l.is_empty()) {
        let parsed = parse_line_with(line, reading)?;
        match out.iter_mut().find(|g| g.rel == parsed.rel) {
            Some(same) => same.mode = same.mode.max(parsed.mode),
            None => out.push(parsed),
        }
    }
    out.sort();
    if out.len() > max_grants() {
        return Err(format!(
            "at most {} folders can be granted to one run",
            max_grants()
        ));
    }
    Ok(out)
}

/// The lines a run is held to where the machine gives scripts a copy-on-write vault (ADR
/// 2026-12-11): the whole vault is theirs and every change is applied, so a vault ` rw` line is a
/// no-op. Returns the lines that count and the text of those ignored (for the note the run says).
/// With `layer` false (the fallback) every line counts, as in the 2026-12-10 ADR. `layer` is the
/// engine's decision for the vault ([`super::Engine::layer_for`]), handed to whoever reads a line.
pub fn drop_vault_lines(lines: Vec<GrantLine>, layer: bool) -> (Vec<GrantLine>, Vec<String>) {
    if !layer {
        return (lines, Vec::new());
    }
    let (vault, rest): (Vec<_>, Vec<_>) = lines.into_iter().partition(|l| l.root() == Root::Vault);
    (rest, vault.iter().map(GrantLine::text).collect())
}

/// The text lines of a skill's `writer-files` split where a copy-on-write vault makes the vault ` rw`
/// ones a no-op ([`drop_vault_lines`] over text): the lines that count, and the ones ignored (for
/// the note the run says).
pub fn split_vault_texts(lines: &[String], layered: bool) -> (Vec<String>, Vec<String>) {
    lines
        .iter()
        .cloned()
        .partition(|l| !layered || !parse_line(l).is_ok_and(|g| g.root() == Root::Vault))
}

/// The lines that count of [`split_vault_texts`].
pub fn drop_vault_texts(lines: &[String], layered: bool) -> Vec<String> {
    split_vault_texts(lines, layered).0
}

/// A list parameter that holds vault files and grants (`files=`): the vault's lines as they were
/// (the one list parser, `file_list`) and the grants, parsed.
pub fn split_files(text: &str) -> Result<(Vec<String>, Vec<GrantLine>), String> {
    split_files_with(text, &Reading::default())
}

/// [`split_files`] of a run's `files=` with what its caller knows ([`Reading`]).
pub fn split_files_with(
    text: &str,
    reading: &Reading,
) -> Result<(Vec<String>, Vec<GrantLine>), String> {
    let (grants, vault): (Vec<&str>, Vec<&str>) = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .partition(|l| is_grant_line_with(l, reading));
    Ok((
        super::deps::parse_list(&vault.join("\n")),
        parse_lines_with(grants, reading)?,
    ))
}

/// The lines as cards, digests and allowances compare them (sorted, one per folder).
pub fn texts(lines: &[GrantLine]) -> Vec<String> {
    let mut v: Vec<String> = lines.iter().map(GrantLine::text).collect();
    v.sort();
    v
}

/// The components of `p` in their own spelling (an exact comparison).
fn exact_of(p: &Path) -> Vec<String> {
    p.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect()
}

fn comps_of_path(p: &Path) -> Vec<String> {
    p.components()
        .map(|c| fold(&c.as_os_str().to_string_lossy()))
        .collect()
}

/// Writer's own folders under `home` that are never granted, from the identifier the app is
/// built with (the places Tauri resolves its data, log, cache and WebKit folders to).
fn writers_own(home: &Path) -> Vec<PathBuf> {
    let id = crate::logging::identifier();
    if cfg!(target_os = "macos") {
        ["Application Support", "Logs", "Caches", "WebKit"]
            .iter()
            .map(|d| home.join("Library").join(d).join(id))
            .collect()
    } else {
        vec![
            home.join(".local/share").join(id),
            home.join(".cache").join(id),
        ]
    }
}

#[cfg(unix)]
pub(super) fn is_socket(kind: &std::fs::FileType) -> bool {
    std::os::unix::fs::FileTypeExt::is_socket(kind)
}

#[cfg(not(unix))]
pub(super) fn is_socket(_: &std::fs::FileType) -> bool {
    false
}

/// A regular file with more than one name (a hard link); one that cannot be looked at counts.
fn is_hard_linked(entry: &std::fs::DirEntry) -> bool {
    entry.metadata().map_or(true, |m| has_other_names(&m))
}

/// Does this file have more than one name (a hard link)? The one test, also the chat's temp
/// folder's (`chat_tmp::check_room`).
#[cfg(unix)]
pub(super) fn has_other_names(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.nlink() > 1
}

#[cfg(not(unix))]
pub(super) fn has_other_names(_: &std::fs::Metadata) -> bool {
    false
}

/// Turns declared grants into real folders, with the rules that depend on where things are.
pub struct Resolver {
    /// The home folder, canonical.
    home: PathBuf,
    /// Folders that are never granted wherever they are (Writer's own, the vault), as folded
    /// components, canonical when they exist.
    denied: Vec<Vec<String>>,
    /// The vault, canonical when it exists (what staging strips), and its folded components.
    vault_path: PathBuf,
    vault: Vec<String>,
    /// The user's choices (folded): folders written, folders with sockets, beyond the table.
    writable: Vec<Vec<String>>,
    sockets: Vec<Vec<String>>,
    /// The skills a link reaches in the vault (`skill::LinkedSkills`), looked for at most once per
    /// resolver, by the first vault line that needs them, whatever the number of lines.
    linked: std::cell::OnceCell<Result<super::skill::LinkedSkills, String>>,
    /// What the caller knows of the run ([`Reading`]): the chat's saved tool results.
    reading: Reading,
}

impl Resolver {
    /// `home` must exist. Writer's own folders are denied from where they really are: its data
    /// folder (`data_dir`, as the app resolved it), its log, cache and WebKit folders, and the
    /// vault.
    pub fn new(
        home: &Path,
        data_dir: Option<&Path>,
        vault: &Path,
        choices: &Choices,
    ) -> Result<Resolver, String> {
        let home = home
            .canonicalize()
            .map_err(|_| "Writer could not find the home folder".to_string())?;
        let own = writers_own(&home);
        let denied = data_dir
            .into_iter()
            .chain(std::iter::once(vault))
            .chain(own.iter().map(PathBuf::as_path))
            .map(|p| comps_of_path(&p.canonicalize().unwrap_or_else(|_| p.to_path_buf())))
            .collect();
        let vault_path = vault.canonicalize().unwrap_or_else(|_| vault.to_path_buf());
        Ok(Resolver {
            home,
            denied,
            vault: comps_of_path(&vault_path),
            vault_path,
            writable: chosen(&choices.writable),
            sockets: chosen(&choices.sockets),
            linked: std::cell::OnceCell::new(),
            reading: Reading::default(),
        })
    }

    /// Lines are read with what the caller knows ([`Reading`]), the lexical rules and these again.
    pub fn reading(mut self, reading: Reading) -> Resolver {
        self.reading = reading;
        self
    }

    fn in_writers_folders(&self, path: &Path) -> bool {
        let c = comps_of_path(path);
        self.denied.iter().any(|d| starts(&c, d) || starts(d, &c))
    }

    /// What to tell a `~/` line that is a vault file, not a home grant (vault files go through
    /// staging, with its own rules; they are never translated). `real` is the canonical path, `None`
    /// when it does not exist: the hint then names no path. A real path outside the canonical vault
    /// gets none (the generic refusal): a copyable path comes only from stripping the vault staging
    /// uses. `None`: not a vault line.
    fn vault_hint(&self, rel: &str, real: Option<&Path>, named: &Path) -> Option<String> {
        const NEVER: &str = "never a `~/` grant";
        let Some(real) = real else {
            return starts(&comps_of_path(named), &self.vault).then(|| {
                format!("{rel} does not exist; vault files are named vault-relative, {NEVER}")
            });
        };
        let inside = real.strip_prefix(&self.vault_path).ok()?;
        if inside.as_os_str().is_empty() {
            return Some(format!(
                "{rel} is the vault, {NEVER}: name its files or folders vault-relative instead"
            ));
        }
        // the one parser must read the suggestion back as one vault input (a name that starts
        // with `~` would be read as a grant)
        let text = inside
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        let one_vault_input = matches!(
            split_files(&text),
            Ok((files, grants)) if files.len() == 1 && files[0] == text && grants.is_empty()
        );
        Some(if one_vault_input {
            format!("{rel} is in the vault, {NEVER}: name the vault file instead, `{text}`")
        } else {
            format!("{rel} is in the vault, {NEVER}: name vault files vault-relative instead")
        })
    }

    /// The folder of `line` as it is on disk now.
    pub fn resolve(&self, line: &GrantLine) -> Result<Grant, String> {
        self.resolve_with(line, false)
    }

    /// [`Resolver::resolve`]; `hard_links` also hides a file inside with more than one link
    /// ([`Resolver::hidden_in`]).
    fn resolve_with(&self, line: &GrantLine, hard_links: bool) -> Result<Grant, String> {
        // the lexical rules again: a line may not have come through `parse_line`
        let checked = check_line(line, &self.reading)?;
        match checked.root() {
            Root::Home => {}
            Root::Vault => return self.resolve_vault(checked),
        }
        let rest = checked.rel.trim_start_matches("~/");
        let named = self.home.join(rest);
        let Ok(real) = named.canonicalize() else {
            return Err(self
                .vault_hint(&checked.rel, None, &named)
                .unwrap_or_else(|| format!("{} does not exist", checked.rel)));
        };
        // before the home rules: a vault on another volume is reached through a link
        if let Some(why) = self.vault_hint(&checked.rel, Some(&real), &named) {
            return Err(why);
        }
        // a line names a folder or one file
        let file = real.is_file();
        if !file && !real.is_dir() {
            return Err(format!("{} is not a file or a folder", checked.rel));
        }
        let under = real.strip_prefix(&self.home).map_err(|_| {
            format!(
                "{} leads outside the home folder, which is never granted",
                checked.rel
            )
        })?;
        if under.as_os_str().is_empty() {
            return Err(format!(
                "{} is the home folder itself, which is never granted",
                checked.rel
            ));
        }
        let under_comps = comps_of_path(under);
        // named in the chat's saved tool results (the lexical rules excused a denied folder only
        // for it): through a link the real path must stay in that folder as it is on disk
        let named_comps = comps_of_path(Path::new(rest));
        let excused = deny_hit(&named_comps);
        if let Some(why) = excused {
            let inside = self.results_expected().is_some_and(|c| real.starts_with(c));
            if !inside {
                return Err(never_granted(&checked.rel, why));
            }
        }
        if credential_files().iter().any(|c| starts(&under_comps, c))
            || (file
                && real
                    .file_name()
                    .is_some_and(|n| crate::code_files::is_secret_name(&n.to_string_lossy())))
        {
            return Err(format!(
                "{} holds keys and is never granted: use a Writer secret",
                checked.rel
            ));
        }
        // login tokens are granted by their own path, never through a folder inside them
        if login_tokens()
            .iter()
            .any(|t| starts(&under_comps, t) && under_comps.len() > t.len())
        {
            return Err(format!(
                "{} is inside a folder of login tokens: grant that folder itself, or use a Writer secret",
                checked.rel
            ));
        }
        // only a line named in the results folder leads into it, never `~/link` to it
        if deny_hit(&under_comps).is_some()
            && !(excused.is_some() && self.reading.excuses(&exact_of(under), &under_comps))
        {
            return Err(format!(
                "{} leads into a folder Writer never shares with a script",
                checked.rel
            ));
        }
        if self.in_writers_folders(&real) || self.in_writers_folders(&named) {
            return Err(format!(
                "{} is, holds or leads into Writer's own data or the vault, which are never granted",
                checked.rel
            ));
        }
        let real_rel = format!("~/{}", under.to_string_lossy());
        // write is judged on the folder that is bound, whatever the name asked for was
        let write_pending = checked.mode == Mode::ReadWrite
            && !writable_hit(&under_comps)
            && !self.writable.iter().any(|w| starts(&under_comps, w));
        let sockets = self.sockets.iter().any(|s| starts(&under_comps, s));
        let (hidden, has_socket) = if file {
            (Vec::new(), false)
        } else {
            self.hidden_in(&real, &under_comps, HIDE_DEPTH, HIDE_ENTRIES, hard_links)
                .map_err(|why| format!("{}: {why}", checked.rel))?
        };
        Ok(Grant {
            line: checked,
            path: real,
            real: real_rel,
            write_pending,
            sockets,
            has_socket,
            file,
            hidden,
            reach: false,
        })
    }

    /// A vault write line as it is on disk: confined to the vault with Writer's own rules for a
    /// write (`vault_ops::confine_with`: `.git` anywhere, the protected prefixes, no link on the
    /// way), a folder or one file, or a path that does not exist yet (a folder when declared with a
    /// trailing `/`, else a file the run creates). Never bound in the sandbox: the run stages it
    /// and Writer copies the changes back.
    fn resolve_vault(&self, checked: GrantLine) -> Result<Grant, String> {
        let declared = checked
            .rel
            .strip_prefix(VAULT_PREFIX)
            .unwrap_or(&checked.rel);
        let folder_said = declared.ends_with('/');
        let rel = declared.trim_end_matches('/');
        let confined =
            crate::vault_ops::confine_with_nested(&self.vault_path, rel, &VAULT_PROTECTED)
                .map_err(|e| format!("{rel}: {e}"))?;
        // a skill under its real path (a linked skills folder) is as protected as `.agents/skills`
        let linked = self
            .linked
            .get_or_init(|| super::skill::LinkedSkills::of(&self.vault_path))
            .as_ref()
            .map_err(|e| super::skill::run_refused(e))?;
        if linked.hides(rel) {
            return Err(format!(
                "{rel} is protected, hidden or secret-named: a script never writes there"
            ));
        }
        let file = match std::fs::metadata(&confined.abs) {
            Ok(m) if m.is_dir() => false,
            Ok(m) if m.is_file() => true,
            Ok(_) => return Err(format!("{rel} is not a file or a folder")),
            Err(_) => !folder_said,
        };
        if file && folder_said {
            return Err(format!("{rel} is a file, not a folder"));
        }
        // keyed on what it resolves to: `Reports` and `Reports/` are one folder, one key
        let canon = format!("{VAULT_PREFIX}{rel}{}", if file { "" } else { "/" });
        let checked = GrantLine {
            rel: canon.clone(),
            ..checked
        };
        Ok(Grant {
            real: canon,
            line: checked,
            path: confined.abs,
            write_pending: false,
            sockets: false,
            has_socket: false,
            file,
            hidden: Vec::new(),
            reach: false,
        })
    }

    /// What inside the folder `dir` (home-relative `under`, folded) the run must not see: credential
    /// files (the table's, and any file whose name says it holds credentials) and login-token
    /// folders reached through this folder. Links are not followed. The same walk says whether a
    /// unix socket file is inside. The walk must finish: one that is cut short (more than `entries`
    /// entries, deeper than `depth`) or meets a folder it cannot read is the error, so a grant is
    /// never given on a look that missed a corner. With `hard_links`, a regular file with more than
    /// one link is hidden too: it may be another file's content, a sandbox rule on a path cannot
    /// tell (a link made after this look is not seen).
    fn hidden_in(
        &self,
        dir: &Path,
        under: &[String],
        depth_limit: usize,
        entry_limit: usize,
        hard_links: bool,
    ) -> Result<(Vec<Hidden>, bool), String> {
        let mut out = Vec::new();
        let mut has_socket = false;
        let mut seen = 0usize;
        let mut stack = vec![(dir.to_path_buf(), under.to_vec(), 0usize)];
        while let Some((at, comps, depth)) = stack.pop() {
            let entries = std::fs::read_dir(&at).map_err(|_| TOO_LARGE.to_string())?;
            for entry in entries {
                let entry = entry.map_err(|_| TOO_LARGE.to_string())?;
                seen += 1;
                if seen > entry_limit {
                    return Err(TOO_LARGE.into());
                }
                let kind = entry.file_type().map_err(|_| TOO_LARGE.to_string())?;
                let name = entry.file_name();
                let mut here = comps.clone();
                here.push(fold(&name.to_string_lossy()));
                let path = entry.path();
                if kind.is_dir() {
                    // a login-token folder is theirs only through its own path (this grant is
                    // above it: `under` does not start with it)
                    if login_tokens().contains(&here) {
                        out.push(Hidden {
                            path,
                            dir: true,
                            token: true,
                        });
                    } else if writable_folders().contains(&here) {
                        // a cache or log folder of the table holds no credential file: its files
                        // are not looked at or counted (a big cache never makes its parent too
                        // large), but a socket or a login-token folder inside it still counts
                        let (tokens, socket) = self.scan_cache(&path, &here, depth_limit)?;
                        out.extend(tokens);
                        has_socket |= socket;
                    } else if depth < depth_limit {
                        stack.push((path, here, depth + 1));
                    } else {
                        return Err(TOO_LARGE.into());
                    }
                } else if is_socket(&kind) {
                    has_socket = true;
                } else if !kind.is_symlink() || path.is_file() {
                    let named = crate::code_files::is_secret_name(&name.to_string_lossy());
                    let linked = hard_links && kind.is_file() && is_hard_linked(&entry);
                    if named || linked || credential_files().iter().any(|c| starts(&here, c)) {
                        out.push(Hidden {
                            path,
                            dir: false,
                            token: false,
                        });
                    }
                }
            }
        }
        out.sort_by(|a, b| a.path.cmp(&b.path));
        Ok((out, has_socket))
    }

    /// What a cache or log folder of the table holds that matters to a grant above it: the
    /// login-token folders inside (hidden) and whether a unix socket file is inside. Only entry
    /// types are read, never a file's name against the credential table, and the count is its own
    /// (large) bound: past it, or a folder that cannot be read, is the same "too large" refusal.
    fn scan_cache(
        &self,
        dir: &Path,
        under: &[String],
        depth_limit: usize,
    ) -> Result<(Vec<Hidden>, bool), String> {
        let mut tokens = Vec::new();
        let mut has_socket = false;
        let mut seen = 0usize;
        let mut stack = vec![(dir.to_path_buf(), under.to_vec(), 0usize)];
        while let Some((at, comps, depth)) = stack.pop() {
            for entry in std::fs::read_dir(&at).map_err(|_| TOO_LARGE.to_string())? {
                let entry = entry.map_err(|_| TOO_LARGE.to_string())?;
                seen += 1;
                if seen > CACHE_ENTRIES {
                    return Err(TOO_LARGE.into());
                }
                let kind = entry.file_type().map_err(|_| TOO_LARGE.to_string())?;
                if kind.is_dir() {
                    let mut here = comps.clone();
                    here.push(fold(&entry.file_name().to_string_lossy()));
                    if login_tokens().contains(&here) {
                        tokens.push(Hidden {
                            path: entry.path(),
                            dir: true,
                            token: true,
                        });
                    } else if depth < depth_limit {
                        stack.push((entry.path(), here, depth + 1));
                    } else {
                        return Err(TOO_LARGE.into());
                    }
                } else if is_socket(&kind) {
                    has_socket = true;
                }
            }
        }
        Ok((tokens, has_socket))
    }

    /// Where the chat's saved tool results really are, the one rule for a link on their way: one
    /// may stand only at the denied folder above them (`~/.claude` kept in a dotfiles folder), as
    /// [`Resolver::resolve`] follows it, never at or below the project folder. `None`: none was
    /// handed in, or that folder is not there.
    fn results_expected(&self) -> Option<PathBuf> {
        let (_, comps) = self.reading.results.as_ref()?;
        let above = denied()
            .iter()
            .filter(|d| starts(&folded(comps), d))
            .map(Vec::len)
            .max()
            .unwrap_or(0);
        let root = self
            .home
            .join(comps[..above].join("/"))
            .canonicalize()
            .ok()?;
        Some(root.join(comps[above..].join("/")))
    }

    /// The chat's saved tool results as they are on disk now, bound read-only with no card
    /// ([`Reading::outside_reach`]): `None` when the caller handed none or it does not exist yet.
    /// The folder bound is where [`Resolver::results_expected`] says, and every rule of `resolve`
    /// applies, with a hard-linked file hidden too. `Err` says why it is not readable in this run.
    pub fn results_reach(&self) -> Option<Result<Grant, String>> {
        let (_, comps) = self.reading.results.as_ref()?;
        self.home.join(comps.join("/")).symlink_metadata().ok()?;
        let rel = format!("~/{}", comps.join("/"));
        let not_plain = format!("{rel} is not a plain folder");
        Some(
            self.resolve_with(
                &GrantLine {
                    rel,
                    mode: Mode::Read,
                },
                true,
            )
            .and_then(|g| {
                (!g.file && self.results_expected().as_ref() == Some(&g.path))
                    .then_some(g)
                    .ok_or(not_plain)
            })
            // never approved, so never allowed sockets, whatever the user chose for the folder
            .map(|g| Grant {
                sockets: false,
                reach: true,
                ..g
            }),
        )
    }

    /// Every line, resolved; the first refusal is the error.
    pub fn resolve_all(&self, lines: &[GrantLine]) -> Result<Vec<Grant>, String> {
        lines.iter().map(|l| self.resolve(l)).collect()
    }

    /// The variables the granted folders set (`shared/sandbox-folders.json`), matched on the
    /// folder as declared (a linked `~/.aws` is still `~/.aws` to the tool): each points at the
    /// real folder, since the run's `HOME` is its own.
    pub fn env(&self, grants: &[Grant]) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for g in grants {
            let at = table_components(&g.line.rel);
            for row in table()
                .vars
                .iter()
                .filter(|r| table_components(&r.folder) == at)
            {
                for s in &row.set {
                    let value = if s.path.is_empty() {
                        g.path.clone()
                    } else {
                        g.path.join(&s.path)
                    };
                    out.push((s.name.clone(), value.to_string_lossy().into_owned()));
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_vault_row_inside_a_folder_still_declared_for_writing_refuses_the_choice() {
        let lines = vec!["Reports/ rw".to_string(), "Reports/Private/ rw".to_string()];
        let rows = vec![
            Folder::from_key("vault:Reports/ rw"),
            Folder::from_key("vault:Reports/Private/ rw"),
        ];
        let child = ["vault:Reports/Private/".to_string()];
        assert!(downgraded_lines(&lines, &rows, &child).is_err());
        // both read-only: both left out
        let both = [
            "vault:Reports/".to_string(),
            "vault:Reports/Private/".to_string(),
        ];
        assert!(downgraded_lines(&lines, &rows, &both).unwrap().is_empty());
        // the parent alone: the child stays written, which is narrower than before
        let parent = ["vault:Reports/".to_string()];
        assert_eq!(
            downgraded_lines(&lines, &rows, &parent).unwrap(),
            ["Reports/Private/ rw".to_string()]
        );
    }

    #[test]
    fn a_vault_row_chosen_read_only_is_left_out_with_or_without_its_slash() {
        let lines = vec!["Reports/ rw".to_string(), "Notes/q.md rw".to_string()];
        let rows = vec![
            Folder::from_key("vault:Reports/ rw"),
            Folder::from_key("vault:Notes/q.md rw"),
        ];
        // nothing chosen: unchanged
        assert_eq!(downgraded_lines(&lines, &rows, &[]).unwrap(), lines);
        for chosen in ["vault:Reports/", "vault:Reports"] {
            let mut rows = rows.clone();
            rows[0].folder = chosen.to_string();
            let out = downgraded_lines(&lines, &rows, &[chosen.to_string()]).unwrap();
            assert_eq!(out, vec!["Notes/q.md rw".to_string()], "{chosen}");
        }
    }

    #[test]
    fn the_whole_vault_row_is_one_key_that_is_no_grant() {
        let row = whole_vault_folder();
        assert!(is_whole_vault(&row));
        assert_eq!(Folder::from_key(&row.key()), row);
        assert_eq!(root_of(&row.folder), Root::Home);
        assert!(!row.key().starts_with(VAULT_PREFIX));
    }

    #[test]
    fn a_vault_line_is_a_no_op_where_there_is_a_layer_and_counts_on_the_fallback() {
        let lines = parse_lines(["Reports/ rw", "~/.aws", "Notes/q.md rw"]).unwrap();
        let (kept, ignored) = drop_vault_lines(lines.clone(), true);
        assert_eq!(texts(&kept), ["~/.aws"]);
        assert_eq!(ignored, ["Notes/q.md rw", "Reports/ rw"]);
        // the fallback keeps every line, as in ADR 2026-12-10
        let (kept, ignored) = drop_vault_lines(lines.clone(), false);
        assert_eq!(kept, lines);
        assert!(ignored.is_empty());
        // a line that breaks a rule is still refused when it is read, layer or not
        assert!(parse_lines([".obsidian/x rw"]).is_err());
    }

    #[test]
    fn a_vault_write_line_parses_and_everything_absolute_or_protected_is_refused() {
        let g = parse_line("Reports/ rw").unwrap();
        assert_eq!(
            (g.rel.as_str(), g.mode),
            ("vault:Reports/", Mode::ReadWrite)
        );
        assert_eq!(g.text(), "Reports/ rw");
        assert_eq!(
            parse_line("Reports/q4.md rw").unwrap().rel,
            "vault:Reports/q4.md"
        );
        assert_eq!(parse_line("./a//b/ rw").unwrap().rel, "vault:a/b/");
        // a read-only vault path is a file of `files=`, never a grant
        assert!(parse_line("Reports/").is_err());
        for bad in [
            "/tmp rw",
            "/tmp/x rw",
            "/private/tmp rw",
            "/etc/passwd rw",
            "../x rw",
            "a/../../x rw",
            ".git/config rw",
            ".obsidian/app.json rw",
            ".writer/x rw",
            ".agents/skills/s rw",
            ".claude/x rw",
            "Notes/.hidden rw",
            "Notes/.env rw",
            "Notes/credentials.md rw",
            "./ rw",
        ] {
            assert!(parse_line(bad).is_err(), "{bad}");
        }
        // `files=`: a plain name stays a vault file, an rw line is a grant, /tmp is no grant
        let (files, grants) = split_files("a.md\nReports/ rw\n~/.aws").unwrap();
        assert_eq!(files, ["a.md"]);
        assert_eq!(grants.len(), 2);
        assert!(split_files("/tmp/x rw").is_err());
        assert!(
            !is_grant_line("/tmp/x"),
            "a bare absolute path is a vault file, refused by staging"
        );
    }

    #[test]
    fn a_vault_line_resolves_through_the_vaults_own_confinement() {
        let vault = tempfile::tempdir().unwrap();
        let root = vault.path().canonicalize().unwrap();
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.join("Reports")).unwrap();
        std::fs::write(root.join("a.md"), "a").unwrap();
        let r = Resolver::new(home.path(), None, &root, &Choices::default()).unwrap();
        let one = |l: &str| r.resolve(&parse_line(l).unwrap());
        let dir = one("Reports rw").unwrap();
        assert!(!dir.file && dir.real == "vault:Reports/" && !dir.write_pending);
        assert_eq!(dir.path, root.join("Reports"));
        // `Reports` and `Reports/` are one folder: one key
        assert_eq!(one("Reports/ rw").unwrap().line, dir.line);
        assert!(one("a.md rw").unwrap().file);
        // a path that does not exist yet: a folder with a slash, else a file
        assert!(!one("Fresh/ rw").unwrap().file);
        assert!(one("Fresh/new.md rw").unwrap().file);
        assert!(one("a.md/ rw").is_err());
        #[cfg(unix)]
        {
            let out = tempfile::tempdir().unwrap();
            std::os::unix::fs::symlink(out.path(), root.join("Leak")).unwrap();
            assert!(
                one("Leak/x.md rw").is_err(),
                "a link is never written through"
            );
        }
        let f = dir.folder();
        assert_eq!(f.key(), "vault:Reports/ rw");
        assert_eq!(f.describe(), "the vault: Reports/ (read and write)");
    }
    use super::*;
    use std::fs;

    fn rel(line: &str) -> String {
        parse_line(line).unwrap().rel
    }

    #[test]
    fn a_line_is_a_home_folder_and_a_mode() {
        assert_eq!(
            parse_line("~/.aws").unwrap(),
            GrantLine {
                rel: "~/.aws".into(),
                mode: Mode::Read
            }
        );
        assert_eq!(parse_line("~/.aws ro").unwrap().mode, Mode::Read);
        let rw = parse_line("  ~/.aws/sso/cache   rw ").unwrap();
        assert_eq!(rw.mode, Mode::ReadWrite);
        assert_eq!(rw.text(), "~/.aws/sso/cache rw");
        // normalised: slashes and dots, the folder's own case kept
        assert_eq!(rel("~//.aws/./sso/"), "~/.aws/sso");
        assert_eq!(rel("~/My Folder/x ro"), "~/My Folder/x");
        // a name that merely ends like a mode is a name
        assert_eq!(rel("~/data-rw"), "~/data-rw");
    }

    #[test]
    fn what_is_not_under_the_home_folder_is_refused() {
        for bad in [
            "",
            "/etc",
            ".aws",
            "~user/x",
            "$HOME/.aws",
            "/Users/x/.aws",
            "../x",
            "~x",
        ] {
            assert!(parse_line(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_home_folder_itself_and_dot_dot_are_refused() {
        for bad in ["~", "~/", "~/.", "~//", "~ rw", "~/rw", "~/.."] {
            let r = parse_line(bad);
            // `~/rw` is a folder named rw: the only one that parses
            if bad == "~/rw" {
                assert!(r.is_ok());
            } else {
                assert!(r.is_err(), "{bad:?}");
            }
        }
        for bad in [
            "~/a/../.ssh",
            "~/a/..",
            "~/../x",
            "~/a/../../etc",
            "~/.aws/../b",
        ] {
            let e = parse_line(bad).unwrap_err();
            assert!(e.contains(".."), "{bad}: {e}");
        }
    }

    #[test]
    fn every_deny_list_entry_is_refused_with_what_is_under_it_and_in_any_case() {
        let entries = &table().deny;
        assert!(entries.len() >= 25);
        for e in entries {
            assert!(parse_line(e).is_err(), "{e}");
            assert!(parse_line(&format!("{e} rw")).is_err(), "{e} rw");
            assert!(
                parse_line(&format!("{e}/inner/deeper")).is_err(),
                "{e}/inner"
            );
            assert!(parse_line(&e.to_uppercase()).is_err(), "{e} upper");
            assert!(parse_line(&e.to_lowercase()).is_err(), "{e} lower");
            // a folder that holds a denied one would hand it over
            if let Some((parent, _)) = e.rsplit_once('/') {
                if parent != "~" {
                    assert!(parse_line(parent).is_err(), "{parent} holds {e}");
                }
            }
        }
        // the entries the ADR names
        for named in [
            "~/.ssh",
            "~/.gnupg",
            "~/Library/Keychains",
            "~/.local/share/keyrings",
            "~/.claude",
            "~/.config/opencode",
            "~/.codex",
            "~/.mozilla",
            "~/.config/gh",
            "~/.config/git",
            "~/.gitconfig",
            "~/.git-credentials",
            "~/.netrc",
            "~/.zshrc",
            "~/.bashrc",
            "~/.profile",
            "~/Library/Application Support/Google/Chrome",
            "~/Library/Application Support/Firefox",
            "~/Library/Application Support/BraveSoftware",
            "~/Library/Application Support/Microsoft Edge",
            "~/.config/google-chrome",
            "~/.config/chromium",
            "~/.config/BraveSoftware",
        ] {
            assert!(parse_line(named).is_err(), "{named}");
        }
        // folders the table is not about are fine, even next to a denied one
        for ok in [
            "~/.aws",
            "~/.config/gcloud",
            "~/.kube",
            "~/.azure",
            "~/.sshfoo",
            "~/.config/gh-extra",
            "~/Library/Application Support/Code",
        ] {
            assert!(parse_line(ok).is_ok(), "{ok}");
        }
    }

    #[test]
    fn the_refusal_says_why_and_never_quotes_what_the_line_held_beyond_the_path() {
        let e = parse_line("~/.ssh").unwrap_err();
        assert!(e.contains("~/.ssh") && e.contains("never granted"), "{e}");
    }

    #[test]
    fn lines_are_sorted_merged_and_capped() {
        let got = parse_lines(["~/.kube", "", "~/.aws/sso/cache", "~/.aws/sso/cache rw"]).unwrap();
        assert_eq!(texts(&got), ["~/.aws/sso/cache rw", "~/.kube"]);
        let many: Vec<String> = (0..=max_grants()).map(|i| format!("~/d{i}")).collect();
        let e = parse_lines(many.iter().map(String::as_str)).unwrap_err();
        assert!(e.contains("at most"), "{e}");
        // the first broken line is the error
        assert!(parse_lines(["~/.aws", "~/.ssh"]).is_err());
    }

    #[test]
    fn files_hold_vault_files_and_grants_apart() {
        let (vault, grants) =
            split_files("Notes/a.csv\n~/.aws\n  ~$draft.docx \n~/.kube/cache rw\n").unwrap();
        assert_eq!(vault, ["Notes/a.csv", "~$draft.docx"]);
        assert_eq!(texts(&grants), ["~/.aws", "~/.kube/cache rw"]);
        assert!(split_files("a.csv\n~/.ssh").is_err());
        assert!(split_files("~").is_err());
        let (v, g) = split_files("").unwrap();
        assert!(v.is_empty() && g.is_empty());
    }

    /// A home with a few folders and a data folder and a vault beside it.
    struct Home {
        _dir: tempfile::TempDir,
        home: PathBuf,
        data: PathBuf,
        vault: PathBuf,
    }

    fn home() -> Home {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        for d in [
            ".aws/sso/cache",
            ".ssh",
            ".kube",
            ".config/gcloud",
            "plain",
            "Vault",
            "Library/Application Support/app.writer",
            "outside-target",
        ] {
            fs::create_dir_all(home.join(d)).unwrap();
        }
        fs::write(home.join(".aws/config"), "[default]\n").unwrap();
        Home {
            data: home.join("Library/Application Support/app.writer"),
            vault: home.join("Vault"),
            home,
            _dir: dir,
        }
    }

    fn resolver(h: &Home) -> Resolver {
        resolver_with(h, &Choices::default())
    }

    fn resolver_with(h: &Home, choices: &Choices) -> Resolver {
        Resolver::new(&h.home, Some(h.data.as_path()), &h.vault, choices).unwrap()
    }

    fn line(l: &str) -> GrantLine {
        parse_line(l).unwrap()
    }

    /// The linked layout (`.agents/skills` a link to `Store/skills`): a write grant never names a
    /// skill by its real path, as a file or as a folder; a folder above it is still grantable (the
    /// staging and the copy-back leave the skills out).
    #[cfg(unix)]
    #[test]
    fn a_write_grant_never_names_a_skill_reached_through_a_link() {
        let h = home();
        fs::create_dir_all(h.vault.join("Store/skills/other")).unwrap();
        fs::write(h.vault.join("Store/skills/other/SKILL.md"), "x").unwrap();
        fs::create_dir_all(h.vault.join(".agents")).unwrap();
        std::os::unix::fs::symlink("../Store/skills", h.vault.join(".agents/skills")).unwrap();
        let r = resolver(&h);
        for bad in [
            "Store/skills/other/SKILL.md rw",
            "Store/skills/other/ rw",
            "Store/skills/ rw",
        ] {
            assert!(r.resolve(&line(bad)).is_err(), "{bad}");
        }
        assert!(r.resolve(&line("Store/ rw")).is_ok());
    }

    #[test]
    fn a_folder_resolves_to_its_real_path_and_sets_the_tools_variables() {
        let h = home();
        let r = resolver(&h);
        let g = r.resolve(&line("~/.aws")).unwrap();
        assert_eq!(g.path, h.home.join(".aws"));
        assert!(!g.writable());
        let env = r.env(&[g]);
        assert_eq!(
            env,
            [
                (
                    "AWS_CONFIG_FILE".into(),
                    h.home.join(".aws/config").to_string_lossy().into_owned()
                ),
                (
                    "AWS_SHARED_CREDENTIALS_FILE".into(),
                    h.home
                        .join(".aws/credentials")
                        .to_string_lossy()
                        .into_owned()
                ),
            ]
        );
        let all = r
            .resolve_all(&[line("~/.config/gcloud"), line("~/.kube")])
            .unwrap();
        let names: Vec<String> = r.env(&all).into_iter().map(|(k, _)| k).collect();
        assert_eq!(names, ["CLOUDSDK_CONFIG", "KUBECONFIG"]);
        // a folder the table does not know is bound with no variable; so is a part of a known one
        for l in ["~/plain", "~/.aws/sso/cache rw"] {
            let g = r.resolve(&line(l)).unwrap();
            assert!(r.env(&[g]).is_empty(), "{l}");
        }
        assert!(r.resolve(&line("~/.aws/sso/cache rw")).unwrap().writable());
        // the variables are the table's, and reserved for secrets
        for n in variable_names() {
            assert!(crate::secret_consumers::is_reserved_name(&n), "{n}");
        }
    }

    #[test]
    fn a_line_may_name_one_file_with_the_same_rules_and_its_own_variable() {
        let h = home();
        fs::write(h.home.join(".kube/config"), "kube").unwrap();
        let r = resolver(&h);
        let g = r.resolve(&line("~/.aws/config")).unwrap();
        assert!(g.file && g.real == "~/.aws/config");
        let env = r.env(&[g]);
        assert_eq!(env.len(), 1);
        assert_eq!(env[0].0, "AWS_CONFIG_FILE");
        assert!(env[0].1.ends_with(".aws/config"));
        let kube = r.resolve(&line("~/.kube/config")).unwrap();
        assert_eq!(r.env(&[kube])[0].0, "KUBECONFIG");
        // a folder is not a file
        assert!(!r.resolve(&line("~/.aws")).unwrap().file);
        // the rules are the same: the deny list, outside the home, write pending
        assert!(parse_line("~/.ssh/id_ed25519").is_err());
        assert!(r.resolve(&line("~/.aws/config rw")).unwrap().write_pending);
        assert!(r.resolve(&line("~/.aws/nope")).is_err());
    }

    /// Claude Code's folder for a working folder `key` with a session `S` that saved a tool
    /// result, its transcript, its memory, another session `T`'s results, and Claude Code's
    /// settings beside it. Returns the folder (`~/.claude/projects/<key>`).
    fn claude_code_folder(h: &Home, key: &str) -> String {
        let dir = h.home.join(".claude/projects").join(key);
        for d in ["S/tool-results", "T/tool-results", "memory"] {
            fs::create_dir_all(dir.join(d)).unwrap();
        }
        fs::write(dir.join("S/tool-results/x.txt"), "result").unwrap();
        fs::write(dir.join("T/tool-results/y.txt"), "other").unwrap();
        fs::write(dir.join("S.jsonl"), "transcript").unwrap();
        fs::write(dir.join("memory/MEMORY.md"), "memory").unwrap();
        for f in [
            ".claude/settings.json",
            ".claude/settings.local.json",
            ".claude/.credentials.json",
            ".claude.json",
            ".claude.json.backup",
        ] {
            fs::write(h.home.join(f), "{}").unwrap();
        }
        format!("~/.claude/projects/{key}")
    }

    /// What the app hands a chat's run: the home folder and `~/<results>`, the chat's own saved
    /// tool results.
    fn reading_for(h: &Home, results: &str) -> Reading {
        Reading::new(
            Some(&h.home),
            Some(&h.home.join(results.trim_start_matches("~/"))),
        )
    }

    const NEVER: &str =
        "is never granted: it holds keys or settings Writer never shares with a script";

    /// The one exception to the deny list: the chat's own saved tool results, read-only, and
    /// nothing else of Claude Code's folder: not the folder, its sessions, transcripts, memory,
    /// another session's results or another working folder's (`~/V-work` shares the vault `V`'s key
    /// prefix once the vault has a folder `work`: no walk, the folder handed in or nothing).
    #[test]
    fn only_the_chats_own_saved_tool_results_are_granted_and_only_read_only() {
        let h = home();
        fs::create_dir_all(h.vault.join("work")).unwrap();
        let dir = claude_code_folder(&h, "-h-V");
        let sibling = claude_code_folder(&h, "-h-V-work");
        let results = format!("{dir}/S/tool-results");
        let reading = reading_for(&h, &results);
        let r = resolver(&h).reading(reading.clone());
        let read = |l: &str| r.resolve(&parse_line_with(l, &reading)?);
        let g = read(&results).unwrap();
        assert!(!g.file && !g.writable(), "{results}");
        let file = format!("{results}/x.txt");
        let g = read(&file).unwrap();
        assert!(g.file && !g.writable(), "{file}");
        assert_eq!(g.path, h.home.join(&file[2..]));
        // its absolute form is the same line
        let abs = h.home.join(&file[2..]).display().to_string();
        assert_eq!(
            parse_line_with(&abs, &reading).unwrap(),
            line_with(&file, &reading)
        );
        // never for writing, refused before the disk is looked at
        for rw in [format!("{file} rw"), format!("{results} rw")] {
            let rel = rw.trim_end_matches(" rw");
            assert_eq!(
                parse_line_with(&rw, &reading).unwrap_err(),
                format!("{rel} is never granted for writing: name it without rw")
            );
            let mut asked = line_with(rel, &reading);
            asked.mode = Mode::ReadWrite;
            assert!(r.resolve(&asked).is_err(), "a line that skipped the parser");
        }
        for bad in [
            dir.clone(),
            format!("{dir}/S"),
            format!("{dir}/S.jsonl"),
            format!("{dir}/memory"),
            format!("{dir}/T/tool-results"),
            format!("{dir}/T/tool-results/y.txt"),
            format!("{sibling}/S/tool-results"),
            // exact, never on the fold: a spelling that folds onto the folder is another one
            format!("{dir}/S/tool-re\u{17f}ults"),
            format!("{}/S/tool-results", dir.replace("-h-V", "-H-V")),
            "~/.claude".into(),
            "~/.claude/projects".into(),
            "~/.claude/settings.json".into(),
            "~/.claude/settings.local.json".into(),
            "~/.claude/.credentials.json".into(),
            "~/.claude.json".into(),
            "~/.claude.json.backup".into(),
        ] {
            assert_eq!(read(&bad).unwrap_err(), format!("{bad} {NEVER}"), "{bad}");
        }
        // no chat, no exception: a skill's line, a folder choice, a plain shell
        assert_eq!(parse_line(&file).unwrap_err(), format!("{file} {NEVER}"));
        assert!(resolver(&h).resolve(&line_with(&file, &reading)).is_err());
    }

    fn line_with(l: &str, reading: &Reading) -> GrantLine {
        parse_line_with(l, reading).unwrap()
    }

    /// A link never widens the results folder: one in it to Claude Code's settings or to another
    /// session, a results folder that is itself a link to `~/.ssh`, and a link from elsewhere in the
    /// home folder into it are all refused.
    #[cfg(unix)]
    #[test]
    fn a_link_never_leads_out_of_or_into_the_chats_saved_tool_results() {
        let h = home();
        let dir = claude_code_folder(&h, "-h-V");
        let results = format!("{dir}/S/tool-results");
        let at = h.home.join(&results[2..]);
        std::os::unix::fs::symlink(h.home.join(".claude/settings.json"), at.join("settings"))
            .unwrap();
        std::os::unix::fs::symlink(h.home.join(&dir[2..]).join("T"), at.join("other")).unwrap();
        std::os::unix::fs::symlink(&at, h.home.join("plain/results")).unwrap();
        let reading = reading_for(&h, &results);
        let r = resolver(&h).reading(reading.clone());
        for through in [format!("{results}/settings"), format!("{results}/other")] {
            assert_eq!(
                r.resolve(&line_with(&through, &reading)).unwrap_err(),
                format!("{through} {NEVER}")
            );
        }
        assert_eq!(
            r.resolve(&line_with("~/plain/results", &reading))
                .unwrap_err(),
            "~/plain/results leads into a folder Writer never shares with a script"
        );
        // a results folder that is a link to `~/.ssh`
        fs::create_dir_all(h.home.join(&dir[2..]).join("U")).unwrap();
        std::os::unix::fs::symlink(
            h.home.join(".ssh"),
            h.home.join(&dir[2..]).join("U/tool-results"),
        )
        .unwrap();
        let linked = format!("{dir}/U/tool-results");
        let reading = reading_for(&h, &linked);
        let r = resolver(&h).reading(reading.clone());
        assert_eq!(
            r.resolve(&line_with(&linked, &reading)).unwrap_err(),
            format!("{linked} {NEVER}")
        );
        // and one that is a link to a plain folder of the home folder (`resolve` called directly
        // for the reach's line): never where Claude Code's folder says, refused
        fs::create_dir_all(h.home.join(&dir[2..]).join("W")).unwrap();
        std::os::unix::fs::symlink(
            h.home.join("plain"),
            h.home.join(&dir[2..]).join("W/tool-results"),
        )
        .unwrap();
        let linked = format!("{dir}/W/tool-results");
        let reading = reading_for(&h, &linked);
        let r = resolver(&h).reading(reading.clone());
        assert_eq!(
            r.resolve(&line_with(&linked, &reading)).unwrap_err(),
            format!("{linked} {NEVER}")
        );
    }

    /// `~/.claude` a link to a dotfiles folder: the chat's results are still granted through it, and
    /// a link in them to the real settings is still refused.
    #[cfg(unix)]
    #[test]
    fn a_linked_claude_folder_still_grants_only_the_chats_saved_tool_results() {
        let h = home();
        fs::create_dir_all(h.home.join("dotfiles/claude")).unwrap();
        std::os::unix::fs::symlink(h.home.join("dotfiles/claude"), h.home.join(".claude")).unwrap();
        let dir = claude_code_folder(&h, "-h-V");
        let results = format!("{dir}/S/tool-results");
        let real_settings = h.home.join("dotfiles/claude/settings.json");
        std::os::unix::fs::symlink(&real_settings, h.home.join(&results[2..]).join("settings"))
            .unwrap();
        let reading = reading_for(&h, &results);
        let r = resolver(&h).reading(reading.clone());
        let g = r
            .resolve(&line_with(&format!("{results}/x.txt"), &reading))
            .unwrap();
        assert!(g.path.starts_with(h.home.join("dotfiles/claude")) && !g.writable());
        let through = format!("{results}/settings");
        assert_eq!(
            r.resolve(&line_with(&through, &reading)).unwrap_err(),
            format!("{through} {NEVER}")
        );
    }

    /// The reach (decided 2026-12-16): the folder the app named, read-only, with its key files
    /// hidden; through a linked `~/.claude` as `resolve` allows, never through a link below it;
    /// nothing when none was handed or it is not there.
    #[cfg(unix)]
    #[test]
    fn the_saved_results_reach_is_the_named_folder_and_no_link_below_claudes_folder_moves_it() {
        let h = home();
        fs::create_dir_all(h.home.join("dotfiles/claude")).unwrap();
        std::os::unix::fs::symlink(h.home.join("dotfiles/claude"), h.home.join(".claude")).unwrap();
        let dir = claude_code_folder(&h, "-h-V");
        let results = format!("{dir}/S/tool-results");
        fs::write(h.home.join(&results[2..]).join(".env"), "K=V").unwrap();
        // a hard link to a file outside: hidden by the reach's look, a grant's look keeps it
        fs::write(h.home.join("plain/outside.txt"), "outside").unwrap();
        fs::hard_link(
            h.home.join("plain/outside.txt"),
            h.home.join(&results[2..]).join("hl.txt"),
        )
        .unwrap();
        let g = resolver(&h)
            .reading(reading_for(&h, &results))
            .results_reach()
            .unwrap()
            .unwrap();
        assert_eq!(
            g.path,
            h.home.join("dotfiles/claude/projects/-h-V/S/tool-results")
        );
        assert!(!g.writable() && !g.file && !g.sockets);
        let names: Vec<_> = g
            .hidden
            .iter()
            .map(|x| x.path.file_name().unwrap())
            .collect();
        assert_eq!(names, [".env", "hl.txt"], "{:?}", g.hidden);
        let reading = reading_for(&h, &results);
        let granted = resolver(&h)
            .reading(reading.clone())
            .resolve(&line_with(&results, &reading))
            .unwrap();
        assert_eq!(granted.hidden.len(), 1, "{:?}", granted.hidden);
        // none handed, or not there yet: no reach
        assert!(resolver(&h).results_reach().is_none());
        let missing = format!("{dir}/N/tool-results");
        assert!(resolver(&h)
            .reading(reading_for(&h, &missing))
            .results_reach()
            .is_none());
        // a link below `~/.claude`: to another session's folder, to a plain folder, to `~/.ssh`
        let at = h.home.join(&dir[2..]);
        for (name, target) in [
            ("U", at.join("T/tool-results")),
            ("W", h.home.join("plain")),
            ("X", h.home.join(".ssh")),
        ] {
            fs::create_dir_all(at.join(name)).unwrap();
            std::os::unix::fs::symlink(&target, at.join(name).join("tool-results")).unwrap();
            let linked = format!("{dir}/{name}/tool-results");
            let e = resolver(&h)
                .reading(reading_for(&h, &linked))
                .results_reach()
                .unwrap()
                .unwrap_err();
            assert_eq!(e, format!("{linked} {NEVER}"));
        }
        std::os::unix::fs::symlink(h.home.join("plain"), at.join("Y")).unwrap();
        let linked = format!("{dir}/Y/tool-results");
        fs::create_dir_all(h.home.join("plain/tool-results")).unwrap();
        assert!(resolver(&h)
            .reading(reading_for(&h, &linked))
            .results_reach()
            .unwrap()
            .is_err());
    }

    /// A line that names the saved results folder or a file in it is no grant once the reach covers
    /// it; every other line stays, another session's folder and the project folder never pass.
    #[test]
    fn a_line_in_the_saved_results_is_left_to_the_reach_and_nothing_else_is() {
        let h = home();
        let dir = claude_code_folder(&h, "-h-V");
        let results = format!("{dir}/S/tool-results");
        let reading = reading_for(&h, &results);
        let lines = vec![
            line_with(&results, &reading),
            line_with(&format!("{results}/x.txt"), &reading),
            line_with("~/.aws", &reading),
            line_with("Reports/ rw", &reading),
        ];
        assert_eq!(
            texts(&reading.outside_reach(lines.clone()).0),
            ["Reports/ rw", "~/.aws"]
        );
        // with no results folder handed in, nothing is taken out
        assert!(
            reading.outside_reach(lines.clone()).1,
            "it says a line named them"
        );
        assert!(!reading.outside_reach(lines[2..].to_vec()).1);
        assert_eq!(
            Reading::default().outside_reach(lines.clone()),
            (lines, false)
        );
        for bad in [dir.clone(), format!("{dir}/T/tool-results")] {
            assert_eq!(
                parse_line_with(&bad, &reading).unwrap_err(),
                format!("{bad} {NEVER}")
            );
        }
    }

    /// An absolute path in the home folder is its `~/` form, for every home path; outside it, or
    /// with no home folder known, the refusal of today.
    #[test]
    fn an_absolute_path_in_the_home_folder_is_read_as_its_home_form() {
        let h = home();
        let reading = Reading::new(Some(&h.home), None);
        let abs = |rel: &str| h.home.join(rel).display().to_string();
        assert_eq!(
            parse_line_with(&abs(".aws/config"), &reading).unwrap(),
            parse_line("~/.aws/config").unwrap()
        );
        assert_eq!(
            parse_line_with(&format!("{} rw", abs(".aws/sso/cache")), &reading).unwrap(),
            parse_line("~/.aws/sso/cache rw").unwrap()
        );
        let (files, grants) =
            split_files_with(&format!("Notes/a.csv\n{}", abs(".kube")), &reading).unwrap();
        assert_eq!(files, ["Notes/a.csv"]);
        assert_eq!(texts(&grants), ["~/.kube"]);
        // the same rules as the `~/` form
        assert_eq!(
            parse_line_with(&abs(".ssh"), &reading).unwrap_err(),
            parse_line("~/.ssh").unwrap_err()
        );
        assert!(parse_line_with(&h.home.display().to_string(), &reading).is_err());
        assert!(parse_line_with(&abs("a/../.ssh"), &reading).is_err());
        for refused in ["/etc/hosts", "/tmp/x rw"] {
            assert!(parse_line_with(refused, &reading)
                .unwrap_err()
                .starts_with("only the vault and ~/ can be granted"));
        }
        assert!(
            parse_line(&abs(".aws/config")).is_err(),
            "no home folder known"
        );
        // a path in the vault stays a vault file, as it always was (`vault_ops::confine`)
        let in_vault = Reading::new(Some(&h.home), None).in_vault(&h.vault);
        let note = h.vault.join("Notes/a.csv").display().to_string();
        let (files, grants) = split_files_with(&note, &in_vault).unwrap();
        assert_eq!((files, grants), (vec![note.clone()], vec![]));
        assert!(parse_line_with(&format!("{note} rw"), &in_vault)
            .unwrap_err()
            .starts_with("only the vault and ~/ can be granted"));
    }

    /// A vault reached through a link in the home folder: an absolute path through the link is in
    /// the vault by the rule that confines a vault file (links followed), so it stays a vault file
    /// and is never a `~/` grant.
    #[cfg(unix)]
    #[test]
    fn an_absolute_path_through_a_link_to_the_vault_stays_a_vault_file() {
        let h = home();
        std::os::unix::fs::symlink(&h.vault, h.home.join("VaultLink")).unwrap();
        let reading = Reading::new(Some(&h.home), None).in_vault(&h.vault);
        let note = h.home.join("VaultLink/Notes/a.csv").display().to_string();
        let (files, grants) = split_files_with(&note, &reading).unwrap();
        assert_eq!((files, grants), (vec![note], vec![]));
    }

    #[test]
    fn a_credential_file_is_never_granted_and_is_hidden_inside_a_granted_folder() {
        // by the table's list, on any line
        for bad in [
            "~/.aws/credentials",
            "~/.docker/config.json",
            "~/.config/gcloud/credentials.db",
            "~/.kube/token",
            "~/.aws/credentials rw",
        ] {
            let e = parse_line(bad).unwrap_err();
            assert!(
                e.contains("Writer secret") || e.contains("never granted"),
                "{bad}: {e}"
            );
        }
        let h = home();
        fs::write(h.home.join(".aws/credentials"), "keys").unwrap();
        fs::write(h.home.join(".aws/config"), "cfg").unwrap();
        fs::write(h.home.join(".aws/sso/cache/tok.json"), "login").unwrap();
        fs::create_dir_all(h.home.join("plain/deep/er")).unwrap();
        fs::write(h.home.join("plain/.env"), "A=1").unwrap();
        fs::write(h.home.join("plain/deep/er/.env.local"), "A=1").unwrap();
        fs::write(h.home.join("plain/deep/my-password.txt"), "x").unwrap();
        fs::write(h.home.join("plain/deep/notes.txt"), "fine").unwrap();
        fs::write(h.home.join("plain/id_ed25519"), "key").unwrap();
        let r = resolver(&h);
        // a file whose name says it holds credentials is refused by name
        let e = r.resolve(&line("~/plain/.env")).unwrap_err();
        assert!(e.contains("Writer secret"), "{e}");
        assert!(r.resolve(&line("~/plain/deep/notes.txt")).is_ok());
        // inside a folder they are hidden, and the card hears their names, not their paths
        let aws = r.resolve(&line("~/.aws")).unwrap();
        let mut names: Vec<String> = aws.hidden.iter().map(|x| x.name()).collect();
        names.sort();
        assert_eq!(names, ["cache", "credentials"]);
        assert!(aws
            .hidden
            .iter()
            .any(|x| x.name() == "credentials" && !x.token && !x.dir));
        assert!(aws
            .hidden
            .iter()
            .any(|x| x.name() == "cache" && x.token && x.dir));
        let f = aws.folder();
        assert_eq!(f.hidden, ["credentials"]);
        assert_eq!(f.login_tokens, ["cache"]);
        assert!(f.hidden.iter().all(|n| !n.contains('/')));
        // the token folder is granted by its own path, and then nothing in it is hidden
        let cache = r.resolve(&line("~/.aws/sso/cache")).unwrap();
        assert!(cache.hidden.is_empty());
        // the Azure token stores and gcloud's legacy credentials are keys and logins too
        for bad in [
            "~/.azure/msal_token_cache.json",
            "~/.azure/msal_token_cache.bin",
            "~/.azure/accessTokens.json",
            "~/.azure/service_principal_entries.json",
            "~/.azure/msal_token_cache.json rw",
        ] {
            let e = parse_line(bad).unwrap_err();
            assert!(
                e.contains("Writer secret") || e.contains("never granted"),
                "{bad}: {e}"
            );
        }
        fs::create_dir_all(h.home.join(".azure")).unwrap();
        fs::create_dir_all(h.home.join(".config/gcloud/legacy_credentials/me")).unwrap();
        fs::write(h.home.join(".azure/msal_token_cache.json"), "tok").unwrap();
        fs::write(h.home.join(".azure/accessTokens.json"), "tok").unwrap();
        fs::write(h.home.join(".azure/azureProfile.json"), "profile").unwrap();
        fs::write(
            h.home.join(".config/gcloud/legacy_credentials/me/adc.json"),
            "tok",
        )
        .unwrap();
        fs::write(h.home.join(".config/gcloud/configurations"), "cfg").unwrap();
        let azure = r.resolve(&line("~/.azure")).unwrap();
        let mut got: Vec<String> = azure.hidden.iter().map(|x| x.name()).collect();
        got.sort();
        assert_eq!(got, ["accessTokens.json", "msal_token_cache.json"]);
        let gcloud = r.resolve(&line("~/.config/gcloud")).unwrap();
        assert!(gcloud
            .hidden
            .iter()
            .any(|x| x.name() == "legacy_credentials" && x.token && x.dir));
        // a login-token folder is granted by its own path; a folder inside it is refused, since
        // nothing would hide the tokens the way a grant of the folder itself does
        assert!(r
            .resolve(&line("~/.config/gcloud/legacy_credentials"))
            .is_ok());
        fs::create_dir_all(h.home.join(".aws/sso/cache/inner")).unwrap();
        for inner in [
            "~/.aws/sso/cache/inner",
            "~/.config/gcloud/legacy_credentials/me",
        ] {
            let e = r.resolve(&line(inner)).unwrap_err();
            assert!(e.contains("login tokens"), "{inner}: {e}");
        }
        // nested credential names are found, other files are not
        let plain = r.resolve(&line("~/plain")).unwrap();
        let mut got: Vec<String> = plain.hidden.iter().map(|x| x.name()).collect();
        got.sort();
        assert_eq!(got, [".env", ".env.local", "id_ed25519", "my-password.txt"]);
        // a file is not hidden from itself, and the card keeps these out of the approval key
        assert_eq!(plain.folder().key(), "~/plain");
    }

    /// The look for hidden things must finish: too many entries, too deep or a folder that cannot
    /// be read refuses the grant ("name a narrower folder"), never gives it on a partial look.
    #[test]
    fn a_look_that_cannot_finish_refuses_the_grant() {
        let h = home();
        let r = resolver(&h);
        let big = h.home.join("big");
        fs::create_dir_all(big.join("a/b/c")).unwrap();
        for i in 0..5 {
            fs::write(big.join(format!("f{i}")), "x").unwrap();
        }
        let under = comps_of_path(Path::new("big"));
        // within the limits it finishes
        assert!(r.hidden_in(&big, &under, 6, 100, false).is_ok());
        // too wide
        let e = r.hidden_in(&big, &under, 6, 3, false).unwrap_err();
        assert!(e.contains("narrower folder"), "{e}");
        // too deep: a folder below the depth limit is not looked into
        let e = r.hidden_in(&big, &under, 1, 100, false).unwrap_err();
        assert!(e.contains("narrower folder"), "{e}");
        // the real limits are what `resolve` uses: a wide enough folder is refused by name
        let wide = h.home.join("wide");
        fs::create_dir_all(&wide).unwrap();
        for i in 0..(HIDE_ENTRIES + 1) {
            fs::write(wide.join(format!("{i}")), "").unwrap();
        }
        let e = r.resolve(&line("~/wide")).unwrap_err();
        assert!(
            e.starts_with("~/wide:") && e.contains("narrower folder"),
            "{e}"
        );
    }

    /// A tool's cache folder holds no credential file and is not looked into: a big one never
    /// makes its parent "too large to check" (`~/.kube` with a huge `cache/`).
    #[test]
    fn a_big_cache_folder_of_the_table_does_not_make_its_parent_too_large() {
        let h = home();
        let cache = h.home.join(".kube/cache");
        fs::create_dir_all(&cache).unwrap();
        for i in 0..(HIDE_ENTRIES + 5_000) {
            fs::write(cache.join(format!("{i}")), "").unwrap();
        }
        fs::write(h.home.join(".kube/config"), "cfg").unwrap();
        let g = resolver(&h).resolve(&line("~/.kube")).unwrap();
        assert!(g.hidden.is_empty());
        // the cache granted by its own path is looked into as any folder: too many entries there
        // is still a refusal, the rule is about folders above it
        assert!(resolver(&h).resolve(&line("~/.kube/cache")).is_err());
    }

    /// A socket inside a cache folder of the table that the walk skips still says so (the cache
    /// is not read for credential files, but its entry types are).
    #[cfg(unix)]
    #[test]
    fn a_socket_inside_a_skipped_cache_still_counts() {
        let h = home();
        let cache = h.home.join(".kube/cache/deep");
        fs::create_dir_all(&cache).unwrap();
        let r = resolver(&h);
        assert!(!r.resolve(&line("~/.kube")).unwrap().has_socket);
        let _listener = std::os::unix::net::UnixListener::bind(cache.join("s")).unwrap();
        assert!(r.resolve(&line("~/.kube")).unwrap().has_socket);
    }

    /// The login-token folders `~/.aws/cli/cache` and `~/.kube/cache/oidc-login` are hidden inside
    /// a granted parent (the second one inside a cache the walk skips) and stay writable when
    /// granted by their own path.
    #[test]
    fn the_cli_and_oidc_token_caches_are_hidden_above_and_writable_by_their_own_path() {
        let h = home();
        fs::create_dir_all(h.home.join(".aws/cli/cache")).unwrap();
        fs::write(h.home.join(".aws/cli/cache/t.json"), "tok").unwrap();
        fs::create_dir_all(h.home.join(".kube/cache/oidc-login")).unwrap();
        fs::write(h.home.join(".kube/cache/oidc-login/t"), "tok").unwrap();
        let r = resolver(&h);
        let aws = r.resolve(&line("~/.aws")).unwrap();
        assert!(aws
            .hidden
            .iter()
            .any(|x| x.token && x.path.ends_with(".aws/cli/cache")));
        let kube = r.resolve(&line("~/.kube")).unwrap();
        assert!(kube
            .hidden
            .iter()
            .any(|x| x.token && x.path.ends_with(".kube/cache/oidc-login")));
        // by their own path: nothing hidden, writable
        for l in ["~/.aws/cli/cache rw", "~/.kube/cache/oidc-login rw"] {
            let g = r.resolve(&line(l)).unwrap();
            assert!(g.hidden.is_empty() && g.writable(), "{l}");
        }
    }

    /// A folder inside the grant that cannot be read is a corner the look missed.
    #[cfg(unix)]
    #[test]
    fn an_unreadable_folder_inside_a_grant_refuses_it() {
        use std::os::unix::fs::PermissionsExt;
        let h = home();
        let r = resolver(&h);
        let dir = h.home.join("closed");
        fs::create_dir_all(dir.join("locked")).unwrap();
        fs::set_permissions(dir.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
        // (a process that is root reads it anyway: then there is nothing to refuse)
        let unreadable = fs::read_dir(dir.join("locked")).is_err();
        let got = r.resolve(&line("~/closed"));
        fs::set_permissions(dir.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
        if unreadable {
            assert!(got.unwrap_err().contains("narrower folder"));
        }
    }

    #[test]
    fn a_missing_path_is_refused_at_resolve_time() {
        let h = home();
        let r = resolver(&h);
        assert!(r
            .resolve(&line("~/nope"))
            .unwrap_err()
            .contains("does not exist"));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_into_a_denied_or_foreign_place_is_refused_by_its_real_path() {
        use std::os::unix::fs::symlink;
        let h = home();
        let r = resolver(&h);
        // the name is fine, the target is not
        for (name, target) in [
            ("to-ssh", h.home.join(".ssh")),
            ("to-ssh-inner", h.home.join(".ssh")),
            ("to-home", h.home.clone()),
            ("to-data", h.data.clone()),
            ("to-vault", h.vault.clone()),
            ("to-etc", PathBuf::from("/etc")),
        ] {
            symlink(&target, h.home.join(name)).unwrap();
            let e = r.resolve(&line(&format!("~/{name}"))).unwrap_err();
            assert!(!e.contains(&*h.home.to_string_lossy()), "no path in {e}");
        }
        // a link to an allowed folder resolves to the real folder, which is what is bound
        symlink(h.home.join("plain"), h.home.join("alias")).unwrap();
        assert_eq!(
            r.resolve(&line("~/alias")).unwrap().path,
            h.home.join("plain")
        );
        // and one whose target is a denied folder by its case on a case-insensitive disk
        symlink(h.home.join(".SSH"), h.home.join("upper")).unwrap();
        assert!(r.resolve(&line("~/upper")).is_err());
    }

    #[test]
    fn writers_data_folder_the_vault_and_what_holds_them_are_refused() {
        let h = home();
        let r = resolver(&h);
        for l in [
            "~/Library/Application Support/app.writer",
            "~/Library/Application Support/app.writer/python",
            "~/Library/Application Support",
            "~/Library",
        ] {
            fs::create_dir_all(h.home.join(l.trim_start_matches("~/"))).unwrap();
            let e = r
                .resolve(&GrantLine {
                    rel: l.into(),
                    mode: Mode::Read,
                })
                .unwrap_err();
            assert!(
                e.contains("never granted") || e.contains("never share"),
                "{l}: {e}"
            );
        }
    }

    #[test]
    fn a_home_line_inside_the_vault_says_what_to_write_instead() {
        let h = home();
        let r = resolver(&h);
        fs::create_dir_all(h.vault.join("a/Sub")).unwrap();
        fs::write(h.vault.join("a/Sub/Note.md"), "x").unwrap();
        let e = r.resolve(&line("~/Vault/a/Sub/Note.md")).unwrap_err();
        assert_eq!(
            e,
            "~/Vault/a/Sub/Note.md is in the vault, never a `~/` grant: name the vault file instead, `a/Sub/Note.md`"
        );
        let e = r.resolve(&line("~/Vault/a/Sub")).unwrap_err();
        assert!(e.contains("instead, `a/Sub`"), "{e}");
        let e = r.resolve(&line("~/Vault")).unwrap_err();
        assert_eq!(
            e,
            "~/Vault is the vault, never a `~/` grant: name its files or folders vault-relative instead"
        );
        // Writer's data folder keeps its own message
        let e = r
            .resolve(&line("~/Library/Application Support/app.writer"))
            .unwrap_err();
        assert!(e.contains("Writer's own data"), "{e}");
    }

    /// Folding and the missing path are judged without the disk (a case-sensitive disk has no
    /// `~/vault`).
    #[test]
    fn the_vault_hint_folds_the_name_and_copies_only_a_real_path() {
        let h = home();
        let r = resolver(&h);
        let e = r
            .vault_hint("~/vault/a", None, &h.home.join("vault/a"))
            .unwrap();
        assert_eq!(
            e,
            "~/vault/a does not exist; vault files are named vault-relative, never a `~/` grant"
        );
        assert!(r.vault_hint("~/x", None, &h.home.join("plain/a")).is_none());
        // the name folds onto the vault, the real path is a sibling: the generic refusal
        assert!(r
            .vault_hint(
                "~/vault/a",
                Some(&h.home.join("plain")),
                &h.home.join("vault/a")
            )
            .is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_from_home_into_the_vault_is_judged_by_its_real_path() {
        use std::os::unix::fs::symlink;
        let h = home();
        let r = resolver(&h);
        fs::write(h.vault.join("n.md"), "x").unwrap();
        symlink(h.vault.join("n.md"), h.home.join("plain/link.md")).unwrap();
        let e = r.resolve(&line("~/plain/link.md")).unwrap_err();
        assert!(e.contains("instead, `n.md`"), "{e}");
        // a link out of the vault is not the vault's: the name alone gives no suggestion
        let out = h.home.join("plain/out");
        symlink(&out, h.vault.join("leaves")).unwrap();
        fs::create_dir_all(&out).unwrap();
        let e = r.resolve(&line("~/Vault/leaves")).unwrap_err();
        assert!(e.contains("Writer's own data or the vault"), "{e}");
    }

    #[cfg(unix)]
    #[test]
    fn a_vault_on_another_volume_is_hinted_before_the_outside_home_refusal() {
        use std::os::unix::fs::symlink;
        let h = home();
        let other = tempfile::tempdir().unwrap();
        let vault = other.path().canonicalize().unwrap();
        fs::write(vault.join("n.md"), "x").unwrap();
        symlink(vault.join("n.md"), h.home.join("plain/v.md")).unwrap();
        let r =
            Resolver::new(&h.home, Some(h.data.as_path()), &vault, &Choices::default()).unwrap();
        let e = r.resolve(&line("~/plain/v.md")).unwrap_err();
        assert!(e.contains("instead, `n.md`"), "{e}");
    }

    #[cfg(unix)]
    #[test]
    fn a_suggestion_that_would_read_as_a_grant_names_no_path() {
        use std::os::unix::fs::symlink;
        let h = home();
        let r = resolver(&h);
        fs::create_dir_all(h.vault.join("~ drafts")).unwrap();
        fs::write(h.vault.join("~ drafts/n.md"), "x").unwrap();
        symlink(h.vault.join("~ drafts/n.md"), h.home.join("plain/d.md")).unwrap();
        let e = r.resolve(&line("~/plain/d.md")).unwrap_err();
        assert_eq!(
            e,
            "~/plain/d.md is in the vault, never a `~/` grant: name vault files vault-relative instead"
        );
    }

    #[test]
    fn a_deny_entry_is_refused_at_resolve_time_even_when_the_declaration_was_skipped() {
        let h = home();
        let r = resolver(&h);
        let forged = GrantLine {
            rel: "~/.ssh".into(),
            mode: Mode::ReadWrite,
        };
        assert!(r.resolve(&forged).is_err());
        let write_anywhere = GrantLine {
            rel: "~/plain".into(),
            mode: Mode::ReadWrite,
        };
        assert!(r.resolve(&write_anywhere).unwrap().write_pending);
        let dotdot = GrantLine {
            rel: "~/plain/../.ssh".into(),
            mode: Mode::Read,
        };
        assert!(r.resolve(&dotdot).is_err());
    }
    #[test]
    fn write_is_an_allow_list_the_user_extends_and_judged_on_the_bound_folder() {
        let h = home();
        for d in [
            ".aws/cli/cache",
            ".kube/cache",
            ".azure",
            ".config/gcloud/logs",
            ".local/bin",
        ] {
            fs::create_dir_all(h.home.join(d)).unwrap();
        }
        let r = resolver(&h);
        // the table's caches, and what is under them, are writable without asking
        for ok in [
            "~/.aws/sso/cache rw",
            "~/.aws/cli/cache rw",
            "~/.kube/cache rw",
            "~/.config/gcloud/logs rw",
        ] {
            assert!(!r.resolve(&line(ok)).unwrap().write_pending, "{ok}");
        }
        // a whole configuration folder is not a cache: settings and extensions a script could
        // rewrite are the user's to allow, and the table does not list them
        for whole in ["~/.config/gcloud", "~/.azure"] {
            assert!(!writable_hit(&table_components(whole)), "{whole}");
            assert!(
                r.resolve(&line(&format!("{whole} rw")))
                    .unwrap()
                    .write_pending
            );
        }
        // any other `rw` line parses (a card can show it) and is pending, never allowed silently
        for pending in ["~/.aws rw", "~/.kube rw", "~/plain rw", "~/.local/bin rw"] {
            assert!(
                r.resolve(&line(pending)).unwrap().write_pending,
                "{pending}"
            );
        }
        // an autostart folder is on the deny list: not a choice at all
        assert!(parse_line("~/Library/LaunchAgents rw").is_err());
        // read-only is never pending
        assert!(!r.resolve(&line("~/.aws")).unwrap().write_pending);
        // the user's choice clears it, for the folder and what is under it, and nothing else
        let chose = Choices {
            writable: vec!["~/plain".into()],
            sockets: vec![],
        };
        let r = resolver_with(&h, &chose);
        assert!(!r.resolve(&line("~/plain rw")).unwrap().write_pending);
        assert!(r.resolve(&line("~/.local/bin rw")).unwrap().write_pending);
        fs::create_dir_all(h.home.join("plain/inner")).unwrap();
        assert!(!r.resolve(&line("~/plain/inner rw")).unwrap().write_pending);
        // the pending row is display only: allowing it changes no key
        let key = |r: &Resolver| r.resolve(&line("~/plain rw")).unwrap().folder().key();
        assert_eq!(key(&r), key(&resolver(&h)));
        for w in &table().writable {
            assert!(
                deny_hit(&table_components(w)).is_none(),
                "{w}: never a denied folder"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_holds_a_socket_says_so_and_a_link_to_one_does_not_count() {
        let h = home();
        fs::create_dir_all(h.home.join("plain")).unwrap();
        let r = resolver(&h);
        assert!(!r.resolve(&line("~/plain")).unwrap().has_socket);
        let sock = h.home.join("plain/s");
        let _listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        let g = r.resolve(&line("~/plain")).unwrap();
        assert!(g.has_socket && g.folder().has_socket);
        // a link to the socket is a link, not a socket file of this folder
        fs::remove_file(&sock).unwrap();
        fs::create_dir_all(h.home.join("other")).unwrap();
        let other = h.home.join("other/s");
        let _l2 = std::os::unix::net::UnixListener::bind(&other).unwrap();
        std::os::unix::fs::symlink(&other, h.home.join("plain/link")).unwrap();
        assert!(!r.resolve(&line("~/plain")).unwrap().has_socket);
    }

    #[test]
    fn unix_sockets_are_a_choice_per_folder_and_a_snapshot_not_a_key() {
        let h = home();
        fs::create_dir_all(h.home.join("plain/sock")).unwrap();
        let none = resolver(&h).resolve(&line("~/plain")).unwrap();
        assert!(!none.sockets);
        let r = resolver_with(
            &h,
            &Choices {
                writable: vec![],
                sockets: vec!["~/plain".into()],
            },
        );
        let some = r.resolve(&line("~/plain")).unwrap();
        assert!(some.sockets);
        assert!(r.resolve(&line("~/plain/sock")).unwrap().sockets);
        assert!(!r.resolve(&line("~/.kube")).unwrap().sockets);
        // sockets are no part of a key (the approval is of the request); a record keeps them as a
        // snapshot of what the user had allowed when they approved
        assert_eq!(none.folder().key(), "~/plain");
        assert_eq!(some.folder().key(), "~/plain");
        assert_eq!(some.folder().approved(), none.folder().approved());
        assert_eq!(some.folder().snapshot_key(), "~/plain +sockets");
        let back = Folder::from_key("~/.docker/x rw +sockets");
        assert_eq!(back.folder, "~/.docker/x");
        assert!(back.sockets && back.mode == Mode::ReadWrite);
        assert_eq!(back.key(), "~/.docker/x rw");
        assert_eq!(back.snapshot_key(), "~/.docker/x rw +sockets");
        assert!(back.describe().contains("unix sockets allowed"));
        // the snapshot an approval keeps: the folders that have sockets allowed now, as they are
        // read when the user answers, and the record keys that carry it
        let choices = Choices {
            writable: vec![],
            sockets: vec!["~/plain".into()],
        };
        let rows = [none.folder(), r.resolve(&line("~/.kube")).unwrap().folder()];
        assert_eq!(sockets_among(&choices, &rows), ["~/plain"]);
        assert!(sockets_among(&Choices::default(), &rows).is_empty());
        assert_eq!(
            snapshot_keys(&rows, &["~/plain".to_string()]),
            ["~/plain +sockets", "~/.kube"]
        );
    }

    #[test]
    fn the_autostart_and_the_other_agents_and_browsers_are_on_the_deny_list() {
        for named in [
            "~/Library/LaunchAgents",
            "~/.config/autostart",
            "~/.config/systemd/user",
            "~/.config/environment.d",
            "~/.local/share/opencode",
            "~/Library/Application Support/Google/Chrome Beta",
            "~/Library/Application Support/Google/Chrome Canary",
            "~/Library/Application Support/Arc",
            "~/Library/Application Support/Vivaldi",
            "~/Library/Application Support/com.operasoftware.Opera",
            "~/Library/Application Support/Chromium",
            "~/.config/microsoft-edge",
            "~/.config/vivaldi",
            "~/snap/firefox",
            "~/.var/app/org.mozilla.firefox",
        ] {
            assert!(parse_line(named).is_err(), "{named}");
            assert!(parse_line(&format!("{named}/inner")).is_err(), "{named}");
        }
    }

    #[test]
    fn a_name_that_only_folds_onto_a_denied_one_is_refused() {
        // the long s folds through the other case; spellings of `.ssh` are all refused
        for bad in [
            "~/.\u{17f}sh",
            "~/.s\u{17f}h",
            "~/.\u{17f}SH",
            "~/.SSH",
            "~/.\u{17f}sh/inner",
        ] {
            assert!(parse_line(bad).is_err(), "{bad}");
        }
        assert!(parse_line("~/.\u{17f}sh").is_err());
        // `~/.aws` has no such twin: its folded spelling is allowed
        assert!(parse_line("~/.AWS").is_ok());
        // the fold is the one the table uses
        assert_eq!(fold("\u{17f}"), "s");
        assert_eq!(fold("\u{212a}"), "k");
    }

    #[test]
    fn writers_logs_caches_and_webkit_folders_are_refused_where_they_are() {
        let h = home();
        let r = resolver(&h);
        for own in writers_own(&h.home) {
            fs::create_dir_all(&own).unwrap();
            let rel = format!("~/{}", own.strip_prefix(&h.home).unwrap().display());
            let e = r
                .resolve(&GrantLine {
                    rel,
                    mode: Mode::Read,
                })
                .unwrap_err();
            assert!(
                e.contains("never granted") || e.contains("never share"),
                "{e}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_approved_folder_is_the_real_one_and_a_link_re_pointed_is_another_row() {
        use std::os::unix::fs::symlink;
        let h = home();
        let r = resolver(&h);
        symlink(h.home.join("plain"), h.home.join("alias")).unwrap();
        let g = r.resolve(&line("~/alias")).unwrap();
        let f = g.folder();
        assert_eq!(f.folder, "~/plain");
        assert_eq!(f.declared.as_deref(), Some("~/alias"));
        assert_eq!(f.key(), "~/plain");
        // a name that is its own folder shows no second name
        let own = r.resolve(&line("~/plain")).unwrap().folder();
        assert_eq!(own.declared, None);
        assert_eq!(own.key(), f.key());
        assert_eq!(own.approved(), f.approved());
        // re-pointed: the same declaration is another approval
        fs::remove_file(h.home.join("alias")).unwrap();
        symlink(h.home.join("outside-target"), h.home.join("alias")).unwrap();
        let moved = r.resolve(&line("~/alias")).unwrap().folder();
        assert_eq!(moved.key(), "~/outside-target");
        assert_ne!(keys(&[moved]), keys(&[f]));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_folder_that_may_not_be_written_is_not_written() {
        use std::os::unix::fs::symlink;
        let h = home();
        let r = resolver(&h);
        symlink(h.home.join("plain"), h.home.join(".aws/sso/cache/lnk")).unwrap();
        let g = r.resolve(&line("~/.aws/sso/cache/lnk rw")).unwrap();
        assert!(g.write_pending, "the folder bound is ~/plain");
        // read-only through the same link is fine
        assert!(
            !r.resolve(&line("~/.aws/sso/cache/lnk"))
                .unwrap()
                .write_pending
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_aws_still_sets_the_variables_the_declared_folder_has() {
        use std::os::unix::fs::symlink;
        let h = home();
        let r = resolver(&h);
        fs::create_dir_all(h.home.join("dotfiles/aws")).unwrap();
        fs::remove_dir_all(h.home.join(".aws")).unwrap();
        symlink(h.home.join("dotfiles/aws"), h.home.join(".aws")).unwrap();
        let g = r.resolve(&line("~/.aws")).unwrap();
        assert_eq!(g.folder().folder, "~/dotfiles/aws");
        let env = r.env(&[g]);
        assert_eq!(env.len(), 2);
        assert_eq!(env[0].0, "AWS_CONFIG_FILE");
        assert!(env[0].1.ends_with("dotfiles/aws/config"), "{env:?}");
    }
}
