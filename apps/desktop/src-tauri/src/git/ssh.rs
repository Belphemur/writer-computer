//! A headless host's own way over SSH (ADR 2026-12-30 "sync a server's vault over SSH with a deploy
//! key", with its note of 2026-12-31): the deploy key it makes or is given, the host keys the user
//! accepted, and the `ssh` that one `git` call runs with. A desktop has none of this: there SSH is the
//! user's own setup, untouched. Tauri-free.
//!
//! **Where the private half is.** A made key is in the host's secret store ([`Slot::secret`]), a mounted
//! one in this process's memory ([`mount`]). A new one is made in this process ([`make_key`]). None is
//! ever a file with a name, and no agent holds one: for one call it is in a piece of memory that only
//! the `git` of that call is given, as an open file ([`Handed`]), and `ssh` opens it through the
//! `/proc/<pid>/fd` of the shell `git` starts it with ([`command`]). It is gone with the last of them,
//! also when the call fails, is cut short, or this process is killed. The accepted host keys go the
//! same way, so nobody can add one.
//!
//! **Who can still reach it.** Not another user of the machine, and not an agent of the server, which
//! runs as the server's own user: the kernel lets no confined process look into the open files of one
//! outside, under bubblewrap (it does not see that process) and under every Landlock (it may not trace
//! it), which is all `agent_confinement.rs` has. (A socket, such as an `ssh-agent`'s, would be safe under
//! the first only: Landlock lets a process connect to a socket file it may not read, wherever that is.)
//! Where nothing confines the agents, one could read the key while a call runs, as it could read the
//! secret store. Off Linux there is no such memory, and the key is a file for the time of a call: that is
//! a server somebody tries out on a Mac.
//!
//! **What is kept beside the repository is public** ([`Known`], `ssh.json`): the public halves, the last
//! scan of the host's keys, the ones the user accepted, and whether the key was seen to read and write.
//!
//! **Checking the host is never off** ([`OPTIONS`]): `ssh` knows the accepted keys and no others.

use super::remote_url::RemoteUrl;
use super::transport::{shell_quote, Exec, Kind, TransportError, QUICK_TIMEOUT};
use super::{location, read_local, remove_local, write_local};
use crate::process_run::{answer_limit, RunError};
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use base64::Engine;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

/// Every program this file starts.
pub const PROGRAMS: [&str; 3] = ["ssh", "ssh-keygen", "ssh-keyscan"];

/// How `ssh` is started: only the one key, only the accepted host keys, no file of anybody's setup,
/// nothing asked, nothing forwarded.
pub const OPTIONS: &[&str] = &[
    "IdentitiesOnly=yes",
    "IdentityAgent=none",
    "CertificateFile=none",
    "AddKeysToAgent=no",
    "GlobalKnownHostsFile=/dev/null",
    "StrictHostKeyChecking=yes",
    "UpdateHostKeys=no",
    "VerifyHostKeyDNS=no",
    "CheckHostIP=no",
    "BatchMode=yes",
    "PreferredAuthentications=publickey",
    "PasswordAuthentication=no",
    "KbdInteractiveAuthentication=no",
    "ForwardAgent=no",
    "ForwardX11=no",
    "ClearAllForwardings=yes",
    "PermitLocalCommand=no",
    "ControlMaster=no",
    "ControlPath=none",
    "CanonicalizeHostname=no",
    "ConnectTimeout=15",
    "ServerAliveInterval=15",
    "ServerAliveCountMax=4",
    "LogLevel=ERROR",
];

const KEYGEN_LIMIT: Duration = Duration::from_secs(10);
const SCAN_LIMIT: Duration = Duration::from_secs(15);
const MAX_SCAN: usize = 64 * 1024;
const MAX_HOST_KEYS: usize = 8;
/// A private key, a large RSA one included.
pub const MAX_KEY: u64 = 64 * 1024;

