//! Plugin secrets (`app.secretStorage`) in the operating system's credential store:
//! macOS Keychain, Windows Credential Manager, Linux Secret Service (via the `keyring`
//! crate). Nothing is ever written to disk by Writer. A server's image answers the Secret Service
//! itself, over `pass`; a server started elsewhere keeps a file (`serve::secrets`).
//!
//! Layout: ONE credential (account `secrets:v2`) holds a JSON document
//! `{"version":2,"secrets":{"<id>":"<value>"}}`. One item means one access, so a rebuilt
//! (ad-hoc signed) app triggers one Keychain password prompt instead of one per secret. The
//! document is read once per process into memory; every change writes the whole document
//! back, and the cache is updated only after that write succeeded. A failed read is never
//! cached, so a retry (after the user denied a prompt, or unlocked the keychain) just works.
//! There is no migration from the earlier one-item-per-secret layout (`secret:<id>` plus
//! `__index__`): those items are ignored and the user re-enters keys.
//!
//! A corrupt document is an error and is never overwritten. Errors never contain secret
//! values. The service name derives from the app identifier, so the e2e build (a different
//! identifier) never touches the real keychain. Secrets are shared by every plugin and vault
//! of the user, like Obsidian's keychain.
//!
//! Feature secrets (`features.<id>.<key>`, `features::secrets`) live in the same document and so
//! in the same single item. The `features.` prefix is reserved: [`PluginSecrets::load_granted`] and
//! [`PluginSecrets::list_ids`] (what plugins and Settings > Secrets see) leave those entries out,
//! and [`PluginSecrets::set`] / [`PluginSecrets::delete`] refuse them, so a plugin or a stray id
//! cannot read, list or overwrite a feature's secret. Only the `feature_*` methods reach them.
//!
//! Item size: macOS Keychain and the Linux Secret Service accept far more than we need;
//! Windows Credential Manager caps a blob at 2560 bytes and `keyring` stores UTF-16, so the
//! whole document is capped at 1280 UTF-8 bytes there and 64 KiB elsewhere.

use crate::secret_consumers;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Reserved id prefix of the secrets built-in features own (`features.<id>.<key>`).
pub const FEATURE_PREFIX: &str = "features.";
pub(crate) const DOC_ACCOUNT: &str = "secrets:v2";
const DOC_VERSION: u32 = 2;
pub(crate) const MAX_SECRET_BYTES: usize = 2048;
const MAX_SECRETS: usize = 256;
/// A server's own secret is not a token somebody typed: a Matrix session has no size of ours.
pub(crate) const MAX_HOST_ENTRY_BYTES: usize = 64 * 1024;
#[cfg(windows)]
const MAX_DOC_BYTES: usize = 1280;
#[cfg(not(windows))]
const MAX_DOC_BYTES: usize = 64 * 1024;

pub trait SecretBackend: Send + Sync {
    /// `Ok(None)` when the credential does not exist.
    fn get(&self, account: &str) -> Result<Option<String>, String>;
    fn set(&self, account: &str, value: &str) -> Result<(), String>;
    /// Removes the credential; one already missing is `Ok(())`.
    fn delete(&self, account: &str) -> Result<(), String>;
}

/// Secrets kept in memory for the life of the process: the e2e build's store (a run never
/// touches the OS credential store, so no keychain prompt and no Secret Service on CI) and the
/// tests' one fake. Clones share the map.
#[cfg(any(test, feature = "e2e"))]
#[derive(Default, Clone)]
pub struct MemoryBackend {
    map: std::sync::Arc<Mutex<BTreeMap<String, String>>>,
}

#[cfg(any(test, feature = "e2e"))]
impl SecretBackend for MemoryBackend {
    fn get(&self, account: &str) -> Result<Option<String>, String> {
        Ok(self.map.lock().get(account).cloned())
    }
    fn set(&self, account: &str, value: &str) -> Result<(), String> {
        self.map.lock().insert(account.into(), value.into());
        Ok(())
    }
    fn delete(&self, account: &str) -> Result<(), String> {
        self.map.lock().remove(account);
        Ok(())
    }
}

#[cfg(test)]
impl MemoryBackend {
    pub(crate) fn accounts(&self) -> Vec<String> {
        self.map.lock().keys().cloned().collect()
    }
    /// Every stored value, in account order.
    pub(crate) fn documents(&self) -> Vec<String> {
        self.map.lock().values().cloned().collect()
    }
}

/// A [`MemoryBackend`] that can fail (a denied or locked keychain) and counts reads and writes.
#[cfg(test)]
#[derive(Default, Clone)]
pub(crate) struct Flaky {
    pub inner: MemoryBackend,
    /// Fails get/set with this message while set.
    pub fail: std::sync::Arc<Mutex<Option<String>>>,
    /// Fails set alone with this message while set: what is stored can still be read.
    pub fail_set: std::sync::Arc<Mutex<Option<String>>>,
    pub gets: std::sync::Arc<Mutex<usize>>,
    pub sets: std::sync::Arc<Mutex<usize>>,
}

#[cfg(test)]
impl SecretBackend for Flaky {
    fn get(&self, a: &str) -> Result<Option<String>, String> {
        *self.gets.lock() += 1;
        match self.fail.lock().clone() {
            Some(m) => Err(m),
            None => self.inner.get(a),
        }
    }
    fn set(&self, a: &str, v: &str) -> Result<(), String> {
        *self.sets.lock() += 1;
        let refused = self.fail.lock().clone();
        match refused.or_else(|| self.fail_set.lock().clone()) {
            Some(m) => Err(m),
            None => self.inner.set(a, v),
        }
    }
    fn delete(&self, a: &str) -> Result<(), String> {
        match self.fail.lock().clone() {
            Some(m) => Err(m),
            None => self.inner.delete(a),
        }
    }
}

/// The one owner of which store this build uses: the OS credential store through `keyring`, or
/// memory in the e2e build (a run never reaches the keychain). Every construction goes through
/// here; `boundary_tests` says so.
pub fn os_backend(service: String) -> Box<dyn SecretBackend> {
    #[cfg(feature = "e2e")]
    {
        let _ = service;
        Box::new(MemoryBackend::default())
    }
    // a unit test never reaches a real keychain or bus: its store does not answer
    #[cfg(all(test, not(feature = "e2e")))]
    {
        let _ = service;
        Box::new(Unanswering)
    }
    #[cfg(not(any(test, feature = "e2e")))]
    Box::new(KeyringBackend::new(service))
}

#[cfg(all(test, not(feature = "e2e")))]
struct Unanswering;

#[cfg(all(test, not(feature = "e2e")))]
impl SecretBackend for Unanswering {
    fn get(&self, _: &str) -> Result<Option<String>, String> {
        Err("no credential store in a test".into())
    }
    fn set(&self, _: &str, _: &str) -> Result<(), String> {
        Err("no credential store in a test".into())
    }
    fn delete(&self, _: &str) -> Result<(), String> {
        Err("no credential store in a test".into())
    }
}

/// The e2e build must not run as the release app (it would share its data and identity).
#[cfg(any(test, feature = "e2e"))]
pub fn check_e2e_identifier(identifier: &str) -> Result<(), String> {
    if identifier == crate::index::paths::RELEASE_IDENTIFIER {
        return Err(format!(
            "the e2e build refuses to run as the release app ({identifier})"
        ));
    }
    Ok(())
}

/// The OS credential store through `keyring`.
// compiled in the e2e and the test build too (never built there: `os_backend` hands out another)
#[cfg_attr(any(test, feature = "e2e"), allow(dead_code))]
struct KeyringBackend {
    service: String,
}

#[cfg_attr(any(test, feature = "e2e"), allow(dead_code))]
impl KeyringBackend {
    fn new(service: String) -> Self {
        Self { service }
    }

    fn entry(&self, account: &str) -> Result<keyring::Entry, String> {
        keyring::Entry::new(&self.service, account).map_err(|e| e.to_string())
    }
}

impl SecretBackend for KeyringBackend {
    fn get(&self, account: &str) -> Result<Option<String>, String> {
        match self.entry(account)?.get_password() {
            Ok(v) => Ok(Some(v)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    fn set(&self, account: &str, value: &str) -> Result<(), String> {
        self.entry(account)?
            .set_password(value)
            .map_err(|e| e.to_string())
    }

    fn delete(&self, account: &str) -> Result<(), String> {
        match self.entry(account)?.delete_credential() {
            Ok(()) => Ok(()),
            Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
}

type Secrets = BTreeMap<String, String>;
/// `secret id -> consumers` (grants) or `secret id -> project paths` (approvals).
type Lists = BTreeMap<String, Vec<String>>;

/// A skill's remembered approval, shown in Settings as "Allowed to run" (feature `skills`, ADR
/// 2026-12-02 addendum, 2026-12-08): the skill's script may run without a card while its `SKILL.md`
/// and `scripts/` are exactly what was approved. Typed, not a secret: it has its own
/// cap ([`MAX_SKILL_RUNS`]), is listed and revoked in Settings, follows a skill's move and delete,
/// and goes when the agent is turned off for a secret the skill declares. No plugin API writes it;
/// only [`PluginSecrets::skill_runs_edit`] does, through the document's one commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillRun {
    /// What was approved (`skills_run::content_hash`).
    pub hash: String,
    /// A hash of the vault's root, so the entries of one vault are told from another's without a
    /// path in the document.
    pub vault: String,
    /// The project folder the skill is in (vault-relative), empty for the vault's own.
    pub project: String,
    /// The skill's folder, vault-relative.
    pub folder: String,
    /// The secrets the skill declared when it was approved (names only).
    #[serde(default)]
    pub secrets: Vec<String>,
    /// The folders of the home folder the skill declared when it was approved (lines with their
    /// modes, ADR 2026-12-04); a skill that declares any is never trusted silently.
    #[serde(default)]
    pub folders: Vec<String>,
    /// The user said yes to "Runs can change references/ and assets/" for this skill (a card that
    /// showed the line, or "Keep these changes?"): its runs keep what they change there with no
    /// card (ADR 2026-12-12 addendum, decided with the maintainer). Kept when the record is made
    /// again over the same files, not over others, gone with it.
    #[serde(default)]
    pub data_writes: bool,
}

impl SkillRun {
    /// The skill's name: its folder's name.
    pub fn skill_name(&self) -> &str {
        self.folder.rsplit('/').next().unwrap_or("")
    }

    /// A yes on "Keep these changes?" added to this record, and only if it is still `approving`,
    /// the record the run went on (a flag-only edit: a record changed or revoked since, or made
    /// again over other files, is left as it is; one made again over the same files compares
    /// equal and gets the flag). The one rule of the keychain's entry and of a chat's allowance.
    pub fn add_data_writes(&mut self, approving: &SkillRun) -> bool {
        let same = SkillRun {
            data_writes: self.data_writes,
            ..approving.clone()
        } == *self;
        if same {
            self.data_writes = true;
        }
        same
    }
}

pub type SkillRuns = BTreeMap<String, SkillRun>;

/// Why [`PluginSecrets::feature_replace`] changed nothing.
#[derive(Debug, PartialEq, Eq)]
pub enum NotReplaced {
    /// What was given cannot be stored: the sentence names the limit.
    Given(String),
    /// The store could not be read or written, in its own words: a caller shows none of them.
    Store(String),
}

/// The most "Always allow" entries kept, outside [`MAX_SECRETS`].
pub const MAX_SKILL_RUNS: usize = 200;

/// The most saved rules (the shell's and the other tools') kept in all projects. The longest one (a rule is a prefix, a glob
/// or one command's text as a card offered it) is `shellRuleMaxChars` of `shared/secret-rules.json`,
/// which the permission card reads too and offers no "Always allow" for a rule over it.
pub const MAX_SHELL_RULES: usize = 300;

/// The refusals of a saved approval that are the user's to act on: each names its limit, never the
/// rule, the path or the store's words. The one table: the store returns [`Refusal::sentence`] as
/// its error, and `agent::runner::approval_error` finds it again with [`Refusal::from_error`] to
/// show it on the card (anything else there is a real store failure and says the keychain).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    RuleEmpty,
    RuleTooLong,
    RulesTooMany,
    RulesTooBig,
    /// The project's folder path is over the id limit (in bytes), so nothing can be remembered for it.
    ProjectPathTooLong,
    /// The project's folder path is empty or has a control character: no key can be made of it.
    ProjectPathUnusable,
    /// The whole document is over what the system credential store takes. The store's own error
    /// for every write ([`Refusal::error`]) keeps its wording; the card's is [`Refusal::sentence`].
    StoreFull,
}

impl Refusal {
    pub const ALL: [Refusal; 7] = [
        Refusal::RuleEmpty,
        Refusal::RuleTooLong,
        Refusal::RulesTooMany,
        Refusal::RulesTooBig,
        Refusal::ProjectPathTooLong,
        Refusal::ProjectPathUnusable,
        Refusal::StoreFull,
    ];

    /// The name a log line gives it (the kind only, nothing of what was refused).
    pub fn kind(self) -> &'static str {
        match self {
            Refusal::RuleEmpty => "rule-empty",
            Refusal::RuleTooLong => "rule-too-long",
            Refusal::RulesTooMany => "rules-too-many",
            Refusal::RulesTooBig => "rules-too-big",
            Refusal::ProjectPathTooLong => "project-path-too-long",
            Refusal::ProjectPathUnusable => "project-path-unusable",
            Refusal::StoreFull => "store-full",
        }
    }

    /// What the card says, formatted from the limits.
    pub fn sentence(self) -> String {
        match self {
            Refusal::RuleEmpty => "There is nothing to always allow in this command".into(),
            Refusal::RuleTooLong => format!(
                "This command is too long to always allow (limit {} characters); allow it once",
                secret_consumers::rules().shell_rule_max_chars
            ),
            Refusal::RulesTooMany => format!(
                "Too many saved shell rules (limit {MAX_SHELL_RULES}); remove one in Settings, or allow it once"
            ),
            Refusal::RulesTooBig => {
                "The saved shell rules are full; remove one in Settings, or allow it once".into()
            }
            Refusal::ProjectPathTooLong => format!(
                "This folder's path is too long to remember an approval for (limit {} bytes); allow it once",
                secret_consumers::rules().id_max_length
            ),
            Refusal::ProjectPathUnusable => {
                "This folder's path cannot be used to remember an approval (it is empty or has a control character); allow it once".into()
            }
            Refusal::StoreFull => format!(
                "The system credential store is full (limit {MAX_DOC_BYTES} bytes); remove a saved secret or rule in Settings, or allow it once"
            ),
        }
    }

    /// What the store returns for it, to every caller of the write (a plugin's set, Settings, an
    /// approval): its own words, with nothing about allowing once, which only the card can say.
    pub fn error(self) -> String {
        match self {
            Refusal::StoreFull => format!(
                "EINVAL: all secrets together are limited to {MAX_DOC_BYTES} bytes by the system credential store"
            ),
            other => other.sentence(),
        }
    }

    /// The refusal that `error` is the store's error of, if any (the approval path then shows its
    /// [`sentence`](Refusal::sentence)).
    pub fn from_error(error: &str) -> Option<Refusal> {
        Self::ALL.into_iter().find(|r| r.error() == error)
    }
}

impl From<Refusal> for String {
    fn from(r: Refusal) -> String {
        r.error()
    }
}

/// The project of an approval must be a path the store can key on; the refusal says which way not.
fn check_project(project: &str) -> Result<(), String> {
    check_id(project).map_err(|_| {
        if project.len() > secret_consumers::rules().id_max_length {
            Refusal::ProjectPathTooLong.into()
        } else {
            Refusal::ProjectPathUnusable.into()
        }
    })
}

/// A folder choice's own budget (its lists are capped by `Choices::MAX`), apart from the shell rules'.
const MAX_FOLDER_CHOICE_CHARS: usize = 1024;
/// The bytes the saved rules (and their project keys) may take in the document: a quarter of
/// it, so they can never crowd out the secrets the document is for.
const MAX_SHELL_RULE_BYTES: usize = MAX_DOC_BYTES / 4;

/// The document in memory: the values, who may read each one, and the runs the user approved.
#[derive(Clone, Default)]
struct State {
    secrets: Secrets,
    /// `access`: the consumers (`secret_consumers`) a secret is granted to. No entry: the default
    /// rule ([`secret_consumers::PLUGINS`] only), which is what every secret had before grants.
    access: Lists,
    /// `approvals`: per secret, the projects (canonical paths) where the user chose "Always
    /// allow" for an online run that uses it. [`NO_SECRET_RUNS`] holds the projects approved for
    /// runs that use no secret. Only the user's own actions write it.
    approvals: Lists,
    /// `agent_projects`: per secret, the projects (canonical paths) where Agent may use it, for a
    /// secret a chat's card saved or granted (ADR 2026-12-02, addendum 3). No entry: every
    /// project, which is what Settings' toggle grants. Only a consumer that is `scoped_by_project`
    /// (the agent's) is limited by it; no code branches on the consumer's id for that.
    ///
    /// The key keeps the name the ADR fixed. It is not generic on purpose: with one scoped
    /// consumer it is a plain map by secret, and a second one would need the consumer in the key
    /// (`{"<consumer>": {"<secret>": [..]}}`), so renaming it now to `projects` would still be the
    /// wrong shape then and would only cost a migration for documents already written.
    agent_projects: Lists,
    /// `skill_runs`: a skill's "Always allow", by key (see [`SkillRun`]).
    skill_runs: SkillRuns,
    /// `shell_rules`: per project (canonical path), the "Always allow" rules of the user for the
    /// agent's shell commands (`ruleContent`s, matched by `bash_rules::covered_by`). Writer's own,
    /// on both backends: in the document, not in a file the agent's shell could write. An agent that
    /// reaches the credential store could still allow itself: the shell gate refuses the programs
    /// that do, and a server's agents are confined away from it (`agent_confinement`). The gate runs
    /// first, so a rule never beats a deny or a rewrite.
    shell_rules: Lists,
    /// `tool_rules`: the same for every other tool, each rule as its card shows it
    /// (`WebFetch(domain:example.com)`, matched by `agent::kept_rules`). A server's only: on
    /// the desktop the backend keeps them. Apart from `shell_rules`, so that a command that reads
    /// like a tool's rule never allows the tool.
    tool_rules: Lists,
    /// `skill_trust_seeded`: the skills that were switched on when no-secret trust shipped were
    /// trusted, once (ADR 2026-12-02, addendum "an enabled skill without secrets runs without a
    /// card"). In the document so that no file the agent's shell can write sets or clears it.
    skill_trust_seeded: bool,
    /// `folder_choices`: the folders the user allowed scripts to write beyond Writer's list, and
    /// the ones where they may open unix sockets (ADR 2026-12-04, addendum). Written only through
    /// a native confirmation; in the document so no file the agent's shell can write sets it.
    folder_choices: crate::pysandbox::grants::Choices,
}

/// The `approvals` key of the runs that use no secret. It can never be an agent secret's name (an
/// env-shaped name starts with a letter), so it cannot collide with one.
pub const NO_SECRET_RUNS: &str = "*";

/// Why a secret can never be "always allowed" for an ad-hoc run.
pub const NEEDS_SKILL: &str =
    "EPERM: a run that uses a secret is allowed once at a time; make it a skill to allow it every time";

pub struct PluginSecrets {
    backend: Box<dyn SecretBackend>,
    /// The cached document (`None` until a read succeeded). Also serialises read-modify-write.
    cache: Mutex<Option<State>>,
    /// How many times a value was read out of the store for a run ([`PluginSecrets::values_for`]):
    /// what a test asks to know that a denied or waiting run never read one.
    #[cfg(test)]
    value_reads: std::sync::atomic::AtomicUsize,
}

#[derive(Serialize, Deserialize)]
struct Doc {
    version: u32,
    secrets: Secrets,
    /// Optional: an older Writer ignores them, a document without them has the default rule.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    access: Lists,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    approvals: Lists,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    agent_projects: Lists,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    skill_runs: SkillRuns,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    shell_rules: Lists,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    tool_rules: Lists,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    skill_trust_seeded: bool,
    #[serde(default, skip_serializing_if = "choices_empty")]
    folder_choices: crate::pysandbox::grants::Choices,
}

fn choices_empty(c: &crate::pysandbox::grants::Choices) -> bool {
    c.writable.is_empty() && c.sockets.is_empty()
}

/// One secret as Settings shows it: the name and the consumers that may read it, never a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretEntry {
    pub id: String,
    pub consumers: Vec<String>,
    /// The projects (canonical paths) Agent is limited to; `None`: every project.
    pub agent_projects: Option<Vec<String>>,
}

/// Values handed to one consumer; no `Display` and a redacted `Debug`, so a log line or an error
/// that formats it cannot leak a value.
#[derive(Default)]
pub struct SecretValues(pub BTreeMap<String, String>);

impl std::fmt::Debug for SecretValues {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SecretValues(<{} redacted>)", self.0.len())
    }
}

