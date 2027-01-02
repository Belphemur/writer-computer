//! The spawner vouches for its own git child (ADR 2026-11-18, addendum 2026-12-03; spec
//! "Credentials"). The credential helper process (`writer git-credential get`, `credential.rs`)
//! never reads the keychain or a forge CLI: it asks the Writer process that started git, over a
//! private socket, and that process answers only its own git run.
//!
//! One [`Vouch`] lives for one git run (`Exec::run_git`, the one seam that also hardens the call,
//! `guard.rs`):
//!
//! * before git starts, a fresh directory (mode 0700, a random name) holds one Unix socket, and a
//!   random nonce is minted; both reach git through the environment of THAT `Command` only
//!   ([`Vouch::apply`]: `WRITER_GIT_CREDENTIAL`, `WRITER_GIT_NONCE`), never through argv (which
//!   `ps` shows to every process of the user) and never through any other child;
//! * when git is spawned its pid and start fingerprint are recorded ([`Vouch::on_spawn`]);
//! * a connection is answered only when ALL hold: the peer is the same user and its pid (read from
//!   the socket, `ipc::peer::peer_of`) is a descendant of that git child
//!   ([`crate::ipc::peer::level_below`], the one ancestry walker, which fails closed), the peer
//!   runs Writer's own binary, the nonce matches (constant time), and the request passes the same
//!   rules as before ([`credential::answer`]: `get` only, https only, the bound host or the
//!   forge's accepted hosts). The token is read from the keychain or the forge CLI at that moment
//!   and written to the connection, never kept (a token that is checked before it takes over is given
//!   to the run instead, [`Ports::with_token`]);
//! * the configuration files the check read (`guard::Watched`: device, inode, size, ctime of each,
//!   absent ones too, includes included) are compared again before every answer, so a writer
//!   racing the check (an atomic rename of `.git/config`, a reset mtime) is caught at answer time;
//! * the nonce is valid for the whole run, not per request: git (and LFS, which asks again
//!   through `git credential fill`) may ask several times in one run, and a one-shot value would
//!   break the second ask. The peer check is the main guard and the nonce the second factor
//!   (an environment is readable by the same user, a process tree position is not forgeable);
//!   the nonce dies with the run: it lives in memory only, and the socket and its directory are
//!   removed when the run ends (and on any error path: [`Drop`]);
//! * a connection is served on its own short-lived thread (at most [`MAX_CONNECTIONS`] at once;
//!   more are dropped), and the cheap checks (user, executable) come before the wait for git's pid,
//!   so a same-user flood neither stalls the real helper nor costs it a slot.
//!
//! Anything else (no environment, a missing socket, a refusal, any error) is no answer: the
//! helper prints nothing and exits 0, so git falls through to "authentication failed". On a system
//! without Unix sockets a helper-carrying run is refused outright ([`Vouch::start`]): never an
//! unvouched answer.
//!
//! What is closed, what is checked, what is left. Closed: hooks and every other program git
//! would start from the repository's configuration or from the inherited environment (`guard.rs`:
//! pins, scrubbed environment, `GIT_ALLOW_PROTOCOL=https`). Checked: the effective configuration,
//! refused (no run, no vouch) when it holds a key that runs a program or redirects the request.
//! Left: a same-user process that replaces a binary Writer runs (a `git` in a user-writable
//! directory on the login shell's `PATH`, which `plugin_env::which` resolves), reads Writer's memory or attaches a debugger. The
//! shell gate is where that is held (ADR 2026-12-02, D5/D6); the CLI also turns off its own
//! dumpability on Linux before a vouch ([`harden_process`]).

#[cfg(unix)]
use super::credential::Request;
use super::credential::{self, Lookup};
use super::forge::Forge;
use super::guard::Watched;
use super::ssh;
use super::transport::{Exec, Helper};
use crate::features::scope::Spawner;
use crate::features::secrets::SecretValue;
use crate::features::{Host, HostKind};
use crate::ipc::peer::{self, PeerId, Processes};
#[cfg(unix)]
use std::io::{BufRead, BufReader};
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(unix)]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;