const FILE: &str = "ssh.json";
pub const NO_SSH: &str = "This server has no SSH client. Update it.";
pub const NO_KEY_FILE: &str = "This server has no key file";
const NO_KEY: &str = "Make the deploy key first";
pub const HOST_CHANGED: &str = "The host key changed. Check again.";

/// Which key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Slot {
    /// The one the server made.
    Made,
    /// A new one that takes its place once it is seen to read and write.
    Next,
    /// The user's file, mounted.
    Mounted,
}

impl Slot {
    /// Where the host's secret store has it; a mounted key is in no store.
    pub fn secret(self) -> Option<&'static str> {
        match self {
            Slot::Made => Some("features.git.deploy-key"),
            Slot::Next => Some("features.git.deploy-key-next"),
            Slot::Mounted => None,
        }
    }
}

/// The fingerprint of the public key `line` (`ssh-ed25519 AAAA...`).
pub fn public_fingerprint(line: &str) -> String {
    let blob = line.split_whitespace().nth(1).unwrap_or("");
    fingerprint(&STANDARD.decode(blob).unwrap_or_default())
}

/// The public half of a key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Key {
    /// `ssh-ed25519 AAAA... writer-server`.
    pub public: String,
    /// The repository it was made for ([`RemoteUrl::repo_id`]): a deploy key opens one.
    pub repo: String,
    /// The forge greeted it as an account's key.
    #[serde(default)]
    pub opens_account: bool,
}

impl Key {
    pub fn fingerprint(&self) -> String {
        public_fingerprint(&self.public)
    }
}

/// One key a host showed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostKey {
    /// As in `known_hosts`: `ssh-ed25519`.
    pub kind: String,
    /// The key in base64.
    pub blob: String,
}

impl HostKey {
    pub fn fingerprint(&self) -> String {
        fingerprint(&STANDARD.decode(&self.blob).unwrap_or_default())
    }

    /// The name people know: `ED25519`.
    pub fn algorithm(&self) -> &str {
        match self.kind.as_str() {
            "ssh-ed25519" => "ED25519",
            "ssh-rsa" => "RSA",
            k if k.starts_with("ecdsa-sha2-") => "ECDSA",
            k => k,
        }
    }
}

/// The keys of one host at one port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostKeys {
    pub host: String,
    pub port: u16,
    pub keys: Vec<HostKey>,
}

impl HostKeys {
    pub fn of(&self, url: &RemoteUrl) -> bool {
        self.host == url.host() && self.port == url.ssh_port()
    }

    /// The lines of a `known_hosts`, as `ssh` looks a host up in it.
    fn lines(&self) -> String {
        let name = match self.port {
            22 => self.host.clone(),
            port => format!("[{}]:{port}", self.host),
        };
        self.keys
            .iter()
            .map(|k| format!("{name} {} {}\n", k.kind, k.blob))
            .collect()
    }
}

/// `SHA256:` and what `ssh-keygen -l` prints after it.
pub fn fingerprint(blob: &[u8]) -> String {
    format!("SHA256:{}", STANDARD_NO_PAD.encode(Sha256::digest(blob)))
}

/// Everything about a vault's SSH that is no secret. A file that is there and does not read is an
/// error, never "nothing".
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Known {
    /// The SSH address the keys and the scan are for. (It has a user and never a password.)
    pub url: Option<String>,
    pub keys: BTreeMap<Slot, Key>,
    pub scanned: Option<HostKeys>,
    pub accepted: Option<HostKeys>,
    /// The key the remote is reached with: `Made` or `Mounted`. (`Next` while the store is being told
    /// that it took over, so that the public and the private half in use are always of one pair.)
    pub in_use: Option<Slot>,
    /// It was seen to read and to write.
    pub verified: bool,
}

impl Known {
    pub fn read(root: &Path) -> Result<Known, TransportError> {
        let read = read_local(root, FILE).map_err(|e| {
            let line = "The server's SSH setup cannot be read";
            TransportError::new(Kind::Other, line, e.to_string())
        })?;
        Ok(read.unwrap_or_default())
    }