/// The answer of [`PluginSecrets::values_for`]: the values of the names the consumer may read, and
/// the names it may not (unknown or not granted), in the order given. Names only.
#[derive(Debug, Default)]
pub struct Lookup {
    pub values: SecretValues,
    pub refused: Vec<String>,
}

/// What an import does to the store, by name, sorted. Names only.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct ImportPlan {
    pub added: Vec<String>,
    pub replaced: Vec<String>,
    /// What stays out: the agent of the server it is for could not use it.
    pub skipped: Vec<String>,
    /// Who may read each replaced secret, who get its new value: a hash of them
    /// ([`State::readers`]). For a server's agent, which gets the new ones too, each of those has its
    /// own, that there is none yet. No page is told; a desktop gives a server back the ones it showed.
    #[serde(skip)]
    pub(crate) readers: BTreeMap<String, String>,
}

/// Whom an import stores the secrets for.
pub enum ImportFor<'a> {
    /// The person, in their own store: a new secret starts with no access, and a replaced one keeps
    /// what it has.
    User,
    /// A server's agent, which may use a new secret in every project. One it may use already keeps
    /// its projects; when it has a list of them, those of `waiting` (by name: the projects of the
    /// chats that asked for it) are added. A secret it could not use is skipped.
    Agent {
        waiting: &'a BTreeMap<String, Vec<String>>,
    },
}

impl ImportFor<'_> {
    fn takes(&self, id: &str, value: &str) -> bool {
        match self {
            ImportFor::User => true,
            ImportFor::Agent { .. } => {
                (crate::pysandbox::secrets::CONSUMER.check)(id, value).is_ok()
            }
        }
    }
}

/// How an import ended. Only `Done` wrote anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Import {
    Done(ImportPlan),
    /// It would now do more than the person was shown: this.
    Changed(ImportPlan),
    /// The person closed the window before the write began.
    Cancelled,
}

impl ImportPlan {
    fn of(state: &State, secrets: &SecretValues, who: &ImportFor<'_>) -> Self {
        let mut plan = Self::default();
        for (id, value) in &secrets.0 {
            if !who.takes(id, value) {
                plan.skipped.push(id.clone());
                continue;
            }
            let is_new = !state.secrets.contains_key(id);
            if !is_new || matches!(who, ImportFor::Agent { .. }) {
                plan.readers.insert(id.clone(), state.readers(id));
            }
            let list = if is_new {
                &mut plan.added
            } else {
                &mut plan.replaced
            };
            list.push(id.clone());
        }
        plan
    }

    /// The names it stores.
    pub fn stored(&self) -> impl Iterator<Item = &String> {
        self.added.iter().chain(&self.replaced)
    }

    /// Does the person's look at `shown` cover this plan? Every secret it replaces was replaced
    /// there too, and is read by the same ones: not by a plugin that made the name, or deleted it
    /// and made it again, since. In the person's own store a replaced secret that is new by now needs
    /// no second look: nobody reads it. A server's agent does, in every project: there every secret it
    /// adds was new there too, neither replaced nor skipped.
    pub fn covered_by(&self, shown: &ImportPlan) -> bool {
        let mut readers = self.readers.iter();
        readers.all(|(id, who)| shown.readers.get(id) == Some(who))
    }
}

fn check_id(id: &str) -> Result<(), String> {
    let max = secret_consumers::rules().id_max_length;
    if id.is_empty() || id.len() > max || id.chars().any(|c| c.is_control()) {
        return Err(format!(
            "EINVAL: secret id must be 1-{max} characters without control characters"
        ));
    }
    Ok(())
}

fn check_value(value: &str) -> Result<(), String> {
    if value.len() > MAX_SECRET_BYTES {
        return Err(format!(
            "EINVAL: a secret is limited to {MAX_SECRET_BYTES} bytes"
        ));
    }
    Ok(())
}

/// May `secrets` leave this store or enter it in an export: each within the store's own limits, and
/// none a built-in feature's own (`features.server.host-tokens` holds the keys of every paired
/// server)? The one rule of both ways (`secret_export`,
/// [`PluginSecrets::import_secrets`]).
pub(crate) fn check_portable(secrets: &SecretValues) -> Result<(), String> {
    if secrets.0.len() > MAX_SECRETS {
        return Err(too_many_secrets());
    }
    secrets.0.iter().try_for_each(|(id, value)| {
        check_plugin_id(id)?;
        check_id(id)?;
        check_value(value)
    })
}

fn too_many_secrets() -> String {
    format!("EINVAL: at most {MAX_SECRETS} secrets")
}

fn check_plugin_id(id: &str) -> Result<(), String> {
    if id.starts_with(FEATURE_PREFIX) {
        return Err(format!(
            "EINVAL: the \"{FEATURE_PREFIX}\" id prefix is reserved for built-in features"
        ));
    }
    Ok(())
}

/// A plugin never creates, overwrites or deletes an env-shaped name (`JIRA_TOKEN`): those names
/// belong to the user and the agent, so a plugin cannot get in first under the name of a secret the
/// user will later type into a card.
fn check_not_env_shaped(id: &str) -> Result<(), String> {
    if secret_consumers::is_env_name(id) {
        return Err("EACCES: names like JIRA_TOKEN belong to the user and the agent".into());
    }
    Ok(())
}

fn check_feature_key(key: &str) -> Result<(), String> {
    if !key.starts_with(FEATURE_PREFIX) {
        return Err(format!(
            "EINVAL: a feature secret starts with \"{FEATURE_PREFIX}\""
        ));
    }
    Ok(())
}

fn encode(state: &State) -> Result<String, String> {
    let raw = serde_json::to_string(&Doc {
        version: DOC_VERSION,
        secrets: state.secrets.clone(),
        access: state.access.clone(),
        approvals: state.approvals.clone(),
        agent_projects: state.agent_projects.clone(),
        skill_runs: state.skill_runs.clone(),
        shell_rules: state.shell_rules.clone(),
        tool_rules: state.tool_rules.clone(),
        skill_trust_seeded: state.skill_trust_seeded,
        folder_choices: state.folder_choices.clone(),
    })
    .map_err(|_| "EIO: could not encode the secrets".to_string())?;
    if raw.len() > MAX_DOC_BYTES {
        return Err(Refusal::StoreFull.into());
    }
    Ok(raw)
}

impl State {
    /// The consumers `id` is granted to: its `access` entry, else the default rule.
    fn grants(&self, id: &str) -> Vec<String> {
        self.access
            .get(id)
            .cloned()
            .unwrap_or_else(|| vec![secret_consumers::PLUGINS.to_string()])
    }

    /// The consumers `id` is granted to and the projects the agent is limited to, as one hash (of
    /// nothing when it is not stored): what tells a desktop whether they are still the same names none
    /// of them, nor a folder of a server.
    fn readers(&self, id: &str) -> String {
        let stored = self.secrets.contains_key(id);
        let who = stored.then(|| (self.grants(id), self.agent_projects.get(id)));
        crate::hash::sha256_hex(serde_json::json!(who).to_string().as_bytes())
    }

    fn granted(&self, id: &str, consumer: &str) -> bool {
        match self.access.get(id) {
            Some(list) => list.iter().any(|c| c == consumer),
            None => consumer == secret_consumers::PLUGINS,
        }
    }

    /// Is `id` granted to `consumer` for a run in `project`? A grant of a consumer that is
    /// `scoped_by_project` (the agent's) can be limited to some projects
    /// ([`State::agent_projects`]): then the run's project must be one of them, and a run whose
    /// project is unknown is refused (closed).
    fn granted_in(
        &self,
        id: &str,
        consumer: &secret_consumers::Consumer,
        project: Option<&str>,
    ) -> bool {
        if !self.granted(id, consumer.id) {
            return false;
        }
        if !consumer.scoped_by_project {
            return true;
        }
        match self.agent_projects.get(id) {
            None => true,
            Some(list) => project.is_some_and(|p| list.iter().any(|q| q == p)),
        }
    }

    /// Does secret `id` exist, is it one a run sees, and may `consumer` use it in `project`? The
    /// one rule of [`PluginSecrets::values_for`] and [`PluginSecrets::refused_for`].
    fn usable(
        &self,
        id: &str,
        consumer: &secret_consumers::Consumer,
        project: Option<&str>,
    ) -> bool {
        self.secrets.contains_key(id)
            && plugin_visible(id)
            && self.granted_in(id, consumer, project)
    }

    /// The user's own write of `id`: a new secret starts with every consumer off, a replaced one
    /// keeps what may read it.
    fn put_by_user(&mut self, id: &str, value: &str) {
        if !self.secrets.contains_key(id) {
            self.access.insert(id.to_string(), Vec::new());
        }
        self.secrets.insert(id.to_string(), value.to_string());
    }

