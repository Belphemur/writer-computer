//! The control listener (`SPECs/server-mode-spec.md` §4.1–4.2): TLS with the host's pinned
//! certificate, then a `Hello` (bounded by its own small pre-auth frame cap) within 5 s, then
//! authentication (device token or one-time pairing code), then typed `Call` dispatch with a
//! per-command deadline and panic containment, `Ping`, and idle close after 90 s without frames.
//! At most 16 authenticated sessions at once (a session permit is taken only after the credential
//! verified). A connection waits in a separate pool until then; when it is full, the oldest one in
//! it makes room, so silent TCP connections neither hold a session slot nor keep a paired desktop
//! out, and nothing cuts one whose credential verified. Every frame write is bounded by the write
//! deadline, so a peer that stops reading cannot hold its slot past it.
//!
//! Every disk or lock operation a command does runs on the blocking pool; the server itself is
//! async over tokio. Logs target `control` and never carry tokens, codes, arguments or paths.

use super::commands::{self, ControlHost};
use super::devices;
use super::identity::ControlIdentity;
use super::pairing;
use super::protocol::{
    write_frame_within, Ask as ControlAsk, Call, ControlError, ControlErrorCode, ControlFrame,
    Event as ControlEvent, FollowSnapshot, FollowSubscribeArgs, FollowUnsubscribeArgs, FrameReader,
    PairIssued, Ping, Pong, Reply, ReplyTo, Subscribe, Subscribed, Unsubscribe, Welcome,
};
use super::{MAX_CONTROL_FRAME_BYTES, PRE_AUTH_FRAME_BYTES, PROTOCOL_VERSION};
use crate::agent::follow::{FollowQueue, Over, StreamOver, FOLLOW_QUEUE_CAP};
use crate::agent::session::Sink;
use crate::ipc::host::Host as IpcHost;
use crate::ipc::protocol::IpcError;
use crate::ipc::registry::{Endpoint, Origin};
use crate::ipc::ErrorCode;
use parking_lot::Mutex;
use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, OwnedSemaphorePermit, Semaphore};
use tokio::task::{AbortHandle, JoinSet};
use tokio_rustls::server::TlsStream;
use tokio_rustls::TlsAcceptor;

/// Server limits (SPECs/server-mode-spec.md §4.1); tests shrink them.
#[derive(Debug, Clone)]
pub struct ServerLimits {
    /// Concurrent authenticated sessions accepted at once (16).
    pub max_connections: usize,
    /// How long the first frame (`Hello`) may take after the TLS handshake (5 s).
    pub hello_timeout: Duration,
    /// Close a connection after this long without any frame (90 s).
    pub idle_timeout: Duration,
    /// Bound on every server frame write: a peer that stops reading cannot hold its slot.
    pub write_timeout: Duration,
    /// Calls one session may have running at once (32); one more is refused, by its id.
    pub max_calls: usize,
    /// How long the files of a message wait for more, or for the message (60 s).
    pub file_idle: Duration,
}

impl Default for ServerLimits {
    fn default() -> Self {
        Self {
            max_connections: 16,
            hello_timeout: Duration::from_secs(5),
            idle_timeout: Duration::from_secs(90),
            write_timeout: Duration::from_secs(10),
            max_calls: 32,
            file_idle: super::uploads::IDLE,
        }
    }
}

/// Failed pairing-code attempts allowed per peer inside one sliding minute.
pub const THROTTLE_MAX_FAILURES: usize = 5;
/// Sliding window for per-peer failed pairing-code attempts.
pub const THROTTLE_WINDOW: Duration = Duration::from_secs(60);
/// Most peers tracked at once (the least recently failing is evicted at the cap).
pub const THROTTLE_MAX_PEERS: usize = 1024;

#[derive(Debug, Clone)]
struct PeerFailures {
    timestamps: Vec<Instant>,
    last_seen: Instant,
}

/// Per-IP failed pairing-code accounting (`SPECs/server-mode-spec.md` §4.1): five failed
/// pairing-code attempts inside a sliding minute block that peer IP address's further pairing
/// attempts (all ports, so reconnecting does not reset it) until the old failures age out; a
/// successful pairing or token authentication clears the peer's record. Token auth and non-pair
/// frames are never counted, so a paired device behind a shared address is never locked out.
/// The map is bounded (least recently failing peer evicted at [`THROTTLE_MAX_PEERS`]).
#[derive(Debug)]
pub struct Throttle {
    window: Duration,
    max_failures: usize,
    max_peers: usize,
    peers: HashMap<IpAddr, PeerFailures>,
}

impl Throttle {
    pub fn new(window: Duration, max_failures: usize, max_peers: usize) -> Self {
        Self {
            window,
            max_failures: max_failures.max(1),
            max_peers: max_peers.max(1),
            peers: HashMap::new(),
        }
    }

    /// Is `ip` blocked: at least `max_failures` pairing failures inside the window at `now`?
    pub fn is_blocked(&self, ip: IpAddr, now: Instant) -> bool {
        let Some(entry) = self.peers.get(&ip) else {
            return false;
        };
        entry
            .timestamps
            .iter()
            .filter(|t| now.saturating_duration_since(**t) < self.window)
            .count()
            >= self.max_failures
    }

    /// Record one failed pairing-code attempt; `true` when the peer has reached the limit and
    /// must be refused. Expired attempts are pruned first; at the peer cap the least recently
    /// failing peer is evicted.
    pub fn record_failure(&mut self, ip: IpAddr, now: Instant) -> bool {
        let window = self.window;
        if !self.peers.contains_key(&ip) && self.peers.len() >= self.max_peers {
            if let Some(oldest) = self
                .peers
                .iter()
                .min_by_key(|(_, p)| p.last_seen)
                .map(|(addr, _)| *addr)
            {
                self.peers.remove(&oldest);
            }
        }
        let entry = self.peers.entry(ip).or_insert_with(|| PeerFailures {
            timestamps: Vec::new(),
            last_seen: now,
        });
        entry.last_seen = now;
        entry
            .timestamps
            .retain(|t| now.saturating_duration_since(*t) < window);
        entry.timestamps.push(now);
        entry.timestamps.len() >= self.max_failures
    }

    /// A successful authentication clears this peer's failures.
    pub fn record_success(&mut self, ip: IpAddr) {
        self.peers.remove(&ip);
    }
}