    /// Changes what is there. The caller has begun the vault's sync, so nobody else does.
    pub fn update(root: &Path, change: impl FnOnce(&mut Known)) -> Result<Known, TransportError> {
        let mut known = Known::read(root)?;
        change(&mut known);
        let text = serde_json::to_string_pretty(&known).map_err(std::io::Error::other);
        text.and_then(|text| write_local(root, FILE, &text))
            .map_err(|e| {
                let line = "Could not save the SSH setup";
                TransportError::new(Kind::Other, line, e.to_string())
            })?;
        Ok(known)
    }

    /// Forgets all of it; the keys in the store are the caller's.
    pub fn remove(root: &Path) -> std::io::Result<()> {
        remove_local(root, FILE)
    }

    /// `url`'s host has keys the user accepted, and the last scan showed no other.
    pub fn host_accepted(&self, url: &RemoteUrl) -> bool {
        let Some(accepted) = self.accepted.as_ref().filter(|a| a.of(url)) else {
            return false;
        };
        // (one kind of key can miss from a scan)
        let scanned = self.scanned.as_ref().filter(|s| s.of(url));
        scanned.is_none_or(|s| s.keys.iter().all(|k| accepted.keys.contains(k)))
    }

    /// Takes the keys of the last scan as `url`'s host's. `fingerprints` are the ones the user was
    /// shown: they must be all of the scan's and no other, so nothing is accepted that nobody saw.
    pub fn accept(
        &mut self,
        url: &RemoteUrl,
        fingerprints: &[String],
    ) -> Result<(), TransportError> {
        let scanned = self
            .scanned
            .as_ref()
            .filter(|s| s.of(url))
            .filter(|s| {
                let theirs: std::collections::BTreeSet<_> =
                    s.keys.iter().map(HostKey::fingerprint).collect();
                theirs == fingerprints.iter().cloned().collect()
            })
            .ok_or_else(|| TransportError::new(Kind::HostKey, HOST_CHANGED, String::new()))?;
        self.accepted = Some(scanned.clone());
        Ok(())
    }

    /// The key a setup of `url` with the server's own key checks: one that waits, or the one there is.
    pub fn deploy_key_for(&self, url: &RemoteUrl) -> Result<Slot, TransportError> {
        let repo = url.repo_id();
        [Slot::Next, Slot::Made]
            .into_iter()
            .find(|slot| self.keys.get(slot).is_some_and(|k| k.repo == repo))
            .ok_or_else(|| TransportError::line(NO_KEY))
    }
}

/// The file of [`Known`] in the private folder, which outlives the repository there
/// ([`location::Location::remove_private`]): a clone that failed must not cost the user the key they
/// just added.
pub(super) fn is_file(name: &std::ffi::OsStr) -> bool {
    name == FILE
}

// ---- a mounted key ------------------------------------------------------------------------------

/// What `writer serve` was given for a key file. No `Debug`: it holds the key.
#[derive(Clone)]
pub enum Mounted {
    Key(String),
    /// Empty, too large, or no text.
    Unreadable,
}

static MOUNTED: RwLock<BTreeMap<PathBuf, Mounted>> = RwLock::new(BTreeMap::new());

/// The vault at `root` has the mounted key `key`: said once, as the host starts.
pub fn mount(root: &Path, key: Mounted) {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    MOUNTED.write().insert(root, key);
}

pub fn mounted(root: &Path) -> Option<Mounted> {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    MOUNTED.read().get(&root).cloned()
}

/// What is in a key file, as it was read from its descriptor.
pub fn read_mounted(from: impl std::io::Read) -> Mounted {
    use std::io::Read;
    let mut bytes = Vec::new();
    let read = from.take(MAX_KEY + 1).read_to_end(&mut bytes);
    match String::from_utf8(bytes) {
        Ok(text) if read.is_ok() && !text.trim().is_empty() && text.len() as u64 <= MAX_KEY => {
            Mounted::Key(text)
        }
        _ => Mounted::Unreadable,
    }
}

