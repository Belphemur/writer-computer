//! The control listener (`SPECs/server-mode-spec.md` §4.1–4.2): TLS with the host's pinned
//! certificate, then a `Hello` within 5 s, then authentication (device token or one-time pairing
//! code), then typed `Call` dispatch with a per-command deadline and panic containment, `Ping`,
//! and idle close after 90 s without frames. At most 16 concurrent connections; an excess
//! connection is closed at once.
//!
//! Every disk or lock operation a command does runs on the blocking pool; the server itself is
//! async over tokio. Logs target `control` and never carry tokens, codes, arguments or paths.

use super::commands::{self, ControlHost};
use super::devices;
use super::identity::ControlIdentity;
use super::pairing;
use super::protocol::{
    Call, ControlError, ControlErrorCode, ControlFrame, PairIssued, Ping, Pong, Reply, ReplyTo,
    Subscribe, Welcome,
};
use super::{MAX_CONTROL_FRAME_BYTES, PROTOCOL_VERSION};
use crate::ipc::host::Host as IpcHost;
use crate::ipc::protocol::IpcError;
use crate::ipc::registry::{Endpoint, Origin};
use crate::ipc::ErrorCode;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio_rustls::TlsAcceptor;

/// Server limits (SPECs/server-mode-spec.md §4.1); tests shrink them.
#[derive(Debug, Clone)]
pub struct ServerLimits {
    /// Concurrent connections accepted at once (16).
    pub max_connections: usize,
    /// How long the first frame (`Hello`) may take after the TLS handshake (5 s).
    pub hello_timeout: Duration,
    /// Close a connection after this long without any frame (90 s).
    pub idle_timeout: Duration,
}

impl Default for ServerLimits {
    fn default() -> Self {
        Self {
            max_connections: 16,
            hello_timeout: Duration::from_secs(5),
            idle_timeout: Duration::from_secs(90),
        }
    }
}

/// The host facts a connection needs to send `Welcome` / `PairIssued`.
#[derive(Debug, Clone)]
struct HostPublic {
    host_id: String,
    host_name: String,
    host_version: String,
    device_id: String,
}

/// The bound control listener: a standard listener plus its TLS config and host facts, ready to
/// [`ControlServer::run`] on a tokio runtime.
pub struct ControlServer {
    listener: std::net::TcpListener,
    acceptor: TlsAcceptor,
    host: Arc<ControlHost>,
    public: HostPublic,
    limits: ServerLimits,
    local_addr: SocketAddr,
}