impl Default for Throttle {
    fn default() -> Self {
        Self::new(THROTTLE_WINDOW, THROTTLE_MAX_FAILURES, THROTTLE_MAX_PEERS)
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

/// What an authenticated session is bound to: the device id plus the stored token hash it
/// authenticated with (so a revoke, or a revoke and re-pair with a fresh token, ends it).
struct SessionAuth {
    device_id: String,
    token_hash: String,
    /// True for the desktop's persistent connection (the one that answers host `Ask`s).
    persistent: bool,
}

/// The connections whose credential has not been verified yet, oldest first. Being in here is
/// what lets another connection cut one; [`PreAuthSlot::leave`] is the way out.
#[derive(Default)]
struct PreAuth {
    waiting: Mutex<VecDeque<(u64, AbortHandle)>>,
    next: std::sync::atomic::AtomicU64,
}

/// One connection's place in [`PreAuth`], until its credential is verified (or it ended).
struct PreAuthSlot {
    pool: Arc<PreAuth>,
    id: u64,
}

impl PreAuth {
    /// Start a connection's task (`start` spawns it). With `max` waiting already, the oldest is
    /// closed first: a real desktop authenticates in a moment, so what is old here is idle.
    fn admit(self: &Arc<Self>, max: usize, start: impl FnOnce(Arc<PreAuthSlot>) -> AbortHandle) {
        // held over the spawn: the slot's drop waits for its own entry to be there
        let mut waiting = self.waiting.lock();
        while waiting.len() >= max {
            let Some((_, oldest)) = waiting.pop_front() else {
                break;
            };
            log::debug!(target: "control", "closed the oldest connection that had not authenticated: the pre-auth limit is reached");
            oldest.abort();
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let task = start(Arc::new(PreAuthSlot {
            pool: Arc::clone(self),
            id,
        }));
        waiting.push_back((id, task));
    }
}

impl PreAuthSlot {
    /// Leave the pool, called when the credential is verified and before anything is changed for
    /// it. `true`: no other connection can cut this one from now on. `false`: one already did,
    /// and nobody will hear the outcome.
    fn leave(&self) -> bool {
        let mut waiting = self.pool.waiting.lock();
        let before = waiting.len();
        waiting.retain(|(id, _)| *id != self.id);
        waiting.len() < before
    }
}

impl Drop for PreAuthSlot {
    fn drop(&mut self) {
        self.leave();
    }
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
        // Authenticated sessions get the 16 permits; unauthenticated connections wait in a
        // separate, wider pool that never consumes a session slot and never refuses a newcomer.
        // What remains: a flood faster than a TLS handshake can still push a desktop out.
        let session_permits = Arc::new(Semaphore::new(self.limits.max_connections.max(1)));
        let pre_auth = Arc::new(PreAuth::default());
        let max_pre_auth = self.limits.max_connections.max(1).saturating_mul(4);
        let throttle = Arc::new(Mutex::new(Throttle::default()));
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
                        Ok((stream, peer)) => {
                            let peer_ip = peer.ip();
                            let acceptor = self.acceptor.clone();
                            let host = Arc::clone(&self.host);
                            let public = self.public.clone();
                            let limits = self.limits.clone();
                            let throttle = Arc::clone(&throttle);
                            let session_permits = Arc::clone(&session_permits);
                            pre_auth.admit(max_pre_auth, |slot| {
                                tasks.spawn(async move {
                                    handle_connection(stream, acceptor, host, public, limits, peer_ip, throttle, slot, session_permits).await;
                                })
                            });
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
    write_timeout: Duration,
) -> bool {
    let reply = ControlFrame::Reply(Reply {
        id,
        to: ReplyTo::Call,
        outcome: Err(error),
    });
    write_frame_within(stream, &reply, write_timeout).await
}

/// Send one pre-auth refusal; never echoes peer text and is bounded by the write deadline.
async fn refuse(
    stream: &mut tokio_rustls::server::TlsStream<tokio::net::TcpStream>,
    error: ControlError,
    write_timeout: Duration,
) {
    let _ = send_error(stream, 0, error, write_timeout).await;
}

async fn shutdown_bounded(
    stream: &mut tokio_rustls::server::TlsStream<tokio::net::TcpStream>,
    write_timeout: Duration,
) {
    let _ = tokio::time::timeout(write_timeout, stream.shutdown()).await;
}

#[allow(clippy::too_many_arguments)]
async fn handle_connection(
    stream: tokio::net::TcpStream,
    acceptor: TlsAcceptor,
    host: Arc<ControlHost>,
    public: HostPublic,
    limits: ServerLimits,
    peer_ip: IpAddr,
    throttle: Arc<Mutex<Throttle>>,
    pre_auth: Arc<PreAuthSlot>,
    session_permits: Arc<Semaphore>,
) {
    let write_timeout = limits.write_timeout;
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
    // only the small pre-auth cap bounds the first frame: a Hello fits in a few KiB
    let first = match tokio::time::timeout(
        limits.hello_timeout,
        super::protocol::read_frame(&mut stream, PRE_AUTH_FRAME_BYTES),
    )
    .await
    {
        Err(_) => {
            log::debug!(target: "control", "connection closed: no Hello within the timeout");
            refuse(
                &mut stream,
                ControlError::new(
                    ControlErrorCode::Timeout,
                    "the hello was not received in time",
                ),
                write_timeout,
            )
            .await;
            shutdown_bounded(&mut stream, write_timeout).await;
            return;
        }
        Ok(Err(error)) => {
            refuse(&mut stream, error, write_timeout).await;
            shutdown_bounded(&mut stream, write_timeout).await;
            return;
        }
        Ok(Ok(None)) => return,
        Ok(Ok(Some(frame))) => frame,
    };
    let ControlFrame::Hello(hello) = first else {
        refuse(&mut stream, ControlError::unauthorized(), write_timeout).await;
        shutdown_bounded(&mut stream, write_timeout).await;
        return;
    };
    if hello.v != PROTOCOL_VERSION {
        refuse(
            &mut stream,
            ControlError::unsupported_version(),
            write_timeout,
        )
        .await;
        shutdown_bounded(&mut stream, write_timeout).await;
        return;
    }
    let Some((auth, session_permit, watch)) = authenticate(
        &hello,
        &host,
        &mut stream,
        AuthEnv {
            public: &public,
            peer_ip,
            throttle: &throttle,
            write_timeout,
            session_permits: &session_permits,
            pre_auth: &pre_auth,
        },
    )
    .await
    else {
        shutdown_bounded(&mut stream, write_timeout).await;
        return;
    };
    session(stream, host, limits, auth, session_permit, watch).await;
}

/// The answer while the paired devices cannot be read: the desktop tries again, where
/// `unauthorized` would have it ask the user to pair again.
fn store_unread() -> ControlError {
    log::warn!(target: "control", "the device store could not be read during authentication");
    ControlError::unavailable("the device store is unavailable")
}

/// The session's revoke watch, or the refusal of a device that is not paired with this token any
/// more.
/// The watch is there before the check, so a revoke (or a newer token's first use) that came after the
/// authentication is seen by one of the two. Asked before the desktop hears that it is in: from
/// then on it can be asked something at once.
async fn watch_paired(
    data_dir: &std::path::Path,
    auth: &SessionAuth,
) -> Result<devices::DeviceWatch, ControlError> {
    let watch = devices::watch(data_dir, &auth.device_id, &auth.token_hash);
    let dir = data_dir.to_path_buf();
    let (device, token_hash) = (auth.device_id.clone(), auth.token_hash.clone());
    let paired =
        tokio::task::spawn_blocking(move || devices::device_matches(&dir, &device, &token_hash))
            .await;
    match paired {
        Ok(Ok(true)) => Ok(watch),
        Ok(Ok(false)) => Err(ControlError::unauthorized()),
        _ => Err(store_unread()),
    }
}

/// Why a pairing attempt did not create a device: an auth failure (generic `unauthorized`, logged
/// with its reason and counted by the pairing throttle), the device cap, or a device-store
/// failure after the code verified (logged; the pairing code is restored so it stays usable).
enum PairFailure {
    Auth(String),
    /// Every session is in use: the code was right and stays usable.
    Busy,
    /// The pool closed the connection while its code was being checked: the code stays usable.
    Cut,
    Cap,
    Store(String),
}

/// Run the `Hello` authentication: send `Welcome` (token) or `PairIssued` (pairing code) and
/// return the authenticated session binding; on failure send the one generic `unauthorized`
/// refusal (auth/pairing failures; the cap and a device store that cannot be read or written stay
/// distinct) and return `None`. Only pairing-code
/// failures are counted by the per-peer throttle; a paired device with a valid token is never
/// refused because its address made pairing mistakes.
#[derive(Clone, Copy)]
struct AuthEnv<'a> {
    public: &'a HostPublic,
    peer_ip: IpAddr,
    throttle: &'a Arc<Mutex<Throttle>>,
    write_timeout: Duration,
    session_permits: &'a Arc<Semaphore>,
    pre_auth: &'a Arc<PreAuthSlot>,
}

async fn authenticate(
    hello: &super::protocol::Hello,
    host: &Arc<ControlHost>,
    stream: &mut tokio_rustls::server::TlsStream<tokio::net::TcpStream>,
    env: AuthEnv<'_>,
) -> Option<(SessionAuth, OwnedSemaphorePermit, devices::DeviceWatch)> {
    let AuthEnv {
        public,
        peer_ip,
        throttle,
        write_timeout,
        session_permits,
        pre_auth,
    } = env;
    let data_dir = host.data_dir_path().to_path_buf();
    match hello.auth() {
        Err(error) => {
            refuse(stream, error, write_timeout).await;
            None
        }
        Ok(super::protocol::HelloAuth::Token(token)) => {
            let token = token.to_string();
            let token_hash = devices::token_hash(&token);
            let dir = data_dir.clone();
            let device_id = hello.device_id.clone();
            let claimed = hello.replaced_ids.clone();
            let found = tokio::task::spawn_blocking(move || {
                devices::authenticate_as(&dir, &token, &device_id, &claimed)
            })
            .await
            .map_err(|_| "the device store did not finish".to_string());
            let record = match found {
                Ok(Ok(Some(record))) => record,
                Ok(Ok(None)) => {
                    refuse(stream, ControlError::unauthorized(), write_timeout).await;
                    return None;
                }
                _ => {
                    refuse(stream, store_unread(), write_timeout).await;
                    return None;
                }
            };
            // a session permit is taken only after the credential is verified (an
            // unauthenticated connection never consumes one of the 16 session slots)
            let Ok(permit) = Arc::clone(session_permits).try_acquire_owned() else {
                log::debug!(target: "control", "connection refused: the connection limit is reached");
                let _ = send_error(
                    stream,
                    0,
                    ControlError::unavailable("too many connections"),
                    write_timeout,
                )
                .await;
                return None;
            };
            if !pre_auth.leave() {
                return None;
            }
            let auth = SessionAuth {
                device_id: record.device_id,
                token_hash,
                persistent: hello.persistent,
            };
            let watch = match watch_paired(&data_dir, &auth).await {
                Ok(watch) => watch,
                Err(refusal) => {
                    refuse(stream, refusal, write_timeout).await;
                    return None;
                }
            };
            let welcome = ControlFrame::Welcome(Welcome {
                v: PROTOCOL_VERSION,
                host_id: public.host_id.clone(),
                host_name: public.host_name.clone(),
                host_version: public.host_version.clone(),
                device_id: public.device_id.clone(),
                paired: true,
            });
            if !write_frame_within(stream, &welcome, write_timeout).await {
                return None;
            }
            throttle.lock().record_success(peer_ip);
            Some((auth, permit, watch))
        }
        Ok(super::protocol::HelloAuth::PairCode(code)) => {
            if throttle.lock().is_blocked(peer_ip, Instant::now()) {
                log::debug!(target: "control", "pairing refused: too many failed pairing attempts");
                let _ = send_error(
                    stream,
                    0,
                    ControlError::unavailable("too many failed pairing attempts"),
                    write_timeout,
                )
                .await;
                return None;
            }
            if !crate::device::valid_id(&hello.device_id) {
                log::debug!(target: "control", "pairing refused: invalid device id");
                throttle.lock().record_failure(peer_ip, Instant::now());
                refuse(stream, ControlError::unauthorized(), write_timeout).await;
                return None;
            }
            let code = code.to_string();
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
            let token_hash = devices::token_hash(&token);
            let dir = data_dir.clone();
            let add_id = device_id.clone();
            let add_name = name;
            let add_token = token.clone();
            let permits = Arc::clone(session_permits);
            let slot = Arc::clone(pre_auth);
            let failures = Arc::clone(throttle);
            let paired = tokio::task::spawn_blocking(move || {
                let now = crate::features::recovery::now_ms();
                // counted here: this runs to its end also when the connection is cut meanwhile
                let refused = |why| {
                    failures.lock().record_failure(peer_ip, Instant::now());
                    Err(PairFailure::Auth(why))
                };
                let claim = match pairing::claim(&dir, &code, now) {
                    Ok(claim) => claim,
                    Err(why) => return refused(why),
                };
                // the permit comes between the verified code and the stored device: a wrong code
                // never takes one, and with none free nothing has been used up
                let Ok(permit) = permits.try_acquire_owned() else {
                    let _ = claim.restore();
                    return Err(PairFailure::Busy);
                };
                // from here to the delivered token (or its undo) the pairing is one piece: it is
                // out of the pool, or it was cut and changes nothing
                if !slot.leave() {
                    let _ = claim.restore();
                    return Err(PairFailure::Cut);
                }
                match devices::add(&dir, &add_id, &add_name, &add_token, now) {
                    Ok(added) => {
                        if claim.commit().is_err() {
                            log::warn!(
                                target: "control",
                                "the consumed pairing file could not be removed"
                            );
                        }
                        Ok((permit, added))
                    }
                    Err(e) if e == devices::CAP_ERROR => {
                        let _ = claim.restore();
                        Err(PairFailure::Cap)
                    }
                    Err(e) if e == devices::HOST_ID_ERROR => {
                        let _ = claim.restore();
                        refused(e)
                    }
                    Err(why) => {
                        let _ = claim.restore();
                        Err(PairFailure::Store(why))
                    }
                }
            })
            .await;
            let (permit, added) = match paired {
                Ok(Ok(done)) => done,
                Ok(Err(PairFailure::Cut)) => return None,
                Ok(Err(PairFailure::Busy)) => {
                    log::debug!(target: "control", "connection refused: the connection limit is reached");
                    let _ = send_error(
                        stream,
                        0,
                        ControlError::unavailable("too many connections"),
                        write_timeout,
                    )
                    .await;
                    return None;
                }
                Ok(Err(PairFailure::Auth(why))) => {
                    log::debug!(target: "control", "pairing refused: {why}");
                    refuse(stream, ControlError::unauthorized(), write_timeout).await;
                    return None;
                }
                Ok(Err(PairFailure::Cap)) => {
                    log::warn!(target: "control", "pairing refused: too many paired devices");
                    let _ = send_error(
                        stream,
                        0,
                        ControlError::unavailable("too many paired devices"),
                        write_timeout,
                    )
                    .await;
                    return None;
                }
                Ok(Err(PairFailure::Store(why))) => {
                    log::error!(
                        target: "control",
                        "the paired device could not be stored: {why}"
                    );
                    let _ = send_error(
                        stream,
                        0,
                        ControlError::internal("the device store is unavailable"),
                        write_timeout,
                    )
                    .await;
                    return None;
                }
                Err(_) => {
                    log::error!(target: "control", "the pairing task did not finish");
                    let _ = send_error(
                        stream,
                        0,
                        ControlError::internal("the device store is unavailable"),
                        write_timeout,
                    )
                    .await;
                    return None;
                }
            };
            let auth = SessionAuth {
                device_id,
                token_hash,
                persistent: false,
            };
            let watch = watch_paired(&data_dir, &auth).await;
            let watch = match watch {
                Ok(watch) => {
                    let issued = ControlFrame::PairIssued(PairIssued {
                        token,
                        device_id: public.device_id.clone(),
                    });
                    let delivered = write_frame_within(stream, &issued, write_timeout).await;
                    delivered.then_some(watch)
                }
                Err(refusal) => {
                    refuse(stream, refusal, write_timeout).await;
                    None
                }
            };
            let Some(watch) = watch else {
                // the token never arrived: no device that nobody can use, and a desktop that was
                // paired already keeps the token it has
                let undone =
                    tokio::task::spawn_blocking(move || devices::undo_add(&data_dir, added)).await;
                if !matches!(undone, Ok(Ok(()))) {
                    log::error!(target: "control", "a pairing that was not delivered could not be undone");
                }
                return None;
            };
            throttle.lock().record_success(peer_ip);
            Some((auth, permit, watch))
        }
    }
}

/// The host→desktop `Ask` hub (`ownership.request`, SPECs/server-mode-spec.md §4.3/§4.5): every
/// live authenticated session of a paired device id is kept (a persistent connection plus any
/// on-demand one-shot session), never overwriting another; an `Ask` goes to the device's
/// persistent session (only it answers `Ask` frames), and its `Reply { to: Ask }` is routed back
/// to the waiting caller by id. Closing a session fails the asks bound to that session at once.
/// Blocking callers run on their own thread (the gateway worker / control test), never inside
/// the async connection loop.
#[derive(Default)]
pub struct AskHub {
    next: std::sync::atomic::AtomicU64,
    next_session: std::sync::atomic::AtomicU64,
    sessions: Mutex<HashMap<String, Vec<AskSession>>>,
    pending: Mutex<HashMap<u64, PendingAsk>>,
}

struct AskSession {
    token: u64,
    persistent: bool,
    tx: mpsc::UnboundedSender<Outbound>,
}

/// One outstanding host `Ask`: its target device and session, plus the channel its outcome is
/// sent on.
struct PendingAsk {
    device_id: String,
    session: u64,
    tx: std::sync::mpsc::SyncSender<Result<serde_json::Value, ControlError>>,
}

/// Why an `Ask` to a paired desktop did not answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AskError {
    Offline,
    Timeout,
    Cancelled,
    Refused(String),
    Failed(String),
}

impl AskError {
    pub fn class(&self) -> &'static str {
        match self {
            Self::Offline | Self::Cancelled => "offline",
            Self::Timeout => "timeout",
            Self::Refused(_) => "refused",
            Self::Failed(_) => "failed",
        }
    }

    /// The wire form `Host::ask_device` hands the gateway: `offline`, `timeout` or
    /// `refused:<reason>`/`failed:<reason>`.
    pub fn to_host_error(&self) -> String {
        match self {
            Self::Offline | Self::Cancelled => "offline".into(),
            Self::Timeout => "timeout".into(),
            Self::Refused(reason) => format!("refused:{reason}"),
            Self::Failed(reason) => format!("failed:{reason}"),
        }
    }
}

impl AskHub {
    fn register(
        &self,
        device_id: &str,
        persistent: bool,
        tx: mpsc::UnboundedSender<Outbound>,
    ) -> u64 {
        let token = self.next_session.fetch_add(1, Ordering::SeqCst) + 1;
        self.sessions
            .lock()
            .entry(device_id.to_string())
            .or_default()
            .push(AskSession {
                token,
                persistent,
                tx,
            });
        token
    }