    /// The write of an import of `id` ([`ImportFor`]).
    fn put_imported(&mut self, id: &str, value: &str, who: &ImportFor<'_>) {
        let ImportFor::Agent { waiting } = who else {
            return self.put_by_user(id, value);
        };
        if !self.granted(id, secret_consumers::AGENT) {
            self.access
                .insert(id.to_string(), vec![secret_consumers::AGENT.to_string()]);
            self.agent_projects.remove(id);
        } else if let Some(projects) = self.agent_projects.get_mut(id) {
            projects.extend(waiting.get(id).into_iter().flatten().cloned());
            projects.sort();
            projects.dedup();
        }
        self.secrets.insert(id.to_string(), value.to_string());
    }

    /// The allowances of the skills that declare secret `id`: gone with the secret or the agent's
    /// access to it.
    fn drop_skill_runs_declaring(&mut self, id: &str) {
        self.skill_runs
            .retain(|_, r| !r.secrets.iter().any(|s| s == id));
    }

    /// Takes `id` out with its grants and approvals.
    fn forget(&mut self, id: &str) -> bool {
        self.access.remove(id);
        self.approvals.remove(id);
        self.agent_projects.remove(id);
        self.drop_skill_runs_declaring(id);
        self.secrets.remove(id).is_some()
    }

    /// Is this state back to a fresh store: no secrets, grants, approvals, skill runs, saved
    /// rules or folder choices, and the trust flag at its fresh-store value (`true`)?
    fn is_empty(&self) -> bool {
        self.secrets.is_empty()
            && self.access.is_empty()
            && self.approvals.is_empty()
            && self.agent_projects.is_empty()
            && self.skill_runs.is_empty()
            && self.shell_rules.is_empty()
            && self.tool_rules.is_empty()
            && choices_empty(&self.folder_choices)
            && self.skill_trust_seeded
    }
}

fn plugin_visible(id: &str) -> bool {
    !id.starts_with(FEATURE_PREFIX)
}