impl ControlServer {
    /// Bind the listener and load the TLS pair and host identity. Fails explicitly (never logs
    /// secrets or paths) when the address is taken or the identity is missing/incomplete.
    pub fn bind(
        addr: SocketAddr,
        host: Arc<ControlHost>,
        limits: ServerLimits,
        identity: &ControlIdentity,
    ) -> Result<Self, String> {
        let listener = std::net::TcpListener::bind(addr)
            .map_err(|e| format!("the control listener could not bind ({})", e.kind()))?;
        listener.set_nonblocking(true).map_err(|e| {
            format!(
                "the control listener could not be configured ({})",
                e.kind()
            )
        })?;
        let local_addr = listener
            .local_addr()
            .map_err(|e| format!("the control listener address is unknown ({})", e.kind()))?;
        let device_id = crate::device::existing_id(host.data_dir_path())
            .ok_or_else(|| "the host identity is missing".to_string())?;
        let config = super::tls::server_config(&identity.cert_der, &identity.key_der)?;
        let public = HostPublic {
            host_id: identity.host_id.clone(),
            host_name: identity.name.clone(),
            host_version: host.app_version(),
            device_id,
        };
        Ok(Self {
            listener,
            acceptor: TlsAcceptor::from(config),
            host,
            public,
            limits,
            local_addr,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Accept connections until `shutdown` resolves, then stop accepting and close open
    /// connections. Logs the listening address on the `control` target.
    pub async fn run(self, shutdown: impl std::future::Future<Output = ()>) -> Result<(), String> {
        let listener = TcpListener::from_std(self.listener)
            .map_err(|e| format!("the control listener could not start ({})", e.kind()))?;
        log::info!(target: "control", "control listener listening on {}", self.local_addr);
        let permits = Arc::new(Semaphore::new(self.limits.max_connections.max(1)));
        let mut tasks: JoinSet<()> = JoinSet::new();
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                _ = &mut shutdown => break,
                Some(joined) = tasks.join_next(), if !tasks.is_empty() => {
                    if let Err(e) = joined {
                        if e.is_panic() {
                            log::error!(target: "control", "a connection task panicked");
                        }
                    }
                }
                accepted = listener.accept() => {
                    match accepted {
                        Ok((stream, _peer)) => {
                            match Arc::clone(&permits).try_acquire_owned() {
                                Ok(permit) => {
                                    let acceptor = self.acceptor.clone();
                                    let host = Arc::clone(&self.host);
                                    let public = self.public.clone();
                                    let limits = self.limits.clone();
                                    tasks.spawn(async move {
                                        let _permit = permit;
                                        handle_connection(stream, acceptor, host, public, limits).await;
                                    });
                                }
                                Err(_) => {
                                    log::debug!(target: "control", "connection refused: the connection limit is reached");
                                    drop(stream);
                                }
                            }
                        }
                        Err(e) => {
                            log::warn!(target: "control", "control accept failed ({})", e.kind());
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                    }
                }
            }
        }
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
        Ok(())
    }
}

async fn send_error(
    stream: &mut tokio_rustls::server::TlsStream<tokio::net::TcpStream>,
    id: u64,
    error: ControlError,
) {
    let reply = ControlFrame::Reply(Reply {
        id,
        to: ReplyTo::Call,
        outcome: Err(error),
    });
    let _ = super::protocol::write_frame(stream, &reply).await;
}

async fn handle_connection(
    stream: tokio::net::TcpStream,
    acceptor: TlsAcceptor,
    host: Arc<ControlHost>,
    public: HostPublic,
    limits: ServerLimits,
) {
    let tls = match tokio::time::timeout(limits.hello_timeout, acceptor.accept(stream)).await {
        Err(_) => {
            log::debug!(target: "control", "TLS handshake timed out");
            return;
        }
        Ok(Err(_)) => {
            log::debug!(target: "control", "TLS handshake failed");
            return;
        }
        Ok(Ok(tls)) => tls,
    };
    let mut stream = tls;
    let first = match tokio::time::timeout(
        limits.hello_timeout,
        super::protocol::read_frame(&mut stream, MAX_CONTROL_FRAME_BYTES),
    )
    .await
    {
        Err(_) => {
            log::debug!(target: "control", "connection closed: no Hello within the timeout");
            return;
        }
        Ok(Err(error)) => {
            send_error(&mut stream, 0, error).await;
            let _ = stream.shutdown().await;
            return;
        }
        Ok(Ok(None)) => return,
        Ok(Ok(Some(frame))) => frame,
    };
    let ControlFrame::Hello(hello) = first else {
        send_error(&mut stream, 0, ControlError::unauthorized()).await;
        let _ = stream.shutdown().await;
        return;
    };
    if hello.v != PROTOCOL_VERSION {
        send_error(&mut stream, 0, ControlError::unsupported_version()).await;
        let _ = stream.shutdown().await;
        return;
    }
    let device_id = match authenticate(&hello, &host, &public, &mut stream).await {
        Some(device_id) => device_id,
        None => {
            let _ = stream.shutdown().await;
            return;
        }
    };
    session(stream, host, limits, device_id).await;
}

/// Run the `Hello` authentication: send `Welcome` (token) or `PairIssued` (pairing code) and
/// return the authenticated device id; on failure send the one generic refusal and return `None`.
async fn authenticate(
    hello: &super::protocol::Hello,
    host: &Arc<ControlHost>,
    public: &HostPublic,
    stream: &mut tokio_rustls::server::TlsStream<tokio::net::TcpStream>,
) -> Option<String> {
    let data_dir = host.data_dir_path().to_path_buf();
    match hello.auth() {
        Err(error) => {
            send_error(stream, 0, error).await;
            None
        }
        Ok(super::protocol::HelloAuth::Token(token)) => {
            let token = token.to_string();
            let dir = data_dir.clone();
            let found = tokio::task::spawn_blocking(move || devices::authenticate(&dir, &token))
                .await
                .map_err(|_| "the device store did not finish".to_string());
            let record = match found {
                Ok(Ok(Some(record))) => record,
                Ok(Ok(None)) => {
                    send_error(stream, 0, ControlError::unauthorized()).await;
                    return None;
                }
                _ => {
                    log::error!(target: "control", "the device store could not be read");
                    send_error(
                        stream,
                        0,
                        ControlError::internal("the device store is unavailable"),
                    )
                    .await;
                    return None;
                }
            };
            if record.device_id != hello.device_id {
                send_error(stream, 0, ControlError::unauthorized()).await;
                return None;
            }
            let welcome = ControlFrame::Welcome(Welcome {
                v: PROTOCOL_VERSION,
                host_id: public.host_id.clone(),
                host_name: public.host_name.clone(),
                host_version: public.host_version.clone(),
                device_id: public.device_id.clone(),
                paired: true,
            });
            if super::protocol::write_frame(stream, &welcome)
                .await
                .is_err()
            {
                return None;
            }
            Some(record.device_id)
        }
        Ok(super::protocol::HelloAuth::PairCode(code)) => {
            if !crate::device::valid_id(&hello.device_id) {
                send_error(stream, 0, ControlError::bad_request("invalid device id")).await;
                return None;
            }
            let code = code.to_string();
            let dir = data_dir.clone();
            let verified = tokio::task::spawn_blocking(move || {
                pairing::verify_and_consume(&dir, &code, crate::features::recovery::now_ms())
            })
            .await
            .map_err(|_| "the pairing store did not finish".to_string());
            match verified {
                Ok(Ok(())) => {}
                _ => {
                    send_error(stream, 0, ControlError::unauthorized()).await;
                    return None;
                }
            }
            let device_id = hello.device_id.clone();
            let name = {
                let clean = crate::device::clean_name(&hello.device_name);
                if clean.is_empty() {
                    "Unknown device".to_string()
                } else {
                    clean
                }
            };
            let token = devices::new_token();
            let dir = data_dir;
            let add_id = device_id.clone();
            let add_name = name;
            let add_token = token.clone();
            let added = tokio::task::spawn_blocking(move || {
                devices::add(
                    &dir,
                    &add_id,
                    &add_name,
                    &add_token,
                    crate::features::recovery::now_ms(),
                )
            })
            .await
            .map_err(|_| "the device store did not finish".to_string());
            match added {
                Ok(Ok(())) => {}
                Ok(Err(_)) => {
                    log::error!(target: "control", "the paired device could not be stored");
                    send_error(
                        stream,
                        0,
                        ControlError::new(
                            ControlErrorCode::Unavailable,
                            "the device could not be paired",
                        ),
                    )
                    .await;
                    return None;
                }
                Err(_) => {
                    send_error(
                        stream,
                        0,
                        ControlError::internal("the device store is unavailable"),
                    )
                    .await;
                    return None;
                }
            }
            let issued = ControlFrame::PairIssued(PairIssued {
                token,
                device_id: public.device_id.clone(),
            });
            if super::protocol::write_frame(stream, &issued).await.is_err() {
                return None;
            }
            Some(device_id)
        }
    }
}

async fn session(
    mut stream: tokio_rustls::server::TlsStream<tokio::net::TcpStream>,
    host: Arc<ControlHost>,
    limits: ServerLimits,
    device_id: String,
) {
    loop {
        let read = tokio::time::timeout(
            limits.idle_timeout,
            super::protocol::read_frame(&mut stream, MAX_CONTROL_FRAME_BYTES),
        )
        .await;
        let frame = match read {
            Err(_) => {
                log::debug!(target: "control", "connection closed: idle timeout");
                break;
            }
            Ok(Err(error)) => {
                send_error(&mut stream, 0, error).await;
                break;
            }
            Ok(Ok(None)) => break,
            Ok(Ok(Some(frame))) => frame,
        };
        match frame {
            ControlFrame::Ping(Ping { nonce }) => {
                if super::protocol::write_frame(&mut stream, &ControlFrame::Pong(Pong { nonce }))
                    .await
                    .is_err()
                {
                    break;
                }
            }
            ControlFrame::Call(Call { id, cmd, args }) => {
                let outcome = dispatch_call(&host, &device_id, &cmd, args).await;
                let reply = ControlFrame::Reply(Reply {
                    id,
                    to: ReplyTo::Call,
                    outcome: outcome.map_err(ControlError::from),
                });
                if super::protocol::write_frame(&mut stream, &reply)
                    .await
                    .is_err()
                {
                    break;
                }
            }
            ControlFrame::Subscribe(Subscribe { id, topic, .. }) => {
                // No subscription topics exist until the follow command lands: refuse explicitly
                // on the same reply channel so a client waiting for `Subscribed` gets a reason.
                let reply = ControlFrame::Reply(Reply {
                    id,
                    to: ReplyTo::Call,
                    outcome: Err(ControlError::new(
                        ControlErrorCode::UnknownCommand,
                        format!("no subscription topic: {topic}"),
                    )),
                });
                if super::protocol::write_frame(&mut stream, &reply)
                    .await
                    .is_err()
                {
                    break;
                }
            }
            ControlFrame::Unsubscribe(_) => {
                // No subscriptions are open in this phase: an unsubscribe is a harmless no-op.
            }
            ControlFrame::Reply(_) => {
                // The host asked nothing in this phase; ignore the stray answer.
            }
            other => {
                log::debug!(target: "control", "unexpected frame {}", other.tag());
                send_error(
                    &mut stream,
                    0,
                    ControlError::bad_request("unexpected frame"),
                )
                .await;
                break;
            }
        }
    }
}

async fn dispatch_call(
    host: &Arc<ControlHost>,
    device_id: &str,
    cmd: &str,
    args: rmpv::Value,
) -> Result<rmpv::Value, IpcError> {
    let Some(endpoint) = commands::find(cmd) else {
        return Err(IpcError::new(ErrorCode::UnknownCommand, "unknown command"));
    };
    let deadline = endpoint.descriptor().timeout;
    dispatch_endpoint(endpoint, host, device_id, args, deadline).await
}

/// Run one table endpoint for a control call under its deadline and panic containment: the handler
/// future is spawned so a panic becomes `internal` (logged with the command name only, never the
/// arguments) and a deadline that passes aborts it and answers `timeout`.
pub(crate) async fn dispatch_endpoint(
    endpoint: &'static dyn Endpoint,
    host: &Arc<ControlHost>,
    device_id: &str,
    raw: rmpv::Value,
    deadline: Duration,
) -> Result<rmpv::Value, IpcError> {
    let ctx = commands::control_ctx(host, host.vault_root().to_path_buf(), endpoint);
    let origin = Origin::Control {
        device_id: device_id.to_string(),
    };
    let name = endpoint.name();
    let mut handle = tokio::spawn(async move { endpoint.call_dyn(ctx, raw, origin).await });
    match tokio::time::timeout(deadline, &mut handle).await {
        Err(_) => {
            handle.abort();
            log::warn!(target: "control", "command {name} timed out");
            Err(IpcError::new(ErrorCode::Timeout, "the command timed out"))
        }
        Ok(Err(joined)) => {
            if joined.is_panic() {
                log::error!(target: "control", "command {name} panicked");
            } else {
                log::error!(target: "control", "command {name} did not finish");
            }
            Err(IpcError::new(ErrorCode::Internal, "the command failed"))
        }
        Ok(Ok(result)) => result,
    }
}