    fn unregister(&self, device_id: &str, token: u64) {
        // hold the sessions lock across the pending drain so a concurrent `ask` cannot insert
        // an entry for this closing session after the drain (lock order: sessions then pending)
        let mut sessions = self.sessions.lock();
        if let Some(slots) = sessions.get_mut(device_id) {
            slots.retain(|slot| slot.token != token);
            if slots.is_empty() {
                sessions.remove(device_id);
            }
        }
        let mut pending = self.pending.lock();
        let drained: Vec<u64> = pending
            .iter()
            .filter(|(_, p)| p.device_id == device_id && p.session == token)
            .map(|(id, _)| *id)
            .collect();
        for id in drained {
            if let Some(entry) = pending.remove(&id) {
                let _ = entry
                    .tx
                    .send(Err(ControlError::unavailable("the device is offline")));
            }
        }
    }

    /// The desktop `device_id` answered an Ask (`Reply { to: Ask, id }`). A reply from any other
    /// paired device is dropped, as is a late/unknown id; only the device the ask was sent to
    /// resolves it (the outer ask id already binds the ask to one chat).
    pub fn complete(&self, id: u64, device_id: &str, outcome: Result<rmpv::Value, ControlError>) {
        let mut pending = self.pending.lock();
        let Some(entry) = pending.get(&id) else {
            return;
        };
        if entry.device_id != device_id {
            log::debug!(target: "control", "ignored ask reply from another device");
            return;
        }
        let entry = pending.remove(&id).expect("pending entry present");
        drop(pending);
        let result = match outcome {
            Ok(value) => crate::ipc::protocol::value_to_json(&value)
                .ok_or_else(|| ControlError::internal("invalid ask reply")),
            Err(error) => Err(error),
        };
        let _ = entry.tx.send(result);
    }

