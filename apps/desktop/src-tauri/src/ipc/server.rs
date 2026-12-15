//! The server half of the socket: an accept loop on the app's tokio runtime and one task per
//! connection. A connection carries exactly one request and one answer, then closes.
//!
//! The guards, in the order a request meets them: owner-only endpoint (see [`super::endpoint`]) and
//! peer uid check, at most [`MAX_CONNECTIONS`] at once, a line of at most [`MAX_MESSAGE_BYTES`] read within 5 s,
//! a well-formed request, the token, the protocol version, an allowlisted command, its feature
//! being live, the vault, then the command under its own deadline. Every refusal before the
//! command is one generic error; none of them says which check failed beyond its code.
//!
//! [`handle_connection`] is generic over the stream, so the Unix socket, the Windows pipe and the
//! tests' in-memory duplex all run the same code.
//!
//! The app's in-process tools (ADR 2026-12-15) enter the same allowlist and the same [`Host`] after
//! the admission step, through [`Dispatcher::call_in_app`]: both paths end in one dispatch (the
//! command's feature, its vault, its deadline, a panic reported as the feature's failure). The app
//! never connects to its own socket.

use super::endpoint;
use super::host::Host;
use super::peer::{Peer, PeerId, Processes, SystemProcesses};
use super::protocol::{
    parse_request, response_line, token_matches, ErrorCode, IpcError, Request, MAX_MESSAGE_BYTES,
    READ_TIMEOUT, VERSION,
};
use super::registry::{Call, InAppCaller, IpcCommand, Origin, Registry, Vault, VaultRule};
use serde_json::{Map, Value};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufRead, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{Notify, Semaphore};

/// Connections served at once; a further one is dropped.
const MAX_CONNECTIONS: usize = 16;

/// What a call is run with, whatever path it took: the allowlist and the app. One per launch, shared
/// by the socket server and the app's in-process tools.
pub struct Dispatcher {
    pub registry: Registry,
    pub host: Arc<dyn Host>,
}

impl Dispatcher {
    pub fn new(registry: Registry, host: Arc<dyn Host>) -> Self {
        Self { registry, host }
    }

    /// The allowlisted command `name`, while its feature is live: the last step of the admission,
    /// for both paths.
    fn command(&self, name: &str) -> Result<&'static IpcCommand, IpcError> {
        let Some(command) = self.registry.find(name) else {
            return Err(IpcError::new(ErrorCode::UnknownCommand, "unknown command"));
        };
        if let Some(feature) = command.feature {
            if !self.host.feature_live(feature) {
                return Err(IpcError::new(
                    ErrorCode::FeatureOff,
                    format!("the {feature} feature is turned off"),
                ));
            }
        }
        Ok(command)
    }

    /// A call of the app's own in-process tool for the chat `caller` (ADR 2026-12-15): the command
    /// is admitted like a socket request's (allowlist, live feature; no token and no version: the
    /// call never left the app) and run by the same dispatch. `gone` resolves when the process of
    /// the chat that made the call is gone: the command is dropped then, so a card it waits on ends
    /// the way it does for a socket caller that closed (D8).
    pub async fn call_in_app(
        &self,
        cmd: &str,
        vault: Option<String>,
        args: Map<String, Value>,
        caller: InAppCaller,
        gone: impl Future<Output = ()>,
    ) -> Result<Value, IpcError> {
        let command = self.command(cmd)?;
        let outcome = tokio::select! {
            biased;
            outcome = self.dispatch(command, vault, args, Origin::InApp(caller)) => outcome,
            () = gone => Err(IpcError::new(ErrorCode::Unavailable, "the chat's agent is gone")),
        };
        tracing::info!(
            target: "ipc",
            command = command.name,
            outcome = outcome.as_ref().map_or_else(|e| e.code.as_str(), |_| "ok"),
            "ipc in-app {}",
            command.name
        );
        outcome
    }

    /// Run an admitted command. The command runs in its own task under its deadline: a panic in it
    /// (a feature's code) is reported to the host as that feature's failure instead of tearing the
    /// caller down silently, and a deadline overrun aborts the task.
    async fn dispatch(
        &self,
        command: &'static IpcCommand,
        vault: Option<String>,
        args: Map<String, Value>,
        origin: Origin,
    ) -> Result<Value, IpcError> {
        let vault = resolve_vault(&self.host, command.vault, vault).await?;
        // a plugin call: give the backend's event stream a moment to show the tool call, off any
        // thread (the check itself, `Call::chat_routed`, never waits)
        if let (Some(session), Some(call)) = (
            args.get(super::SESSION_ARG).and_then(Value::as_str),
            args.get(super::CALL_ARG).and_then(Value::as_str),
        ) {
            let presented = super::call_digest::digest_of_request(command, &args);
            self.host
                .wait_plugin_call(
                    session,
                    call,
                    presented
                        .as_ref()
                        .map(|(tool, digest)| (*tool, digest.as_str())),
                )
                .await;
        }
        let call = Call {
            host: self.host.clone(),
            vault,
            args,
            command,
            origin,
        };
        let run = command.run;
        // aborted when this future is dropped (the caller closed: `serve_one`; the chat's process
        // is gone: `call_in_app`), so a wait the command holds ends with it
        let mut task = AbortOnDrop(tokio::spawn(async move { run(call).await }));
        match tokio::time::timeout(command.timeout, &mut task.0).await {
            Err(_) => {
                task.0.abort();
                Err(IpcError::new(
                    ErrorCode::Timeout,
                    "the command took too long",
                ))
            }
            Ok(Ok(outcome)) => outcome,
            Ok(Err(join)) => {
                if join.is_panic() {
                    self.host.command_panicked(command.feature);
                }
                Err(IpcError::new(ErrorCode::Internal, "the command failed"))
            }
        }
    }
}

