//! A headless host's own way over SSH (ADR 2026-12-30 "sync a server's vault over SSH with a deploy
//! key", with its note of 2026-12-31): the deploy key it makes or is given, the host keys the user
//! accepted, and the `ssh` that one `git` call runs with. A desktop has none of this: there SSH is the
//! user's own setup, untouched. Tauri-free.
//!
//! **Where the private half is.** A made key is in the host's secret store ([`Slot::secret`]), a mounted
//! one in this process's memory ([`mount`]). For one call it is given to an `ssh-agent` of that call on
//! standard input ([`Agent`]), which `ssh` is told of by name (`IdentityAgent`) and nothing else is; the
//! agent ends with the call, also when that fails, is cut short, or the feature stops, and forgets the
//! key by itself should this process be killed. Making a key needs a file for an instant ([`make_key`]):
//! `ssh-keygen` writes it with mode 0600 into a closed folder of `/dev/shm`, which is in memory and on no
//! disk, and a Linux host without one makes no key ([`key_folder`]).
//!
//! **Who can still reach it.** Other users of the machine cannot. A process of the *same* user can, while
//! a call runs: it may read that file, or ask the agent at its socket to sign. The agents of a server run
//! as its own user, on the image too, and what their confinement protects (`agent_confinement.rs`) is
//! neither the temp folder, where the socket is, nor `/dev/shm`: nothing keeps them from it yet. What
//! limits the harm is that the key opens one repository.
//!
//! **What is kept beside the repository is public** ([`Known`], `ssh.json`): the public halves, the last
//! scan of the host's keys, the ones the user accepted, and whether the key was seen to read and write.
//! `known_hosts` and the public half are written for each call from it, into the folder of the agent's
//! socket.
//!
//! **Checking the host is never off** ([`OPTIONS`]): `ssh` knows the accepted keys and no others.

use super::remote_url::RemoteUrl;
use super::transport::{shell_quote, Exec, Kind, TransportError, QUICK_TIMEOUT};
use super::{location, read_local, remove_local, write_local};
use crate::features::scope::ScopedChild;
use crate::process_run::{answer_limit, Output, RunError};
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use base64::Engine;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// Every program this file starts.
pub const PROGRAMS: [&str; 5] = ["ssh", "ssh-agent", "ssh-add", "ssh-keygen", "ssh-keyscan"];

/// How `ssh` is started: only the one key, only the accepted host keys, no file of anybody's setup,
/// nothing asked, nothing forwarded.
pub const OPTIONS: &[&str] = &[
    "IdentitiesOnly=yes",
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
/// How long the agent has to open its socket and take the key.
const AGENT_LIMIT: Duration = Duration::from_secs(5);
/// How much longer than its call an agent may keep the key, when nobody is left to end it.
const AGENT_SPARE: Duration = Duration::from_secs(30);
const MAX_SCAN: usize = 64 * 1024;
const MAX_HOST_KEYS: usize = 8;
/// A private key, a large RSA one included.
pub const MAX_KEY: u64 = 64 * 1024;

const FILE: &str = "ssh.json";
pub const NO_SSH: &str = "This server has no SSH client. Update it.";
pub const NO_KEY_FILE: &str = "This server has no key file";
const NO_KEY: &str = "Make the deploy key first";
const NO_MEMORY_DIR: &str = "The server cannot make a key: /dev/shm is not in memory";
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

/// A folder of one call, closed to every other user, with a short name nobody can guess; gone when
/// this is.
struct Closed(PathBuf);

impl Closed {
    fn new(within: &Path) -> std::io::Result<Closed> {
        super::vouch::private_dir(within).map(Closed)
    }

    fn write(&self, name: &str, text: &str) -> std::io::Result<PathBuf> {
        crate::plugins::write_atomic_private(&self.0, name, text.as_bytes(), 0o600)
            .map_err(std::io::Error::other)?;
        Ok(self.0.join(name))
    }
}

impl Drop for Closed {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_dir_all(&self.0) {
            log::warn!(target: "git", "git: a folder of a call was not removed: {}", e.kind());
        }
    }
}

fn local(e: std::io::Error) -> TransportError {
    TransportError::new(Kind::Other, "Git failed", e.kind().to_string())
}

/// An `ssh-agent` that holds one key for one call. Dropping it ends it.
struct Agent {
    /// (killed before its folder goes: the fields drop in this order)
    _child: ScopedChild,
    socket: PathBuf,
    dir: Closed,
}