    /// Ask the paired desktop `device_id` `cmd` with JSON `args`, waiting up to `timeout`.
    pub fn ask(
        &self,
        device_id: &str,
        cmd: &str,
        args: serde_json::Value,
        timeout: Duration,
    ) -> Result<serde_json::Value, AskError> {
        self.ask_cancellable(device_id, cmd, args, timeout, &|| false)
    }

    /// [`AskHub::ask`] whose wait is interruptible: `cancel` is polled in short slices; when it
    /// turns true the pending entry is dropped and the ask returns [`AskError::Cancelled`].
    pub fn ask_cancellable(
        &self,
        device_id: &str,
        cmd: &str,
        args: serde_json::Value,
        timeout: Duration,
        cancel: &dyn Fn() -> bool,
    ) -> Result<serde_json::Value, AskError> {
        let id = self.next.fetch_add(1, Ordering::SeqCst) + 1;
        let wire = crate::ipc::protocol::to_wire(&args)
            .map_err(|e| AskError::Failed(e.message.clone()))?;
        let frame = ControlFrame::Ask(ControlAsk {
            id,
            cmd: cmd.to_string(),
            args: wire,
        });
        let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
        // choose the device's persistent session and register the pending ask under the sessions
        // lock so a concurrent `unregister` either sees the ask or has already removed the slot
        let tx = {
            let sessions = self.sessions.lock();
            let slot = sessions
                .get(device_id)
                .and_then(|slots| slots.iter().rev().find(|s| s.persistent))
                .ok_or(AskError::Offline)?;
            self.pending.lock().insert(
                id,
                PendingAsk {
                    device_id: device_id.to_string(),
                    session: slot.token,
                    tx: reply_tx,
                },
            );
            slot.tx.clone()
        };
        if tx.send(Outbound::Ask { frame }).is_err() {
            self.pending.lock().remove(&id);
            return Err(AskError::Offline);
        }
        let deadline = Instant::now() + timeout;
        loop {
            if cancel() {
                self.pending.lock().remove(&id);
                return Err(AskError::Cancelled);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                self.pending.lock().remove(&id);
                return Err(AskError::Timeout);
            }
            let wait = remaining.min(Duration::from_millis(50));
            match reply_rx.recv_timeout(wait) {
                Ok(Ok(value)) => return Ok(value),
                Ok(Err(error)) => {
                    return if error.code == ControlErrorCode::Unavailable {
                        Err(AskError::Offline)
                    } else {
                        Err(AskError::Refused(error.message))
                    };
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    self.pending.lock().remove(&id);
                    return Err(AskError::Failed("the answer channel closed".into()));
                }
            }
        }
    }
}

struct Subscription {
    hub: Arc<crate::agent::follow::FollowHub>,
    hub_id: u64,
}

enum Outbound {
    Event {
        frame: ControlFrame,
        queue: Arc<FollowQueue>,
    },
    Lagged {
        server_id: u64,
        hub_id: u64,
        chat_id: String,
    },
    Ask {
        frame: ControlFrame,
    },
}

/// One spawned `Call`'s outcome, sent back to the session loop so the loop stays free to poll
/// follow events, host revocations and new frames while the call runs.
struct CallDone {
    id: u64,
    unsub: Option<u64>,
    outcome: Result<rmpv::Value, IpcError>,
}

/// The subscribe snapshot/subscription race gate: a subscriber registered before the snapshot is
/// taken buffers hub events until the snapshot's `afterSeq` is known, then drops the events the
/// snapshot already carries and lets later ones flow in order.
#[derive(Default)]
struct FollowGate {
    after: Option<u64>,
    buffered: Vec<crate::agent::events::AgentEventEnvelope>,
    /// The stream was replaced while the snapshot was under way, so the snapshot may be the old
    /// one's and its `afterSeq` says nothing about what is buffered.
    restarted: bool,
    /// More than [`FOLLOW_QUEUE_CAP`] events came before the snapshot did: they were dropped, so
    /// this stream does not go on for the follower.
    overflowed: bool,
    /// The snapshot under way may say of the chat what does not hold any more.
    snapshot_old: bool,
}

impl FollowGate {
    /// Buffer an event until the snapshot's `afterSeq` is known (at most [`FOLLOW_QUEUE_CAP`], as
    /// for a slow follower); once known, drop the events the snapshot already carries and let later
    /// ones through.
    fn admit(
        &mut self,
        env: crate::agent::events::AgentEventEnvelope,
    ) -> Option<crate::agent::events::AgentEventEnvelope> {
        match self.after {
            None => {
                if self.buffered.len() >= FOLLOW_QUEUE_CAP {
                    self.overflowed = true;
                    self.buffered = Vec::new();
                }
                if !self.overflowed {
                    self.buffered.push(env);
                }
                None
            }
            Some(after) if env.seq <= after => None,
            Some(_) => {
                self.after = Some(env.seq);
                Some(env)
            }
        }
    }

    /// The chat's next events belong to another stream. `true`: the follower has events of the
    /// old one, so it must read the note and subscribe again; `false`: it has none yet, or
    /// [`Self::activate`] will say so.
    fn restart(&mut self) -> bool {
        self.buffered.clear();
        self.overflowed = false;
        self.restarted = self.after.is_none();
        self.after.is_some_and(|after| after > 0)
    }

    /// What the snapshot says of the chat does not hold any more. `true`: the follower has it, so it
    /// must subscribe again; `false`: [`Self::activate`] will say so.
    fn refresh(&mut self) -> bool {
        self.snapshot_old = self.after.is_none();
        self.after.is_some()
    }