/// What every connection shares.
pub struct Shared {
    pub dispatcher: Arc<Dispatcher>,
    pub token: String,
    /// How long a request line may take to arrive ([`READ_TIMEOUT`]; shorter in tests).
    pub read_timeout: Duration,
    /// The machine's process table, for the peer of a chat-bound call (`super::peer`).
    pub procs: Arc<dyn Processes>,
    /// Writer's own `writer` command, which the agent's MCP server must be (`<app data>/bin`).
    pub launcher: Option<PathBuf>,
}

impl Shared {
    pub fn new(registry: Registry, host: Arc<dyn Host>, token: String) -> Self {
        Self::over(Arc::new(Dispatcher::new(registry, host)), token)
    }

    /// The socket's state over the launch's one dispatcher (the app's in-process tools share it).
    pub fn over(dispatcher: Arc<Dispatcher>, token: String) -> Self {
        Self {
            dispatcher,
            token,
            read_timeout: READ_TIMEOUT,
            procs: Arc::new(SystemProcesses),
            launcher: None,
        }
    }

    /// The peer of a connection whose process id the socket read (`None`: it could not).
    fn peer(&self, id: Option<PeerId>) -> Peer {
        Peer {
            id,
            procs: self.procs.clone(),
            launcher: self.launcher.clone(),
        }
    }
}

/// A request that passed the checks that need no IO.
#[derive(Debug)]
pub struct Admitted {
    pub request: Request,
    pub command: &'static IpcCommand,
}

/// A refusal, with the request id when the line parsed far enough to have one.
#[derive(Debug)]
pub struct Refused {
    pub id: String,
    pub error: IpcError,
}

/// The synchronous checks in order: parse, token, version, then the command and its feature (the
/// step the app's in-process tools share, [`Dispatcher::command`]). Pure apart from
/// `host.feature_live`, so the shared vectors run through it without a socket.
pub fn admit(shared: &Shared, line: &[u8]) -> Result<Admitted, Refused> {
    let request = parse_request(line).map_err(|error| Refused {
        id: String::new(),
        error,
    })?;
    let refuse = |code, message: &str| Refused {
        id: request.id.clone(),
        error: IpcError::new(code, message),
    };
    // The token first: a peer that cannot authenticate learns nothing else.
    if !token_matches(&shared.token, &request.token) {
        return Err(refuse(ErrorCode::Unauthorized, "unauthorized"));
    }
    if request.v != VERSION {
        return Err(refuse(
            ErrorCode::UnsupportedVersion,
            "unsupported protocol version",
        ));
    }
    match shared.dispatcher.command(&request.cmd) {
        Ok(command) => Ok(Admitted { request, command }),
        Err(error) => Err(Refused {
            id: request.id.clone(),
            error,
        }),
    }
}