/// The socket's path, in git's environment.
pub const ENV_SOCKET: &str = "WRITER_GIT_CREDENTIAL";
/// The run's nonce, in git's environment.
pub const ENV_NONCE: &str = "WRITER_GIT_NONCE";

/// The stored token.
pub const TOKEN: &str = "features.git.token";
/// The token a server was given to take its place, until it was seen to work.
pub const NEXT_TOKEN: &str = "features.git.token-next";

/// How long a connection may take to say its piece, and how long the answer may wait for the git
/// pid to be recorded (the spawn returns before git's first request, but not atomically).
const IO_TIMEOUT: Duration = Duration::from_secs(3);
/// The most a request may be: a protocol, a host, a username and a path are a few hundred bytes.
const MAX_REQUEST: u64 = 8192;
/// How often the accept loop looks at the end of the run.
#[cfg(unix)]
const POLL: Duration = Duration::from_millis(15);
/// Connections served at once; the next is dropped (git asks one at a time, LFS a few).
#[cfg(unix)]
pub const MAX_CONNECTIONS: usize = 8;

/// Where the secrets are read, at the moment of an answer.
pub trait Secrets: Send + Sync {
    /// The stored token ([`TOKEN`]), or the one that is checked before it takes its place.
    fn token(&self) -> Option<String>;
    /// The forge CLI's token for a host: [`Forge::token`].
    fn cli(&self, forge: &Forge, host: &str) -> Option<String>;
    /// The private half of a deploy key of a headless host, for the `ssh` of one call.
    fn deploy_key(&self, _slot: ssh::Slot) -> Option<SecretValue> {
        None
    }
}

/// The real source: the store of the process that starts git (the desktop's keychain document, a
/// headless host's own file), read when git asks and never before, and on the desktop the forge
/// CLIs, run detached from any feature scope (a stop of the scope must not leave a credential read
/// half done). A server's machine is nobody's login: no forge CLI is asked there.
struct HostSecrets {
    host: Arc<dyn Host>,
    /// The token of this run, in the place of the stored one.
    given: Option<SecretValue>,
    exec: Exec,
}

impl HostSecrets {
    fn stored(&self, key: &str) -> Option<SecretValue> {
        crate::features::secrets::secret_with(self.host.secrets()?, "git", key)
            .ok()
            .flatten()
            .filter(|v| !v.expose().is_empty())
    }
}

impl Secrets for HostSecrets {
    fn token(&self) -> Option<String> {
        match &self.given {
            Some(given) => Some(given.expose().to_string()),
            None => self.stored(TOKEN).map(|v| v.expose().to_string()),
        }
    }

    fn deploy_key(&self, slot: ssh::Slot) -> Option<SecretValue> {
        self.stored(slot.secret()?)
    }

    fn cli(&self, forge: &Forge, host: &str) -> Option<String> {
        let server = self
            .host
            .features()
            .is_some_and(|f| f.host_kind == HostKind::Host);
        (!server).then(|| (forge.token)(&self.exec, host)).flatten()
    }
}

/// What a vouch reads and asks: the secrets and the process table (tests give fakes).
#[derive(Clone)]
pub struct Ports {
    pub secrets: Arc<dyn Secrets>,
    pub procs: Arc<dyn Processes>,
}

impl Ports {
    /// `host`'s store and the system process table.
    pub fn of(host: &dyn Host) -> Ports {
        Ports::over(host, None)
    }

    /// The same with `token` in the place of the stored one: a run that is asked with this value, and
    /// with no other that is stored while it goes on.
    pub fn with_token(host: &dyn Host, token: SecretValue) -> Ports {
        Ports::over(host, Some(token))
    }

    fn over(host: &dyn Host, given: Option<SecretValue>) -> Ports {
        Ports {
            secrets: Arc::new(HostSecrets {
                host: host.clone_host(),
                given,
                exec: Exec::new(Spawner::detached()),
            }),
            procs: Arc::new(peer::SystemProcesses),
        }
    }
}

/// One git run's vouch. Dropping it ends the run's answers and removes the socket and its folder.
pub struct Vouch {
    dir: PathBuf,
    socket: PathBuf,
    nonce: String,
    git: Arc<Mutex<Option<PeerId>>>,
    done: Arc<AtomicBool>,
    procs: Arc<dyn Processes>,
}