impl PluginSecrets {
    /// See the field.
    #[cfg(test)]
    pub(crate) fn value_reads(&self) -> usize {
        self.value_reads.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn new(backend: Box<dyn SecretBackend>) -> Self {
        Self {
            backend,
            cache: Mutex::new(None),
            #[cfg(test)]
            value_reads: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Service name for this build: the app identifier keeps dev, e2e and release apart.
    pub fn service_name(app_identifier: &str) -> String {
        format!("{app_identifier}.plugin-secrets")
    }

    /// Reads the document into the cache if it is not there yet. A failed read leaves the
    /// cache empty so the next call tries again.
    fn loaded<'a>(&self, guard: &'a mut Option<State>) -> Result<&'a mut State, String> {
        if guard.is_none() {
            let state = match self.backend.get(DOC_ACCOUNT)? {
                // no document at all is a fresh install: nothing of it was there to be trusted when
                // no-secret trust shipped (ADR 2026-12-02, addendum), so the one-time trust of the
                // skills that were on is already behind it
                None => State {
                    skill_trust_seeded: true,
                    ..State::default()
                },
                // Corrupt = error, never empty: writing over it would destroy the user's keys.
                // The parse error is not echoed: it can quote document content.
                Some(raw) => match serde_json::from_str::<Doc>(&raw) {
                    Ok(d) if d.version == DOC_VERSION => State {
                        secrets: d.secrets,
                        access: d.access,
                        approvals: d.approvals,
                        agent_projects: d.agent_projects,
                        skill_runs: d.skill_runs,
                        shell_rules: d.shell_rules,
                        tool_rules: d.tool_rules,
                        skill_trust_seeded: d.skill_trust_seeded,
                        folder_choices: d.folder_choices,
                    },
                    Ok(_) => return Err("EIO: the secret store has an unsupported version".into()),
                    Err(e) => {
                        return Err(format!(
                            "EIO: the secret store is unreadable (line {}, column {})",
                            e.line(),
                            e.column()
                        ))
                    }
                },
            };
            *guard = Some(state);
        }
        Ok(guard.as_mut().expect("just loaded"))
    }

    /// Every secret `consumer` may read, as `id -> value` (a feature's secrets are never in it).
    /// The plugin host asks for [`secret_consumers::PLUGINS`]: a secret granted to others only is
    /// not in the answer.
    pub fn load_granted(&self, consumer: &str) -> Result<Secrets, String> {
        let mut g = self.cache.lock();
        let st = self.loaded(&mut g)?;
        Ok(st
            .secrets
            .iter()
            .filter(|(id, _)| plugin_visible(id) && st.granted(id, consumer))
            .map(|(id, v)| (id.clone(), v.clone()))
            .collect())
    }

    /// Ids of the plugin secrets, sorted. Names only.
    pub fn list_ids(&self) -> Result<Vec<String>, String> {
        let mut g = self.cache.lock();
        Ok(self
            .loaded(&mut g)?
            .secrets
            .keys()
            .filter(|id| plugin_visible(id))
            .cloned()
            .collect())
    }

    /// The secrets Settings lists, with the consumers each is granted to.
    pub fn list_entries(&self) -> Result<Vec<SecretEntry>, String> {
        let mut g = self.cache.lock();
        let st = self.loaded(&mut g)?;
        Ok(st
            .secrets
            .keys()
            .filter(|id| plugin_visible(id))
            .map(|id| SecretEntry {
                id: id.clone(),
                consumers: st.grants(id),
                agent_projects: st.agent_projects.get(id).cloned(),
            })
            .collect())
    }

    /// The names of `names` that `consumer` may not use in a run of `project` (unknown, not
    /// granted, or granted to Agent for other projects only): the grant check of
    /// [`PluginSecrets::values_for`] without copying a value out, so a run can be refused before
    /// the user is asked, and read only after.
    pub fn refused_for(
        &self,
        consumer: &secret_consumers::Consumer,
        project: Option<&str>,
        names: &[String],
    ) -> Result<Vec<String>, String> {
        let mut g = self.cache.lock();
        let st = self.loaded(&mut g)?;
        Ok(names
            .iter()
            .filter(|name| !st.usable(name, consumer, project))
            .cloned()
            .collect())
    }

    /// The values of `names` for `consumer` in a run of `project`: those it may read, and the names
    /// it may not (unknown, not granted, or granted to Agent for other projects only). The one
    /// read an agent run uses, so one rule decides both.
    pub fn values_for(
        &self,
        consumer: &secret_consumers::Consumer,
        project: Option<&str>,
        names: &[String],
    ) -> Result<Lookup, String> {
        #[cfg(test)]
        self.value_reads
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let mut g = self.cache.lock();
        let st = self.loaded(&mut g)?;
        let mut out = Lookup::default();
        for name in names {
            match st.secrets.get(name) {
                Some(v) if st.usable(name, consumer, project) => {
                    out.values.0.insert(name.clone(), v.clone());
                }
                _ => out.refused.push(name.clone()),
            }
        }
        Ok(out)
    }

    /// The names granted to `consumer`, sorted.
    pub fn names_granted(&self, consumer: &str) -> Result<Vec<String>, String> {
        let mut g = self.cache.lock();
        let st = self.loaded(&mut g)?;
        Ok(st
            .secrets
            .keys()
            .filter(|id| plugin_visible(id) && st.granted(id, consumer))
            .cloned()
            .collect())
    }

    /// The names granted to `consumer` for a run in `project`, sorted.
    pub fn names_granted_in(
        &self,
        consumer: &secret_consumers::Consumer,
        project: Option<&str>,
    ) -> Result<Vec<String>, String> {
        let mut g = self.cache.lock();
        let st = self.loaded(&mut g)?;
        Ok(st
            .secrets
            .keys()
            .filter(|id| plugin_visible(id) && st.granted_in(id, consumer, project))
            .cloned()
            .collect())
    }

    /// Writes `next` as the whole document, then makes it the cache. An empty state removes
    /// the stored credential instead of leaving an empty document behind.
    fn commit(&self, guard: &mut Option<State>, next: State) -> Result<(), String> {
        if next.is_empty() {
            self.backend.delete(DOC_ACCOUNT)?;
        } else {
            let raw = encode(&next)?;
            self.backend.set(DOC_ACCOUNT, &raw)?;
        }
        *guard = Some(next);
        Ok(())
    }

    /// A plugin sets its secret. A reserved (`features.`) id is refused, and so is a secret that
    /// exists and is not granted to Plugins: a plugin never overwrites what it may not read. A
    /// plugin creates a secret under the default rule and cannot change any grant.
    pub fn set(&self, id: &str, value: &str) -> Result<(), String> {
        check_plugin_id(id)?;
        check_not_env_shaped(id)?;
        self.put(id, value, Who::Plugin)
    }

    pub fn delete(&self, id: &str) -> Result<(), String> {
        check_plugin_id(id)?;
        check_not_env_shaped(id)?;
        self.remove(id, Who::Plugin)
    }

    /// The user adds or replaces a secret in Settings. A new one starts granted to no consumer
    /// (the user turns each on); a replaced one keeps its grants and approvals.
    pub fn user_set(&self, id: &str, value: &str) -> Result<(), String> {
        check_plugin_id(id)?;
        self.put(id, value, Who::User)
    }

    pub fn user_delete(&self, id: &str) -> Result<(), String> {
        check_plugin_id(id)?;
        self.remove(id, Who::User)
    }

    /// The user turns `consumer` on or off for `id`. `consumer.check` can refuse a secret that
    /// consumer cannot use (the agent's name and length rules); turning off never fails on it.
    /// Turning the agent off also forgets its approvals for the secret (no other consumer's).
    pub fn set_access(
        &self,
        id: &str,
        consumer: &secret_consumers::Consumer,
        on: bool,
    ) -> Result<(), String> {
        check_plugin_id(id)?;
        let mut g = self.cache.lock();
        let mut next = self.loaded(&mut g)?.clone();
        let Some(value) = next.secrets.get(id) else {
            return Err("ENOENT: no such secret".into());
        };
        if on {
            (consumer.check)(id, value)?;
        }
        let mut list = next.grants(id);
        list.retain(|c| c != consumer.id);
        if consumer.scoped_by_project {
            // Settings' toggle grants every project, and off forgets the scope with the grant
            next.agent_projects.remove(id);
        }
        if on {
            list.push(consumer.id.to_string());
            list.sort();
        } else if consumer.scoped_by_project {
            // "Always allow" is for the agent's runs: only turning the agent off forgets it, and
            // the allowances of the skills that declare this secret with it
            next.approvals.remove(id);
            next.drop_skill_runs_declaring(id);
        }
        next.access.insert(id.to_string(), list);
        self.commit(&mut g, next)
    }

    /// The user answers a secret request: saves `value` under `id` and grants it to `consumer`
    /// ONLY, in one write: the secret's access becomes exactly that consumer, so a plugin that
    /// created the name first, or a consumer the user had turned on, can no longer read the value
    /// the user just typed. Nothing is approved for any run.
    ///
    /// A grant of Agent made for a chat is for that chat's `project` only (`agent_projects`); no
    /// project: every project.
    pub fn user_save_granted(
        &self,
        id: &str,
        value: &str,
        consumer: &secret_consumers::Consumer,
        project: Option<&str>,
    ) -> Result<(), String> {
        check_plugin_id(id)?;
        check_id(id)?;
        (consumer.check)(id, value)?;
        self.put_with(id, value, Who::User, |st| {
            st.access
                .insert(id.to_string(), vec![consumer.id.to_string()]);
            st.agent_projects.remove(id);
            if let (true, Some(p)) = (consumer.scoped_by_project, project) {
                st.agent_projects
                    .insert(id.to_string(), vec![p.to_string()]);
            }
            Ok(())
        })
    }

    /// Grants an existing secret to `consumer` (the "grant it" answer of a request card), for
    /// `project` when it is Agent: a secret not yet granted starts limited to that project, one
    /// limited to others gains it, and one granted to every project stays so.
    pub fn grant_existing(
        &self,
        id: &str,
        consumer: &secret_consumers::Consumer,
        project: Option<&str>,
    ) -> Result<(), String> {
        let scoped = consumer.scoped_by_project && project.is_some();
        if !scoped {
            return self.set_access(id, consumer, true);
        }
        let project = project.expect("scoped");
        let mut g = self.cache.lock();
        let mut next = self.loaded(&mut g)?.clone();
        let Some(value) = next.secrets.get(id).cloned() else {
            return Err("ENOENT: no such secret".into());
        };
        (consumer.check)(id, &value)?;
        let mut list = next.grants(id);
        let was_on = list.iter().any(|c| c == consumer.id);
        if !was_on {
            list.push(consumer.id.to_string());
            list.sort();
            next.access.insert(id.to_string(), list);
            next.agent_projects
                .insert(id.to_string(), vec![project.to_string()]);
        } else {
            match next.agent_projects.get_mut(id) {
                Some(ps) if !ps.iter().any(|p| p == project) => {
                    ps.push(project.to_string());
                    ps.sort();
                }
                // it has every project, or this one
                _ => return Ok(()),
            }
        }
        self.commit(&mut g, next)
    }

    /// Makes Agent's use of `id` cover every project (Settings' "all projects"). Nothing changes
    /// when it already does.
    pub fn widen_agent(&self, id: &str) -> Result<(), String> {
        check_plugin_id(id)?;
        let mut g = self.cache.lock();
        let mut next = self.loaded(&mut g)?.clone();
        if next.agent_projects.remove(id).is_none() {
            return Ok(());
        }
        self.commit(&mut g, next)
    }

    /// Is `project` approved ("Always allow") for runs? Only a run that names no secret can be: an
    /// ad-hoc run that uses a secret is allowed once at a time, and only a skill's script, bound
    /// to its hash, is allowed for good (ADR 2026-12-02, addendum 3). So any `names` is never
    /// approved, whatever an older Writer left in the document.
    pub fn approved(&self, project: &str, names: &[String]) -> Result<bool, String> {
        let mut g = self.cache.lock();
        let st = self.loaded(&mut g)?;
        Ok(names.is_empty()
            && st
                .approvals
                .get(NO_SECRET_RUNS)
                .is_some_and(|ps| ps.iter().any(|p| p == project)))
    }

    /// "Always allow" for runs that use no secret in `project`. A secret is refused ([`NEEDS_SKILL`]):
    /// there is no such approval, and the store never writes one.
    pub fn approve(&self, project: &str, names: &[String]) -> Result<(), String> {
        check_project(project)?;
        if !names.is_empty() {
            return Err(NEEDS_SKILL.into());
        }
        let mut g = self.cache.lock();
        let mut next = self.loaded(&mut g)?.clone();
        let list = next
            .approvals
            .entry(NO_SECRET_RUNS.to_string())
            .or_default();
        if !list.iter().any(|p| p == project) {
            list.push(project.to_string());
            list.sort();
        }
        self.commit(&mut g, next)
    }

    /// Forgets one approval (`secret` may be [`NO_SECRET_RUNS`]).
    pub fn revoke(&self, secret: &str, project: &str) -> Result<(), String> {
        let mut g = self.cache.lock();
        let mut next = self.loaded(&mut g)?.clone();
        let Some(list) = next.approvals.get_mut(secret) else {
            return Ok(());
        };
        let before = list.len();
        list.retain(|p| p != project);
        if list.len() == before {
            return Ok(());
        }
        if list.is_empty() {
            next.approvals.remove(secret);
        }
        self.commit(&mut g, next)
    }

    /// Every approval as `(secret, project)`, for the revoke list: the projects approved for runs
    /// that use no secret. An entry for a named secret (an older Writer's "Always allow") is
    /// inert and is not listed; it goes with the secret.
    pub fn approval_list(&self) -> Result<Vec<(String, String)>, String> {
        let mut g = self.cache.lock();
        Ok(self
            .loaded(&mut g)?
            .approvals
            .iter()
            .filter(|(s, _)| s.as_str() == NO_SECRET_RUNS)
            .flat_map(|(s, ps)| ps.iter().map(move |p| (s.clone(), p.clone())))
            .collect())
    }

    /// Every skill "Always allow", by key.
    pub fn skill_runs(&self) -> Result<SkillRuns, String> {
        let mut g = self.cache.lock();
        Ok(self.loaded(&mut g)?.skill_runs.clone())
    }

    /// The one write of the skill allowances: `f` edits the map, the result is checked against
    /// [`MAX_SKILL_RUNS`] and committed with the whole document. Nothing is written when `f` leaves
    /// the map as it was.
    pub fn skill_runs_edit(&self, f: impl FnOnce(&mut SkillRuns)) -> Result<(), String> {
        let mut g = self.cache.lock();
        let mut next = self.loaded(&mut g)?.clone();
        let before = next.skill_runs.clone();
        f(&mut next.skill_runs);
        if next.skill_runs == before {
            return Ok(());
        }
        if next.skill_runs.len() > MAX_SKILL_RUNS {
            return Err(format!(
                "EINVAL: at most {MAX_SKILL_RUNS} skills can be allowed for good; revoke one in Settings"
            ));
        }
        self.commit(&mut g, next)
    }

    /// The saved shell rules of `project`, in the order they were saved.
    pub fn shell_rules(&self, project: &str) -> Result<Vec<String>, String> {
        let mut g = self.cache.lock();
        Ok(self
            .loaded(&mut g)?
            .shell_rules
            .get(project)
            .cloned()
            .unwrap_or_default())
    }

    /// The saved rules of `project` for the other tools ([`State::tool_rules`]).
    pub fn tool_rules(&self, project: &str) -> Result<Vec<String>, String> {
        let mut g = self.cache.lock();
        let rules = self.loaded(&mut g)?.tool_rules.get(project).cloned();
        Ok(rules.unwrap_or_default())
    }

    /// Every saved shell rule as `(project, rule)`, for Settings.
    pub fn shell_rule_list(&self) -> Result<Vec<(String, String)>, String> {
        let mut g = self.cache.lock();
        Ok(self
            .loaded(&mut g)?
            .shell_rules
            .iter()
            .flat_map(|(p, rules)| rules.iter().map(move |r| (p.clone(), r.clone())))
            .collect())
    }

    /// Saves shell rules for `project` (the user's "Always allow" on a shell card). A rule already
    /// there is kept once; an empty or over-long one, or too many rules, is refused and nothing is
    /// written. Committed with the whole document.
    pub fn shell_rules_allow(&self, project: &str, rules: &[String]) -> Result<(), String> {
        self.rules_allow(|s| &mut s.shell_rules, project, rules)
    }

    /// [`PluginSecrets::shell_rules_allow`] for the rules of the other tools, within the same limits:
    /// the two lists share them.
    pub fn tool_rules_allow(&self, project: &str, rules: &[String]) -> Result<(), String> {
        self.rules_allow(|s| &mut s.tool_rules, project, rules)
    }

    fn rules_allow(
        &self,
        of: impl Fn(&mut State) -> &mut Lists,
        project: &str,
        rules: &[String],
    ) -> Result<(), String> {
        check_project(project)?;
        if rules.is_empty() || rules.iter().any(|r| r.trim().is_empty()) {
            return Err(Refusal::RuleEmpty.into());
        }
        let max = secret_consumers::rules().shell_rule_max_chars;
        if rules.iter().any(|r| r.chars().count() > max) {
            return Err(Refusal::RuleTooLong.into());
        }
        let mut g = self.cache.lock();
        let mut next = self.loaded(&mut g)?.clone();
        let list = of(&mut next).entry(project.to_string()).or_default();
        let before = list.len();
        for r in rules {
            if !list.contains(r) {
                list.push(r.clone());
            }
        }
        if list.len() == before {
            return Ok(());
        }
        let saved = || next.shell_rules.iter().chain(&next.tool_rules);
        if saved().map(|(_, rules)| rules.len()).sum::<usize>() > MAX_SHELL_RULES {
            return Err(Refusal::RulesTooMany.into());
        }
        let bytes: usize = saved()
            .map(|(p, rules)| p.len() + rules.iter().map(String::len).sum::<usize>())
            .sum();
        if bytes > MAX_SHELL_RULE_BYTES {
            return Err(Refusal::RulesTooBig.into());
        }
        self.commit(&mut g, next)
    }

    /// Forgets one saved shell rule (Settings' Remove); a rule that is not there is not an error.
    pub fn shell_rule_revoke(&self, project: &str, rule: &str) -> Result<(), String> {
        let mut g = self.cache.lock();
        let mut next = self.loaded(&mut g)?.clone();
        let Some(list) = next.shell_rules.get_mut(project) else {
            return Ok(());
        };
        let before = list.len();
        list.retain(|r| r != rule);
        if list.len() == before {
            return Ok(());
        }
        if list.is_empty() {
            next.shell_rules.remove(project);
        }
        self.commit(&mut g, next)
    }

    /// The user's folder choices (see [`State::folder_choices`]).
    pub fn folder_choices(&self) -> Result<crate::pysandbox::grants::Choices, String> {
        let mut g = self.cache.lock();
        Ok(self.loaded(&mut g)?.folder_choices.clone())
    }

    /// The one write of the folder choices: `f` edits them, each list is capped and kept sorted
    /// without repeats, and the whole document is committed. Nothing is written when `f` leaves
    /// them as they were. The callers are the confirmed dialogs (`secret_confirm`) and Settings'
    /// Remove, never a command an agent or a plugin can reach unconfirmed.
    pub fn folder_choices_edit(
        &self,
        f: impl FnOnce(&mut crate::pysandbox::grants::Choices),
    ) -> Result<(), String> {
        let mut g = self.cache.lock();
        let mut next = self.loaded(&mut g)?.clone();
        let before = next.folder_choices.clone();
        f(&mut next.folder_choices);
        for list in [
            &mut next.folder_choices.writable,
            &mut next.folder_choices.sockets,
        ] {
            list.sort();
            list.dedup();
            if list
                .iter()
                .any(|f| f.chars().count() > MAX_FOLDER_CHOICE_CHARS)
            {
                return Err("EINVAL: not a folder".into());
            }
            if list.len() > crate::pysandbox::grants::Choices::MAX {
                return Err(format!(
                    "EINVAL: at most {} folders can be allowed; remove one in Settings",
                    crate::pysandbox::grants::Choices::MAX
                ));
            }
        }
        if next.folder_choices == before {
            return Ok(());
        }
        self.commit(&mut g, next)
    }

    /// Has the one-time trust of the skills that were on been done?
    pub fn skill_trust_seeded(&self) -> Result<bool, String> {
        let mut g = self.cache.lock();
        Ok(self.loaded(&mut g)?.skill_trust_seeded)
    }

    /// Records that it has (committed with the whole document).
    pub fn set_skill_trust_seeded(&self) -> Result<(), String> {
        let mut g = self.cache.lock();
        let mut next = self.loaded(&mut g)?.clone();
        if next.skill_trust_seeded {
            return Ok(());
        }
        next.skill_trust_seeded = true;
        self.commit(&mut g, next)
    }

    /// The value of a feature secret (`key` is the full `features.<id>.<key>`), if set.
    pub fn feature_get(&self, key: &str) -> Result<Option<String>, String> {
        check_feature_key(key)?;
        let mut g = self.cache.lock();
        Ok(self.loaded(&mut g)?.secrets.get(key).cloned())
    }

    pub fn feature_set(&self, key: &str, value: &str) -> Result<(), String> {
        check_feature_key(key)?;
        self.put(key, value, Who::Feature)
    }

    pub fn feature_delete(&self, key: &str) -> Result<(), String> {
        check_feature_key(key)?;
        self.remove(key, Who::Feature)
    }

    /// Deletes it if it still is `value`: one that was stored since is somebody's newer answer.
    pub fn feature_delete_value(&self, key: &str, value: &str) -> Result<(), String> {
        check_feature_key(key)?;
        let mut g = self.cache.lock();
        let mut next = self.loaded(&mut g)?.clone();
        if next.secrets.get(key).is_none_or(|stored| stored != value) {
            return Ok(());
        }
        next.forget(key);
        self.commit(&mut g, next)
    }

    /// Makes `values` the feature secrets whose key starts with `prefix`, in one write: each is
    /// stored, and any other is removed, but for one that `keep` names. `wanted` is asked last, right before the write (`false`: it
    /// was not, and nothing is written).
    pub fn feature_replace(
        &self,
        prefix: &str,
        values: &SecretValues,
        keep: &dyn Fn(&str) -> bool,
        wanted: &dyn Fn() -> bool,
    ) -> Result<bool, NotReplaced> {
        let check = || -> Result<(), String> {
            check_feature_key(prefix)?;
            values.0.iter().try_for_each(|(key, value)| {
                if !key.starts_with(prefix) {
                    return Err("EINVAL: a secret of another feature".into());
                }
                check_id(key)?;
                check_value(value)
            })
        };
        check().map_err(NotReplaced::Given)?;
        let mut g = self.cache.lock();
        let mut next = self.loaded(&mut g).map_err(NotReplaced::Store)?.clone();
        let before = next.secrets.clone();
        for key in before.keys().filter(|k| k.starts_with(prefix)) {
            if !values.0.contains_key(key) && !keep(key) {
                next.forget(key);
            }
        }
        next.secrets.extend(values.0.clone());
        if next.secrets.len() > MAX_SECRETS && next.secrets.len() > before.len() {
            return Err(NotReplaced::Given(too_many_secrets()));
        }
        if !wanted() {
            return Ok(false);
        }
        if next.secrets != before {
            self.commit(&mut g, next).map_err(NotReplaced::Store)?;
        }
        Ok(true)
    }

    /// A secret a server has for itself (`host_secret.rs`): an entry of the store of its own, beside
    /// the document of the user's secrets, so neither the limits of that document nor a write of it
    /// ever touches this one.
    pub(crate) fn host_entry(&self, account: &str) -> Result<Option<String>, String> {
        self.backend.get(account)
    }

    pub(crate) fn set_host_entry(&self, account: &str, value: &str) -> Result<(), String> {
        if value.len() > MAX_HOST_ENTRY_BYTES {
            return Err(format!("EINVAL: limited to {MAX_HOST_ENTRY_BYTES} bytes"));
        }
        self.backend.set(account, value)
    }

    pub(crate) fn delete_host_entry(&self, account: &str) -> Result<(), String> {
        self.backend.delete(account)
    }

    /// A host agent's asked secret (`id` is the agent's requested name, never a feature key):
    /// stored and granted to the agent consumer for `project` in one write, through the desktop
    /// path's consumer validation and project scoping. The host has no native dialog; the control
    /// call is the user's explicit action (the desktop answered its card).
    pub fn host_agent_set(
        &self,
        id: &str,
        value: &str,
        project: Option<&str>,
    ) -> Result<(), String> {
        check_plugin_id(id)?;
        check_id(id)?;
        let consumer = &crate::pysandbox::secrets::CONSUMER;
        (consumer.check)(id, value)?;
        self.put_with(id, value, Who::User, |st| {
            let already_agent = st
                .access
                .get(id)
                .is_some_and(|list| list.iter().any(|c| c == consumer.id));
            // a secret already granted to Agent for every project keeps that scope; a fresh or
            // differently-granted one starts scoped to the asking project
            let all_projects = already_agent && !st.agent_projects.contains_key(id);
            st.access
                .insert(id.to_string(), vec![consumer.id.to_string()]);
            if consumer.scoped_by_project && !all_projects {
                if let Some(p) = project {
                    let list = st.agent_projects.entry(id.to_string()).or_default();
                    if !list.iter().any(|q| q == p) {
                        list.push(p.to_string());
                        list.sort();
                    }
                }
            }
            Ok(())
        })
    }

    /// Non-feature secrets granted to the agent consumer (the names a resolved agent request left
    /// behind, still listed and manageable through the host control channel).
    pub fn agent_granted_keys(&self) -> Result<Vec<String>, String> {
        let mut g = self.cache.lock();
        let st = self.loaded(&mut g)?;
        Ok(st
            .secrets
            .keys()
            .filter(|id| plugin_visible(id) && st.granted(id, secret_consumers::AGENT))
            .cloned()
            .collect())
    }

    /// Replaces an existing agent-granted secret, validating it with the agent consumer and
    /// keeping its grants and project scope (never widening it).
    pub fn agent_granted_set(&self, id: &str, value: &str) -> Result<(), String> {
        check_plugin_id(id)?;
        (crate::pysandbox::secrets::CONSUMER.check)(id, value)?;
        self.put_with(id, value, Who::User, |st| {
            if st.granted(id, secret_consumers::AGENT) {
                Ok(())
            } else {
                Err("EACCES: this secret is not granted to the agent".into())
            }
        })
    }

    /// The secrets an agent could use, each with whether the agent here may. Names only.
    pub fn fit_for_agent(&self) -> Result<Vec<(String, bool)>, String> {
        let consumer = &crate::pysandbox::secrets::CONSUMER;
        let mut g = self.cache.lock();
        let st = self.loaded(&mut g)?;
        Ok(st
            .secrets
            .iter()
            .filter(|(id, value)| plugin_visible(id) && (consumer.check)(id, value).is_ok())
            .map(|(id, _)| (id.clone(), st.granted(id, consumer.id)))
            .collect())
    }

    /// The values of `names` for an export the user asked for (`secret_export`). A name that is not
    /// there, or is a feature's own, refuses the whole of it: an export never holds less than what
    /// was chosen without saying so.
    pub fn values_to_export(&self, names: &[String]) -> Result<SecretValues, String> {
        let mut g = self.cache.lock();
        let st = self.loaded(&mut g)?;
        let mut out = SecretValues::default();
        for name in names {
            check_plugin_id(name)?;
            let value = st
                .secrets
                .get(name)
                .ok_or_else(|| format!("ENOENT: \"{name}\" is no longer stored"))?;
            out.0.insert(name.clone(), value.clone());
        }
        Ok(out)
    }

    /// What [`PluginSecrets::import_secrets`] would do now. Writes nothing.
    pub fn import_plan(
        &self,
        secrets: &SecretValues,
        who: &ImportFor<'_>,
    ) -> Result<ImportPlan, String> {
        let mut g = self.cache.lock();
        Ok(ImportPlan::of(self.loaded(&mut g)?, secrets, who))
    }

    /// Stores `secrets` for `who`, all but the skipped ones, in one write, or none: each replaces the
    /// value of its name. `agreed` is the plan the person said yes to: one it does not cover is not
    /// written ([`ImportPlan::covered_by`]). `wanted` is asked last, right before the write.
    pub fn import_secrets(
        &self,
        secrets: &SecretValues,
        who: &ImportFor<'_>,
        agreed: &ImportPlan,
        wanted: &dyn Fn() -> bool,
    ) -> Result<Import, String> {
        check_portable(secrets)?;
        let mut g = self.cache.lock();
        let mut next = self.loaded(&mut g)?.clone();
        let plan = ImportPlan::of(&next, secrets, who);
        if !plan.covered_by(agreed) {
            return Ok(Import::Changed(plan));
        }
        for id in plan.stored() {
            next.put_imported(id, &secrets.0[id], who);
        }
        if !plan.added.is_empty() && next.secrets.len() > MAX_SECRETS {
            return Err(too_many_secrets());
        }
        if !wanted() {
            return Ok(Import::Cancelled);
        }
        self.commit(&mut g, next)?;
        Ok(Import::Done(plan))
    }

    /// Which of `keys` (full feature keys) hold a value. Names only, never values.
    pub fn feature_keys_set(&self, keys: &[String]) -> Result<Vec<String>, String> {
        let mut g = self.cache.lock();
        let doc = self.loaded(&mut g)?;
        Ok(keys
            .iter()
            .filter(|k| doc.secrets.contains_key(*k))
            .cloned()
            .collect())
    }

    fn put(&self, id: &str, value: &str, who: Who) -> Result<(), String> {
        self.put_with(id, value, who, |_| Ok(()))
    }

    /// The one write of a value. `also` edits the next state before it is committed (a grant that
    /// goes in the same write as the value) and can refuse the write.
    fn put_with(
        &self,
        id: &str,
        value: &str,
        who: Who,
        also: impl FnOnce(&mut State) -> Result<(), String>,
    ) -> Result<(), String> {
        check_id(id)?;
        check_value(value)?;
        let mut g = self.cache.lock();
        // Never writes unless the full document was read first: no partial overwrite.
        let mut next = self.loaded(&mut g)?.clone();
        let exists = next.secrets.contains_key(id);
        if who == Who::Plugin && exists && !next.granted(id, secret_consumers::PLUGINS) {
            return Err("EACCES: this secret is not granted to plugins".into());
        }
        if !exists && next.secrets.len() >= MAX_SECRETS {
            return Err(too_many_secrets());
        }
        if who == Who::User {
            next.put_by_user(id, value);
        } else {
            next.secrets.insert(id.to_string(), value.to_string());
        }
        also(&mut next)?;
        self.commit(&mut g, next)
    }

    fn remove(&self, id: &str, who: Who) -> Result<(), String> {
        check_id(id)?;
        let mut g = self.cache.lock();
        let mut next = self.loaded(&mut g)?.clone();
        if who == Who::Plugin
            && next.secrets.contains_key(id)
            && !next.granted(id, secret_consumers::PLUGINS)
        {
            return Err("EACCES: this secret is not granted to plugins".into());
        }
        if !next.forget(id) {
            return Ok(());
        }
        self.commit(&mut g, next)
    }
}

/// Who writes: a plugin (bound by the grants), the user (Settings, a request card) or a built-in
/// feature (its own reserved keys).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Who {
    Plugin,
    User,
    Feature,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removing_the_last_secret_deletes_the_stored_document() {
        let (s, f) = secrets();
        s.feature_set("features.x.token", "v").unwrap();
        assert!(f.get(DOC_ACCOUNT).unwrap().is_some());
        s.feature_delete("features.x.token").unwrap();
        assert_eq!(f.get(DOC_ACCOUNT).unwrap(), None);
        assert!(f.inner.accounts().is_empty());
        assert_eq!(s.feature_get("features.x.token").unwrap(), None);
        assert!(s.list_ids().unwrap().is_empty());

        // The file-backed host store loses the account too (its map no longer names it).
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(crate::serve::secrets::SECRETS_FILE);
        let file_store = PluginSecrets::new(Box::new(crate::serve::secrets::FileBackend::new(
            path.clone(),
        )));
        file_store.feature_set("features.x.token", "v").unwrap();
        file_store.feature_delete("features.x.token").unwrap();
        let reopened = PluginSecrets::new(Box::new(crate::serve::secrets::FileBackend::new(
            path.clone(),
        )));
        assert_eq!(reopened.feature_get("features.x.token").unwrap(), None);
        if path.exists() {
            let raw = std::fs::read_to_string(&path).unwrap();
            assert!(!raw.contains(DOC_ACCOUNT), "{raw}");
        }
    }