/// Resolve the request's `vault` for the command's rule (disk: canonicalize, on the blocking pool).
async fn resolve_vault(
    host: &Arc<dyn Host>,
    rule: VaultRule,
    given: Option<String>,
) -> Result<Option<Vault>, IpcError> {
    let Some(given) = given else {
        return match rule {
            VaultRule::Optional => Ok(None),
            _ => Err(IpcError::invalid_args("vault is required")),
        };
    };
    let path = PathBuf::from(&given);
    if !path.is_absolute() {
        return Err(IpcError::invalid_args("vault must be an absolute path"));
    }
    let canonical = tokio::task::spawn_blocking(move || path.canonicalize())
        .await
        .map_err(|_| IpcError::new(ErrorCode::Internal, "the check did not finish"))?;
    let root = match canonical {
        Ok(root) if root.is_dir() => root,
        _ => {
            return Err(IpcError::new(
                ErrorCode::InvalidPath,
                "the vault is not a folder",
            ))
        }
    };
    let open = host.open_vaults().contains(&root);
    if rule == VaultRule::MustBeOpen && !open {
        return Err(IpcError::new(
            ErrorCode::VaultNotOpen,
            "that vault is not open in Writer",
        ));
    }
    Ok(Some(Vault { root, open }))
}

/// Run an admitted socket request: the one dispatch, with the peer as the call's origin.
async fn run(shared: &Shared, admitted: Admitted, peer: Option<PeerId>) -> Result<Value, IpcError> {
    let Admitted { request, command } = admitted;
    shared
        .dispatcher
        .dispatch(
            command,
            request.vault,
            request.args,
            shared.peer(peer).into(),
        )
        .await
}

/// A spawned command that is aborted when its owner goes away.
struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// One request line: at most [`MAX_MESSAGE_BYTES`] before the newline.
async fn read_line<R: AsyncBufRead + Unpin>(reader: &mut R) -> Result<Vec<u8>, IpcError> {
    let mut buf = Vec::new();
    // The line, its newline, and one byte more to tell "exactly at the limit" from "over".
    let mut limited = reader.take(MAX_MESSAGE_BYTES as u64 + 2);
    let n = tokio::io::AsyncBufReadExt::read_until(&mut limited, b'\n', &mut buf)
        .await
        .map_err(|_| IpcError::new(ErrorCode::BadRequest, "malformed request"))?;
    if n == 0 {
        return Err(IpcError::new(ErrorCode::BadRequest, "empty request"));
    }
    let complete = buf.last() == Some(&b'\n');
    if complete {
        buf.pop();
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
    }
    if buf.len() > MAX_MESSAGE_BYTES {
        return Err(IpcError::new(
            ErrorCode::TooLarge,
            "the request is too large",
        ));
    }
    if !complete {
        return Err(IpcError::new(
            ErrorCode::BadRequest,
            "the request is not a full line",
        ));
    }
    Ok(buf)
}

/// What one connection ended with, for the log line: the command's name (a registered one, never
/// the client's string) and the outcome.
struct Finished {
    id: String,
    command: &'static str,
    outcome: Result<Value, IpcError>,
}

async fn serve_one<R: AsyncBufRead + Unpin>(
    shared: &Shared,
    reader: &mut R,
    peer: Option<PeerId>,
) -> Finished {
    let line = match tokio::time::timeout(shared.read_timeout, read_line(reader)).await {
        Err(_) => Err(IpcError::new(
            ErrorCode::Timeout,
            "no request arrived in time",
        )),
        Ok(line) => line,
    };
    let refused = |error: IpcError, id: String| Finished {
        id,
        command: "-",
        outcome: Err(error),
    };
    let line = match line {
        Ok(line) => line,
        Err(e) => return refused(e, String::new()),
    };
    match admit(shared, &line) {
        Err(Refused { id, error }) => refused(error, id),
        Ok(admitted) => {
            let id = admitted.request.id.clone();
            let command = admitted.command.name;
            // The caller sends one line and then only waits. A call that waits on a card (ADR
            // 2026-12-02, addendum D8) must not outlive the caller: when the peer closes (the
            // client's read timed out, the shell command was killed) the command's future is
            // dropped, so its card wait ends and a later answer reaches the agent as a note
            // instead of a result nobody reads. A client keeps its end open until it has read the
            // answer (the `writer` client never half-closes).
            let outcome = tokio::select! {
                biased;
                outcome = run(shared, admitted, peer) => outcome,
                () = peer_closed(reader) => {
                    tracing::info!(target: "ipc", command, "the caller closed before the answer");
                    Err(IpcError::new(ErrorCode::Unavailable, "the caller closed the connection"))
                }
            };
            Finished {
                id,
                command,
                outcome,
            }
        }
    }
}