impl Vouch {
    /// [`Vouch::start_watching`] with no file to watch (tests of the rest of the rule).
    pub fn start(spawner: &Spawner, helper: &Helper, ports: Ports) -> std::io::Result<Vouch> {
        Vouch::start_watching(spawner, helper, ports, Watched::default())
    }

    /// Opens the socket and starts answering for `helper`. The answers are read from `ports`, and
    /// only while every file in `watched` (the configuration the check read) is as recorded.
    #[cfg(unix)]
    pub fn start_watching(
        spawner: &Spawner,
        helper: &Helper,
        ports: Ports,
        watched: Watched,
    ) -> std::io::Result<Vouch> {
        let dir = private_dir(&std::env::temp_dir())?;
        let socket = dir.join("c.sock");
        let listener = match UnixListener::bind(&socket).and_then(|l| {
            l.set_nonblocking(true)?;
            Ok(l)
        }) {
            Ok(l) => l,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&dir);
                return Err(e);
            }
        };
        let vouch = Vouch {
            dir,
            socket,
            nonce: crate::ipc::endpoint::new_token(),
            git: Arc::default(),
            done: Arc::default(),
            procs: ports.procs.clone(),
        };
        let serve = Arc::new(Serve {
            helper: helper.clone(),
            ports,
            nonce: vouch.nonce.clone(),
            git: vouch.git.clone(),
            done: vouch.done.clone(),
            watched,
            active: AtomicUsize::new(0),
        });
        let conn_spawner = spawner.clone();
        // on failure `vouch` drops here: nothing is left behind
        spawner.spawn("git-vouch", move |token| {
            while !serve.done.load(Ordering::Acquire) && !token.is_cancelled() {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if serve.active.fetch_add(1, Ordering::AcqRel) >= MAX_CONNECTIONS {
                            serve.active.fetch_sub(1, Ordering::AcqRel);
                            continue;
                        }
                        let one = serve.clone();
                        let started = conn_spawner.spawn("git-vouch-conn", move |_| {
                            one.connection(stream);
                            one.active.fetch_sub(1, Ordering::AcqRel);
                        });
                        if started.is_err() {
                            serve.active.fetch_sub(1, Ordering::AcqRel);
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(POLL)
                    }
                    Err(_) => break,
                }
            }
        })?;
        Ok(vouch)
    }

    /// Without Unix sockets there is no vouch, and so no helper answer: the run is refused.
    #[cfg(not(unix))]
    pub fn start_watching(_: &Spawner, _: &Helper, _: Ports, _: Watched) -> std::io::Result<Vouch> {
        Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
    }

    /// Hands git its way to the socket: on THIS command only.
    pub fn apply(&self, cmd: &mut Command) {
        cmd.env(ENV_SOCKET, &self.socket)
            .env(ENV_NONCE, &self.nonce);
    }

    /// What the runner calls with git's pid as soon as git is spawned.
    pub fn on_spawn(&self) -> Arc<dyn Fn(u32) + Send + Sync> {
        let (git, procs) = (self.git.clone(), self.procs.clone());
        Arc::new(move |pid| {
            *git.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(PeerId::read(procs.as_ref(), pid));
        })
    }
}

impl Drop for Vouch {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// How the name of every [`private_dir`] begins.
pub(super) const PRIVATE_DIR: &str = "wgc-";

/// A new directory in `within`, the OS temp dir for a socket (a short path: a Unix socket's is capped
/// near 100 bytes), mode 0700, with a name nobody can guess.
pub(super) fn private_dir(within: &Path) -> std::io::Result<PathBuf> {
    let name = format!("{PRIVATE_DIR}{}", &crate::ipc::endpoint::new_token()[..16]);
    let dir = within.join(name);
    let mut make = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut make, 0o700);
    make.create(&dir)?;
    Ok(dir)
}

/// What the answering threads know.
#[cfg(unix)]
struct Serve {
    helper: Helper,
    ports: Ports,
    nonce: String,
    git: Arc<Mutex<Option<PeerId>>>,
    done: Arc<AtomicBool>,
    /// The configuration the check read: a change since refuses every answer.
    watched: Watched,
    /// Connections being served now.
    active: AtomicUsize,
}

