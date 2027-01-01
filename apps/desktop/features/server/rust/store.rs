//! `<app data>/servers.json` and the keychain-backed host tokens (`SPECs/server-mode-spec.md`
//! §4.1, §5.2, §7): metadata only in the file (0600, atomic), tokens and certificate pins in the
//! OS keychain under the declared secret `features.server.host-tokens` as a JSON map
//! `hostId -> { token, pin }` (at most 10 hosts, and the whole value fits the keychain's 2048-byte
//! per-secret cap). Nothing here logs a token or pin.

use crate::plugin_secrets::PluginSecrets;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// The file name under the app data dir.
pub const SERVERS_FILE: &str = "servers.json";
/// The declared keychain secret holding every host's `{ token, pin }`.
pub const HOST_TOKENS_KEY: &str = "features.server.host-tokens";
pub const MAX_HOSTS: usize = 10;

/// One configured host record (metadata only, never the device token or the pin).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HostRecord {
    pub id: String,
    pub name: String,
    pub address: String,
    pub host_id: String,
    pub device_id: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub last_seen: Option<f64>,
    /// Docker context used to start/stop this host (optional; absent for a manually added host).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    /// Docker container name this desktop started for the host; absent means the record carries
    /// no Docker metadata (a manually added host), never a default container.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    /// Named data volume (defaults to `writer-data`), for "Remove host" with volume deletion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_volume: Option<String>,
    /// How this desktop made the container; absent for a server the user set up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_shape: Option<RunShape>,
    /// The old-only `vaultVolume` key: accepted from a `servers.json` written before the vault
    /// volume moved into `RunShape`, never written again. Not a second live source: `vault_volume()`
    /// reads it only when no `run_shape` names the placement.
    #[serde(default, rename = "vaultVolume", skip_serializing)]
    #[specta(skip)]
    pub legacy_vault_volume: Option<String>,
    /// The id of the setup that made the container, which its label names too: a container of that
    /// name with another label is another server's. Absent on a record from before the label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<String>,
}

/// What it takes to make a container again, beside what the record says anyway (its context, its
/// name, its data volume and its setup): written once, by the setup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RunShape {
    /// The vault folder on the Docker machine, or the vault volume's name.
    pub vault_source: String,
    /// The folder on the Docker machine, or the volume, that holds the encrypted secrets and their
    /// key (`/data/pass`); absent when they are in the data volume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secrets_source: Option<String>,
    /// The file on the Docker machine with the SSH deploy key of the vault's Git remote, when the user
    /// keeps the key there and not in the server's secrets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_key: Option<String>,
    pub bind: String,
    pub port: u16,
    pub image: String,
}

/// Where a setup put a server in Docker, and what it made for it: all of it on a record, or none.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Place {
    pub context: Option<String>,
    pub container: Option<String>,
    pub data_volume: Option<String>,
    pub setup: Option<String>,
    pub run_shape: Option<RunShape>,
}

impl HostRecord {
    pub fn set_place(&mut self, place: Place) {
        self.context = place.context;
        self.container = place.container;
        self.data_volume = place.data_volume;
        self.setup = place.setup;
        self.run_shape = place.run_shape;
        self.legacy_vault_volume = None;
    }

    /// The container Writer started for this server; `None` for a server added by hand.
    pub fn container_name(&self) -> Option<&str> {
        self.container
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
    }

    /// The vault volume of the record: derived from the one source, `RunShape.vault_source`,
    /// when that names a volume rather than an absolute folder path.
    pub fn vault_volume(&self) -> Option<&str> {
        let source = match self.run_shape.as_ref() {
            Some(shape) => shape.vault_source.as_str(),
            None => self.legacy_vault_volume.as_deref()?,
        };
        volume_name(source)
    }

    /// The volume of the secrets, when they have one of their own.
    pub fn secrets_volume(&self) -> Option<&str> {
        volume_name(self.run_shape.as_ref()?.secrets_source.as_deref()?)
    }

    /// The volumes its setup named, each once: the data, then the vault and the secrets when they are
    /// no folder.
    pub fn volumes(&self) -> Vec<&str> {
        let mut volumes: Vec<&str> = Vec::new();
        for volume in [
            self.data_volume.as_deref(),
            self.vault_volume(),
            self.secrets_volume(),
        ]
        .into_iter()
        .flatten()
        .map(|v| v.trim())
        {
            if !volume.is_empty() && !volumes.contains(&volume) {
                volumes.push(volume);
            }
        }
        volumes
    }

    /// Whether this is the server in `(container, context)`.
    pub fn runs_in(&self, container: &str, context: Option<&str>) -> bool {
        self.container_name() == Some(container.trim())
            && normalized_context(self.context.as_deref()) == normalized_context(context)
    }
}

/// The mount source `source` when it names a volume rather than a folder.
fn volume_name(source: &str) -> Option<&str> {
    let source = source.trim();
    (!source.is_empty() && !source.starts_with('/')).then_some(source)
}

/// A Docker context as records are compared by it: blank and `"default"` fold to None.
pub fn normalized_context(context: Option<&str>) -> Option<&str> {
    context
        .map(str::trim)
        .filter(|c| !c.is_empty() && *c != "default")
}

/// A configured host as its row shows it.
#[derive(Debug, Clone, PartialEq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct HostSummary {
    #[serde(flatten)]
    pub host: HostRecord,
    /// The address the server had when it was paired, while the record names another one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address_was: Option<String>,
    /// What is being done to the server now, whichever window asked for it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation: Option<HostOperation>,
}

/// An operation on a server as its row shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "lowercase")]
pub enum HostOperation {
    Starting,
    Updating,
    Stopping,
    Removing,
}

/// The chats this desktop gave to a host that did not confirm them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WaitingChats {
    pub count: usize,
    /// Those of them that cannot be taken back now, because their vault cannot be read in full (an
    /// unplugged disk, a folder or note that cannot be read).
    pub away: Vec<AwayChats>,
}