impl Agent {
    /// Starts one and gives it `key`, for at most `life`.
    fn start(exec: &Exec, root: &Path, key: &str, life: Duration) -> Result<Agent, TransportError> {
        let dir = Closed::new(&std::env::temp_dir()).map_err(local)?;
        let socket = dir.0.join("a.sock");
        let limit = exec.budget(answer_limit(AGENT_LIMIT)).map_err(no_ssh)?;
        // in the foreground: a child of the feature's scope like any other, ended with it
        let mut cmd = exec.host_tool(root, "ssh-agent", &["-D", "-a"]);
        cmd.arg(&socket)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let child = exec
            .spawner()
            .process(&mut cmd)
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => no_ssh(RunError::Absent),
                _ if exec.spawner().token().is_cancelled() => no_ssh(RunError::Cancelled),
                _ => local(e),
            })?;
        let mut agent = Agent {
            _child: child,
            socket,
            dir,
        };
        agent.wait(exec, limit)?;
        let text = match key.ends_with('\n') {
            true => key.to_string(),
            false => format!("{key}\n"),
        };
        let life = (life + AGENT_SPARE).as_secs().to_string();
        let out = agent.add(exec, root, &["-q", "-t", &life, "-"], Some(text))?;
        match out.ok() {
            true => Ok(agent),
            // what it says names no part of the key, and is of no use to anybody
            false => Err(bad_key()),
        }
    }

    /// Until it answers.
    fn wait(&mut self, exec: &Exec, limit: Duration) -> Result<(), TransportError> {
        let until = Instant::now() + limit;
        loop {
            #[cfg(unix)]
            if std::os::unix::net::UnixStream::connect(&self.socket).is_ok() {
                return Ok(());
            }
            if exec.spawner().token().is_cancelled() {
                return Err(no_ssh(RunError::Cancelled));
            }
            let over = Instant::now() >= until || !matches!(self._child.try_wait(), Ok(None));
            if over {
                let line = "The server could not use its deploy key";
                return Err(TransportError::new(Kind::Other, line, String::new()));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// `ssh-add <args>` of this agent. Nobody is there for a question it may have.
    fn add(
        &self,
        exec: &Exec,
        root: &Path,
        args: &[&str],
        stdin: Option<String>,
    ) -> Result<Output, TransportError> {
        let mut cmd = exec.host_tool(root, "ssh-add", args);
        cmd.env("SSH_AUTH_SOCK", &self.socket)
            .env("SSH_ASKPASS", "/nonexistent")
            .env("SSH_ASKPASS_REQUIRE", "force");
        let limit = answer_limit(AGENT_LIMIT);
        exec.run_named("ssh-add", cmd, limit, stdin.map(String::into_bytes))
            .map_err(no_ssh)
    }
}

fn bad_key() -> TransportError {
    TransportError::new(Kind::KeyFile, "The key could not be read", String::new())
}

/// What one `ssh` is started with: the agent with the key, and the accepted host keys.
pub struct Session {
    agent: Agent,
    command: String,
}

impl Session {
    /// For one call of at most `life` to `url`, with the key in `slot`, whose private half is `key`.
    pub fn open(
        exec: &Exec,
        root: &Path,
        url: &RemoteUrl,
        slot: Slot,
        key: &str,
        life: Duration,
    ) -> Result<Session, TransportError> {
        let known = Known::read(root)?;
        let hosts = known
            .accepted
            .as_ref()
            .filter(|a| a.of(url))
            .ok_or_else(|| {
                let line = "The host key was not accepted yet";
                TransportError::new(Kind::HostKey, line, String::new())
            })?;
        let public = known
            .keys
            .get(&slot)
            .ok_or_else(|| TransportError::line(NO_KEY))?;
        let ssh = exec
            .host_program(root, "ssh")
            .ok_or_else(|| no_ssh(RunError::Absent))?;
        let agent = Agent::start(exec, root, key, life)?;
        let write = |name, text: &str| agent.dir.write(name, text).map_err(local);
        let public = write("key.pub", &format!("{}\n", public.public))?;
        let hosts = write("known_hosts", &hosts.lines())?;
        let command = command(&ssh, &public, &hosts, &agent.socket)?;
        Ok(Session { agent, command })
    }

    /// Has `cmd`, a `git`, use it: this command and no other.
    pub fn apply(&self, cmd: &mut Command) {
        cmd.env("GIT_ALLOW_PROTOCOL", "ssh")
            .env("GIT_SSH_VARIANT", "ssh")
            .env("GIT_SSH_COMMAND", &self.command);
    }

    /// How the forge greets the key, for one that greets: `Hi ada!` for an account's,
    /// `Hi ada/notes!` for a repository's.
    pub fn greeting(&self, exec: &Exec, root: &Path, url: &RemoteUrl) -> Option<String> {
        let dir = &self.agent.dir.0;
        let at = [
            dir.join("key.pub"),
            dir.join("known_hosts"),
            self.agent.socket.clone(),
        ];
        let port = url.ssh_port().to_string();
        let args = arguments(&at[0], &at[1], &at[2]);
        let mut args: Vec<&str> = args.iter().map(String::as_str).collect();
        let to = format!("git@{}", url.host());
        args.extend(["-T", "-p", &port, &to]);
        let cmd = exec.host_tool(root, "ssh", &args);
        let out = exec.run_named("ssh", cmd, QUICK_TIMEOUT, None).ok()?;
        let said = format!("{}\n{}", out.stdout, out.stderr);
        let (_, rest) = said.split_once("Hi ")?;
        Some(rest.split_once('!')?.0.to_string())
    }
}

fn arguments(public: &Path, known_hosts: &Path, socket: &Path) -> Vec<String> {
    let text = |p: &Path| p.to_string_lossy().into_owned();
    let own = [
        format!("IdentityAgent={}", text(socket)),
        format!("UserKnownHostsFile={}", text(known_hosts)),
    ];
    let mut args = vec!["-F".into(), "/dev/null".into(), "-i".into(), text(public)];
    let all = own.into_iter().chain(OPTIONS.iter().map(|o| o.to_string()));
    args.extend(all.flat_map(|o| ["-o".into(), o]));
    args
}

/// `GIT_SSH_COMMAND`: git gives it to a shell.
fn command(
    ssh: &Path,
    public: &Path,
    known_hosts: &Path,
    socket: &Path,
) -> Result<String, TransportError> {
    // `ssh` splits a value at a space, and reads `%` and `~` in it, whatever the shell was told
    let plain = |p: &&Path| {
        p.to_str().is_some_and(|s| {
            s.chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '+' | ','))
        })
    };
    if ![public, known_hosts, socket].iter().all(plain) {
        let line = "SSH cannot use the server's temporary folder: its name has a special character";
        return Err(TransportError::line(line));
    }
    let args = arguments(public, known_hosts, socket);
    let quoted: Vec<String> = std::iter::once(ssh.to_string_lossy().as_ref())
        .chain(args.iter().map(String::as_str))
        .map(shell_quote)
        .collect();
    Ok(quoted.join(" "))
}