    #[test]
    fn the_e2e_check_refuses_only_the_release_identifier() {
        assert!(check_e2e_identifier(crate::index::paths::RELEASE_IDENTIFIER).is_err());
        assert!(check_e2e_identifier("com.writer-computer.e2e").is_ok());
    }

    #[cfg(feature = "e2e")]
    #[test]
    fn os_backend_is_memory_in_the_e2e_build() {
        let a = os_backend("svc".into());
        assert_eq!(a.get("x").unwrap(), None);
        a.set("x", "1").unwrap();
        assert_eq!(a.get("x").unwrap().as_deref(), Some("1"));
        // a second backend is a fresh store, never a shared OS one
        assert_eq!(os_backend("svc".into()).get("x").unwrap(), None);
    }

    /// The OS store is built in one place, `os_backend` (the e2e build swaps it for memory
    /// there); no other file names the keyring backend's constructor.
    #[test]
    fn the_keyring_backend_is_built_only_in_this_file() {
        fn walk(dir: &std::path::Path, hits: &mut Vec<String>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, hits);
                } else if p.extension().is_some_and(|x| x == "rs")
                    && p.file_name().is_some_and(|n| n != "plugin_secrets.rs")
                    && std::fs::read_to_string(&p)
                        .unwrap()
                        .contains(&["KeyringBackend", "::new"].concat())
                {
                    hits.push(p.display().to_string());
                }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut hits = Vec::new();
        walk(&root.join("src"), &mut hits);
        walk(&root.join("../features"), &mut hits);
        assert!(hits.is_empty(), "use os_backend instead: {hits:?}");
    }

    #[test]
    fn the_memory_backend_round_trips_and_clones_share_one_map() {
        let a = MemoryBackend::default();
        let b = a.clone();
        assert_eq!(a.get("x").unwrap(), None);
        b.set("x", "1").unwrap();
        assert_eq!(a.get("x").unwrap().as_deref(), Some("1"));
        assert_eq!(a.accounts(), ["x"]);
    }

    fn secrets() -> (PluginSecrets, Flaky) {
        let f = Flaky::default();
        (PluginSecrets::new(Box::new(f.clone())), f)
    }

    #[test]
    fn fresh_install_is_empty_and_writes_nothing() {
        let (s, f) = secrets();
        assert!(s.load_granted("plugins").unwrap().is_empty());
        assert!(s.list_ids().unwrap().is_empty());
        assert!(f.inner.accounts().is_empty());
    }

    #[test]
    fn set_load_overwrite_delete_list() {
        let (s, f) = secrets();
        s.set("openai", "k1").unwrap();
        s.set("anthropic", "k2").unwrap();
        s.set("openai", "k3").unwrap();
        assert_eq!(s.load_granted("plugins").unwrap()["openai"], "k3");
        assert_eq!(s.list_ids().unwrap(), ["anthropic", "openai"]);
        s.delete("openai").unwrap();
        s.delete("openai").unwrap();
        assert_eq!(s.list_ids().unwrap(), ["anthropic"]);
        // exactly one keychain item, whatever the number of secrets
        assert_eq!(f.inner.accounts(), [DOC_ACCOUNT]);
    }

    #[test]
    fn stores_the_documented_json_shape() {
        let (s, f) = secrets();
        s.set("a", "1").unwrap();
        let raw = f.get(DOC_ACCOUNT).unwrap().unwrap();
        // a document Writer starts carries the marker that no old skills are left to trust
        assert_eq!(
            raw,
            r#"{"version":2,"secrets":{"a":"1"},"skill_trust_seeded":true}"#
        );
    }

    #[test]
    fn reads_the_keychain_once_per_process() {
        let (s, f) = secrets();
        s.set("a", "1").unwrap();
        *f.gets.lock() = 0;
        let again = PluginSecrets::new(Box::new(f.clone()));
        again.load_granted("plugins").unwrap();
        again.list_ids().unwrap();
        again.set("b", "2").unwrap();
        again.delete("b").unwrap();
        assert_eq!(*f.gets.lock(), 1);
        assert_eq!(again.load_granted("plugins").unwrap()["a"], "1");
    }

    #[test]
    fn legacy_items_are_ignored_and_left_alone() {
        let (s, f) = secrets();
        f.set("__index__", r#"["old"]"#).unwrap();
        f.set("secret:old", "legacy-value").unwrap();
        assert!(s.load_granted("plugins").unwrap().is_empty());
        s.set("new", "v").unwrap();
        assert_eq!(s.list_ids().unwrap(), ["new"]);
        assert_eq!(f.get("secret:old").unwrap().unwrap(), "legacy-value");
    }

    #[test]
    fn a_corrupt_document_is_an_error_and_is_not_overwritten() {
        for bad in ["{not json", r#"{"version":1,"secrets":{}}"#, "[1,2]"] {
            let (s, f) = secrets();
            f.set(DOC_ACCOUNT, bad).unwrap();
            assert!(s.load_granted("plugins").is_err());
            assert!(s.list_ids().is_err());
            assert!(s.set("a", "1").is_err());
            assert!(s.delete("a").is_err());
            assert_eq!(f.get(DOC_ACCOUNT).unwrap().unwrap(), bad);
        }
    }

    #[test]
    fn a_failed_read_is_not_cached_and_blocks_writes() {
        let (s, f) = secrets();
        s.set("a", "1").unwrap();
        let s = PluginSecrets::new(Box::new(f.clone()));
        *f.fail.lock() = Some("user canceled".into());
        assert!(s.load_granted("plugins").is_err());
        assert!(s.set("b", "2").is_err());
        assert!(s.delete("a").is_err());
        *f.fail.lock() = None;
        // the retry works without a restart, and nothing was lost or overwritten
        assert_eq!(s.load_granted("plugins").unwrap().len(), 1);
        s.set("b", "2").unwrap();
        assert_eq!(s.list_ids().unwrap(), ["a", "b"]);
    }

    #[test]
    fn a_failed_write_keeps_the_cache_and_the_store_unchanged() {
        let (s, f) = secrets();
        s.set("a", "1").unwrap();
        *f.fail.lock() = Some("keychain locked".into());
        assert!(s.set("b", "2").is_err());
        *f.fail.lock() = None;
        assert_eq!(s.list_ids().unwrap(), ["a"]);
    }

    #[test]
    fn validates_ids_and_sizes() {
        let (s, _) = secrets();
        assert!(s.set("", "x").is_err());
        assert!(s.set("bad\nid", "x").is_err());
        assert!(s.set(&"a".repeat(257), "x").is_err());
        assert!(s.set("big", &"x".repeat(MAX_SECRET_BYTES + 1)).is_err());
    }

    #[test]
    fn the_document_has_a_size_cap_with_a_clear_error() {
        let (s, f) = secrets();
        let mut hit = None;
        for i in 0..(MAX_DOC_BYTES / 1000 + 2) {
            if let Err(e) = s.set(&format!("k{i}"), &"x".repeat(1000)) {
                hit = Some(e);
                break;
            }
        }
        let e = hit.expect("cap reached");
        assert_eq!(e, Refusal::StoreFull.error());
        assert!(e.starts_with("EINVAL:") && !e.contains("allow it once"));
        assert!(f.get(DOC_ACCOUNT).unwrap().unwrap().len() <= MAX_DOC_BYTES);
    }

    #[test]
    fn caps_the_number_of_secrets() {
        // Many tiny secrets: the count cap (or the document cap on Windows) must trip cleanly.
        let (s, _) = secrets();
        let mut failed = false;
        for i in 0..=MAX_SECRETS {
            if s.set(&format!("i{i}"), "v").is_err() {
                failed = true;
                break;
            }
        }
        assert!(failed);
        let n = s.list_ids().unwrap().len();
        assert!(n <= MAX_SECRETS);
        // replacing an existing id is still allowed at the cap
        s.set("i0", "w").unwrap();
    }

    #[test]
    fn errors_never_contain_values() {
        let (s, f) = secrets();
        let secret = "synthetic-secret-value-XYZ";
        s.set("a", secret).unwrap();
        let e = s
            .set("b", &format!("{secret}{}", "x".repeat(MAX_SECRET_BYTES)))
            .unwrap_err();
        assert!(!e.contains(secret));
        // a corrupt document whose type error would quote a value
        let s2 = PluginSecrets::new(Box::new(f.clone()));
        f.set(
            DOC_ACCOUNT,
            &format!(r#"{{"version":"{secret}","secrets":{{}}}}"#),
        )
        .unwrap();
        let e = s2.load_granted("plugins").unwrap_err();
        assert!(!e.contains(secret));
        let e = s2.set("c", "v").unwrap_err();
        assert!(!e.contains(secret));
    }

    #[test]
    fn feature_secrets_share_the_item_but_are_hidden_from_plugins() {
        let (s, f) = secrets();
        s.set("plug", "p").unwrap();
        s.feature_set("features.x.token", "f").unwrap();
        assert_eq!(
            s.feature_get("features.x.token").unwrap().as_deref(),
            Some("f")
        );
        assert_eq!(s.feature_get("features.x.other").unwrap(), None);
        // plugins and Settings > Secrets see the plugin secret only
        assert_eq!(s.list_ids().unwrap(), ["plug"]);
        assert_eq!(s.load_granted("plugins").unwrap().len(), 1);
        // and cannot reach a feature's secret, nor the other way round
        assert!(s.set("features.x.token", "evil").is_err());
        assert!(s.delete("features.x.token").is_err());
        assert!(s.feature_set("plug", "evil").is_err());
        assert!(s.feature_get("plug").is_err());
        assert_eq!(
            s.feature_keys_set(&["features.x.token".into(), "features.x.other".into()])
                .unwrap(),
            ["features.x.token"]
        );
        s.feature_delete("features.x.token").unwrap();
        assert_eq!(s.feature_get("features.x.token").unwrap(), None);
        // still exactly one keychain item
        assert_eq!(f.inner.accounts(), [DOC_ACCOUNT]);
    }

    const PLUGINS: secret_consumers::Consumer = secret_consumers::Consumer {
        id: "plugins",
        label: "Plugins",
        check: secret_consumers::any_secret,
        scoped_by_project: false,
    };
    const AGENT: secret_consumers::Consumer = secret_consumers::Consumer {
        id: "agent",
        label: "Agent",
        check: |id, value| {
            if secret_consumers::is_env_name(id) && value.len() >= 8 {
                Ok(())
            } else {
                Err("EINVAL: not usable by the agent".into())
            }
        },
        scoped_by_project: true,
    };

    fn doc(f: &Flaky) -> serde_json::Value {
        serde_json::from_str(&f.get(DOC_ACCOUNT).unwrap().unwrap()).unwrap()
    }

    fn grants_of(s: &PluginSecrets, id: &str) -> Vec<String> {
        s.list_entries()
            .unwrap()
            .into_iter()
            .find(|e| e.id == id)
            .unwrap()
            .consumers
    }

    const SENTINEL: &str = "sentinel-Zq93-VALUE";

    #[test]
    fn a_hand_added_secret_starts_with_no_consumer_and_an_existing_one_keeps_plugins() {
        let (_, f) = secrets();
        // a document from before grants has no `access`: every secret keeps Plugins
        f.set(DOC_ACCOUNT, r#"{"version":2,"secrets":{"old":"o"}}"#)
            .unwrap();
        let s = PluginSecrets::new(Box::new(f.clone()));
        assert_eq!(grants_of(&s, "old"), ["plugins"]);
        // a plugin creates its own key under the default rule, and writes no grant
        s.set("plug", "p").unwrap();
        assert_eq!(grants_of(&s, "plug"), ["plugins"]);
        assert!(doc(&f).get("access").is_none());
        // the user adds one by hand: an explicit empty list
        s.user_set("JIRA_TOKEN", SENTINEL).unwrap();
        assert!(grants_of(&s, "JIRA_TOKEN").is_empty());
        assert_eq!(doc(&f)["access"]["JIRA_TOKEN"], serde_json::json!([]));
        // replacing it keeps its grants
        s.set_access("JIRA_TOKEN", &AGENT, true).unwrap();
        s.user_set("JIRA_TOKEN", "another-87654321").unwrap();
        assert_eq!(grants_of(&s, "JIRA_TOKEN"), ["agent"]);
    }

    #[test]
    fn a_toggle_takes_effect_at_once_and_is_written_to_the_document() {
        let (s, f) = secrets();
        s.user_set("JIRA_TOKEN", SENTINEL).unwrap();
        s.set("plug", "p").unwrap();
        // not granted to plugins: not what the plugin host loads
        assert_eq!(
            s.load_granted("plugins")
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            ["plug"]
        );
        s.set_access("JIRA_TOKEN", &PLUGINS, true).unwrap();
        assert_eq!(s.load_granted("plugins").unwrap().len(), 2);
        s.set_access("JIRA_TOKEN", &PLUGINS, false).unwrap();
        assert_eq!(s.load_granted("plugins").unwrap().len(), 1);
        s.set_access("JIRA_TOKEN", &AGENT, true).unwrap();
        assert_eq!(
            doc(&f)["access"]["JIRA_TOKEN"],
            serde_json::json!(["agent"])
        );
        assert_eq!(
            s.names_granted("agent").unwrap(),
            ["JIRA_TOKEN"],
            "read at once"
        );
    }

    #[test]
    fn a_plugin_cannot_read_write_delete_or_grant_what_is_not_granted_to_it() {
        let (s, f) = secrets();
        s.user_set("JIRA_TOKEN", SENTINEL).unwrap();
        s.set_access("JIRA_TOKEN", &AGENT, true).unwrap();
        let before = f.get(DOC_ACCOUNT).unwrap();
        // reads nothing of it, overwrites nothing, deletes nothing
        assert!(s.load_granted("plugins").unwrap().is_empty());
        assert!(s
            .set("JIRA_TOKEN", "evil-evil-evil")
            .unwrap_err()
            .starts_with("EACCES"));
        assert!(s.delete("JIRA_TOKEN").unwrap_err().starts_with("EACCES"));
        assert_eq!(f.get(DOC_ACCOUNT).unwrap(), before);
        // and the plugin path has no way to change a grant: a key it creates has none written
        s.set("mine", "v").unwrap();
        assert!(doc(&f)["access"].get("mine").is_none());
        s.set("mine", "w").unwrap();
        assert!(doc(&f)["access"].get("mine").is_none());
    }

    #[test]
    fn the_agent_gets_only_what_is_granted_to_it_and_a_refusal_lists_names_only() {
        let (s, _) = secrets();
        s.user_set("JIRA_TOKEN", SENTINEL).unwrap();
        s.user_set("OTHER_TOKEN", "another-87654321").unwrap();
        s.set("plug", "plug-value-1").unwrap();
        s.set_access("JIRA_TOKEN", &AGENT, true).unwrap();
        let names = ["JIRA_TOKEN", "OTHER_TOKEN", "plug", "MISSING"].map(String::from);
        let got = s.values_for(&AGENT, None, &names).unwrap();
        assert_eq!(got.values.0.len(), 1);
        assert_eq!(got.values.0["JIRA_TOKEN"], SENTINEL);
        assert_eq!(got.refused, ["OTHER_TOKEN", "plug", "MISSING"]);
        // the lookup prints without a value
        assert!(!format!("{got:?}").contains(SENTINEL));
        // a feature's reserved secret is never an agent secret
        s.feature_set("features.x.k", "feature-secret-1").unwrap();
        let r = s
            .values_for(&AGENT, None, &["features.x.k".to_string()])
            .unwrap();
        assert!(r.values.0.is_empty());
    }

    #[test]
    fn the_agent_needs_a_shaped_name_and_a_long_value_and_turning_it_off_never_fails() {
        let (s, _) = secrets();
        s.user_set("jira-token", SENTINEL).unwrap();
        s.user_set("SHORT_ONE", "short").unwrap();
        let e = s.set_access("jira-token", &AGENT, true).unwrap_err();
        assert!(e.starts_with("EINVAL") && !e.contains(SENTINEL));
        assert!(s.set_access("SHORT_ONE", &AGENT, true).is_err());
        s.set_access("SHORT_ONE", &AGENT, false).unwrap();
        assert!(s.set_access("MISSING", &AGENT, true).is_err());
    }

    /// ADR 2026-12-02, addendum 3: "Always allow" is for runs that use no secret. A run that uses
    /// a secret has none, so the store refuses to write one and never says yes for a name.
    #[test]
    fn always_allow_is_per_project_for_runs_without_a_secret_only_and_revocable() {
        let (s, f) = secrets();
        s.user_set("JIRA_TOKEN", SENTINEL).unwrap();
        s.set_access("JIRA_TOKEN", &AGENT, true).unwrap();
        let one = ["JIRA_TOKEN".to_string()];
        // a secret cannot be approved: refused, nothing written
        assert_eq!(s.approve("/v/P", &one).unwrap_err(), NEEDS_SKILL);
        assert!(!s.approved("/v/P", &one).unwrap());
        assert!(doc(&f).get("approvals").is_none());
        // a run with no secrets: per project
        assert!(!s.approved("/v/P", &[]).unwrap());
        s.approve("/v/P", &[]).unwrap();
        assert!(s.approved("/v/P", &[]).unwrap());
        assert!(!s.approved("/v/Q", &[]).unwrap(), "per project");
        assert_eq!(doc(&f)["approvals"]["*"], serde_json::json!(["/v/P"]));
        // revoking makes it ask again
        s.revoke("*", "/v/P").unwrap();
        assert!(!s.approved("/v/P", &[]).unwrap());
        assert!(s.approval_list().unwrap().is_empty());
    }

    /// A document an earlier Writer wrote can hold a per-secret "Always allow". It covers nothing
    /// now, is not listed, and goes with the secret or the agent's access to it.
    #[test]
    fn an_earlier_per_secret_approval_is_inert_unlisted_and_cleaned_up() {
        let (s, f) = secrets();
        s.user_set("JIRA_TOKEN", SENTINEL).unwrap();
        s.set_access("JIRA_TOKEN", &AGENT, true).unwrap();
        let mut d = doc(&f);
        d["approvals"] = serde_json::json!({"JIRA_TOKEN": ["/v/P"], "*": ["/v/P"]});
        f.set(DOC_ACCOUNT, &d.to_string()).unwrap();
        let s = PluginSecrets::new(Box::new(f.clone()));
        let one = ["JIRA_TOKEN".to_string()];
        assert!(!s.approved("/v/P", &one).unwrap(), "inert");
        assert!(s.approved("/v/P", &[]).unwrap());
        assert_eq!(
            s.approval_list().unwrap(),
            [("*".to_string(), "/v/P".to_string())],
            "only the no-secret approval is listed"
        );
        s.set_access("JIRA_TOKEN", &AGENT, false).unwrap();
        assert!(doc(&f)["approvals"].get("JIRA_TOKEN").is_none());
    }

    /// ADR 2026-12-02, addendum 3, point 7: a grant a chat's card makes is for its project.
    #[test]
    fn a_card_grant_is_for_its_project_only_and_settings_widens_it() {
        let (s, f) = secrets();
        let names = ["JIRA_TOKEN".to_string()];
        let refused =
            |s: &PluginSecrets, p: Option<&str>| s.values_for(&AGENT, p, &names).unwrap().refused;
        // saved from a card in /v/P
        s.user_save_granted("JIRA_TOKEN", SENTINEL, &AGENT, Some("/v/P"))
            .unwrap();
        assert_eq!(
            doc(&f)["agent_projects"]["JIRA_TOKEN"],
            serde_json::json!(["/v/P"])
        );
        assert!(refused(&s, Some("/v/P")).is_empty());
        assert_eq!(refused(&s, Some("/v/Q")), ["JIRA_TOKEN"], "another project");
        assert_eq!(refused(&s, None), ["JIRA_TOKEN"], "no project: closed");
        assert_eq!(
            s.names_granted_in(&AGENT, Some("/v/P")).unwrap(),
            ["JIRA_TOKEN"]
        );
        assert!(s.names_granted_in(&AGENT, Some("/v/Q")).unwrap().is_empty());
        // Settings lists the scope
        assert_eq!(
            s.list_entries().unwrap()[0].agent_projects,
            Some(vec!["/v/P".to_string()])
        );
        // another chat grants it for its own project too
        s.grant_existing("JIRA_TOKEN", &AGENT, Some("/v/Q"))
            .unwrap();
        assert!(refused(&s, Some("/v/Q")).is_empty() && refused(&s, Some("/v/R")).len() == 1);
        // Settings widens it to every project
        s.widen_agent("JIRA_TOKEN").unwrap();
        assert!(refused(&s, Some("/v/R")).is_empty() && refused(&s, None).is_empty());
        assert!(doc(&f).get("agent_projects").is_none());
        // narrowing again is a new card; the Settings toggle off then on is every project
        s.user_save_granted("JIRA_TOKEN", SENTINEL, &AGENT, Some("/v/P"))
            .unwrap();
        s.set_access("JIRA_TOKEN", &AGENT, false).unwrap();
        assert!(
            doc(&f).get("agent_projects").is_none(),
            "off forgets the scope"
        );
        s.set_access("JIRA_TOKEN", &AGENT, true).unwrap();
        assert!(refused(&s, Some("/v/anywhere")).is_empty());
    }

    #[test]
    fn granting_an_existing_secret_from_a_card_never_narrows_what_settings_gave() {
        let (s, f) = secrets();
        s.user_set("JIRA_TOKEN", SENTINEL).unwrap();
        // not granted yet: the card grants it for its project only
        s.grant_existing("JIRA_TOKEN", &AGENT, Some("/v/P"))
            .unwrap();
        assert_eq!(grants_of(&s, "JIRA_TOKEN"), ["agent"]);
        assert_eq!(
            doc(&f)["agent_projects"]["JIRA_TOKEN"],
            serde_json::json!(["/v/P"])
        );
        // granted to every project in Settings: a card changes nothing
        s.widen_agent("JIRA_TOKEN").unwrap();
        s.grant_existing("JIRA_TOKEN", &AGENT, Some("/v/Q"))
            .unwrap();
        assert!(doc(&f).get("agent_projects").is_none());
        // a missing secret, or one the agent may not use, is refused
        assert!(s.grant_existing("NOPE_NOPE", &AGENT, Some("/v/P")).is_err());
        s.user_set("short-one", "x").unwrap();
        assert!(s.grant_existing("short-one", &AGENT, Some("/v/P")).is_err());
        // deleting the secret takes its scope with it
        s.user_save_granted("JIRA_TOKEN", SENTINEL, &AGENT, Some("/v/P"))
            .unwrap();
        s.user_delete("JIRA_TOKEN").unwrap();
        assert!(doc(&f).get("agent_projects").is_none());
    }

    #[test]
    fn saving_for_the_agent_grants_it_in_the_same_write_and_approves_no_run() {
        let (s, f) = secrets();
        s.user_save_granted("JIRA_TOKEN", SENTINEL, &AGENT, None)
            .unwrap();
        assert_eq!(grants_of(&s, "JIRA_TOKEN"), ["agent"]);
        assert!(doc(&f).get("approvals").is_none());
        assert!(s.user_save_granted("jira", SENTINEL, &AGENT, None).is_err());
        assert!(s
            .user_save_granted("NEW_TOKEN", "short", &AGENT, None)
            .is_err());
        assert_eq!(
            s.list_ids().unwrap(),
            ["JIRA_TOKEN"],
            "a refused save stores nothing"
        );
    }

    #[test]
    fn host_agent_save_scopes_the_project_validates_and_stays_manageable() {
        let (s, f) = secrets();
        // the host path applies the agent consumer's rule (env-shaped name, min length)
        assert!(s
            .host_agent_set("github-token", SENTINEL, Some("/v/P"))
            .is_err());
        assert!(s
            .host_agent_set("NEW_TOKEN", "short", Some("/v/P"))
            .is_err());
        assert!(
            s.list_ids().unwrap().is_empty(),
            "a refused save stores nothing"
        );
        assert!(f.get(DOC_ACCOUNT).unwrap().is_none());

        s.host_agent_set("JIRA_TOKEN", SENTINEL, Some("/v/P"))
            .unwrap();
        assert_eq!(grants_of(&s, "JIRA_TOKEN"), ["agent"]);
        assert_eq!(
            doc(&f)["agent_projects"]["JIRA_TOKEN"],
            serde_json::json!(["/v/P"])
        );
        let names = ["JIRA_TOKEN".to_string()];
        assert_eq!(
            s.values_for(&AGENT, Some("/v/P"), &names)
                .unwrap()
                .values
                .0
                .get("JIRA_TOKEN")
                .map(String::as_str),
            Some(SENTINEL)
        );
        assert_eq!(
            s.values_for(&AGENT, Some("/v/Q"), &names).unwrap().refused,
            ["JIRA_TOKEN"]
        );
        // resolved agent secrets stay listed and manageable without widening the scope
        assert_eq!(s.agent_granted_keys().unwrap(), ["JIRA_TOKEN"]);
        assert!(s.agent_granted_set("JIRA_TOKEN", "short").is_err());
        assert!(s.agent_granted_set("OTHER_TOKEN", SENTINEL).is_err());
        let value = "sentinel-second-VALUE";
        s.agent_granted_set("JIRA_TOKEN", value).unwrap();
        assert_eq!(
            doc(&f)["agent_projects"]["JIRA_TOKEN"],
            serde_json::json!(["/v/P"])
        );
        assert_eq!(
            s.values_for(&AGENT, Some("/v/P"), &names)
                .unwrap()
                .values
                .0
                .get("JIRA_TOKEN")
                .map(String::as_str),
            Some(value)
        );
        assert_eq!(
            s.values_for(&AGENT, Some("/v/Q"), &names).unwrap().refused,
            ["JIRA_TOKEN"]
        );
        s.user_delete("JIRA_TOKEN").unwrap();
        assert!(s.agent_granted_keys().unwrap().is_empty());
        assert!(f.get(DOC_ACCOUNT).unwrap().is_none());
    }

    /// Writer's own saved shell rules: per project, in the document (never a file), deduplicated,
    /// capped, revocable, and a rejected write leaves the document as it was.
    #[test]
    fn saved_shell_rules_are_per_project_in_the_document_and_revocable() {
        let (s, f) = secrets();
        assert!(s.shell_rules("/v/P").unwrap().is_empty());
        s.shell_rules_allow("/v/P", &["git status:*".into(), "ls:*".into()])
            .unwrap();
        // the same rule again is kept once
        s.shell_rules_allow("/v/P", &["ls:*".into()]).unwrap();
        assert_eq!(s.shell_rules("/v/P").unwrap(), ["git status:*", "ls:*"]);
        assert!(s.shell_rules("/v/Q").unwrap().is_empty(), "per project");
        assert_eq!(
            doc(&f)["shell_rules"]["/v/P"],
            serde_json::json!(["git status:*", "ls:*"])
        );
        assert_eq!(
            s.shell_rule_list().unwrap(),
            [
                ("/v/P".to_string(), "git status:*".to_string()),
                ("/v/P".to_string(), "ls:*".to_string())
            ]
        );
        // refused, nothing written: empty, over-long, none at all
        let before = doc(&f);
        assert!(s.shell_rules_allow("/v/P", &["  ".into()]).is_err());
        assert!(s.shell_rules_allow("/v/P", &[]).is_err());
        assert!(s
            .shell_rules_allow("/v/P", &["x".repeat(max_rule() + 1)])
            .is_err());
        assert_eq!(doc(&f), before);
        // revoking one leaves the other; the last one takes the project's entry with it
        s.shell_rule_revoke("/v/P", "ls:*").unwrap();
        s.shell_rule_revoke("/v/P", "not there").unwrap();
        assert_eq!(s.shell_rules("/v/P").unwrap(), ["git status:*"]);
        s.shell_rule_revoke("/v/P", "git status:*").unwrap();
        assert_eq!(
            f.get(DOC_ACCOUNT).unwrap(),
            None,
            "the empty store removes the whole document"
        );
    }

    fn max_rule() -> usize {
        secret_consumers::rules().shell_rule_max_chars
    }

    /// A refused shell rule says which limit it hit, in the words the card shows: an over-long one
    /// is not "empty", the budgets are their own, and nothing is written. The sentences are the
    /// table's, formatted from the limits, and each is found again from its own words.
    #[test]
    #[cfg(not(windows))]
    fn a_refused_shell_rule_says_which_limit_it_hit() {
        assert!(Refusal::RuleTooLong
            .sentence()
            .contains(&max_rule().to_string()));
        assert!(Refusal::RulesTooMany
            .sentence()
            .contains(&MAX_SHELL_RULES.to_string()));
        let mut seen = std::collections::HashSet::new();
        for r in Refusal::ALL {
            assert_eq!(Refusal::from_error(&r.error()), Some(r));
            assert!(seen.insert(r.sentence()), "{r:?} says what another says");
            assert!(!r.sentence().starts_with("E"), "no errno prefix on a card");
        }
        assert_eq!(Refusal::from_error("keychain locked"), None);
        let (s, f) = secrets();
        s.user_set("JIRA_TOKEN", SENTINEL).unwrap();
        let before = doc(&f);
        assert_eq!(
            s.shell_rules_allow("/v/P", &["x".repeat(max_rule() + 1)])
                .unwrap_err(),
            Refusal::RuleTooLong.sentence()
        );
        assert_eq!(
            s.shell_rules_allow("/v/P", &["  ".into()]).unwrap_err(),
            Refusal::RuleEmpty.sentence()
        );
        assert_eq!(
            s.shell_rules_allow("/v/P", &[]).unwrap_err(),
            Refusal::RuleEmpty.sentence()
        );
        // a project path over the id limit fails every approval in it, in its own words
        let far = format!("/v/{}", "p".repeat(secret_consumers::rules().id_max_length));
        let project = Refusal::ProjectPathTooLong.sentence();
        assert_eq!(
            s.shell_rules_allow(&far, &["ls:*".into()]).unwrap_err(),
            project
        );
        assert_eq!(s.approve(&far, &[]).unwrap_err(), project);
        // a short path with a control character (or none at all) is not "too long"
        let unusable = Refusal::ProjectPathUnusable.sentence();
        for bad in ["/v/P\nQ", ""] {
            assert_eq!(s.approve(bad, &[]).unwrap_err(), unusable);
            assert_eq!(
                s.shell_rules_allow(bad, &["ls:*".into()]).unwrap_err(),
                unusable
            );
        }
        assert_eq!(doc(&f), before, "a refusal writes nothing");
        // a rule at the limit is saved, then the count budget is reached exactly at the limit
        s.shell_rules_allow("/v/P", &["x".repeat(max_rule())])
            .unwrap();
        for i in 1..MAX_SHELL_RULES {
            s.shell_rules_allow("/v/P", &[format!("c{i}:*")]).unwrap();
        }
        assert_eq!(
            s.shell_rules_allow("/v/P", &["one more:*".into()])
                .unwrap_err(),
            Refusal::RulesTooMany.sentence()
        );
    }

    /// Shell rules have a byte budget of their own, a part of the document, and a refusal says it
    /// is about shell rules and leaves the secrets (and the rules) as they were.
    #[test]
    #[cfg(not(windows))]
    fn saved_shell_rules_have_a_byte_budget_that_leaves_room_for_secrets() {
        let (s, f) = secrets();
        s.user_set("JIRA_TOKEN", SENTINEL).unwrap();
        let long = |n: usize| format!("{}:*", "x".repeat(900) + n.to_string().as_str());
        let mut saved = 0;
        let err = loop {
            match s.shell_rules_allow("/v/P", &[long(saved)]) {
                Ok(()) => saved += 1,
                Err(e) => break e,
            }
            assert!(saved < MAX_SHELL_RULES, "the budget comes first");
        };
        assert_eq!(err, Refusal::RulesTooBig.sentence());
        assert!(saved * 900 <= MAX_SHELL_RULE_BYTES);
        let before = doc(&f);
        assert!(s.shell_rules_allow("/v/P", &[long(999)]).is_err());
        assert_eq!(doc(&f), before);
        // the secrets still fit: the budget is a quarter of the document
        s.user_set("OTHER_TOKEN", SENTINEL).unwrap();
        assert_eq!(s.shell_rules("/v/P").unwrap().len(), saved);
    }

    #[test]
    fn saved_shell_rules_are_capped() {
        let (s, _f) = secrets();
        for i in 0..MAX_SHELL_RULES {
            s.shell_rules_allow("/v/P", &[format!("cmd{i}:*")]).unwrap();
        }
        assert!(s.shell_rules_allow("/v/P", &["one more:*".into()]).is_err());
        assert_eq!(s.shell_rules("/v/P").unwrap().len(), MAX_SHELL_RULES);
        // a rule already there is not "one more"
        s.shell_rules_allow("/v/P", &["cmd0:*".into()]).unwrap();
    }

    /// The rules of the other tools are a list of their own beside the shell's: neither answers for
    /// the other, and both share the limits.
    #[test]
    fn saved_tool_rules_are_apart_from_the_shells_and_share_their_limits() {
        let (s, f) = secrets();
        s.tool_rules_allow("/v/P", &["WebSearch".into()]).unwrap();
        s.tool_rules_allow("/v/P", &["WebSearch".into()]).unwrap();
        assert_eq!(s.tool_rules("/v/P").unwrap(), ["WebSearch"]);
        assert!(s.tool_rules("/v/Q").unwrap().is_empty());
        assert!(s.shell_rules("/v/P").unwrap().is_empty());
        assert!(s.shell_rule_list().unwrap().is_empty());
        assert_eq!(
            doc(&f)["tool_rules"],
            serde_json::json!({"/v/P": ["WebSearch"]})
        );
        // another process reads them, and a write of the other list keeps them
        let again = PluginSecrets::new(Box::new(f.clone()));
        assert_eq!(again.tool_rules("/v/P").unwrap(), ["WebSearch"]);
        for i in 1..MAX_SHELL_RULES {
            s.shell_rules_allow("/v/P", &[format!("c{i}:*")]).unwrap();
        }
        let full = Refusal::RulesTooMany.sentence();
        assert_eq!(s.tool_rules_allow("/v/P", &["WebFetch".into()]), Err(full));
        assert!(s.tool_rules_allow("/v/P", &[]).is_err());
        assert_eq!(s.tool_rules("/v/P").unwrap(), ["WebSearch"]);
    }

    /// The Keychain is the only store: a keyring that cannot be read or written refuses every
    /// grant, approval and save, and nothing is written anywhere else (no file in any folder).
    #[test]
    fn a_failing_keyring_refuses_and_writes_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let before = std::env::current_dir().unwrap();
        let (s, f) = secrets();
        s.user_set("JIRA_TOKEN", SENTINEL).unwrap();
        let s = PluginSecrets::new(Box::new(f.clone()));
        *f.fail.lock() = Some("keychain locked".into());
        assert!(s
            .values_for(&AGENT, None, &["JIRA_TOKEN".to_string()])
            .is_err());
        assert!(s.set_access("JIRA_TOKEN", &AGENT, true).is_err());
        assert!(s.approve("/v/P", &[]).is_err());
        assert!(s.approved("/v/P", &[]).is_err());
        assert!(s
            .user_save_granted("NEW_TOKEN", SENTINEL, &AGENT, None)
            .is_err());
        assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
        assert_eq!(std::env::current_dir().unwrap(), before);
        *f.fail.lock() = None;
        assert_eq!(
            s.list_ids().unwrap(),
            ["JIRA_TOKEN"],
            "nothing was lost or half-written"
        );
    }

    #[test]
    fn the_new_keys_are_optional_and_an_unknown_document_shape_stays_an_error() {
        let (s, f) = secrets();
        s.set("a", "1").unwrap();
        // no access, no approvals: the documented v2 shape is unchanged, bar the seeded marker
        assert_eq!(
            f.get(DOC_ACCOUNT).unwrap().unwrap(),
            r#"{"version":2,"secrets":{"a":"1"},"skill_trust_seeded":true}"#
        );
        s.user_set("B_TOKEN", SENTINEL).unwrap();
        let raw = f.get(DOC_ACCOUNT).unwrap().unwrap();
        assert!(raw.contains(r#""access":{"B_TOKEN":[]}"#), "{raw}");
        // an older Writer's document (without them) and this one both load
        assert!(PluginSecrets::new(Box::new(f.clone())).list_ids().is_ok());
    }

    /// The name `JIRA_TOKEN` belongs to the user and the agent: a plugin cannot get in first, so
    /// what the user later types into a card is never readable by it.
    #[test]
    fn a_plugin_cannot_create_overwrite_or_delete_an_env_shaped_name() {
        let (s, _) = secrets();
        for id in ["JIRA_TOKEN", "A", "X_1"] {
            assert!(s
                .set(id, "plugin-value-1")
                .unwrap_err()
                .starts_with("EACCES"));
            assert!(s.delete(id).unwrap_err().starts_with("EACCES"));
        }
        assert!(s.list_ids().unwrap().is_empty());
        // Obsidian's own ids still work
        s.set("my-key", "v").unwrap();
        // the user can hold an env-shaped name
        s.user_set("JIRA_TOKEN", SENTINEL).unwrap();
        assert!(s.set("JIRA_TOKEN", "evil-value-1").is_err());
        assert!(!s
            .load_granted("plugins")
            .unwrap()
            .contains_key("JIRA_TOKEN"));
    }

    /// A card's Replace sets the access to exactly the answering consumer.
    #[test]
    fn a_value_saved_from_a_card_is_granted_to_that_consumer_only() {
        let (s, _) = secrets();
        s.user_set("JIRA_TOKEN", "old-value-1234").unwrap();
        s.set_access("JIRA_TOKEN", &PLUGINS, true).unwrap();
        assert!(s
            .load_granted("plugins")
            .unwrap()
            .contains_key("JIRA_TOKEN"));
        s.user_save_granted("JIRA_TOKEN", SENTINEL, &AGENT, None)
            .unwrap();
        assert_eq!(grants_of(&s, "JIRA_TOKEN"), ["agent"]);
        assert!(!s
            .load_granted("plugins")
            .unwrap()
            .contains_key("JIRA_TOKEN"));
        assert_eq!(s.load_granted("agent").unwrap()["JIRA_TOKEN"], SENTINEL);
    }

    fn to_import(pairs: &[(&str, &str)]) -> SecretValues {
        SecretValues(
            pairs
                .iter()
                .map(|(n, v)| (n.to_string(), v.to_string()))
                .collect(),
        )
    }

    /// ADR 2026-12-31: an import always replaces, in one write; a replaced secret keeps who may
    /// read it, a new one starts with nobody (no entry at all would mean Plugins).
    #[test]
    fn an_import_replaces_and_adds_in_one_write_and_grants_nothing() {
        let (s, f) = secrets();
        s.user_save_granted("JIRA_TOKEN", SENTINEL, &AGENT, Some("/v/P"))
            .unwrap();
        s.set("plug", "p").unwrap();
        s.user_set("KEPT", "stays-1234").unwrap();
        s.approve("/v/P", &[]).unwrap();
        let before = doc(&f);
        let writes = *f.sets.lock();
        let file = to_import(&[("JIRA_TOKEN", "new-value-1"), ("plug", "q"), ("NEW", "n")]);
        let plan = s.import_plan(&file, &ImportFor::User).unwrap();
        assert_eq!(plan.replaced, ["JIRA_TOKEN", "plug"]);
        assert_eq!(plan.added, ["NEW"]);
        assert_eq!((doc(&f), *f.sets.lock()), (before.clone(), writes));
        let import = |wanted: bool| {
            s.import_secrets(&file, &ImportFor::User, &plan, &|| wanted)
                .unwrap()
        };
        assert_eq!(import(false), Import::Cancelled);
        assert_eq!((doc(&f), *f.sets.lock()), (before.clone(), writes));
        assert_eq!(import(true), Import::Done(plan.clone()));
        assert_eq!(*f.sets.lock(), writes + 1, "one write");
        let mut want = before;
        for (name, value) in &file.0 {
            want["secrets"][name] = value.as_str().into();
        }
        want["access"]["NEW"] = serde_json::json!([]);
        assert_eq!(doc(&f), want, "nothing else changed");
        assert_eq!(s.load_granted("plugins").unwrap().len(), 1, "plug alone");
    }

    #[test]
    fn an_import_that_cannot_be_whole_changes_nothing() {
        let (s, f) = secrets();
        s.user_set("JIRA_TOKEN", SENTINEL).unwrap();
        s.feature_set("features.server.host-tokens", "keys")
            .unwrap();
        let before = doc(&f);
        let big = "x".repeat(MAX_SECRET_BYTES);
        let full: Vec<(String, String)> = (0..MAX_DOC_BYTES / MAX_SECRET_BYTES + 1)
            .map(|i| (format!("BIG_{i}"), big.clone()))
            .collect();
        let many: Vec<(String, String)> = (0..MAX_SECRETS)
            .map(|i| (format!("N{i}"), "v".into()))
            .collect();
        for (why, bad) in [
            ("a full store", SecretValues(full.into_iter().collect())),
            ("too many", SecretValues(many.into_iter().collect())),
            (
                "a feature's own",
                to_import(&[("A", "1"), ("features.server.host-tokens", "stolen")]),
            ),
            ("too long", to_import(&[("A", &format!("{big}x"))])),
            ("no name", to_import(&[("A", "1"), ("", "v")])),
        ] {
            let plan = s.import_plan(&bad, &ImportFor::User).unwrap();
            let refused = s.import_secrets(&bad, &ImportFor::User, &plan, &|| true);
            assert!(refused.is_err(), "{why}");
            assert_eq!(doc(&f), before, "{why}");
            assert_eq!(s.list_ids().unwrap(), ["JIRA_TOKEN"], "{why}");
        }
        *f.fail_set.lock() = Some("keychain locked".into());
        let file = to_import(&[("JIRA_TOKEN", "other")]);
        let plan = s.import_plan(&file, &ImportFor::User).unwrap();
        let refused = s.import_secrets(&file, &ImportFor::User, &plan, &|| true);
        assert_eq!(refused.unwrap_err(), "keychain locked");
        assert_eq!(doc(&f), before);
        assert_eq!(s.load_granted("plugins").unwrap().len(), 0);
    }

    /// A list of a feature's secrets replaces the one before it in one write, and touches no other
    /// secret; what cannot be whole, or is no longer wanted, changes nothing.
    #[test]
    fn a_features_list_is_replaced_in_one_write_or_not_at_all() {
        let (s, f) = secrets();
        s.set("plug", "p").unwrap();
        for key in ["features.x.a.old", "features.x.a.kept", "features.x.ab.k"] {
            s.feature_set(key, "before").unwrap();
        }
        let before = doc(&f);
        let list = to_import(&[("features.x.a.kept", "now"), ("features.x.a.new", "n")]);
        let replace = |values: &SecretValues| {
            s.feature_replace("features.x.a.", values, &|_| false, &|| true)
        };

        assert!(!s
            .feature_replace("features.x.a.", &list, &|_| false, &|| false)
            .unwrap());
        for bad in ["features.x.ab.k", "plug"] {
            assert!(replace(&to_import(&[("features.x.a.new", "n"), (bad, "evil")])).is_err());
        }
        let other = s.feature_replace("plug", &list, &|_| false, &|| true);
        assert!(matches!(other, Err(NotReplaced::Given(_))));
        *f.fail_set.lock() = Some("the store is locked".into());
        let locked = NotReplaced::Store("the store is locked".into());
        assert_eq!(replace(&list), Err(locked));
        *f.fail_set.lock() = None;
        assert_eq!(doc(&f), before);
        assert_eq!(s.feature_get("features.x.a.new").unwrap(), None);

        let keep = |key: &str| key.ends_with(".old");
        assert!(s
            .feature_replace("features.x.a.", &list, &keep, &|| true)
            .unwrap());
        assert!(s.feature_get("features.x.a.old").unwrap().is_some());

        let writes = *f.sets.lock();
        assert!(replace(&list).unwrap());
        assert!(replace(&list).unwrap(), "the same list again");
        assert_eq!(*f.sets.lock(), writes + 1, "one write");
        let mut want = before;
        let secrets = want["secrets"].as_object_mut().unwrap();
        secrets.remove("features.x.a.old");
        secrets.insert("features.x.a.kept".into(), "now".into());
        secrets.insert("features.x.a.new".into(), "n".into());
        assert_eq!(doc(&f), want, "nothing else changed");
    }

    /// What the person saw covers a plan that replaces the same secrets for the same readers, or
    /// fewer of them; anything else is shown again and writes nothing.
    #[test]
    fn a_plan_covers_the_same_secrets_with_the_same_readers_only() {
        type Change = fn(&PluginSecrets);
        let changes: [(&str, bool, Change); 6] = [
            ("nothing", true, |_| {}),
            ("another secret", true, |s| s.set("else", "x").unwrap()),
            ("a replaced one is gone", true, |s| {
                s.user_delete("hand").unwrap()
            }),
            ("a plugin made the new one", false, |s| {
                s.set("new", "x").unwrap()
            }),
            ("a plugin made a replaced one again", false, |s| {
                s.user_delete("hand").unwrap();
                s.set("hand", "x").unwrap();
            }),
            ("a replaced one was granted", false, |s| {
                s.set_access("hand", &PLUGINS, true).unwrap()
            }),
        ];
        for (why, covered, change) in changes {
            let (s, f) = secrets();
            s.user_set("hand", "typed").unwrap();
            s.user_set("KEPT", "stays-1234").unwrap();
            let file = to_import(&[("hand", "1"), ("new", "2")]);
            let plan = || s.import_plan(&file, &ImportFor::User).unwrap();
            let shown = plan();
            change(&s);
            let (now, before) = (plan(), doc(&f));
            let import = s
                .import_secrets(&file, &ImportFor::User, &shown, &|| true)
                .unwrap();
            if covered {
                assert_eq!(import, Import::Done(now), "{why}");
            } else {
                assert_eq!(import, Import::Changed(now), "{why}");
                assert_eq!(doc(&f), before, "{why}");
            }
        }
    }

    /// A server's agent reads what an import adds, in every project: what was shown as replaced, or as
    /// skipped, and would be added now is shown again. In the person's own store nobody reads it.
    #[test]
    fn a_plan_for_an_agent_covers_what_it_called_new_only() {
        let waiting = BTreeMap::new();
        let agent = || ImportFor::Agent { waiting: &waiting };
        let (s, f) = secrets();
        s.user_set("KEPT", "stays-1234").unwrap();
        s.host_agent_set("LISTED", "old-value-1", Some("/v/W"))
            .unwrap();
        let file = to_import(&[("LISTED", "new-value-1"), ("NEW", "new-value-2")]);
        let shown = s.import_plan(&file, &agent()).unwrap();
        let skipping = to_import(&[("LISTED", "new-value-1"), ("NEW", "x")]);
        let skipped = s.import_plan(&skipping, &agent()).unwrap();
        assert_eq!(skipped.skipped, ["NEW"]);
        let import = |agreed: &ImportPlan, who: &ImportFor<'_>| {
            s.import_secrets(&file, who, agreed, &|| true).unwrap()
        };
        let before = doc(&f);
        assert_eq!(import(&skipped, &agent()), Import::Changed(shown.clone()));
        assert_eq!(
            import(&ImportPlan::default(), &agent()),
            Import::Changed(shown.clone()),
            "nothing was shown"
        );
        assert_eq!(doc(&f), before);
        s.user_delete("LISTED").unwrap();
        let before = doc(&f);
        let now = s.import_plan(&file, &agent()).unwrap();
        assert_eq!(now.added, ["LISTED", "NEW"]);
        assert_eq!(import(&shown, &agent()), Import::Changed(now.clone()));
        assert_eq!(doc(&f), before);
        assert!(matches!(import(&shown, &ImportFor::User), Import::Done(_)));
        s.user_delete("LISTED").unwrap();
        s.user_delete("NEW").unwrap();
        assert_eq!(import(&now, &agent()), Import::Done(now));
    }

    /// A project that has the secret already is no write; another one is one.
    #[test]
    fn granting_a_project_it_has_writes_nothing() {
        let (s, f) = secrets();
        s.host_agent_set("LISTED", SENTINEL, Some("/v/A")).unwrap();
        s.host_agent_set("ALL", SENTINEL, None).unwrap();
        let writes = *f.sets.lock();
        for name in ["LISTED", "ALL"] {
            s.grant_existing(name, &AGENT, Some("/v/A")).unwrap();
        }
        assert_eq!(*f.sets.lock(), writes);
        s.grant_existing("LISTED", &AGENT, Some("/v/B")).unwrap();
        assert_eq!(*f.sets.lock(), writes + 1);
        assert_eq!(doc(&f)["agent_projects"]["LISTED"][1], "/v/B");
    }

    /// On a server: a new secret is the agent's in every project, one the agent could not use stays
    /// out, one it had keeps its projects and gains those of the chats that wait. One write, or none.
    #[test]
    fn an_import_for_a_servers_agent_is_the_agents() {
        let (s, f) = secrets();
        s.host_agent_set("LISTED", "old-value-1", Some("/v/W"))
            .unwrap();
        s.host_agent_set("ALL", "old-value-2", None).unwrap();
        s.user_set("PLUGINS_ONLY", "old-value-3").unwrap();
        s.set_access("PLUGINS_ONLY", &PLUGINS, true).unwrap();
        s.host_agent_set("TINY", "old-value-4", None).unwrap();
        let file = to_import(&[
            ("LISTED", SENTINEL),
            ("ALL", "new-value-2"),
            ("PLUGINS_ONLY", "new-value-3"),
            ("NEW", "new-value-5"),
            ("TINY", "x"),
        ]);
        let waiting = ["LISTED", "ALL", "NEW"].map(|n| (n.to_string(), vec!["/v/A".to_string()]));
        let who = ImportFor::Agent {
            waiting: &waiting.into(),
        };
        let before = doc(&f);
        let plan = s.import_plan(&file, &who).unwrap();
        assert_eq!(plan.added, ["NEW"]);
        assert_eq!(plan.replaced, ["ALL", "LISTED", "PLUGINS_ONLY"]);
        assert_eq!(plan.skipped, ["TINY"], "not even its value");
        *f.fail_set.lock() = Some("the store is locked".into());
        assert!(s.import_secrets(&file, &who, &plan, &|| true).is_err());
        *f.fail_set.lock() = None;
        assert_eq!(doc(&f), before);
        let writes = *f.sets.lock();
        assert_eq!(s.load_granted("agent").unwrap()["ALL"], "old-value-2");
        let done = s.import_secrets(&file, &who, &plan, &|| true).unwrap();
        assert_eq!(done, Import::Done(plan));
        assert_eq!(*f.sets.lock(), writes + 1, "one write");
        let now = doc(&f);
        assert_eq!(now["secrets"]["TINY"], "old-value-4");
        assert_eq!(
            now["agent_projects"]["LISTED"],
            serde_json::json!(["/v/A", "/v/W"])
        );
        for name in ["ALL", "NEW", "PLUGINS_ONLY"] {
            assert_eq!(grants_of(&s, name), ["agent"], "{name}");
            assert!(now["agent_projects"].get(name).is_none(), "{name}");
        }
    }

    #[test]
    fn an_export_reads_the_chosen_names_and_never_a_features_secret() {
        let (s, _) = secrets();
        s.user_set("JIRA_TOKEN", SENTINEL).unwrap();
        s.set("plug", "p").unwrap();
        s.feature_set("features.server.host-tokens", "keys")
            .unwrap();
        let names = |n: &[&str]| n.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let got = s.values_to_export(&names(&["JIRA_TOKEN"])).unwrap();
        assert_eq!(got.0.len(), 1);
        assert_eq!(got.0["JIRA_TOKEN"], SENTINEL);
        assert!(!format!("{got:?}").contains(SENTINEL));
        for bad in ["features.server.host-tokens", "GONE"] {
            assert!(s.values_to_export(&names(&["plug", bad])).is_err(), "{bad}");
        }
        let gone = s.values_to_export(&names(&["GONE"])).unwrap_err();
        assert!(gone.contains("GONE"));
    }

    /// Turning Plugins off leaves the agent's scope alone; only the agent's own toggle moves it.
    #[test]
    fn turning_plugins_off_keeps_the_agents_project_scope() {
        let (s, _) = secrets();
        s.user_save_granted("JIRA_TOKEN", SENTINEL, &AGENT, Some("/v/P"))
            .unwrap();
        s.set_access("JIRA_TOKEN", &PLUGINS, true).unwrap();
        s.set_access("JIRA_TOKEN", &PLUGINS, false).unwrap();
        let names = ["JIRA_TOKEN".to_string()];
        assert!(s
            .values_for(&AGENT, Some("/v/Q"), &names)
            .unwrap()
            .values
            .0
            .is_empty());
        assert_eq!(
            s.values_for(&AGENT, Some("/v/P"), &names).unwrap().values.0["JIRA_TOKEN"],
            SENTINEL
        );
    }

    #[test]
    fn service_name_follows_the_app_identifier() {
        assert_ne!(
            PluginSecrets::service_name("com.writer-computer.e2e"),
            PluginSecrets::service_name("com.writer-computer.app")
        );
    }

    /// The project scope belongs to the consumer's declaration, not to its id: a consumer a
    /// feature declares `scoped_by_project` gets the same per-project grant the agent has, and the
    /// agent's id without the flag gets none.
    #[test]
    fn the_scope_follows_the_consumers_flag_never_its_id() {
        const REPORTS: secret_consumers::Consumer = secret_consumers::Consumer {
            id: "reports",
            label: "Reports",
            check: secret_consumers::any_secret,
            scoped_by_project: true,
        };
        const AGENT_UNSCOPED: secret_consumers::Consumer = secret_consumers::Consumer {
            id: "agent",
            label: "Agent",
            check: secret_consumers::any_secret,
            scoped_by_project: false,
        };
        let (s, _) = secrets();
        let names = vec!["JIRA_TOKEN".to_string()];
        s.user_save_granted("JIRA_TOKEN", SENTINEL, &REPORTS, Some("/v/P"))
            .unwrap();
        assert!(s
            .values_for(&REPORTS, Some("/v/P"), &names)
            .unwrap()
            .refused
            .is_empty());
        assert_eq!(
            s.values_for(&REPORTS, Some("/v/Q"), &names)
                .unwrap()
                .refused,
            names
        );
        assert_eq!(
            s.values_for(&REPORTS, None, &names).unwrap().refused,
            names,
            "an unknown project fails closed"
        );
        // another consumer under the id "agent" that is not scoped has no per-project grant
        let (t, _) = secrets();
        t.user_save_granted("JIRA_TOKEN", SENTINEL, &AGENT_UNSCOPED, Some("/v/P"))
            .unwrap();
        assert!(t
            .values_for(&AGENT_UNSCOPED, Some("/v/Q"), &names)
            .unwrap()
            .refused
            .is_empty());
        assert_eq!(t.list_entries().unwrap()[0].agent_projects, None);
    }
}