/// Ends when the peer has closed its side: after the request line it sends nothing, so any read
/// that returns is end of stream or an error. Bytes that do arrive are dropped.
async fn peer_closed<R: AsyncBufRead + Unpin>(reader: &mut R) {
    use tokio::io::AsyncBufReadExt;
    loop {
        match reader.fill_buf().await {
            Ok(buf) if !buf.is_empty() => {
                let n = buf.len();
                reader.consume(n);
            }
            _ => return,
        }
    }
}

/// Serve one connection: read, answer, close. Logs the command name, outcome and duration, and
/// nothing else (SPECs/local-logging-spec.md "IPC").
pub async fn handle_connection<S>(stream: S, shared: Arc<Shared>, peer: Option<PeerId>)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let started = Instant::now();
    let (read, mut write) = tokio::io::split(stream);
    let mut reader = BufReader::new(read);
    let done = serve_one(&shared, &mut reader, peer).await;
    let delivered = write
        .write_all(&response_line(&done.id, &done.outcome))
        .await;
    let _ = write.shutdown().await;
    if delivered.is_err() {
        // the command is named, nothing of the answer
        tracing::warn!(target: "ipc", command = done.command, "the answer was not delivered");
    }
    let outcome = match &done.outcome {
        Ok(_) => "ok",
        Err(e) => e.code.as_str(),
    };
    tracing::info!(
        target: "ipc",
        command = done.command,
        outcome,
        duration_ms = started.elapsed().as_millis() as u64,
        "ipc {} {}",
        done.command,
        outcome
    );
}

/// The running server: stop it at exit (also on drop). Stopping closes the listener and removes
/// the socket and the token, so a client sees "not running" at once.
pub struct ServerHandle {
    shutdown: Arc<Notify>,
    dir: PathBuf,
}