#[cfg(unix)]
impl Serve {
    /// One connection: the peer is checked before a byte is read from it.
    fn connection(&self, mut stream: UnixStream) {
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
        if !self.vouched_peer(&stream) || !self.watched.unchanged() {
            return;
        }
        if let Some(reply) = self.reply(&stream) {
            let _ = stream.write_all(reply.as_bytes());
        }
    }

    /// Is the other end the same user, Writer's own binary, running under the git child of this
    /// run? The checks that need no wait come first.
    fn vouched_peer(&self, stream: &UnixStream) -> bool {
        use std::os::fd::AsRawFd;
        let procs = self.ports.procs.as_ref();
        let Some(cred) = peer::peer_of(stream.as_raw_fd()) else {
            return false;
        };
        // SAFETY: `geteuid` has no preconditions.
        if cred.uid != unsafe { libc::geteuid() } {
            return false;
        }
        let Some(pid) = cred.pid else {
            return false;
        };
        let peer = PeerId::read(procs, pid);
        if !peer::runs_file(procs, pid, &self.helper.exe) {
            return false;
        }
        let Some(git) = self.git_child() else {
            return false;
        };
        // the git pid is still the process this run started (not a pid reused after it exited)
        if git.started.is_none() || procs.start_time(git.pid) != git.started {
            return false;
        }
        peer::level_below(procs, peer, git.pid).is_some()
    }

    /// The git child, waiting a moment for the spawn to have recorded it.
    fn git_child(&self) -> Option<PeerId> {
        let until = Instant::now() + IO_TIMEOUT;
        loop {
            if let Some(id) = *self.git.lock().unwrap_or_else(|e| e.into_inner()) {
                return Some(id);
            }
            if Instant::now() >= until || self.done.load(Ordering::Acquire) {
                return None;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The nonce line, the operation line and the request, then the answer: `None` for no answer.
    fn reply(&self, stream: &UnixStream) -> Option<String> {
        let mut input = BufReader::new(stream.take(MAX_REQUEST));
        let mut nonce = String::new();
        let mut op = String::new();
        input.read_line(&mut nonce).ok()?;
        input.read_line(&mut op).ok()?;
        if !same(nonce.trim_end().as_bytes(), self.nonce.as_bytes()) {
            return None;
        }
        let req: Request = credential::parse_request(input);
        let secrets = self.ports.secrets.as_ref();
        credential::answer(
            op.trim_end(),
            &req,
            self.helper.source,
            self.helper.host.as_deref(),
            &Lookup {
                token: &|| secrets.token(),
                cli: &|forge, host| secrets.cli(forge, host),
            },
        )
    }
}

#[cfg(unix)]
/// Equal bytes, in time that does not depend on where they differ (the lengths are not secret).
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

/// The helper side of the wire: connects to `socket`, sends `nonce`, `op` and the raw `request`
/// (key=value lines), returns what the spawner answers (nothing on any failure).
#[cfg(unix)]
pub fn ask(socket: &Path, nonce: &str, op: &str, request: &str) -> Option<String> {
    let mut stream = UnixStream::connect(socket).ok()?;
    stream.set_read_timeout(Some(IO_TIMEOUT)).ok()?;
    stream.set_write_timeout(Some(IO_TIMEOUT)).ok()?;
    stream
        .write_all(format!("{nonce}\n{op}\n{request}").as_bytes())
        .ok()?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply).ok()?;
    (!reply.is_empty()).then_some(reply)
}

/// Without Unix sockets there is nothing to ask: no answer.
#[cfg(not(unix))]
pub fn ask(_: &Path, _: &str, _: &str, _: &str) -> Option<String> {
    None
}

/// The CLI's process before it reads a secret for a vouch: on Linux it is made non-dumpable, so
/// another process of the user can neither attach to it nor read `/proc/<pid>/mem` and
/// `environ` (`PR_SET_DUMPABLE`). Nothing on other systems.
pub fn harden_process() {
    #[cfg(target_os = "linux")]
    // SAFETY: `prctl(PR_SET_DUMPABLE, 0)` takes plain integers and changes only this process.
    unsafe {
        libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
    }
}

#[cfg(test)]
#[path = "vouch_tests.rs"]
mod tests;