/// Does the private key `text` need a passphrase? OpenSSH's own format names the cipher in its clear
/// part; the older ones say so in their header.
fn locked(text: &str) -> bool {
    let Some(body) = text
        .split_once("-----BEGIN OPENSSH PRIVATE KEY-----")
        .and_then(|(_, rest)| rest.split_once("-----END"))
        .map(|(body, _)| body)
    else {
        return text.contains("ENCRYPTED");
    };
    let body: String = body.chars().filter(|c| !c.is_whitespace()).collect();
    let bytes = STANDARD.decode(body).unwrap_or_default();
    let cipher = bytes
        .strip_prefix(b"openssh-key-v1\0")
        .and_then(|rest| wire_string(rest));
    cipher.is_some_and(|c| c != b"none")
}

/// The first field of a value in SSH's own format: its length, then its bytes.
fn wire_string(bytes: &[u8]) -> Option<&[u8]> {
    let (len, rest) = bytes.split_first_chunk::<4>()?;
    rest.get(..u32::from_be_bytes(*len) as usize)
}

// ---- one call -----------------------------------------------------------------------------------

fn no_ssh(e: RunError) -> TransportError {
    match e {
        RunError::Absent => TransportError::new(Kind::NoSsh, NO_SSH, String::new()),
        other => super::transport::run_error(other),
    }
}

/// Is every program there is need of on this host?
pub fn ready(exec: &Exec, root: &Path) -> bool {
    PROGRAMS
        .iter()
        .all(|p| exec.host_program(root, p).is_some())
}

fn local(e: std::io::Error) -> TransportError {
    TransportError::new(Kind::Other, "Git failed", e.kind().to_string())
}

fn bad_key() -> TransportError {
    TransportError::new(Kind::KeyFile, "The key could not be read", String::new())
}

/// A private key with its last line end: without it, it is none to OpenSSH.
fn ended(key: &str) -> String {
    format!("{}\n", key.trim_end())
}

/// A text that only the programs of one call can read: the one place that says where a private key is
/// while an OpenSSH program needs it.
struct Handed {
    /// Its name in the shell that starts the program.
    name: String,
    at: Place,
}

enum Place {
    /// In memory, with no name of its own: an open file of this process, which no child has but the
    /// one it is given to.
    Memory(Arc<std::fs::File>),
    /// In a folder that goes with this.
    Folder { _dir: Closed },
}

impl Handed {
    fn new(text: &str) -> Result<Handed, TransportError> {
        if let Some(file) = in_memory(text).map_err(local)? {
            #[cfg(unix)]
            return Ok(Handed {
                name: format!("/proc/$$/fd/{}", std::os::fd::AsRawFd::as_raw_fd(&file)),
                at: Place::Memory(Arc::new(file)),
            });
        }
        static TOLD: std::sync::Once = std::sync::Once::new();
        TOLD.call_once(|| {
            log::warn!(target: "git", "git: this system cannot hand a key over in memory: it is a file while it is used");
        });
        Handed::in_folder(&std::env::temp_dir(), text)
    }

    fn in_folder(within: &Path, text: &str) -> Result<Handed, TransportError> {
        let dir = Closed(super::vouch::private_dir(within).map_err(local)?);
        let name = "text";
        crate::plugins::write_atomic_private(&dir.0, name, text.as_bytes(), 0o600)
            .map_err(|e| local(std::io::Error::other(e)))?;
        // `ssh` splits a value at a space, and reads `%` and `~` in it, whatever the shell was told
        let plain = |c: char| c.is_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '+' | ',');
        match dir.0.join(name).to_str().filter(|s| s.chars().all(plain)) {
            Some(name) => Ok(Handed {
                name: name.to_string(),
                at: Place::Folder { _dir: dir },
            }),
            None => Err(TransportError::line(
                "SSH cannot use the server's temporary folder: its name has a special character",
            )),
        }
    }

    /// `cmd`, and what it starts, can read it.
    fn give(&self, cmd: &mut Command) {
        #[cfg(unix)]
        if let Place::Memory(file) = &self.at {
            use std::os::unix::process::CommandExt;
            let file = file.clone();
            // SAFETY: one `fcntl(2)` between fork and exec, on a descriptor the closure keeps open. It
            // changes the child's own table only.
            unsafe {
                cmd.pre_exec(move || {
                    let fd = std::os::fd::AsRawFd::as_raw_fd(&*file);
                    match libc::fcntl(fd, libc::F_SETFD, 0) {
                        -1 => Err(std::io::Error::last_os_error()),
                        _ => Ok(()),
                    }
                });
            }
        }
    }
}