impl ServerHandle {
    pub fn stop(&self) {
        self.shutdown.notify_one();
        endpoint::remove_files(&self.dir);
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Start the server of this launch on `rt`: prepare the endpoint (private dir, stale socket gone,
/// fresh token), bind, accept. Fails explicitly when the endpoint cannot be made safe; the app
/// then runs without the socket.
#[cfg(unix)]
pub fn start(
    rt: &tokio::runtime::Handle,
    dir: &Path,
    dispatcher: Arc<Dispatcher>,
) -> Result<ServerHandle, endpoint::EndpointError> {
    let (std_listener, token) = endpoint::bind_unix(dir)?;
    let listener = {
        let _guard = rt.enter();
        tokio::net::UnixListener::from_std(std_listener)?
    };
    let mut shared = Shared::over(dispatcher, token);
    shared.launcher = Some(
        dir.join("bin")
            .join(crate::agent::cli_launcher::LAUNCHER_NAME),
    );
    let shared = Arc::new(shared);
    let shutdown = Arc::new(Notify::new());
    rt.spawn(accept_unix(listener, shared, shutdown.clone()));
    Ok(ServerHandle {
        shutdown,
        dir: dir.to_path_buf(),
    })
}

#[cfg(unix)]
async fn accept_unix(
    listener: tokio::net::UnixListener,
    shared: Arc<Shared>,
    shutdown: Arc<Notify>,
) {
    let limit = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    // SAFETY: `geteuid` has no preconditions.
    let me = unsafe { libc::geteuid() };
    loop {
        let stream = tokio::select! {
            _ = shutdown.notified() => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => stream,
                Err(e) => {
                    log::warn!("ipc accept failed: {e}");
                    continue;
                }
            },
        };
        // Defence in depth beside the 0700 directory: only the same user. The pid comes from the
        // same read (`peer::peer_of`) for `super::peer`.
        use std::os::fd::AsRawFd;
        let Some(cred) = super::peer::peer_of(stream.as_raw_fd()) else {
            continue;
        };
        if cred.uid != me {
            continue;
        }
        // the process and when it started, read now: a pid reused later is not this peer
        let peer = cred.pid.map(|pid| PeerId::read(shared.procs.as_ref(), pid));
        let Ok(permit) = limit.clone().try_acquire_owned() else {
            continue;
        };
        let shared = shared.clone();
        tokio::spawn(async move {
            handle_connection(stream, shared, peer).await;
            drop(permit);
        });
    }
}

/// The Windows twin of [`start`]: a named pipe for the current user only (`super::windows`).
#[cfg(windows)]
pub fn start(
    rt: &tokio::runtime::Handle,
    dir: &Path,
    dispatcher: Arc<Dispatcher>,
) -> Result<ServerHandle, endpoint::EndpointError> {
    let name = super::windows::pipe_name()?;
    let first = {
        let _guard = rt.enter();
        super::windows::create_instance(&name, true)?
    };
    let token = endpoint::new_token();
    let ipc = endpoint::ipc_dir(dir);
    std::fs::create_dir_all(&ipc)?;
    let _ = std::fs::remove_file(endpoint::token_path(dir));
    crate::plugins::write_atomic_private(&ipc, endpoint::TOKEN_FILE, token.as_bytes(), 0o600)
        .map_err(endpoint::EndpointError::Io)?;
    let shared = Arc::new(Shared::over(dispatcher, token));
    let shutdown = Arc::new(Notify::new());
    rt.spawn(accept_pipe(name, first, shared, shutdown.clone()));
    Ok(ServerHandle {
        shutdown,
        dir: dir.to_path_buf(),
    })
}

#[cfg(windows)]
async fn accept_pipe(
    name: String,
    first: tokio::net::windows::named_pipe::NamedPipeServer,
    shared: Arc<Shared>,
    shutdown: Arc<Notify>,
) {
    let limit = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let mut server = first;
    loop {
        tokio::select! {
            _ = shutdown.notified() => break,
            connected = server.connect() => {
                if let Err(e) = connected {
                    log::warn!("ipc pipe accept failed: {e}");
                    continue;
                }
            }
        }
        let next = match super::windows::create_instance(&name, false) {
            Ok(next) => next,
            Err(e) => {
                log::error!("ipc pipe could not make a new instance, the socket stops: {e}");
                break;
            }
        };
        let stream = std::mem::replace(&mut server, next);
        let Ok(permit) = limit.clone().try_acquire_owned() else {
            continue;
        };
        let shared = shared.clone();
        tokio::spawn(async move {
            handle_connection(stream, shared, None).await;
            drop(permit);
        });
    }
}

/// The app's own [`crate::cli::AppLink`] for one in-process tool call of a chat (ADR 2026-12-15):
/// what `cli::cmd_app::send` reaches inside the app. It blocks the tool's thread (never a runtime
/// worker: the agent runs every in-process call on a thread of its own) on
/// [`Dispatcher::call_in_app`].
pub struct DirectLink {
    pub dispatcher: Arc<Dispatcher>,
    pub runtime: tokio::runtime::Handle,
    pub caller: InAppCaller,
    /// Is the chat's process that made the call still there? Polled while the command runs.
    pub alive: Arc<dyn Fn() -> bool + Send + Sync>,
}

/// How often [`DirectLink`] looks whether the call's process is still there.
const ALIVE_EVERY: Duration = Duration::from_millis(250);

impl crate::cli::AppLink for DirectLink {
    fn call(
        &self,
        _: &crate::cli::Env,
        cmd: &str,
        vault: Option<&Path>,
        args: Map<String, Value>,
    ) -> Result<Value, super::client::ClientError> {
        let vault = vault.map(|v| v.to_string_lossy().into_owned());
        let alive = Arc::clone(&self.alive);
        let gone = async move {
            while alive() {
                tokio::time::sleep(ALIVE_EVERY).await;
            }
        };
        self.runtime
            .block_on(
                self.dispatcher
                    .call_in_app(cmd, vault, args, self.caller.clone(), gone),
            )
            .map_err(|e| super::client::ClientError::Remote(e.into()))
    }

    fn command_panicked(&self, feature: Option<&'static str>) {
        self.dispatcher.host.command_panicked(feature);
    }
}