    /// The snapshot's `afterSeq` is known: keep only the buffered events after it, in order.
    /// `None`: the follower must read the note and subscribe again, as when [`Self::restart`]
    /// answers `true`: it got events of a stream that was replaced meanwhile, the
    /// buffer overflowed, or the snapshot is old already.
    fn activate(&mut self, after: u64) -> Option<Vec<crate::agent::events::AgentEventEnvelope>> {
        let buffered = std::mem::take(&mut self.buffered);
        self.after = Some(after);
        let replaced = std::mem::take(&mut self.restarted) && after > 0;
        let overflowed = std::mem::take(&mut self.overflowed);
        if overflowed || replaced || std::mem::take(&mut self.snapshot_old) {
            return None;
        }
        let kept: Vec<_> = buffered.into_iter().filter(|env| env.seq > after).collect();
        self.after = Some(kept.last().map_or(after, |env| env.seq));
        Some(kept)
    }
}

/// Activate the gate and flush its buffered events while holding the gate lock, so a live event
/// admitted by the hub sink can never overtake the buffered ones (a newer event waits on the
/// lock until the flush finishes, then flows in order). When the stream was replaced before the
/// snapshot came, nothing is flushed and `restarted` is called instead, under the same lock.
fn flush_follow_gate(
    gate: &Mutex<FollowGate>,
    after: u64,
    restarted: impl FnOnce(),
    mut emit: impl FnMut(crate::agent::events::AgentEventEnvelope),
) {
    let mut guard = gate.lock();
    match guard.activate(after) {
        Some(kept) => kept.into_iter().for_each(&mut emit),
        None => restarted(),
    }
}

/// A synthetic resync snapshot for a slow follower whose fresh `follow.subscribe` failed (note
/// deleted or handed off): the desktop maps the unsolicited `Subscribed` to a resync and reads
/// the note (or surfaces its read error) instead of staying silently live on a dead subscription.
fn resync_fallback_frame(server_id: u64, chat_id: &str) -> Option<ControlFrame> {
    let snapshot = FollowSnapshot {
        chat_id: chat_id.to_string(),
        owner_device_id: String::new(),
        owner_epoch: 0,
        summary: None,
        state: crate::agent::events::AgentSessionState::Ended,
        session_id: None,
        after_seq: 0,
        events: Vec::new(),
        resync: true,
        stream: None,
        open_cards: None,
        takes: Some(super::protocol::ChatTakes::not_known_now()),
    };
    crate::ipc::protocol::to_wire(&snapshot)
        .ok()
        .map(|snapshot| {
            ControlFrame::Subscribed(Subscribed {
                id: server_id,
                snapshot,
            })
        })
}

/// This follower's stream does not go on (it lagged, or the chat has a new stream): nothing more
/// is sent on it, and the session loop answers it with a resync, once.
fn drop_follower(
    out_tx: &mpsc::UnboundedSender<Outbound>,
    server_id: u64,
    dropped: &AtomicBool,
    hub_id: u64,
    chat_id: &str,
) {
    if !dropped.swap(true, Ordering::AcqRel) {
        let _ = out_tx.send(Outbound::Lagged {
            server_id,
            hub_id,
            chat_id: chat_id.to_string(),
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_follow_event(
    out_tx: &mpsc::UnboundedSender<Outbound>,
    server_id: u64,
    queue: &Arc<FollowQueue>,
    dropped: &AtomicBool,
    hub_id: u64,
    chat_id: &str,
    env: crate::agent::events::AgentEventEnvelope,
) {
    if dropped.load(Ordering::Acquire) {
        return;
    }
    if !queue.try_push() {
        drop_follower(out_tx, server_id, dropped, hub_id, chat_id);
        return;
    }
    let event = match crate::ipc::protocol::to_wire(&env.event) {
        Ok(value) => value,
        Err(_) => {
            queue.done();
            return;
        }
    };
    let frame = ControlFrame::Event(ControlEvent {
        id: server_id,
        seq: env.seq,
        event,
    });
    if out_tx
        .send(Outbound::Event {
            frame,
            queue: Arc::clone(queue),
        })
        .is_err()
    {
        queue.done();
    }
}

fn remove_subscription(subs: &mut HashMap<u64, Subscription>, id: u64) {
    if let Some(sub) = subs.remove(&id) {
        sub.hub.unsubscribe(sub.hub_id);
    }
}

/// Write one frame of a session; `false`: the peer is gone and the session ends. A frame that
/// cannot be encoded (it is over the cap) is the trouble of one call or one follow, not of the
/// connection: that id gets the error ([`too_large_answer`]) and everything else goes on.
async fn write_split_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    frame: &ControlFrame,
    timeout: Duration,
) -> bool {
    let encoded = super::protocol::encode_frame(frame).or_else(|error| {
        log::warn!(target: "control", "a {} frame could not be sent ({})", frame.tag(), error.code.as_str());
        match too_large_answer(frame, error) {
            Some(answer) => super::protocol::encode_frame(&answer),
            None => Ok(Vec::new()),
        }
    });
    let Ok(bytes) = encoded else {
        return false;
    };
    bytes.is_empty()
        || super::protocol::with_deadline(timeout, super::protocol::write_bytes(writer, &bytes))
            .await
            .is_ok()
}

/// What the id of a frame that cannot be sent is told instead: its call or its subscription
/// failed, or its follow has to read the note. `None`: nobody waits for it.
fn too_large_answer(frame: &ControlFrame, error: ControlError) -> Option<ControlFrame> {
    match frame {
        ControlFrame::Reply(Reply { id, to, .. }) => Some(ControlFrame::Reply(Reply {
            id: *id,
            to: *to,
            outcome: Err(error),
        })),
        ControlFrame::Subscribed(Subscribed { id, .. }) => Some(ControlFrame::Reply(Reply {
            id: *id,
            to: ReplyTo::Call,
            outcome: Err(error),
        })),
        ControlFrame::Event(ControlEvent { id, .. }) => resync_fallback_frame(*id, ""),
        _ => None,
    }
}

async fn send_split_error<W: AsyncWrite + Unpin>(
    writer: &mut W,
    id: u64,
    error: ControlError,
    timeout: Duration,
) -> bool {
    let reply = ControlFrame::Reply(Reply {
        id,
        to: ReplyTo::Call,
        outcome: Err(error),
    });
    write_split_frame(writer, &reply, timeout).await
}

async fn session(
    stream: TlsStream<tokio::net::TcpStream>,
    host: Arc<ControlHost>,
    limits: ServerLimits,
    auth: SessionAuth,
    _session_permit: OwnedSemaphorePermit,
    mut watch: devices::DeviceWatch,
) {
    let write_timeout = limits.write_timeout;
    // what this connection brings for a message is its own, and goes with it
    let host = Arc::new(host.for_session(limits.file_idle));
    let uploads = host.session_uploads();
    let (reader, mut writer) = tokio::io::split(stream);
    let mut reader = FrameReader::new(reader, MAX_CONTROL_FRAME_BYTES);
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Outbound>();
    let (call_done_tx, mut call_done_rx) = mpsc::unbounded_channel::<CallDone>();
    let mut call_tasks: JoinSet<()> = JoinSet::new();
    let ask_token = host
        .ask_hub()
        .register(&auth.device_id, auth.persistent, out_tx.clone());
    let mut subs: HashMap<u64, Subscription> = HashMap::new();
    let mut revoked = false;
    let mut in_flight_calls = 0usize;
    'session: loop {
        if watch.is_revoked() {
            log::debug!(target: "control", "connection closed: the device was revoked");
            revoked = true;
            break 'session;
        }
        // a `chat.file.put` that is answered comes by here, so this is the store as it is
        let files_idle_at = uploads.idle_at();
        let read = tokio::select! {
            _ = watch.changed() => {
                log::debug!(target: "control", "connection closed: the device was revoked");
                revoked = true;
                break 'session;
            }
            _ = tokio::time::sleep_until(files_idle_at.unwrap_or_else(tokio::time::Instant::now)),
                if files_idle_at.is_some() =>
            {
                uploads.drop_idle();
                continue;
            }
            out = out_rx.recv() => {
                match out {
                    Some(Outbound::Event { frame, queue }) => {
                        let ok = write_split_frame(&mut writer, &frame, write_timeout).await;
                        queue.done();
                        if !ok {
                            break 'session;
                        }
                    }
                    Some(Outbound::Ask { frame }) => {
                        if !write_split_frame(&mut writer, &frame, write_timeout).await {
                            break 'session;
                        }
                    }
                    Some(Outbound::Lagged { server_id, hub_id, chat_id }) => {
                        if subs.get(&server_id).is_some_and(|s| s.hub_id == hub_id) {
                            // Tell the client its follower lagged: a fresh resync snapshot with
                            // the host's head (forced by an unreachable after_seq) so it reads
                            // the note and resubscribes from there.
                            let args = crate::ipc::protocol::to_wire(&FollowSubscribeArgs {
                                chat_id: chat_id.clone(),
                                after_seq: Some(u64::MAX),
                                stream: None,
                            });
                            let snapshot = match args {
                                Ok(args) => {
                                    dispatch_call(&host, &auth.device_id, "follow.subscribe", args)
                                        .await
                                        .ok()
                                }
                                Err(_) => None,
                            };
                            remove_subscription(&mut subs, server_id);
                            // a failed fresh snapshot (note deleted/handed off) still answers
                            // with a synthetic resync snapshot so the desktop drops its dead
                            // subscription and reads the note (or surfaces the read error)
                            let frame = snapshot
                                .map(|snapshot| ControlFrame::Subscribed(Subscribed {
                                    id: server_id,
                                    snapshot,
                                }))
                                .or_else(|| resync_fallback_frame(server_id, &chat_id));
                            // the follower is told, or the session ends: the desktop connects
                            // again and asks from the seq it had
                            let Some(frame) = frame else { break 'session };
                            if !write_split_frame(&mut writer, &frame, write_timeout).await {
                                break 'session;
                            }
                        }
                    }
                    None => break 'session,
                }
                continue;
            }
            Some(done) = call_done_rx.recv() => {
                in_flight_calls = in_flight_calls.saturating_sub(1);
                if done.outcome.is_ok() {
                    if let Some(unsub) = done.unsub {
                        remove_subscription(&mut subs, unsub);
                    }
                }
                let reply = ControlFrame::Reply(Reply {
                    id: done.id,
                    to: ReplyTo::Call,
                    outcome: done.outcome.map_err(ControlError::from),
                });
                if !write_split_frame(&mut writer, &reply, write_timeout).await {
                    break 'session;
                }
                continue;
            }
            Some(joined) = call_tasks.join_next(), if !call_tasks.is_empty() => {
                if let Err(e) = joined {
                    if e.is_panic() {
                        log::error!(target: "control", "a command task panicked");
                    }
                }
                continue;
            }
            r = reader.next_within(limits.idle_timeout) => r,
        };
        let frame = match read {
            Err(_) => {
                log::debug!(target: "control", "connection closed: idle timeout");
                break;
            }
            Ok(Err(error)) => {
                let _ = send_split_error(&mut writer, 0, error, write_timeout).await;
                break;
            }
            Ok(Ok(None)) => break,
            Ok(Ok(Some(frame))) => frame,
        };
        // A revoked device ends on its next frame (any frame: Ping, Call, Subscribe or a stray
        // answer); the session is bound to the token hash it authenticated with, so a re-pair of
        // the same device id with a fresh token does not revive it.
        let dir = host.data_dir_path().to_path_buf();
        let device = auth.device_id.clone();
        let token_hash = auth.token_hash.clone();
        let paired = tokio::task::spawn_blocking(move || {
            devices::device_matches(&dir, &device, &token_hash)
        })
        .await;
        match paired {
            Ok(Ok(true)) => {}
            Ok(Ok(false)) => {
                let _ =
                    send_split_error(&mut writer, 0, ControlError::unauthorized(), write_timeout)
                        .await;
                break;
            }
            _ => {
                log::error!(target: "control", "the device store could not be read");
                let _ = send_split_error(
                    &mut writer,
                    0,
                    ControlError::internal("the device store is unavailable"),
                    write_timeout,
                )
                .await;
                break;
            }
        }
        let tag = frame.tag();
        match frame {
            ControlFrame::Ping(Ping { nonce }) => {
                if !write_split_frame(
                    &mut writer,
                    &ControlFrame::Pong(Pong { nonce }),
                    write_timeout,
                )
                .await
                {
                    break;
                }
            }
            ControlFrame::Call(Call { id, .. }) if in_flight_calls >= limits.max_calls => {
                let busy = ControlError::unavailable("too many calls in progress");
                if !send_split_error(&mut writer, id, busy, write_timeout).await {
                    break;
                }
            }
            ControlFrame::Call(Call { id, cmd, args }) => {
                // Spawn the call so this session keeps polling outbound follow events, host Ask
                // frames, revocations and new client frames while a long call (up to 700 s)
                // runs; its deadline and panic containment stay inside `dispatch_call`.
                let unsub_id = if cmd == "follow.unsubscribe" {
                    crate::ipc::protocol::from_wire::<FollowUnsubscribeArgs>(args.clone())
                        .ok()
                        .map(|a| a.id)
                } else {
                    None
                };
                let host_for_call = Arc::clone(&host);
                let device_id = auth.device_id.clone();
                let done_tx = call_done_tx.clone();
                in_flight_calls += 1;
                call_tasks.spawn(async move {
                    let outcome = dispatch_call(&host_for_call, &device_id, &cmd, args).await;
                    let _ = done_tx.send(CallDone {
                        id,
                        unsub: unsub_id,
                        outcome,
                    });
                });
            }
            ControlFrame::Subscribe(Subscribe { id, topic, args }) => {
                if topic != "follow" {
                    // Only follow exists; refuse explicitly on the same reply channel with a fixed
                    // message (never echoing the client topic).
                    let reply = ControlFrame::Reply(Reply {
                        id,
                        to: ReplyTo::Call,
                        outcome: Err(ControlError::new(
                            ControlErrorCode::UnknownCommand,
                            "no subscription topic",
                        )),
                    });
                    if !write_split_frame(&mut writer, &reply, write_timeout).await {
                        break;
                    }
                    continue;
                }
                let chat_id =
                    match crate::ipc::protocol::from_wire::<FollowSubscribeArgs>(args.clone()) {
                        Ok(a) => a.chat_id,
                        Err(_) => {
                            let reply = ControlFrame::Reply(Reply {
                                id,
                                to: ReplyTo::Call,
                                outcome: Err(ControlError::invalid_args(
                                    "invalid follow arguments",
                                )),
                            });
                            if !write_split_frame(&mut writer, &reply, write_timeout).await {
                                break;
                            }
                            continue;
                        }
                    };
                remove_subscription(&mut subs, id);
                let snapshot_value = if let Some(sessions) = host.control_chat_sessions() {
                    let hub = sessions.follow_hub();
                    let queue = Arc::new(FollowQueue::default());
                    let dropped = Arc::new(AtomicBool::new(false));
                    let hub_id_cell = Arc::new(std::sync::atomic::AtomicU64::new(0));
                    let gate = Arc::new(Mutex::new(FollowGate::default()));
                    let out_tx_sink = out_tx.clone();
                    let queue_sink = Arc::clone(&queue);
                    let dropped_sink = Arc::clone(&dropped);
                    let hub_id_sink = Arc::clone(&hub_id_cell);
                    let gate_sink = Arc::clone(&gate);
                    let chat_id_sink = chat_id.clone();
                    let sink: Sink = Arc::new(move |env| {
                        let Some(env) = gate_sink.lock().admit(env) else {
                            return;
                        };
                        emit_follow_event(
                            &out_tx_sink,
                            id,
                            &queue_sink,
                            &dropped_sink,
                            hub_id_sink.load(Ordering::Acquire),
                            &chat_id_sink,
                            env,
                        );
                    });
                    // register first, then take the snapshot: events published in between are
                    // buffered and dropped if the snapshot already carries them, or delivered
                    let over: StreamOver = {
                        let (out_tx, dropped) = (out_tx.clone(), Arc::clone(&dropped));
                        let (hub_id, gate) = (Arc::clone(&hub_id_cell), Arc::clone(&gate));
                        let chat_id = chat_id.clone();
                        Arc::new(move |why| {
                            let told = match why {
                                Over::Replaced => gate.lock().restart(),
                                Over::SnapshotOld => gate.lock().refresh(),
                            };
                            if told {
                                let hub_id = hub_id.load(Ordering::Acquire);
                                drop_follower(&out_tx, id, &dropped, hub_id, &chat_id);
                            }
                        })
                    };
                    let hub_id = hub.subscribe(&chat_id, sink, over);
                    hub_id_cell.store(hub_id, Ordering::Release);
                    let snapshot =
                        dispatch_call(&host, &auth.device_id, "follow.subscribe", args).await;
                    match snapshot {
                        Ok(value) => {
                            let after = crate::ipc::protocol::from_wire::<
                                super::protocol::FollowSnapshot,
                            >(value.clone())
                            .map(|s| s.after_seq)
                            .unwrap_or(0);
                            // hold the gate lock across the buffered flush so a newer event
                            // admitted by the hub sink cannot overtake the buffered ones
                            flush_follow_gate(
                                &gate,
                                after,
                                || drop_follower(&out_tx, id, &dropped, hub_id, &chat_id),
                                |env| {
                                    emit_follow_event(
                                        &out_tx, id, &queue, &dropped, hub_id, &chat_id, env,
                                    );
                                },
                            );
                            subs.insert(
                                id,
                                Subscription {
                                    hub: Arc::clone(&hub),
                                    hub_id,
                                },
                            );
                            value
                        }
                        Err(error) => {
                            hub.unsubscribe(hub_id);
                            let reply = ControlFrame::Reply(Reply {
                                id,
                                to: ReplyTo::Call,
                                outcome: Err(ControlError::from(error)),
                            });
                            if !write_split_frame(&mut writer, &reply, write_timeout).await {
                                break;
                            }
                            continue;
                        }
                    }
                } else {
                    match dispatch_call(&host, &auth.device_id, "follow.subscribe", args).await {
                        Ok(value) => value,
                        Err(error) => {
                            let reply = ControlFrame::Reply(Reply {
                                id,
                                to: ReplyTo::Call,
                                outcome: Err(ControlError::from(error)),
                            });
                            if !write_split_frame(&mut writer, &reply, write_timeout).await {
                                break;
                            }
                            continue;
                        }
                    }
                };
                let subscribed = ControlFrame::Subscribed(Subscribed {
                    id,
                    snapshot: snapshot_value,
                });
                if !write_split_frame(&mut writer, &subscribed, write_timeout).await {
                    break;
                }
            }
            ControlFrame::Unsubscribe(Unsubscribe { id }) => {
                remove_subscription(&mut subs, id);
            }
            ControlFrame::Reply(Reply {
                id,
                to: ReplyTo::Ask,
                outcome,
            }) => {
                host.ask_hub().complete(id, &auth.device_id, outcome);
            }
            ControlFrame::Reply(_)
            | ControlFrame::Pong(_)
            | ControlFrame::Event(_)
            | ControlFrame::Subscribed(_) => {
                // Stray/answer frames from the client are harmless no-ops (symmetric with the
                // client).
                log::debug!(target: "control", "ignored stray frame {tag}");
            }
            _ => {
                log::debug!(target: "control", "unexpected frame {tag}");
                let _ = send_split_error(
                    &mut writer,
                    0,
                    ControlError::bad_request("unexpected frame"),
                    write_timeout,
                )
                .await;
                break;
            }
        }
    }
    uploads.close();
    if revoked {
        // a revoke triggered by an in-flight call (the device revoking itself) still gets its
        // reply before the session closes; a long unrelated call only delays close by the brief
        // grace bound, never until the call's own deadline
        const REVOKE_REPLY_GRACE: Duration = Duration::from_millis(250);
        let grace_deadline = Instant::now() + REVOKE_REPLY_GRACE;
        while in_flight_calls > 0 {
            let remaining = grace_deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            match tokio::time::timeout(remaining, call_done_rx.recv()).await {
                Ok(Some(done)) => {
                    in_flight_calls = in_flight_calls.saturating_sub(1);
                    let reply = ControlFrame::Reply(Reply {
                        id: done.id,
                        to: ReplyTo::Call,
                        outcome: done.outcome.map_err(ControlError::from),
                    });
                    if !write_split_frame(&mut writer, &reply, write_timeout).await {
                        break;
                    }
                }
                _ => break,
            }
        }
        let _ = send_split_error(&mut writer, 0, ControlError::unauthorized(), write_timeout).await;
    }
    call_tasks.abort_all();
    for (_, sub) in subs.drain() {
        sub.hub.unsubscribe(sub.hub_id);
    }
    host.ask_hub().unregister(&auth.device_id, ask_token);
    let _ = tokio::time::timeout(write_timeout, writer.shutdown()).await;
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
    if endpoint.descriptor().vault == crate::ipc::registry::VaultRule::MustBeOpen
        && ctx.vault.as_ref().is_some_and(|v| !v.open)
    {
        return Err(IpcError::new(
            ErrorCode::VaultNotOpen,
            "the vault is not open in Writer",
        ));
    }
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

#[cfg(test)]
mod watch_tests {
    use super::*;

    #[tokio::test]
    async fn a_device_revoked_before_its_watch_exists_gets_no_session() {
        let dir = tempfile::tempdir().unwrap();
        let auth = |token: &str| SessionAuth {
            device_id: "desk-1".into(),
            token_hash: devices::token_hash(token),
            persistent: false,
        };
        devices::add(dir.path(), "desk-1", "Desk", "tok", 1).unwrap();
        assert!(watch_paired(dir.path(), &auth("tok")).await.is_ok());
        // between the authentication and the watch: paired again and the new token used, then
        // revoked
        devices::add(dir.path(), "desk-1", "Desk", "fresh", 2).unwrap();
        assert!(watch_paired(dir.path(), &auth("tok")).await.is_ok());
        devices::authenticate_as(dir.path(), "fresh", "desk-1", &[])
            .unwrap()
            .unwrap();
        assert!(watch_paired(dir.path(), &auth("tok")).await.is_err());
        let live = watch_paired(dir.path(), &auth("fresh")).await.unwrap();
        devices::revoke(dir.path(), "desk-1").unwrap();
        assert!(live.is_revoked());
        assert!(watch_paired(dir.path(), &auth("fresh")).await.is_err());
    }
}

#[cfg(test)]
mod subscribe_gate_tests {
    use super::FollowGate;
    use crate::agent::events::{AgentEvent, AgentEventEnvelope};

    fn env(seq: u64) -> AgentEventEnvelope {
        AgentEventEnvelope {
            chat_id: "chat-1".into(),
            seq,
            event: AgentEvent::Notice {
                text: format!("e{seq}"),
                lasting: false,
            },
        }
    }

    #[test]
    fn a_live_event_cannot_overtake_buffered_events_flushed_at_activation() {
        use super::flush_follow_gate;
        use parking_lot::Mutex;
        use std::sync::Arc;
        let gate = Arc::new(Mutex::new(FollowGate::default()));
        assert!(gate.lock().admit(env(1)).is_none());
        assert!(gate.lock().admit(env(2)).is_none());
        let (out_tx, out_rx) = std::sync::mpsc::channel();
        let gate_thread = Arc::clone(&gate);
        let out_thread = out_tx.clone();
        let mut live_thread = None;
        flush_follow_gate(
            &gate,
            0,
            || panic!("nothing restarted"),
            |e| {
                let _ = out_tx.send(e.seq);
                if e.seq == 1 {
                    let gate_thread = Arc::clone(&gate_thread);
                    let out_thread = out_thread.clone();
                    live_thread = Some(std::thread::spawn(move || {
                        let admitted = gate_thread.lock().admit(env(3));
                        if let Some(env) = admitted {
                            let _ = out_thread.send(env.seq);
                        }
                    }));
                }
            },
        );
        live_thread
            .expect("the live publish thread")
            .join()
            .unwrap();
        let seqs: Vec<u64> = out_rx.try_iter().collect();
        assert_eq!(seqs, vec![1, 2, 3]);
    }

    #[test]
    fn a_restart_before_activation_never_splices_the_new_stream_onto_the_old_one() {
        use super::flush_follow_gate;
        use parking_lot::Mutex;
        // the snapshot carried seq 5 of the old stream; the new one is already past that number
        let flushed = |after: u64| {
            let gate = Mutex::new(FollowGate::default());
            assert!(gate.lock().admit(env(6)).is_none());
            assert!(!gate.lock().restart(), "not known before the snapshot");
            for seq in 1..=8 {
                assert!(gate.lock().admit(env(seq)).is_none());
            }
            let (mut told, mut sent) = (false, Vec::new());
            flush_follow_gate(&gate, after, || told = true, |e| sent.push(e.seq));
            (told, sent)
        };
        assert_eq!(flushed(5), (true, vec![]));
        // a snapshot with nothing in it: the new stream is followed from its start
        assert_eq!(flushed(0), (false, (1..=8).collect()));
    }

    /// What the snapshot says can be out of date while it is under way, on a chat with no event too,
    /// and a new stream that comes after does not make it newer.
    #[test]
    fn an_old_snapshot_is_asked_for_again_whatever_it_carries() {
        use super::flush_follow_gate;
        use parking_lot::Mutex;
        for (after, replaced) in [(0, false), (0, true), (5, false)] {
            let gate = Mutex::new(FollowGate::default());
            assert!(!gate.lock().refresh(), "not known before the snapshot");
            if replaced {
                assert!(!gate.lock().restart());
            }
            let mut told = false;
            flush_follow_gate(&gate, after, || told = true, |_| panic!("nothing is sent"));
            assert!(told, "after {after}");
        }
        let mut gate = FollowGate::default();
        assert!(gate.activate(0).is_some());
        assert!(!gate.restart(), "it has read nothing of the old stream");
        assert!(gate.refresh(), "its snapshot is old all the same");
    }

    /// A snapshot that takes long never makes the host keep a whole turn in memory: at the cap the
    /// buffer goes and the follower is told to read the note, whatever its snapshot carried.
    #[test]
    fn a_buffer_at_its_cap_is_dropped_and_the_follower_is_told() {
        use super::{flush_follow_gate, FOLLOW_QUEUE_CAP};
        use parking_lot::Mutex;
        let cap = FOLLOW_QUEUE_CAP as u64;
        let filled = |events: u64| {
            let gate = Mutex::new(FollowGate::default());
            for seq in 1..=events {
                assert!(gate.lock().admit(env(seq)).is_none());
                assert!(gate.lock().buffered.len() <= FOLLOW_QUEUE_CAP);
            }
            gate
        };
        let flushed = |gate: &Mutex<FollowGate>, after: u64| {
            let (mut told, mut sent) = (false, Vec::new());
            flush_follow_gate(gate, after, || told = true, |e| sent.push(e.seq));
            (told, sent)
        };
        // as many as the cap are kept, and one more drops them all
        assert_eq!(flushed(&filled(cap), 0), (false, (1..=cap).collect()));
        for after in [0, 5] {
            let gate = filled(cap + 40);
            assert!(gate.lock().buffered.is_empty());
            assert_eq!(flushed(&gate, after), (true, vec![]), "after {after}");
        }
        // a new stream starts with an empty buffer, so it is followed from its start
        let gate = filled(cap + 1);
        assert!(!gate.lock().restart());
        assert!(gate.lock().admit(env(1)).is_none());
        assert_eq!(flushed(&gate, 0), (false, vec![1]));
    }

    #[test]
    fn events_before_the_snapshot_are_kept_if_newer_and_dropped_if_already_in_it() {
        let mut gate = FollowGate::default();
        assert!(gate.admit(env(1)).is_none());
        assert!(gate.admit(env(2)).is_none());
        // the snapshot carried seq 1; seq 2 arrived between snapshot and subscribe and must
        // still be delivered in order, while seq 1 is dropped as a duplicate
        let flushed: Vec<u64> = gate
            .activate(1)
            .unwrap()
            .into_iter()
            .map(|e| e.seq)
            .collect();
        assert_eq!(flushed, vec![2]);
        // after activation, events flow directly and duplicates are dropped
        assert!(gate.admit(env(1)).is_none());
        assert_eq!(gate.admit(env(3)).map(|e| e.seq), Some(3));
    }
}

#[cfg(test)]
mod ask_hub_tests {
    use super::*;
    use crate::ipc::protocol::to_wire;

    fn wire(value: serde_json::Value) -> rmpv::Value {
        to_wire(&value).expect("a wire value")
    }

    /// Registered sessions for devices A and B: B's reply (even with the right id) is dropped;
    /// A's reply resolves the ask.
    #[test]
    fn a_reply_resolves_only_the_ask_sent_to_that_device() {
        let hub = std::sync::Arc::new(AskHub::default());
        let (tx_a, mut rx_a) = mpsc::unbounded_channel();
        let (tx_b, _rx_b) = mpsc::unbounded_channel();
        hub.register("A", true, tx_a);
        hub.register("B", true, tx_b);
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let asker = std::sync::Arc::clone(&hub);
        std::thread::spawn(move || {
            let result = asker.ask(
                "A",
                "ownership.request",
                serde_json::json!({
                    "chatId": "chat-1",
                    "hostDeviceId": "host",
                    "requester": "host"
                }),
                Duration::from_secs(5),
            );
            let _ = done_tx.send(result);
        });
        let ask = loop {
            match rx_a.blocking_recv() {
                Some(Outbound::Ask {
                    frame: ControlFrame::Ask(ask),
                }) => break ask,
                Some(_) => continue,
                None => panic!("the ask channel closed"),
            }
        };
        // B tries to answer A's ask.
        hub.complete(
            ask.id,
            "B",
            Ok(wire(
                serde_json::json!({"accepted": false, "reason": "not mine"}),
            )),
        );
        assert!(
            done_rx.recv_timeout(Duration::from_millis(150)).is_err(),
            "another device's reply must not resolve the ask"
        );
        // A's reply resolves it.
        hub.complete(
            ask.id,
            "A",
            Ok(wire(serde_json::json!({
                "accepted": true,
                "markdown": "note",
                "epoch": 2
            }))),
        );
        let reply = done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("the ask resolves")
            .expect("accepted");
        assert_eq!(reply["accepted"], true);
        assert_eq!(reply["epoch"], 2);
    }

    /// Every live session per device is kept: a one-shot session registered after the
    /// persistent one never steals or erases the device's Ask target.
    #[test]
    fn a_one_shot_session_does_not_evict_the_persistent_ask_session() {
        let hub = std::sync::Arc::new(AskHub::default());
        let (tx_a, mut rx_a) = mpsc::unbounded_channel();
        let (tx_b, mut rx_b) = mpsc::unbounded_channel();
        let token_a = hub.register("dev", true, tx_a);
        let token_b = hub.register("dev", false, tx_b);
        // while the one-shot session is live the ask still goes to the persistent session
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let asker = std::sync::Arc::clone(&hub);
        std::thread::spawn(move || {
            let result = asker.ask(
                "dev",
                "ownership.request",
                serde_json::json!({"chatId": "c"}),
                Duration::from_secs(5),
            );
            let _ = done_tx.send(result);
        });
        let ask = loop {
            match rx_a.blocking_recv() {
                Some(Outbound::Ask {
                    frame: ControlFrame::Ask(ask),
                }) => break ask,
                Some(_) => continue,
                None => panic!("the persistent ask channel closed"),
            }
        };
        assert!(
            rx_b.try_recv().is_err(),
            "the one-shot session must never receive an Ask"
        );
        hub.complete(
            ask.id,
            "dev",
            Ok(wire(serde_json::json!({"accepted": true}))),
        );
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("the ask resolves")
            .expect("accepted");
        // closing the one-shot session removes only its own token: the persistent slot stays
        hub.unregister("dev", token_b);
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let asker = std::sync::Arc::clone(&hub);
        std::thread::spawn(move || {
            let result = asker.ask(
                "dev",
                "ownership.request",
                serde_json::json!({"chatId": "c"}),
                Duration::from_secs(5),
            );
            let _ = done_tx.send(result);
        });
        let ask = loop {
            match rx_a.blocking_recv() {
                Some(Outbound::Ask {
                    frame: ControlFrame::Ask(ask),
                }) => break ask,
                Some(_) => continue,
                None => panic!("the persistent ask channel closed after the one-shot left"),
            }
        };
        hub.complete(
            ask.id,
            "dev",
            Ok(wire(serde_json::json!({"accepted": true}))),
        );
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("the ask still resolves on the persistent session")
            .expect("accepted");
        let _ = token_a;
    }

    /// Closing the session an ask was sent to fails the pending ask at once (no wait for its deadline).
    #[test]
    fn unregistering_the_ask_session_fails_pending_asks_at_once() {
        let hub = std::sync::Arc::new(AskHub::default());
        let (tx, mut rx) = mpsc::unbounded_channel();
        let token = hub.register("dev", true, tx);
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let asker = std::sync::Arc::clone(&hub);
        std::thread::spawn(move || {
            let start = Instant::now();
            let result = asker.ask_cancellable(
                "dev",
                "ownership.request",
                serde_json::json!({"chatId": "c"}),
                crate::control::commands::OWNERSHIP_TAKE_TIMEOUT,
                &|| false,
            );
            let _ = done_tx.send((result, start.elapsed()));
        });
        let ask = loop {
            match rx.blocking_recv() {
                Some(Outbound::Ask {
                    frame: ControlFrame::Ask(ask),
                }) => break ask,
                Some(_) => continue,
                None => panic!("the ask channel closed"),
            }
        };
        let _ = ask;
        assert_eq!(hub.pending.lock().len(), 1);
        hub.unregister("dev", token);
        let (result, elapsed) = done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("the ask returns promptly when its session closes");
        assert_eq!(result.unwrap_err(), AskError::Offline);
        assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
        assert!(hub.pending.lock().is_empty(), "pending ask drained");
    }

    #[test]
    fn a_cancelled_ask_drops_its_pending_entry_and_returns() {
        let hub = std::sync::Arc::new(AskHub::default());
        let (tx_a, _rx_a) = mpsc::unbounded_channel();
        hub.register("A", true, tx_a);
        let cancelled = std::sync::Arc::new(AtomicBool::new(false));
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let asker = std::sync::Arc::clone(&hub);
        let flag = std::sync::Arc::clone(&cancelled);
        std::thread::spawn(move || {
            let start = Instant::now();
            let result = asker.ask_cancellable(
                "A",
                "ownership.request",
                serde_json::json!({"chatId": "chat-1"}),
                Duration::from_secs(5),
                &|| flag.load(Ordering::SeqCst),
            );
            let _ = done_tx.send((result, start.elapsed()));
        });
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(hub.pending.lock().len(), 1);
        cancelled.store(true, Ordering::SeqCst);
        let (result, elapsed) = done_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("the cancelled ask returns");
        assert_eq!(result.unwrap_err(), AskError::Cancelled);
        assert!(elapsed < Duration::from_secs(1));
        assert!(hub.pending.lock().is_empty(), "pending entry dropped");
    }
}

#[cfg(test)]
mod published_head_tests {
    use super::*;
    use crate::agent::events::AgentEvent;
    use crate::agent::session::HeldLog;

    /// A resync snapshot's `afterSeq` is the highest published seq: events queued in the outbox
    /// or held inside a blocked sink are not dropped by the new subscription's gate.
    #[test]
    fn resync_after_seq_excludes_unpublished_events_and_the_follower_keeps_them() {
        let event = |i: u32| AgentEvent::Notice {
            text: format!("e{i}"),
            lasting: false,
        };
        let held = HeldLog::new("chat-1", event(1));
        let log = &held.log;
        log.push(event(2));
        log.push(event(3));
        let (_, gap) = log.snapshot_with_gap(u64::MAX);
        assert!(gap, "a follower driven from beyond the log resyncs");
        let after = log.head();
        assert_eq!(after, 0, "unpublished events are not the head");
        let mut gate = FollowGate::default();
        assert!(gate.activate(after).unwrap().is_empty());
        held.release();
        let mut delivered = Vec::new();
        while delivered.len() < 3 {
            if let Some(env) = gate.admit(held.next()) {
                delivered.push(env.seq);
            }
        }
        assert_eq!(delivered, vec![1, 2, 3]);
        // an event counts as published once the sink has returned, a moment after it is received
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while log.head() < 3 && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert_eq!(log.head(), 3, "the published head catches up");
        log.close();
    }
}