/// `text` in memory that is on no disk and in no folder; `None` where the system has no such thing.
fn in_memory(text: &str) -> std::io::Result<Option<std::fs::File>> {
    #[cfg(target_os = "linux")]
    {
        use std::io::Write;
        use std::os::fd::FromRawFd;
        // SAFETY: a NUL-terminated name, which is only shown.
        let fd = unsafe { libc::memfd_create(c"writer-git".as_ptr(), libc::MFD_CLOEXEC) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: just opened, and nobody else's.
        let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
        // `ssh` takes no key that others may read
        let owner = std::os::unix::fs::PermissionsExt::from_mode(0o600);
        file.set_permissions(owner)?;
        file.write_all(text.as_bytes())?;
        Ok(Some(file))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = text;
        Ok(None)
    }
}

/// A folder of one call, closed to every other user, with a name nobody can guess; gone when this is.
struct Closed(PathBuf);

impl Drop for Closed {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_dir_all(&self.0) {
            log::warn!(target: "git", "git: a folder of a call was not removed: {}", e.kind());
        }
    }
}

/// What one `ssh` is started with: the key, and the accepted host keys.
pub struct Session {
    key: Handed,
    hosts: Handed,
    command: String,
}

impl Session {
    /// For one call to `url` with the private key `key`.
    pub fn open(
        exec: &Exec,
        root: &Path,
        url: &RemoteUrl,
        key: &str,
    ) -> Result<Session, TransportError> {
        let known = Known::read(root)?;
        let accepted = known
            .accepted
            .as_ref()
            .filter(|a| a.of(url))
            .ok_or_else(|| {
                let line = "The host key was not accepted yet";
                TransportError::new(Kind::HostKey, line, String::new())
            })?;
        let ssh = exec
            .host_program(root, "ssh")
            .ok_or_else(|| no_ssh(RunError::Absent))?;
        let key = Handed::new(&ended(key))?;
        let hosts = Handed::new(&accepted.lines())?;
        let command = command(&ssh, &key.name, &hosts.name);
        Ok(Session {
            key,
            hosts,
            command,
        })
    }

    /// Has `cmd`, a `git`, use it: this command and no other.
    pub fn apply(&self, cmd: &mut Command) {
        cmd.env("GIT_ALLOW_PROTOCOL", "ssh")
            .env("GIT_SSH_VARIANT", "ssh")
            .env("GIT_SSH_COMMAND", &self.command);
        self.give(cmd);
    }

    fn give(&self, cmd: &mut Command) {
        self.key.give(cmd);
        self.hosts.give(cmd);
    }

    /// How the forge greets the key, for one that greets: `Hi ada!` for an account's,
    /// `Hi ada/notes!` for a repository's.
    pub fn greeting(&self, exec: &Exec, root: &Path, url: &RemoteUrl) -> Option<String> {
        let port = url.ssh_port().to_string();
        let to = format!("git@{}", url.host());
        // as `git` starts it
        let script = format!("{} \"$@\"", self.command);
        let mut cmd = exec.host_tool(root, "sh", &["-c", &script, "ssh", "-T", "-p", &port, &to]);
        self.give(&mut cmd);
        let out = exec.run_named("ssh", cmd, QUICK_TIMEOUT, None).ok()?;
        let said = format!("{}\n{}", out.stdout, out.stderr);
        let (_, rest) = said.split_once("Hi ")?;
        Some(rest.split_once('!')?.0.to_string())
    }
}