// ---- making and reading keys --------------------------------------------------------------------

/// The folder that is in memory only, `None` where the system has none.
fn memory_dir() -> Option<&'static Path> {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: a NUL-terminated path, and a struct the call fills when it answers 0.
        let in_memory = unsafe {
            let mut stat: libc::statfs = std::mem::zeroed();
            libc::statfs(c"/dev/shm".as_ptr(), &mut stat) == 0 && stat.f_type == libc::TMPFS_MAGIC
        };
        in_memory.then_some(Path::new("/dev/shm"))
    }
    #[cfg(not(target_os = "linux"))]
    None
}

/// Where a key is a file for an instant: in `memory`, where what is written and removed is on no disk.
/// `needed`: without it there is no key at all. That is a server, which runs on Linux; a host on a Mac
/// is somebody trying it out, and has no such folder.
fn key_folder(memory: Option<&Path>, needed: bool) -> Result<PathBuf, TransportError> {
    match memory {
        Some(dir) => Ok(dir.to_path_buf()),
        None if needed => Err(TransportError::line(NO_MEMORY_DIR)),
        None => {
            log::warn!(target: "git", "git: this system has no folder in memory: a new key is on the disk while it is made");
            Ok(std::env::temp_dir())
        }
    }
}

/// A new key: its private half, for the store, and its public one.
pub fn make_key(exec: &Exec, root: &Path) -> Result<(String, String), TransportError> {
    let within = key_folder(memory_dir(), cfg!(target_os = "linux"))?;
    let dir = Closed::new(&within).map_err(local)?;
    let file = dir.0.join("key");
    let mut cmd = exec.host_tool(
        root,
        "ssh-keygen",
        &["-q", "-t", "ed25519", "-N", "", "-C", "writer-server", "-f"],
    );
    cmd.arg(&file);
    let limit = answer_limit(KEYGEN_LIMIT);
    let out = exec.run_named("ssh-keygen", cmd, limit, None);
    if !out.map_err(no_ssh)?.ok() {
        return Err(TransportError::line("The server could not make a key"));
    }
    let read = |path: &Path| std::fs::read_to_string(path).map_err(local);
    let private = read(&file)?;
    let public = public_line(&read(&file.with_extension("pub"))?);
    let public = public.ok_or_else(|| TransportError::line("The server could not make a key"))?;
    Ok((private, public))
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

/// The public half of the mounted key of the vault at `root`: read by the agent that will hold it.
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
    let agent = Agent::start(exec, root, &key, AGENT_LIMIT)?;
    let out = agent.add(exec, root, &["-L"], None)?;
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