/// Chats of a vault that cannot be read in full: without it only the vault can be named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwayChats {
    /// The vault's folder name.
    pub vault: String,
    pub chats: usize,
}

/// Bounded logs of the last failed Docker start, captured before the failed container was
/// removed so "Show logs" can still show the startup/pairing failure.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FailedContainerLogs {
    pub container: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    pub text: String,
}

/// A chat this desktop gave to a host whose receipt is not known yet: written before the note
/// names the host as owner, dropped when the host answers. The note says who owns the chat; only
/// this says whether the host was told. It survives the host's removal, so pairing the same host
/// again still delivers it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingGive {
    /// The host record's id.
    pub host: String,
    /// The vault that holds the note.
    pub vault: PathBuf,
    pub chat_id: String,
    /// The owner epoch the note gets with the handoff: a note still below it is not given yet.
    pub epoch: u32,
}

/// Those of `gives` about whose note nothing can be said now, because its vault is not there: it can
/// be neither given nor taken back, and must stay recorded. Each vault is looked through once.
pub fn away<'a>(gives: &[&'a PendingGive]) -> Vec<&'a PendingGive> {
    use crate::agent::chat_store::{whereabouts, Whereabouts};
    let mut vaults: BTreeMap<&Path, Vec<&'a PendingGive>> = BTreeMap::new();
    for give in gives {
        vaults.entry(&give.vault).or_default().push(give);
    }
    let mut out = Vec::new();
    for (vault, gives) in vaults {
        let ids: Vec<&str> = gives.iter().map(|g| g.chat_id.as_str()).collect();
        let places = whereabouts(vault, &ids);
        out.extend(
            gives
                .into_iter()
                .zip(places)
                .filter(|(_, place)| matches!(place, Whereabouts::Unknown(_)))
                .map(|(give, _)| give),
        );
    }
    out
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostsFile {
    #[serde(default)]
    pub hosts: Vec<HostRecord>,
    /// Kept in the same metadata file (never a secret): the failed-start logs of the Docker
    /// target, bounded at capture time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_container_logs: Option<FailedContainerLogs>,
    /// Chats given to a host that has not confirmed them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_gives: Vec<PendingGive>,
    /// `record id -> the address it was paired at`, for a record whose address was changed since.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub paired_addresses: BTreeMap<String, String>,
    /// The setups that began and did not end, by the id their container is labelled with: one that
    /// a quit cut off left a container no record names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub setups: Vec<String>,
    /// `host id -> the deploy keys its server has or had`, public halves: what the desktop added on
    /// a forge, it takes away. By the host's own id, so that pairing it again keeps them. Those of a
    /// server that was removed stay until they are off their forge or the user knows of them.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub deploy_keys: BTreeMap<String, Vec<DeployKey>>,
    /// Keys this version does not know, written back as they were.
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

/// The public half of a server's deploy key, on the forge it is on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeployKey {
    /// The forge's name.
    pub site: String,
    pub host: String,
    pub owner: String,
    pub repo: String,
    pub public: String,
    /// Its name there, when this desktop added it; absent for one the user added.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

pub fn deploy_keys(data_dir: &Path, host_id: &str) -> Result<Vec<DeployKey>, String> {
    let mut file = read_file(data_dir)?;
    Ok(file.deploy_keys.remove(host_id).unwrap_or_default())
}

/// The keys of the servers that are not here any more, by host id.
pub fn orphan_keys(data_dir: &Path) -> Result<BTreeMap<String, Vec<DeployKey>>, String> {
    let mut file = read_file(data_dir)?;
    for host in &file.hosts {
        file.deploy_keys.remove(&host.host_id);
    }
    Ok(file.deploy_keys)
}

/// Puts `key` on record, once: added here is what counts for one the user added before.
pub fn keep_deploy_key(data_dir: &Path, host_id: &str, key: DeployKey) -> Result<(), String> {
    let _guard = store_guard();
    let mut file = read_file(data_dir)?;
    let keys = file.deploy_keys.entry(host_id.to_string()).or_default();
    keys.retain(|k| k.public != key.public);
    keys.push(key);
    write_file(data_dir, &file)
}

pub fn forget_deploy_key(data_dir: &Path, host_id: &str, public: &str) -> Result<(), String> {
    let _guard = store_guard();
    let mut file = read_file(data_dir)?;
    let Some(keys) = file.deploy_keys.get_mut(host_id) else {
        return Ok(());
    };
    keys.retain(|k| k.public != public);
    if keys.is_empty() {
        file.deploy_keys.remove(host_id);
    }
    write_file(data_dir, &file)
}

impl HostsFile {
    /// Remember where `id` was before its address became `now`; coming back to it forgets it.
    fn address_changed(&mut self, id: &str, before: String, now: &str) {
        if before == now {
            return;
        }
        let was = self
            .paired_addresses
            .entry(id.to_string())
            .or_insert(before);
        if was == now {
            self.paired_addresses.remove(id);
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostSecret {
    pub token: String,
    pub pin: String,
}

impl std::fmt::Debug for HostSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostSecret")
            .field("token", &"<redacted>")
            .field("pin", &"<redacted>")
            .finish()
    }
}

pub type HostSecrets = std::collections::BTreeMap<String, HostSecret>;

pub fn path(data_dir: &Path) -> PathBuf {
    data_dir.join(SERVERS_FILE)
}

fn read_file(data_dir: &Path) -> Result<HostsFile, String> {
    crate::plugins::require_plain_dir(data_dir)
        .map_err(|_| "the app data folder is not a plain directory".to_string())?;
    match crate::plugins::plain_file_present(&path(data_dir)) {
        Ok(false) => Ok(HostsFile::default()),
        Ok(true) => {
            let raw = std::fs::read(path(data_dir))
                .map_err(|_| "servers.json is unreadable".to_string())?;
            serde_json::from_slice(&raw).map_err(|_| "servers.json is unreadable".to_string())
        }
        Err(_) => Err("servers.json is not a plain file".to_string()),
    }
}

fn write_file(data_dir: &Path, file: &HostsFile) -> Result<(), String> {
    if file.hosts.len() > MAX_HOSTS {
        return Err(format!("at most {MAX_HOSTS} hosts are kept"));
    }
    crate::plugins::ensure_plain_dir(data_dir)
        .map_err(|_| "the app data folder is not a plain directory".to_string())?;
    crate::plugins::make_private_dir(data_dir)
        .map_err(|_| "the app data folder could not be restricted to its owner".to_string())?;
    crate::plugins::plain_file_present(&path(data_dir))
        .map_err(|_| "servers.json is not a plain file".to_string())?;
    let bytes =
        serde_json::to_vec(file).map_err(|_| "servers.json could not be encoded".to_string())?;
    crate::plugins::write_atomic_private(data_dir, SERVERS_FILE, &bytes, 0o600)
}

pub fn load(data_dir: &Path) -> Result<Vec<HostRecord>, String> {
    Ok(read_file(data_dir)?.hosts)
}

/// One mutex over every `servers.json` read-modify-write so concurrent metadata updates
/// (`test_connection`, `update`, `remove`) serialize: a stale read can never resurrect a removed
/// host or lose another call's metadata.
static STORE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn store_guard() -> std::sync::MutexGuard<'static, ()> {
    STORE_LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

/// The one write of a whole record. A container has one record: any other that named this one's is
/// of a server whose container is gone, and keeps nothing by which this one could be stopped or
/// deleted. The setup that made it ends in the same write: a quit after it leaves no setup on record
/// whose container is a server's.
fn upsert_locked(data_dir: &Path, record: HostRecord) -> Result<HostRecord, String> {
    let mut file = read_file(data_dir)?;
    if let Some(container) = record.container_name() {
        let others = file.hosts.iter_mut().filter(|h| h.id != record.id);
        for other in others.filter(|h| h.runs_in(container, record.context.as_deref())) {
            other.set_place(Place::default());
        }
    }
    file.setups
        .retain(|s| Some(s.as_str()) != record.setup.as_deref());
    match file.hosts.iter_mut().find(|h| h.id == record.id) {
        Some(existing) => {
            // set up again: the keys of the server that was there are of no use to this one, and
            // are taken off their forge once it works
            if existing.host_id != record.host_id {
                if let Some(keys) = file.deploy_keys.remove(&existing.host_id) {
                    let now = file.deploy_keys.entry(record.host_id.clone()).or_default();
                    now.extend(keys);
                }
            }
            let before = std::mem::replace(existing, record.clone()).address;
            file.address_changed(&record.id, before, &record.address);
        }
        None => {
            if file.hosts.len() >= MAX_HOSTS {
                return Err(format!("at most {MAX_HOSTS} hosts are supported"));
            }
            file.hosts.push(record.clone());
        }
    }
    write_file(data_dir, &file)?;
    Ok(record)
}

/// A record for `id`, when a test hands a chat to a host it never added.
#[cfg(test)]
pub(crate) fn ensure_host_for_tests(data_dir: &Path, id: &str) {
    if find(data_dir, id).unwrap().is_none() {
        let record = serde_json::json!({
            "id": id, "name": "Studio", "address": "127.0.0.1:9", "hostId": "h1", "deviceId": "host-device"
        });
        upsert(data_dir, serde_json::from_value(record).unwrap()).unwrap();
    }
}

#[cfg(test)]
pub fn upsert(data_dir: &Path, record: HostRecord) -> Result<HostRecord, String> {
    let _guard = store_guard();
    upsert_locked(data_dir, record)
}

fn remove_locked(data_dir: &Path, id: &str) -> Result<(), String> {
    let id = id.trim();
    let mut file = read_file(data_dir)?;
    file.hosts.retain(|h| h.id != id);
    file.paired_addresses.remove(id);
    write_file(data_dir, &file)
}

#[cfg(test)]
pub fn remove(data_dir: &Path, id: &str) -> Result<(), String> {
    let _guard = store_guard();
    remove_locked(data_dir, id)
}

/// Update one host record under the store lock; re-reads inside the lock and returns `Ok(None)`
/// when the host was removed meanwhile (never resurrects it).
pub fn update_host(
    data_dir: &Path,
    id: &str,
    update: impl FnOnce(&mut HostRecord),
) -> Result<Option<HostRecord>, String> {
    let _guard = store_guard();
    let id = id.trim();
    let mut file = read_file(data_dir)?;
    let Some(host) = file.hosts.iter_mut().find(|h| h.id == id) else {
        return Ok(None);
    };
    let before = host.clone();
    update(host);
    let updated = host.clone();
    if updated.name != before.name {
        name_is_free(&file.hosts, &updated)?;
    }
    file.address_changed(id, before.address, &updated.address);
    write_file(data_dir, &file)?;
    Ok(Some(updated))
}

/// `id` was paired at the address its record has now.
pub fn address_paired(data_dir: &Path, id: &str) -> Result<(), String> {
    let _guard = store_guard();
    let mut file = read_file(data_dir)?;
    match file.paired_addresses.remove(id) {
        Some(_) => write_file(data_dir, &file),
        None => Ok(()),
    }
}

/// The host `id` with the chats that wait for it.
pub fn find_with_waiting(
    data_dir: &Path,
    id: &str,
) -> Result<Option<(HostRecord, WaitingChats)>, String> {
    let file = read_file(data_dir)?;
    let Some(host) = file.hosts.into_iter().find(|h| h.id == id) else {
        return Ok(None);
    };
    let gives: Vec<&PendingGive> = file.pending_gives.iter().filter(|g| g.host == id).collect();
    let by_vault = |gives: &[&PendingGive]| {
        let mut chats: BTreeMap<PathBuf, BTreeSet<String>> = BTreeMap::new();
        for give in gives {
            let vault = chats.entry(give.vault.clone()).or_default();
            vault.insert(give.chat_id.clone());
        }
        chats
    };
    let named = |(vault, chats): (&PathBuf, &BTreeSet<String>)| AwayChats {
        vault: vault
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into(),
        chats: chats.len(),
    };
    let waiting = WaitingChats {
        count: by_vault(&gives).values().map(BTreeSet::len).sum(),
        away: by_vault(&away(&gives)).iter().map(named).collect(),
    };
    Ok(Some((host, waiting)))
}

/// Every host, with what `operation` says is done to it now.
pub fn summaries(
    data_dir: &Path,
    operation: impl Fn(&str) -> Option<HostOperation>,
) -> Result<Vec<HostSummary>, String> {
    let file = read_file(data_dir)?;
    let hosts = file.hosts.iter().cloned();
    Ok(hosts
        .map(|host| HostSummary {
            address_was: file.paired_addresses.get(&host.id).cloned(),
            operation: operation(&host.id),
            host,
        })
        .collect())
}

/// The setup `id` is about to make its container.
pub fn setup_began(data_dir: &Path, id: &str) -> Result<(), String> {
    let _guard = store_guard();
    let mut file = read_file(data_dir)?;
    file.setups.push(id.to_string());
    write_file(data_dir, &file)
}

/// The container of the setup `id` is gone, or was never made. (One that got a record ends with it,
/// [`upsert_locked`].)
pub fn setup_ended(data_dir: &Path, id: &str) -> Result<(), String> {
    let _guard = store_guard();
    let mut file = read_file(data_dir)?;
    file.setups.retain(|s| s != id);
    write_file(data_dir, &file)
}

/// Whether a container labelled `id` is what a setup that never ended left.
pub fn is_unfinished_setup(data_dir: &Path, id: &str) -> Result<bool, String> {
    Ok(read_file(data_dir)?.setups.iter().any(|s| s == id))
}

/// The chats `host` has not confirmed yet, oldest first.
pub fn pending_gives(data_dir: &Path, host: &str) -> Result<Vec<PendingGive>, String> {
    let mut gives = read_file(data_dir)?.pending_gives;
    gives.retain(|g| g.host == host);
    Ok(gives)
}

/// Remember `give` until [`settle_give`] (once per handoff).
pub fn add_pending_give(data_dir: &Path, give: PendingGive) -> Result<(), String> {
    let _guard = store_guard();
    let mut file = read_file(data_dir)?;
    if file.pending_gives.contains(&give) {
        return Ok(());
    }
    file.pending_gives.push(give);
    write_file(data_dir, &file)
}

/// The host answered for `give` (or the chat was never given): nothing is left to send.
pub fn settle_give(data_dir: &Path, give: &PendingGive) -> Result<(), String> {
    let _guard = store_guard();
    let mut file = read_file(data_dir)?;
    file.pending_gives.retain(|g| g != give);
    write_file(data_dir, &file)
}

/// Store the bounded logs of a failed container start; `None` clears them (a fresh start).
pub fn set_failed_logs(data_dir: &Path, logs: Option<FailedContainerLogs>) -> Result<(), String> {
    let _guard = store_guard();
    let mut file = read_file(data_dir)?;
    file.failed_container_logs = logs;
    write_file(data_dir, &file)
}

/// The captured failed-start logs for the named container/context, when one was stored.
pub fn failed_logs(
    data_dir: &Path,
    container: &str,
    context: Option<&str>,
) -> Result<Option<String>, String> {
    let file = read_file(data_dir)?;
    Ok(file
        .failed_container_logs
        .filter(|logs| logs.container == container && logs.context.as_deref() == context)
        .map(|logs| logs.text))
}

/// Refused when one of `hosts` besides `record` has its name. Two servers with one name would look
/// like one: the user knows a server, and is asked about it, by its name.
pub fn name_is_free(hosts: &[HostRecord], record: &HostRecord) -> Result<(), String> {
    let name = |host: &HostRecord| host.name.trim().to_lowercase();
    let mut others = hosts.iter().filter(|h| h.id != record.id);
    match others.find(|h| name(h) == name(record)) {
        Some(other) => Err(format!(
            "Another server is already called \u{201c}{}\u{201d}. Choose another name, or remove that one first.",
            other.name
        )),
        None => Ok(()),
    }
}

/// Another server in the place of one this desktop knows: the record would name another host, or the
/// host another certificate. Every secret, login and chat sent there afterwards goes to it, so only
/// the user may allow it.
#[derive(Clone, PartialEq, Eq)]
pub struct IdentityChange {
    /// The name the user knows the server by.
    pub server: String,
    /// The record's host id before and after.
    host_id: Option<(String, String)>,
    /// The certificate pin before and after.
    pin: Option<(String, String)>,
}

/// What saving `record` with `pin` would replace; `None` for a server that is new or the same.
pub fn identity_change(
    data_dir: &Path,
    secrets: &PluginSecrets,
    record: &HostRecord,
    pin: Option<&str>,
) -> Result<Option<IdentityChange>, String> {
    let hosts = load(data_dir)?;
    let same_record = hosts.iter().find(|h| h.id == record.id);
    let host_id = same_record
        .filter(|h| h.host_id != record.host_id)
        .map(|h| (h.host_id.clone(), record.host_id.clone()));
    let pin = match pin {
        Some(pin) => host_secret(secrets, &record.host_id)?
            .filter(|known| known.pin != pin)
            .map(|known| (known.pin, pin.to_string())),
        None => None,
    };
    if host_id.is_none() && pin.is_none() {
        return Ok(None);
    }
    let known = same_record.or_else(|| hosts.iter().find(|h| h.host_id == record.host_id));
    Ok(Some(IdentityChange {
        server: known.map_or(&record.name, |h| &h.name).clone(),
        host_id,
        pin,
    }))
}

/// The stored record that `record` would replace. Refused when a second server would get a known
/// one's name; two that already share a name can still be paired again. The one answer for a setup
/// before it begins (a record with no id: any server of that name has it), for a pairing before its
/// code is used, and for the save.
pub fn replaced_by(data_dir: &Path, record: &HostRecord) -> Result<Option<HostRecord>, String> {
    let hosts = load(data_dir)?;
    let previous = hosts.iter().find(|h| h.id == record.id).cloned();
    if previous.as_ref().is_none_or(|h| h.name != record.name) {
        name_is_free(&hosts, record)?;
    }
    Ok(previous)
}

/// Save a host record and its device secret as one failure-atomic step: the record goes first
/// (a failed save never touches the keychain); if the secret write fails, the file is put back as it
/// was and the old secret stays. On success, a record whose
/// `host_id` changed drops the previous `host_id`'s secret, whether or not a new secret is given.
/// A save that puts another server in place of a known one is refused unless it is exactly the
/// change the user `agreed` to: what is stored can have changed while they were asked.
pub fn save_host_and_secret(
    data_dir: &Path,
    secrets: &PluginSecrets,
    record: HostRecord,
    secret: Option<(&str, &str)>,
    agreed: Option<&IdentityChange>,
) -> Result<HostRecord, String> {
    let _guard = store_guard();
    let change = identity_change(data_dir, secrets, &record, secret.map(|(_, pin)| pin))?;
    if change.is_some() && change.as_ref() != agreed {
        return Err("this server changed meanwhile: try again".into());
    }
    let previous = replaced_by(data_dir, &record)?;
    let before = read_file(data_dir)?;
    let saved = upsert_locked(data_dir, record)?;
    if let Some((token, pin)) = secret {
        if let Err(e) = store_host_secret(secrets, &saved.host_id, token, pin) {
            if let Err(r) = write_file(data_dir, &before) {
                log::warn!(target: "server", "rolling back the host record failed: {r}");
            }
            return Err(e);
        }
    }
    if let Some(old) = previous {
        if old.host_id != saved.host_id {
            if let Err(e) = remove_host_secret(secrets, &old.host_id) {
                log::warn!(target: "server", "removing the replaced host token failed: {e}");
            }
        }
    }
    Ok(saved)
}

/// Remove a host record and its device secret as one failure-atomic step: the record goes first
/// (a failed save leaves the secret intact); if the secret removal fails the file is put back,
/// so neither an orphan secret nor a credential-less record is left behind.
pub fn remove_host_and_secret(
    data_dir: &Path,
    secrets: &PluginSecrets,
    id: &str,
) -> Result<(), String> {
    let _guard = store_guard();
    let Some(host) = find(data_dir, id)? else {
        return remove_locked(data_dir, id);
    };
    let before = read_file(data_dir)?;
    remove_locked(data_dir, id)?;
    if let Err(e) = remove_host_secret(secrets, &host.host_id) {
        if let Err(r) = write_file(data_dir, &before) {
            log::warn!(target: "server", "restoring the host record failed: {r}");
        }
        return Err(e);
    }
    Ok(())
}

pub fn find(data_dir: &Path, id: &str) -> Result<Option<HostRecord>, String> {
    let id = id.trim();
    Ok(load(data_dir)?.into_iter().find(|h| h.id == id))
}

/// The stored `{ token, pin }` map. A missing secret is an empty map; a malformed document is an
/// explicit error (never silently replaced by an empty map on the next write).
pub fn load_secrets(secrets: &PluginSecrets) -> Result<HostSecrets, String> {
    let Some(raw) = secrets
        .feature_get(HOST_TOKENS_KEY)
        .map_err(|_| "the stored host tokens could not be read".to_string())?
    else {
        return Ok(HostSecrets::new());
    };
    serde_json::from_str::<HostSecrets>(&raw)
        .map_err(|_| "the stored host tokens are unreadable".to_string())
}

/// The stored `{ token, pin }` for a host: `Ok(None)` when the host has no token (or an unusable
/// empty one), an explicit error when the stored document is malformed.
pub fn host_secret(secrets: &PluginSecrets, host_id: &str) -> Result<Option<HostSecret>, String> {
    Ok(load_secrets(secrets)?
        .get(host_id)
        .filter(|secret| !secret.token.is_empty() && !secret.pin.is_empty())
        .cloned())
}

fn encode_secrets(map: &HostSecrets) -> Result<String, String> {
    let raw = serde_json::to_string(map)
        .map_err(|_| "the host token could not be encoded".to_string())?;
    if raw.len() > crate::plugin_secrets::MAX_SECRET_BYTES {
        return Err(format!(
            "the host tokens would exceed the keychain's {} byte secret limit; remove a host first",
            crate::plugin_secrets::MAX_SECRET_BYTES
        ));
    }
    Ok(raw)
}

pub fn store_host_secret(
    secrets: &PluginSecrets,
    host_id: &str,
    token: &str,
    pin: &str,
) -> Result<(), String> {
    let mut map = load_secrets(secrets)?;
    if !map.contains_key(host_id) && map.len() >= MAX_HOSTS {
        return Err(format!("at most {MAX_HOSTS} host tokens are kept"));
    }
    map.insert(
        host_id.to_string(),
        HostSecret {
            token: token.to_string(),
            pin: pin.to_string(),
        },
    );
    let raw = encode_secrets(&map)?;
    secrets
        .feature_set(HOST_TOKENS_KEY, &raw)
        .map_err(|_| "the host token could not be stored in the keychain".to_string())
}

pub fn remove_host_secret(secrets: &PluginSecrets, host_id: &str) -> Result<(), String> {
    let mut map = load_secrets(secrets)?;
    if map.remove(host_id).is_none() {
        return Ok(());
    }
    if map.is_empty() {
        secrets
            .feature_delete(HOST_TOKENS_KEY)
            .map_err(|_| "the host token could not be removed from the keychain".to_string())
    } else {
        let raw = encode_secrets(&map)?;
        secrets
            .feature_set(HOST_TOKENS_KEY, &raw)
            .map_err(|_| "the host token could not be stored in the keychain".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin_secrets::MemoryBackend;

    /// The save of a user who agrees to whatever it replaces.
    fn save_host_and_secret(
        data_dir: &Path,
        secrets: &PluginSecrets,
        record: HostRecord,
        secret: Option<(&str, &str)>,
    ) -> Result<HostRecord, String> {
        let agreed = identity_change(data_dir, secrets, &record, secret.map(|(_, pin)| pin))?;
        super::save_host_and_secret(data_dir, secrets, record, secret, agreed.as_ref())
    }

    fn record(id: &str) -> HostRecord {
        HostRecord {
            id: id.into(),
            name: "Studio".into(),
            address: "127.0.0.1:8443".into(),
            host_id: "h1".into(),
            device_id: "d1".into(),
            version: Some("0.16.0".into()),
            last_seen: Some(1.0),
            context: None,
            container: None,
            data_volume: None,
            run_shape: None,
            legacy_vault_volume: None,
            setup: None,
        }
    }

    fn placed(id: &str, context: Option<&str>, setup: &str) -> HostRecord {
        let mut host = record(id);
        host.name = format!("Studio {id}");
        host.host_id = format!("h-{id}");
        host.set_place(Place {
            context: context.map(str::to_string),
            container: Some("writer-server".into()),
            data_volume: Some("writer-data".into()),
            setup: Some(setup.into()),
            run_shape: Some(RunShape {
                vault_source: "writer-vault".into(),
                secrets_source: None,
                git_key: None,
                bind: "127.0.0.1".into(),
                port: 8443,
                image: "example.test/writer:1".into(),
            }),
        });
        host
    }

    /// The save of a server takes the container from every record that named it, and ends its setup;
    /// one that failed changes neither.
    #[test]
    fn a_container_has_one_record_and_its_setup_ends_with_it() {
        use crate::plugin_secrets::Flaky;
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let flaky = Flaky::default();
        let secrets = PluginSecrets::new(Box::new(flaky.clone()));
        let elsewhere = placed("other", Some("ssh://builder"), "s-other");
        upsert(data, elsewhere.clone()).unwrap();
        upsert(data, placed("a", Some("default"), "s-a")).unwrap();
        setup_began(data, "s-b").unwrap();
        setup_began(data, "s-c").unwrap();
        let before = std::fs::read(path(data)).unwrap();
        let b = placed("b", None, "s-b");
        *flaky.fail_set.lock() = Some("locked".into());
        save_host_and_secret(data, &secrets, b.clone(), Some(("tok", "pin"))).unwrap_err();
        assert_eq!(std::fs::read(path(data)).unwrap(), before);
        *flaky.fail_set.lock() = None;
        save_host_and_secret(data, &secrets, b.clone(), Some(("tok", "pin"))).unwrap();
        let mut a = placed("a", None, "s-a");
        a.set_place(Place::default());
        assert_eq!(load(data).unwrap(), vec![elsewhere, a, b]);
        assert!(!is_unfinished_setup(data, "s-b").unwrap());
        assert!(is_unfinished_setup(data, "s-c").unwrap());
    }

    #[test]
    fn an_old_servers_json_with_a_vault_volume_still_loads_and_never_writes_it_again() {
        use super::super::questions::{self, Behind};
        let dir = tempfile::tempdir().unwrap();
        let old = serde_json::json!({
            "hosts": [{
                "id": "host-1",
                "name": "Studio",
                "address": "127.0.0.1:8443",
                "hostId": "h1",
                "deviceId": "d1",
                "dataVolume": "writer-data",
                "vaultVolume": "writer-vault",
                "container": "writer-server",
                "setup": "s-1"
            }]
        });
        std::fs::write(path(dir.path()), serde_json::to_vec(&old).unwrap()).unwrap();
        let loaded = load(dir.path()).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].vault_volume(), Some("writer-vault"));
        assert!(loaded[0].volumes().contains(&"writer-vault"));
        let question = questions::remove(&loaded[0], &WaitingChats::default(), true, &Behind::Own);
        assert!(
            question
                .message
                .contains("the volumes writer-data and writer-vault")
                && question.message.contains("the notes in its vault"),
            "{}",
            question.message
        );

        // a phase-10 record carries both keys: the run shape stays the one source
        let mut both = old.clone();
        both["hosts"][0]["vaultVolume"] = "stale-volume".into();
        both["hosts"][0]["runShape"] = serde_json::json!({
            "vaultSource": "writer-vault",
            "bind": "127.0.0.1",
            "port": 8443,
            "image": "example.test/writer:1"
        });
        std::fs::write(path(dir.path()), serde_json::to_vec(&both).unwrap()).unwrap();
        let loaded = load(dir.path()).unwrap();
        assert_eq!(loaded[0].vault_volume(), Some("writer-vault"));
        assert!(loaded[0].volumes().contains(&"writer-vault"));
        assert!(!loaded[0].volumes().contains(&"stale-volume"));

        // saving writes only the new shape: the old key is gone
        upsert(dir.path(), loaded[0].clone()).unwrap();
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path(dir.path())).unwrap()).unwrap();
        assert!(raw["hosts"][0].get("vaultVolume").is_none());
        assert_eq!(raw["hosts"][0]["runShape"]["vaultSource"], "writer-vault");
    }

    #[test]
    fn servers_json_round_trips_private_and_never_holds_a_token() {
        let dir = tempfile::tempdir().unwrap();
        let rec = record("host-1");
        upsert(dir.path(), rec.clone()).unwrap();
        assert_eq!(load(dir.path()).unwrap(), vec![rec.clone()]);
        let raw = std::fs::read_to_string(path(dir.path())).unwrap();
        assert!(!raw.contains("token"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(path(dir.path()))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
        remove(dir.path(), "host-1").unwrap();
        assert!(load(dir.path()).unwrap().is_empty());
    }

    #[test]
    fn a_write_keeps_the_keys_it_does_not_know() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(path(dir.path()), r#"{"hosts":[],"later":{"a":1}}"#).unwrap();
        upsert(dir.path(), record("host-1")).unwrap();
        let raw = std::fs::read(path(dir.path())).unwrap();
        let raw: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(raw["later"]["a"], 1);
        assert!(raw["hosts"][0].get("runShape").is_none());
    }

    #[test]
    fn host_tokens_live_only_in_the_secret_store_as_host_id_map() {
        let secrets = PluginSecrets::new(Box::new(MemoryBackend::default()));
        store_host_secret(&secrets, "host-1", "tok-sentinel", "pin-1").unwrap();
        let got = host_secret(&secrets, "host-1").unwrap().unwrap();
        assert_eq!(got.token, "tok-sentinel");
        assert_eq!(got.pin, "pin-1");
        let raw = secrets.feature_get(HOST_TOKENS_KEY).unwrap().unwrap();
        assert!(raw.contains("host-1"));
        remove_host_secret(&secrets, "host-1").unwrap();
        assert!(secrets.feature_get(HOST_TOKENS_KEY).unwrap().is_none());
    }
    #[test]
    fn real_sized_host_tokens_fit_ten_hosts_and_malformed_is_an_error() {
        let secrets = PluginSecrets::new(Box::new(MemoryBackend::default()));
        for i in 0..10u32 {
            let host_id = format!("{i:032x}");
            store_host_secret(&secrets, &host_id, &"a".repeat(64), &"b".repeat(64))
                .unwrap_or_else(|e| panic!("host {i}: {e}"));
        }
        let err = store_host_secret(&secrets, &"f".repeat(32), &"a".repeat(64), &"b".repeat(64))
            .unwrap_err();
        assert!(err.contains("at most 10 host tokens"), "{err}");
        // a value beyond the per-secret byte cap is refused before touching the store
        let small = PluginSecrets::new(Box::new(MemoryBackend::default()));
        for i in 0..4u32 {
            store_host_secret(
                &small,
                &format!("{i:032x}"),
                &"a".repeat(256),
                &"b".repeat(128),
            )
            .unwrap();
        }
        let err = store_host_secret(&small, &"f".repeat(32), &"a".repeat(256), &"b".repeat(128))
            .unwrap_err();
        assert!(err.contains("2048"), "{err}");
        assert_eq!(load_secrets(&small).unwrap().len(), 4);
        // a malformed stored map is an explicit error, never read as empty and overwritten
        let broken = PluginSecrets::new(Box::new(MemoryBackend::default()));
        broken.feature_set(HOST_TOKENS_KEY, "{not json").unwrap();
        assert!(load_secrets(&broken).is_err());
        assert!(host_secret(&broken, "h1").is_err());
        assert_eq!(host_secret(&secrets, "missing").unwrap(), None);
        secrets
            .feature_set(
                HOST_TOKENS_KEY,
                "{\"empty\":{\"token\":\"\",\"pin\":\"pin\"}}",
            )
            .unwrap();
        assert_eq!(host_secret(&secrets, "empty").unwrap(), None);
        assert!(store_host_secret(&broken, "h1", "tok", "pin").is_err());
        assert_eq!(
            broken.feature_get(HOST_TOKENS_KEY).unwrap().as_deref(),
            Some("{not json")
        );
    }

    #[test]
    fn save_host_and_secret_rolls_back_the_record_when_the_secret_write_fails() {
        use crate::plugin_secrets::Flaky;
        let dir = tempfile::tempdir().unwrap();
        let flaky = Flaky::default();
        let secrets = PluginSecrets::new(Box::new(flaky.clone()));
        let old = record("host-1");
        save_host_and_secret(dir.path(), &secrets, old.clone(), Some(("tok1", "pin1"))).unwrap();
        *flaky.fail_set.lock() = Some("locked".into());
        let mut replacement = old.clone();
        replacement.name = "Renamed".into();
        let err = save_host_and_secret(dir.path(), &secrets, replacement, Some(("tok2", "pin2")))
            .unwrap_err();
        assert!(err.contains("keychain"), "{err}");
        *flaky.fail_set.lock() = None;
        assert_eq!(load(dir.path()).unwrap(), vec![old.clone()]);
        assert_eq!(host_secret(&secrets, "h1").unwrap().unwrap().token, "tok1");

        // a brand new host's record is removed again when its secret cannot be written
        let fresh_dir = tempfile::tempdir().unwrap();
        *flaky.fail_set.lock() = Some("locked".into());
        let err = save_host_and_secret(
            fresh_dir.path(),
            &secrets,
            record("host-2"),
            Some(("tok", "pin")),
        )
        .unwrap_err();
        assert!(err.contains("keychain"), "{err}");
        *flaky.fail_set.lock() = None;
        assert!(load(fresh_dir.path()).unwrap().is_empty());
    }

    #[test]
    fn pair_upsert_failure_leaves_no_orphan_secret() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = PluginSecrets::new(Box::new(MemoryBackend::default()));
        for i in 0..MAX_HOSTS {
            let mut r = record(&format!("host-{i}"));
            r.host_id = format!("h{i}");
            upsert(dir.path(), r).unwrap();
        }
        let mut extra = record("host-extra");
        extra.host_id = "h-extra".into();
        extra.name = "One more".into();
        let err =
            save_host_and_secret(dir.path(), &secrets, extra, Some(("tok", "pin"))).unwrap_err();
        assert!(err.contains("at most 10 hosts"), "{err}");
        assert!(secrets.feature_get(HOST_TOKENS_KEY).unwrap().is_none());
    }

    #[test]
    fn remove_host_and_secret_restores_the_record_when_the_secret_delete_fails() {
        use crate::plugin_secrets::Flaky;
        let dir = tempfile::tempdir().unwrap();
        let flaky = Flaky::default();
        let secrets = PluginSecrets::new(Box::new(flaky.clone()));
        let rec = record("host-1");
        save_host_and_secret(dir.path(), &secrets, rec.clone(), Some(("tok", "pin"))).unwrap();
        *flaky.fail.lock() = Some("locked".into());
        assert!(remove_host_and_secret(dir.path(), &secrets, "host-1").is_err());
        *flaky.fail.lock() = None;
        assert_eq!(load(dir.path()).unwrap(), vec![rec]);
        assert_eq!(host_secret(&secrets, "h1").unwrap().unwrap().token, "tok");
    }

    #[test]
    fn remove_host_and_secret_keeps_the_secret_when_the_record_save_fails() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = PluginSecrets::new(Box::new(MemoryBackend::default()));
        let rec = record("host-1");
        store_host_secret(&secrets, &rec.host_id, "tok", "pin").unwrap();
        // 12 records make the rewrite after removal exceed MAX_HOSTS (a data check, not a
        // directory permission: it fails identically as root), so the servers.json write fails
        // while the existing file still loads.
        let mut hosts = vec![rec];
        for i in 2..=12 {
            let mut other = record(&format!("host-{i}"));
            other.host_id = format!("h{i}");
            hosts.push(other);
        }
        let file = HostsFile {
            hosts,
            ..HostsFile::default()
        };
        std::fs::write(path(dir.path()), serde_json::to_vec(&file).unwrap()).unwrap();
        let result = remove_host_and_secret(dir.path(), &secrets, "host-1");
        assert!(
            result.is_err(),
            "a failed servers.json write must report an error"
        );
        let loaded = load(dir.path()).unwrap();
        assert_eq!(loaded.len(), 12);
        assert!(loaded.iter().any(|h| h.id == "host-1"), "record intact");
        assert_eq!(host_secret(&secrets, "h1").unwrap().unwrap().token, "tok");
    }

    #[test]
    fn host_secret_debug_redacts_token_and_pin_and_serialization_is_unchanged() {
        let secret = HostSecret {
            token: "tok-sentinel-Zq93".into(),
            pin: "pin-sentinel-Wk71".into(),
        };
        let debug = format!("{secret:?}");
        assert!(debug.contains("token") && debug.contains("pin"), "{debug}");
        assert!(!debug.contains("tok-sentinel-Zq93"), "{debug}");
        assert!(!debug.contains("pin-sentinel-Wk71"), "{debug}");
        let json = serde_json::to_value(&secret).unwrap();
        assert_eq!(json["token"], "tok-sentinel-Zq93");
        assert_eq!(json["pin"], "pin-sentinel-Wk71");
        let back: HostSecret = serde_json::from_value(json).unwrap();
        assert_eq!(back, secret);
    }

    #[test]
    fn changing_host_id_drops_the_old_secret_with_or_without_a_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = PluginSecrets::new(Box::new(MemoryBackend::default()));
        let mut first = record("host-1");
        first.host_id = "a".into();
        save_host_and_secret(dir.path(), &secrets, first, Some(("tok-a", "pin-a"))).unwrap();
        assert_eq!(host_secret(&secrets, "a").unwrap().unwrap().token, "tok-a");

        // re-add with a new host_id and no token: the old host_id's secret is removed
        let mut renamed = record("host-1");
        renamed.host_id = "b".into();
        let saved = save_host_and_secret(dir.path(), &secrets, renamed.clone(), None).unwrap();
        assert_eq!(saved.host_id, "b");
        assert_eq!(load(dir.path()).unwrap(), vec![renamed.clone()]);
        assert_eq!(host_secret(&secrets, "a").unwrap(), None);
        assert_eq!(host_secret(&secrets, "b").unwrap(), None);

        // re-add with another host_id and a new token: old removed, new stored
        let mut third = record("host-1");
        third.host_id = "c".into();
        save_host_and_secret(
            dir.path(),
            &secrets,
            third.clone(),
            Some(("tok-c", "pin-c")),
        )
        .unwrap();
        assert_eq!(host_secret(&secrets, "b").unwrap(), None);
        assert_eq!(host_secret(&secrets, "c").unwrap().unwrap().token, "tok-c");
        assert_eq!(load(dir.path()).unwrap(), vec![third]);
    }

    #[test]
    fn changing_host_id_with_a_failing_secret_write_rolls_back_and_keeps_the_old_secret() {
        use crate::plugin_secrets::Flaky;
        let dir = tempfile::tempdir().unwrap();
        let flaky = Flaky::default();
        let secrets = PluginSecrets::new(Box::new(flaky.clone()));
        let mut old = record("host-1");
        old.host_id = "a".into();
        save_host_and_secret(dir.path(), &secrets, old.clone(), Some(("tok-a", "pin-a"))).unwrap();
        *flaky.fail_set.lock() = Some("locked".into());
        let mut replacement = record("host-1");
        replacement.host_id = "b".into();
        let err = save_host_and_secret(dir.path(), &secrets, replacement, Some(("tok-b", "pin-b")))
            .unwrap_err();
        assert!(err.contains("keychain"), "{err}");
        *flaky.fail_set.lock() = None;
        assert_eq!(load(dir.path()).unwrap(), vec![old]);
        assert_eq!(host_secret(&secrets, "a").unwrap().unwrap().token, "tok-a");
        assert_eq!(host_secret(&secrets, "b").unwrap(), None);
    }

    #[test]
    fn failed_container_logs_round_trip_in_the_host_file_and_survive_host_saves() {
        let dir = tempfile::tempdir().unwrap();
        let logs = FailedContainerLogs {
            container: "writer-server".into(),
            context: Some("ssh://builder".into()),
            text: "boom".into(),
        };
        set_failed_logs(dir.path(), Some(logs.clone())).unwrap();
        assert_eq!(
            failed_logs(dir.path(), "writer-server", Some("ssh://builder")).unwrap(),
            Some("boom".into())
        );
        assert_eq!(
            failed_logs(dir.path(), "writer-server", None).unwrap(),
            None
        );
        assert_eq!(
            failed_logs(dir.path(), "other", Some("ssh://builder")).unwrap(),
            None
        );
        upsert(dir.path(), record("host-1")).unwrap();
        assert_eq!(
            failed_logs(dir.path(), "writer-server", Some("ssh://builder")).unwrap(),
            Some("boom".into())
        );
        set_failed_logs(dir.path(), None).unwrap();
        assert_eq!(
            failed_logs(dir.path(), "writer-server", Some("ssh://builder")).unwrap(),
            None
        );
    }
}