/// `GIT_SSH_COMMAND`: git gives it to a shell, with the arguments after it. `key` and `known_hosts` are
/// names that shell reads ([`Handed::name`]), so they are not quoted. It is a function that goes on after
/// `ssh`, since a shell with nothing left to do *becomes* `ssh`, which closes every file it was given
/// before it opens one.
fn command(ssh: &Path, key: &str, known_hosts: &str) -> String {
    let ssh = shell_quote(&ssh.to_string_lossy());
    let options: String = OPTIONS
        .iter()
        .map(|o| format!(" -o {}", shell_quote(o)))
        .collect();
    format!(
        "writer_ssh() {{ {ssh} -F /dev/null -i {key} -o UserKnownHostsFile={known_hosts}{options} \"$@\"; return $?; }}; writer_ssh"
    )
}

// ---- making and reading keys --------------------------------------------------------------------

/// What a PKCS#8 file says before the 32 bytes of an Ed25519 key (RFC 8410): the algorithm, and an
/// octet string in an octet string.
const ED25519_SEED: &[u8] = b"\x30\x05\x06\x03\x2b\x65\x70\x04\x22\x04\x20";
const ED25519: &[u8] = b"ssh-ed25519";

/// A new key: its private half, for the store, and its public one. It is made here, and not by
/// `ssh-keygen`, which only writes one to a file.
pub fn make_key() -> Result<(String, String), TransportError> {
    let failed = || TransportError::line("The server could not make a key");
    let pair = rcgen::KeyPair::generate_for(&rcgen::PKCS_ED25519).map_err(|_| failed())?;
    let der = pair.serialized_der();
    let seed = der
        .windows(ED25519_SEED.len())
        .position(|w| w == ED25519_SEED)
        .and_then(|at| der[at + ED25519_SEED.len()..].first_chunk::<32>())
        .ok_or_else(failed)?;
    let public: &[u8; 32] = pair.public_key_raw().try_into().map_err(|_| failed())?;
    let check = uuid::Uuid::new_v4().into_bytes();
    Ok(openssh_key(seed, public, "writer-server", &check[..4]))
}

/// The two halves of an Ed25519 key as OpenSSH writes them (its `PROTOCOL.key`), with no passphrase.
/// `check`: four bytes of no meaning, there twice.
fn openssh_key(
    seed: &[u8; 32],
    public: &[u8; 32],
    comment: &str,
    check: &[u8],
) -> (String, String) {
    let blob = wire(&[ED25519, public]);
    let pair = [&seed[..], public].concat();
    let fields = wire(&[ED25519, public, &pair, comment.as_bytes()]);
    let mut secret = [check, check, &fields].concat();
    secret.extend((1..).take(secret.len().next_multiple_of(8) - secret.len()));
    let body = [
        b"openssh-key-v1\0".as_slice(),
        &wire(&[b"none", b"none", b""]),
        &1u32.to_be_bytes(),
        &wire(&[&blob, &secret]),
    ]
    .concat();
    let text = STANDARD.encode(body);
    let mut private = String::from("-----BEGIN OPENSSH PRIVATE KEY-----\n");
    for line in text.as_bytes().chunks(70) {
        private.extend(line.iter().map(|b| char::from(*b)));
        private.push('\n');
    }
    private.push_str("-----END OPENSSH PRIVATE KEY-----\n");
    let public = format!("ssh-ed25519 {} {comment}", STANDARD.encode(blob));
    (private, public)
}

/// Values in SSH's own format, each its length and its bytes ([`wire_string`] reads one).
fn wire(fields: &[&[u8]]) -> Vec<u8> {
    let one = |f: &&[u8]| [&(f.len() as u32).to_be_bytes(), *f].concat();
    fields.iter().flat_map(one).collect()
}

/// The one line of a public key, when `text` is one.
fn public_line(text: &str) -> Option<String> {
    let line = text.lines().next()?.trim();
    let mut words = line.split_whitespace();
    let (kind, blob) = (words.next()?, words.next()?);
    real_key(kind, blob).then(|| line.to_string())
}

/// Is `blob` a key of this kind? It names its own kind first.
fn real_key(kind: &str, blob: &str) -> bool {
    let bytes = STANDARD.decode(blob).unwrap_or_default();
    wire_string(&bytes) == Some(kind.as_bytes())
}

/// The public half of the mounted key of the vault at `root`, as `ssh-keygen` reads it.
pub fn inspect_mounted(exec: &Exec, root: &Path) -> Result<String, TransportError> {
    let key = match mounted(root) {
        Some(Mounted::Key(key)) => key,
        Some(Mounted::Unreadable) => {
            let line = "The key file could not be read";
            return Err(TransportError::new(Kind::KeyFile, line, String::new()));
        }
        None => return Err(TransportError::line(NO_KEY_FILE)),
    };
    if locked(&key) {
        let line = "This key has a passphrase. A server cannot type it: use one without.";
        return Err(TransportError::new(Kind::Passphrase, line, String::new()));
    }
    let keygen = exec
        .host_program(root, "ssh-keygen")
        .ok_or_else(|| no_ssh(RunError::Absent))?;
    let handed = Handed::new(&ended(&key))?;
    // (`-P`: it asks for nothing; and the shell goes on after it, as in [`command`])
    let keygen = shell_quote(&keygen.to_string_lossy());
    let script = format!("{keygen} -y -P '' -f {}; exit $?", handed.name);
    let mut cmd = exec.host_tool(root, "sh", &["-c", &script]);
    handed.give(&mut cmd);
    let out = exec
        .run_named("ssh-keygen", cmd, answer_limit(KEYGEN_LIMIT), None)
        .map_err(no_ssh)?;
    // (what it says of a bad one names no part of the key, and is of no use to anybody)
    public_line(&out.stdout)
        .filter(|_| out.ok())
        .ok_or_else(bad_key)
}

/// The keys `url`'s host shows, asked by `ssh-keyscan`. Its answer is data from anybody.
pub fn scan(exec: &Exec, root: &Path, url: &RemoteUrl) -> Result<HostKeys, TransportError> {
    let (host, port) = (url.host(), url.ssh_port());
    let asked = port.to_string();
    let cmd = exec.host_tool(root, "ssh-keyscan", &["-T", "5", "-p", &asked, host]);
    let out = match exec.run_named("ssh-keyscan", cmd, answer_limit(SCAN_LIMIT), None) {
        // it prints what it got before the time was over, or nothing
        Err(RunError::Timeout) => None,
        out => Some(out.map_err(no_ssh)?),
    };
    let keys = host_keys(out.as_ref().map_or("", |o| &o.stdout));
    if keys.is_empty() {
        let line = format!("{host} did not answer on port {port}");
        return Err(TransportError::new(Kind::Offline, &line, String::new()));
    }
    Ok(HostKeys {
        host: host.to_string(),
        port,
        keys,
    })
}

fn host_keys(said: &str) -> Vec<HostKey> {
    if said.len() > MAX_SCAN {
        return Vec::new();
    }
    let mut keys: Vec<HostKey> = Vec::new();
    for line in said.lines().filter(|l| !l.starts_with('#')) {
        let words: Vec<&str> = line.split_whitespace().collect();
        let [_, kind, blob] = words[..] else { continue };
        let key = HostKey {
            kind: kind.into(),
            blob: blob.into(),
        };
        if real_key(kind, blob) && !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys.truncate(MAX_HOST_KEYS);

    keys.sort_by_key(|k| (k.algorithm() != "ED25519", k.kind.clone()));
    keys
}

/// Is there an SSH setup of the vault at `root` that waits for the user, with no repository yet?
pub fn waiting(root: &Path) -> bool {
    location::served(root) && Known::read(root).is_ok_and(|k| !k.keys.is_empty())
}

#[cfg(test)]
#[path = "ssh_tests.rs"]
mod tests;
