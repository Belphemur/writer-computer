//! The desktop's persistent control connection (`SPECs/server-mode-spec.md` §4.1, §4.4, §4.5):
//! one background thread per configured host owns an authenticated, pinned-TLS connection and
//! multiplexes typed calls, live follow subscriptions, pings and host `Ask`s (`ownership.request`).
//! The codec and TLS pinning are the shared control primitives (`control::client`/`protocol`); no
//! frame encoding is duplicated here.

use super::control::{parse_addrs, Resolver};
use crate::control::client::{Connected, ControlClient};
use crate::control::protocol::{
    self, Call, ControlError, ControlErrorCode, ControlFrame, Event as ControlEvent,
    FollowSnapshot, FollowSubscribeArgs, Pong, Reply, ReplyTo, Subscribe, Unsubscribe,
};
use crate::control::MAX_CONTROL_FRAME_BYTES;
use crate::features::scope::Spawner;
use crate::ipc::protocol::{to_wire, value_to_json};
use parking_lot::Mutex;
use serde::de::DeserializeOwned;
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

/// A pushed follow event (`server:follow-event` on the desktop).
#[derive(Debug, Clone)]
pub struct FollowEventNotice {
    pub host_id: String,
    pub subscription_id: u64,
    pub seq: u64,
    /// The exact `AgentEvent` JSON shape of the shared event contract.
    pub event: serde_json::Value,
}

/// A resync snapshot (`server:follow-resync`): reconnect, a gap or a slow-follower drop. The
/// desktop reads the note (`chat.read`) when `resync` is true and resumes from `after_seq`.
#[derive(Debug, Clone)]
pub struct FollowResyncNotice {
    pub host_id: String,
    pub subscription_id: u64,
    pub snapshot: serde_json::Value,
    pub resync: bool,
}

/// What the connection tells the feature layer; the Tauri glue turns these into events.
pub trait ConnectionObserver: Send + Sync {
    fn connected(&self, host_id: &str, host_name: &str);
    fn disconnected(&self, host_id: &str);
    /// The host refused the device token; the connection does not retry (pair again).
    fn refused(&self, host_id: &str);
    fn event(&self, notice: FollowEventNotice);
    fn resync(&self, notice: FollowResyncNotice);
}

/// Answers a host `Ask` (`ownership.request`): returns the JSON reply value.
pub trait AskHandler: Send + Sync {
    fn answer(
        &self,
        command: &str,
        args: serde_json::Value,
    ) -> Result<serde_json::Value, ControlError>;
}

/// The immutable connection target (secrets are never formatted by `Debug`).
#[derive(Clone)]
pub struct PersistentConfig {
    pub host_id: String,
    /// The host's `device.rs` id (`writer-chat-owner`), the only owner id an
    /// `ownership.request` Ask from this connection may name.
    pub host_device_id: String,
    pub address: String,
    pub pin: String,
    pub device_id: String,
    pub device_name: String,
    pub token: String,
    pub connect_timeout: Duration,
    pub call_timeout: Duration,
    pub write_timeout: Duration,
    pub ping_interval: Duration,
    /// How long the host may be silent (it answers every ping, also while it runs a long call)
    /// before the connection counts as dead.
    pub read_timeout: Duration,
    pub backoff_base: Duration,
    pub backoff_max: Duration,
}

impl std::fmt::Debug for PersistentConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PersistentConfig")
            .field("host_id", &self.host_id)
            .field("host_device_id", &self.host_device_id)
            .field("address", &self.address)
            .field("pin", &"<redacted>")
            .field("device_id", &self.device_id)
            .field("device_name", &self.device_name)
            .field("token", &"<redacted>")
            .finish_non_exhaustive()
    }
}

impl PersistentConfig {
    /// Whether both reach the same host in the same name, whatever their timings.
    fn same_target(&self, other: &Self) -> bool {
        let target = |c: &Self| {
            [
                &c.host_id,
                &c.host_device_id,
                &c.address,
                &c.pin,
                &c.device_id,
                &c.token,
            ]
            .map(String::clone)
        };
        target(self) == target(other)
    }

    /// Production timings: reconnect backoff 1 s -> 60 s, ping every 30 s (90 s server idle),
    /// bounded writes (10 s), 20 s default calls.
    pub fn production(
        host_id: impl Into<String>,
        host_device_id: impl Into<String>,
        address: impl Into<String>,
        pin: impl Into<String>,
        device_id: impl Into<String>,
        device_name: impl Into<String>,
        token: impl Into<String>,
    ) -> Self {
        Self {
            host_id: host_id.into(),
            host_device_id: host_device_id.into(),
            address: address.into(),
            pin: pin.into(),
            device_id: device_id.into(),
            device_name: device_name.into(),
            token: token.into(),
            connect_timeout: Duration::from_secs(10),
            call_timeout: Duration::from_secs(20),
            write_timeout: Duration::from_secs(10),
            ping_interval: Duration::from_secs(30),
            // two unanswered pings and some slack
            read_timeout: Duration::from_secs(75),
            backoff_base: Duration::from_secs(1),
            backoff_max: Duration::from_secs(60),
        }
    }
}

/// When a call may leave.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    /// As soon as there is a connection, until the caller's deadline.
    Connected,
    /// On the connection there is, or never.
    Now,
}

enum Command {
    Call {
        when: When,
        cmd: String,
        args: rmpv::Value,
        /// The caller's deadline, stamped when the command was enqueued: never re-armed at
        /// dequeue, so a call the caller already gave up on is dropped instead of executed later.
        expires_at: Instant,
        reply: SyncSender<Result<rmpv::Value, ControlError>>,
    },
    Subscribe {
        chat_id: String,
        after_seq: Option<u64>,
        stream: Option<String>,
        created: Instant,
        reply: SyncSender<Result<(u64, rmpv::Value), ControlError>>,
    },
    Unsubscribe {
        local_id: u64,
        reply: SyncSender<Result<(), ControlError>>,
    },
    Shutdown,
}

struct Subscription {
    chat_id: String,
    /// `None` until the first snapshot pins the host's seq (a `from_now` subscribe reconnects
    /// with no `after_seq` while it is still unknown).
    after_seq: Option<u64>,
    /// The host stream `after_seq` counts in, sent back when subscribing again.
    stream: Option<String>,
    wire_id: Option<u64>,
}

impl Subscription {
    /// The host's snapshot is where this subscription continues from.
    fn pin(&mut self, snapshot: &rmpv::Value) {
        self.after_seq = Some(snapshot_after_seq(snapshot).unwrap_or(0));
        self.stream = value_to_json(snapshot)
            .and_then(|json| json.get("stream")?.as_str().map(str::to_string));
    }
}

struct PendingCall {
    reply: SyncSender<Result<rmpv::Value, ControlError>>,
    expires_at: std::time::Instant,
}

enum PendingSubscribe {
    Initial {
        local_id: u64,
        reply: SyncSender<Result<(u64, rmpv::Value), ControlError>>,
    },
    Resubscribe {
        local_id: u64,
    },
}

struct Conn {
    reader: protocol::FrameReader<
        tokio::io::ReadHalf<tokio_rustls::client::TlsStream<tokio::net::TcpStream>>,
    >,
    writer: tokio::io::WriteHalf<tokio_rustls::client::TlsStream<tokio::net::TcpStream>>,
    next_id: u64,
    pending_calls: HashMap<u64, PendingCall>,
    pending_subscribes: HashMap<u64, PendingSubscribe>,
}

impl Conn {
    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }
}

/// One host's persistent connection. Methods are synchronous (called on blocking threads) and
/// route to the background runtime thread; the connection reconnects with backoff and
/// re-subscribes live follows from their last applied seq.
pub struct PersistentClient {
    config: PersistentConfig,
    tx: UnboundedSender<Command>,
    call_timeout: Duration,
    connected: Arc<AtomicBool>,
    done: Arc<(Mutex<bool>, parking_lot::Condvar)>,
}

impl std::fmt::Debug for PersistentClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PersistentClient")
            .field("host_id", &self.config.host_id)
            .finish_non_exhaustive()
    }
}

impl PersistentClient {
    /// Spawn the background connection thread (lazy I/O starts at once; a failure reconnects).
    pub fn start(
        config: PersistentConfig,
        observer: Arc<dyn ConnectionObserver>,
        asker: Arc<dyn AskHandler>,
        spawner: Spawner,
    ) -> Result<Arc<Self>, String> {
        Self::start_with(config, observer, asker, spawner, parse_addrs)
    }

    /// [`Self::start`] with the name lookup given (a stalled one in a test).
    fn start_with(
        config: PersistentConfig,
        observer: Arc<dyn ConnectionObserver>,
        asker: Arc<dyn AskHandler>,
        spawner: Spawner,
        resolver: Resolver,
    ) -> Result<Arc<Self>, String> {
        if config.host_id.is_empty() || config.address.is_empty() {
            return Err("the host connection needs an id and an address".into());
        }
        let (tx, rx) = unbounded_channel();
        let kept = config.clone();
        let call_timeout = config.call_timeout;
        let connected = Arc::new(AtomicBool::new(false));
        let connected_bg = Arc::clone(&connected);
        let done = Arc::new((Mutex::new(false), parking_lot::Condvar::new()));
        let done_bg = Arc::clone(&done);
        let child_spawner = spawner.clone();
        spawner
            .spawn("server-control", move |_scope_token| {
                if let Err(e) = super::control::block_on(run_connection(
                    config,
                    observer,
                    asker,
                    rx,
                    connected_bg,
                    child_spawner,
                    resolver,
                )) {
                    log::error!(target: "server", "{e}");
                }
                let mut finished = done_bg.0.lock();
                *finished = true;
                done_bg.1.notify_all();
            })
            .map_err(|_| "the control connection thread did not start".to_string())?;
        Ok(Arc::new(Self {
            config: kept,
            tx,
            call_timeout,
            connected,
            done,
        }))
    }

    /// Whether this client is the one `config` asks for.
    pub fn serves(&self, config: &PersistentConfig) -> bool {
        self.config.same_target(config)
    }

    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Acquire)
    }

    /// Send one control call over the persistent connection and wait for its answer.
    #[cfg(test)]
    pub fn call(
        &self,
        cmd: &str,
        args: rmpv::Value,
        timeout: Option<Duration>,
    ) -> Result<rmpv::Value, ControlError> {
        self.call_when(When::Connected, cmd, args, timeout)
    }

    /// One call that leaves `when` it may. An error of one that is known never to have left is marked
    /// [`ControlError::unsent`].
    fn call_when(
        &self,
        when: When,
        cmd: &str,
        args: rmpv::Value,
        timeout: Option<Duration>,
    ) -> Result<rmpv::Value, ControlError> {
        let timeout = timeout.unwrap_or(self.call_timeout);
        let expires_at = Instant::now() + timeout;
        let (tx, rx) = sync_channel(1);
        self.tx
            .send(Command::Call {
                when,
                cmd: cmd.to_string(),
                args,
                expires_at,
                reply: tx,
            })
            .map_err(|_| ControlError::unavailable("the control connection is closed").unsent())?;
        match rx.recv_timeout(timeout) {
            Ok(result) => result,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(ControlError::new(
                ControlErrorCode::Timeout,
                "the host did not answer in time",
            )),
            Err(_) => Err(ControlError::unavailable(
                "the control connection is closed",
            )),
        }
    }

    /// Typed call helper.
    pub fn call_typed<T: DeserializeOwned, A: Serialize>(
        &self,
        cmd: &str,
        args: Option<&A>,
        timeout: Option<Duration>,
    ) -> Result<T, ControlError> {
        self.call_typed_when(When::Connected, cmd, args, timeout)
    }

    pub fn call_typed_when<T: DeserializeOwned, A: Serialize>(
        &self,
        when: When,
        cmd: &str,
        args: Option<&A>,
        timeout: Option<Duration>,
    ) -> Result<T, ControlError> {
        let value = match args {
            Some(args) => to_wire(args).map_err(|e| ControlError::from(e).unsent())?,
            None => rmpv::Value::Map(Vec::new()),
        };
        let reply = self.call_when(when, cmd, value, timeout)?;
        crate::features::server::control::decode_reply(reply).map_err(|_| {
            ControlError::new(
                ControlErrorCode::Internal,
                "the host's answer could not be read",
            )
        })
    }

    /// Subscribe to a chat's live follow: returns the local subscription id and the snapshot.
    /// `stream` is the one `after_seq` counts in, as the last snapshot named it.
    pub fn subscribe(
        &self,
        chat_id: &str,
        after_seq: Option<u64>,
        stream: Option<String>,
    ) -> Result<(u64, FollowSnapshot), ControlError> {
        let (tx, rx) = sync_channel(1);
        self.tx
            .send(Command::Subscribe {
                chat_id: chat_id.to_string(),
                after_seq,
                stream,
                created: Instant::now(),
                reply: tx,
            })
            .map_err(|_| ControlError::unavailable("the control connection is closed"))?;
        match rx.recv_timeout(self.call_timeout) {
            Ok(Ok((id, value))) => {
                let snapshot: FollowSnapshot = crate::ipc::protocol::from_wire(value)
                    .map_err(|_| ControlError::internal("the follow snapshot is invalid"))?;
                Ok((id, snapshot))
            }
            Ok(Err(e)) => Err(e),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(ControlError::new(
                ControlErrorCode::Timeout,
                "the host did not answer in time",
            )),
            Err(_) => Err(ControlError::unavailable(
                "the control connection is closed",
            )),
        }
    }

    /// Stop one live follow subscription.
    pub fn unsubscribe(&self, local_id: u64) -> Result<(), ControlError> {
        let (tx, rx) = sync_channel(1);
        self.tx
            .send(Command::Unsubscribe {
                local_id,
                reply: tx,
            })
            .map_err(|_| ControlError::unavailable("the control connection is closed"))?;
        match rx.recv_timeout(self.call_timeout) {
            Ok(result) => result,
            Err(_) => Ok(()),
        }
    }

    /// Ask the connection thread to stop without waiting for it.
    pub fn signal_shutdown(&self) {
        let _ = self.tx.send(Command::Shutdown);
    }

    /// Wait until the connection thread has finished, bounded by one shared deadline.
    pub fn wait_shutdown_until(&self, deadline: std::time::Instant) {
        let mut finished = self.done.0.lock();
        while !*finished {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                break;
            }
            let _ = self.done.1.wait_for(&mut finished, left);
        }
    }

    /// Close the connection thread (idempotent).
    pub fn shutdown(&self) {
        self.signal_shutdown();
        self.wait_shutdown_until(std::time::Instant::now() + Duration::from_secs(5));
    }
}

impl Drop for PersistentClient {
    fn drop(&mut self) {
        let _ = self.tx.send(Command::Shutdown);
    }
}

async fn write_frame(
    writer: &mut tokio::io::WriteHalf<tokio_rustls::client::TlsStream<tokio::net::TcpStream>>,
    frame: &ControlFrame,
    timeout: Duration,
) -> Result<(), ControlError> {
    protocol::with_deadline(timeout, protocol::write_frame(writer, frame)).await
}

/// Expire pending calls past the caller's deadline, answering `Timeout` and dropping the entry
/// so a host that never answers cannot grow `pending_calls` unboundedly.
fn expire_pending_calls(pending: &mut HashMap<u64, PendingCall>) {
    let now = std::time::Instant::now();
    let expired: Vec<u64> = pending
        .iter()
        .filter(|(_, p)| p.expires_at <= now)
        .map(|(id, _)| *id)
        .collect();
    for id in expired {
        if let Some(p) = pending.remove(&id) {
            let _ = p.reply.send(Err(ControlError::new(
                ControlErrorCode::Timeout,
                "the host did not answer in time",
            )));
        }
    }
}

fn fail_all_pending(
    pending_calls: &mut HashMap<u64, PendingCall>,
    pending_subscribes: &mut HashMap<u64, PendingSubscribe>,
    subs: &mut HashMap<u64, Subscription>,
    message: &str,
) {
    for (_, p) in pending_calls.drain() {
        let _ = p.reply.send(Err(ControlError::unavailable(message)));
    }
    for (_, p) in pending_subscribes.drain() {
        match p {
            PendingSubscribe::Initial { local_id, reply } => {
                // the initial subscribe never landed: forget the local subscription so a
                // reconnect cannot resubscribe to a caller that already got the error
                subs.remove(&local_id);
                let _ = reply.send(Err(ControlError::unavailable(message)));
            }
            PendingSubscribe::Resubscribe { local_id } => {
                if let Some(sub) = subs.get_mut(&local_id) {
                    sub.wire_id = None;
                }
            }
        }
    }
}

async fn connect_once(
    config: &PersistentConfig,
    resolver: Resolver,
) -> Result<(Conn, protocol::Welcome), ControlError> {
    let deadline = tokio::time::Instant::now() + config.connect_timeout;
    let addrs = super::control::resolve_addrs_within(resolver, &config.address, deadline).await?;
    let hello = super::control::token_hello(&config.device_id, &config.device_name, &config.token)
        .persistent();
    let connected =
        crate::features::server::control::connect_any(&addrs, &config.pin, hello, deadline).await?;
    let Connected::Welcome { client, welcome } = connected else {
        return Err(ControlError::new(
            ControlErrorCode::Unauthorized,
            "the host did not accept the device token",
        ));
    };
    let io = ControlClient::into_io(client);
    Ok((
        Conn {
            reader: protocol::FrameReader::new(io.reader, MAX_CONTROL_FRAME_BYTES),
            writer: io.writer,
            next_id: 1,
            pending_calls: HashMap::new(),
            pending_subscribes: HashMap::new(),
        },
        welcome,
    ))
}

fn snapshot_after_seq(snapshot: &rmpv::Value) -> Option<u64> {
    value_to_json(snapshot).and_then(|json| json.get("afterSeq").and_then(|v| v.as_u64()))
}

fn snapshot_resync(snapshot: &rmpv::Value) -> bool {
    value_to_json(snapshot)
        .and_then(|json| json.get("resync").and_then(|v| v.as_bool()))
        .unwrap_or(false)
}

fn snapshot_json(snapshot: &rmpv::Value) -> serde_json::Value {
    value_to_json(snapshot).unwrap_or(serde_json::Value::Null)
}

/// A host-shaped resync snapshot for a resubscribe the host refused, or for a follow whose client
/// ended: there is no fresh host snapshot, so the observer reads the note and subscribes again (or surfaces the read error)
/// from the last applied seq.
fn refused_resubscribe_snapshot(
    chat_id: &str,
    host_device_id: &str,
    after_seq: Option<u64>,
) -> serde_json::Value {
    to_wire(&FollowSnapshot {
        chat_id: chat_id.to_string(),
        owner_device_id: host_device_id.to_string(),
        owner_epoch: 0,
        summary: None,
        state: crate::agent::events::AgentSessionState::Idle,
        session_id: None,
        after_seq: after_seq.unwrap_or(0),
        events: Vec::new(),
        resync: true,
        stream: None,
    })
    .map(|v| snapshot_json(&v))
    .unwrap_or(serde_json::Value::Null)
}

/// The next subscription id, one count for every client of this run: a window may end a follow after
/// its client was replaced, and that id must never be a follow of the next one.
static NEXT_SUBSCRIPTION: AtomicU64 = AtomicU64::new(1);

enum Ended {
    Lost,
    Shutdown,
}

/// Drop queued commands whose deadline has passed before they are sent: a subscription the
/// caller already gave up on must never register or send a wire subscription, and a call the
/// caller was told timed out must never reach the host (`Timeout` for a live waiter).
fn prune_expired_commands(queue: &mut VecDeque<Command>, call_timeout: Duration) {
    let now = Instant::now();
    let mut kept = VecDeque::with_capacity(queue.len());
    while let Some(cmd) = queue.pop_front() {
        match cmd {
            Command::Subscribe { created, reply, .. } if created.elapsed() >= call_timeout => {
                let _ = reply.send(Err(ControlError::new(
                    ControlErrorCode::Timeout,
                    "the host did not answer in time",
                )));
            }
            Command::Call {
                reply, expires_at, ..
            } if expires_at <= now => {
                let _ = reply.send(Err(ControlError::new(
                    ControlErrorCode::Timeout,
                    "the host did not answer in time",
                )
                .unsent()));
            }
            other => kept.push_back(other),
        }
    }
    *queue = kept;
}

#[allow(clippy::too_many_arguments)]
async fn connected_loop(
    mut conn: Conn,
    config: &PersistentConfig,
    observer: &Arc<dyn ConnectionObserver>,
    asker: &Arc<dyn AskHandler>,
    rx: &mut UnboundedReceiver<Command>,
    queued: &mut VecDeque<Command>,
    subs: &mut HashMap<u64, Subscription>,
    spawner: &Spawner,
) -> Ended {
    let host_id = config.host_id.clone();
    prune_expired_commands(queued, config.call_timeout);
    let (ask_tx, mut ask_rx) = unbounded_channel::<ControlFrame>();
    let mut ping = tokio::time::interval(config.ping_interval);
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // re-subscribe every live subscription from its last applied seq (or from now while the
    // first snapshot never pinned one)
    for (local_id, sub) in subs.iter_mut() {
        let wire_id = conn.alloc_id();
        let args = match to_wire(&FollowSubscribeArgs {
            chat_id: sub.chat_id.clone(),
            after_seq: sub.after_seq,
            stream: sub.stream.clone(),
        }) {
            Ok(a) => a,
            Err(_) => continue,
        };
        if write_frame(
            &mut conn.writer,
            &ControlFrame::Subscribe(Subscribe {
                id: wire_id,
                topic: "follow".into(),
                args,
            }),
            config.write_timeout,
        )
        .await
        .is_err()
        {
            fail_all_pending(
                &mut conn.pending_calls,
                &mut conn.pending_subscribes,
                subs,
                "the connection closed",
            );
            return Ended::Lost;
        }
        conn.pending_subscribes.insert(
            wire_id,
            PendingSubscribe::Resubscribe {
                local_id: *local_id,
            },
        );
        sub.wire_id = Some(wire_id);
    }
    loop {
        expire_pending_calls(&mut conn.pending_calls);
        // process queued commands before waiting for new ones; an expired subscribe or call is
        // dropped before it can reach the wire
        prune_expired_commands(queued, config.call_timeout);
        let queued_cmd = queued.pop_front();
        let cmd = match queued_cmd {
            Some(cmd) => cmd,
            None => {
                let call_deadline = conn.pending_calls.values().map(|p| p.expires_at).min();
                tokio::select! {
                    maybe = rx.recv() => match maybe {
                        Some(cmd) => cmd,
                        None => return Ended::Shutdown,
                    },
                    maybe_frame = ask_rx.recv() => {
                        if let Some(frame) = maybe_frame {
                            if write_frame(&mut conn.writer, &frame, config.write_timeout).await.is_err() {
                                fail_all_pending(&mut conn.pending_calls, &mut conn.pending_subscribes, subs, "the connection closed");
                                return Ended::Lost;
                            }
                        }
                        continue;
                    }
                    _ = ping.tick() => {
                        let id = conn.alloc_id();
                        if write_frame(&mut conn.writer, &ControlFrame::Ping(protocol::Ping { nonce: id }), config.write_timeout).await.is_err() {
                            fail_all_pending(&mut conn.pending_calls, &mut conn.pending_subscribes, subs, "the connection closed");
                            return Ended::Lost;
                        }
                        continue;
                    }
                    _ = async {
                        match call_deadline {
                            Some(at) => tokio::time::sleep_until(tokio::time::Instant::from_std(at)).await,
                            None => std::future::pending::<()>().await,
                        }
                    } => {
                        expire_pending_calls(&mut conn.pending_calls);
                        continue;
                    }
                    frame = conn.reader.next_within(config.read_timeout) => {
                        let frame = match frame {
                            Err(_) => {
                                fail_all_pending(&mut conn.pending_calls, &mut conn.pending_subscribes, subs, "the host stopped answering");
                                return Ended::Lost;
                            }
                            Ok(Err(_)) => {
                                fail_all_pending(&mut conn.pending_calls, &mut conn.pending_subscribes, subs, "the connection closed");
                                return Ended::Lost;
                            }
                            Ok(Ok(None)) => {
                                fail_all_pending(&mut conn.pending_calls, &mut conn.pending_subscribes, subs, "the connection closed");
                                return Ended::Lost;
                            }
                            Ok(Ok(Some(frame))) => frame,
                        };
                        match frame {
                            ControlFrame::Reply(Reply { id, to: ReplyTo::Call, outcome }) => {
                                let outcome = outcome.map_err(ControlError::answered);
                                if let Some(p) = conn.pending_calls.remove(&id) {
                                    let _ = p.reply.send(outcome);
                                } else if let Some(pending) = conn.pending_subscribes.remove(&id) {
                                    match pending {
                                        PendingSubscribe::Initial { local_id, reply } => {
                                            subs.remove(&local_id);
                                            let _ = reply
                                                .send(outcome.map(|_| (0, rmpv::Value::Nil)));
                                        }
                                        PendingSubscribe::Resubscribe { local_id } => {
                                            // the resubscribe failed: drop the dead local
                                            // subscription and tell the observer to read/resubscribe
                                            if let Some(sub) = subs.remove(&local_id) {
                                                let snapshot = refused_resubscribe_snapshot(
                                                    &sub.chat_id,
                                                    &config.host_device_id,
                                                    sub.after_seq,
                                                );
                                                observer.resync(FollowResyncNotice {
                                                    host_id: host_id.clone(),
                                                    subscription_id: local_id,
                                                    snapshot,
                                                    resync: true,
                                                });
                                            }
                                        }
                                    }
                                }
                            }
                            ControlFrame::Reply(Reply { id, to: ReplyTo::Ask, outcome }) => {
                                let _ = (id, outcome);
                            }
                            ControlFrame::Subscribed(protocol::Subscribed { id, snapshot }) => {
                                match conn.pending_subscribes.remove(&id) {
                                    Some(PendingSubscribe::Initial { local_id, reply }) => {
                                        if let Some(sub) = subs.get_mut(&local_id) {
                                            sub.pin(&snapshot);
                                        }
                                        if reply.send(Ok((local_id, snapshot))).is_err() {
                                            // the caller timed out while the host was answering:
                                            // drop the subscription and tell the host
                                            subs.remove(&local_id);
                                            let _ = write_frame(
                                                &mut conn.writer,
                                                &ControlFrame::Unsubscribe(Unsubscribe { id }),
                                                config.write_timeout,
                                            )
                                            .await;
                                        }
                                    }
                                    Some(PendingSubscribe::Resubscribe { local_id }) => {
                                        if let Some(sub) = subs.get_mut(&local_id) {
                                            sub.pin(&snapshot);
                                        }
                                        let resync = snapshot_resync(&snapshot);
                                        observer.resync(FollowResyncNotice {
                                            host_id: host_id.clone(),
                                            subscription_id: local_id,
                                            snapshot: snapshot_json(&snapshot),
                                            resync,
                                        });
                                    }
                                    None => {
                                        // an unsolicited Subscribed for an active wire id (the
                                        // host dropped a slow follower and sent a fresh resync
                                        // snapshot): surface it as a resync so the pane reads the
                                        // note and resubscribes from the snapshot's afterSeq
                                        let local = subs
                                            .iter()
                                            .find(|(_, s)| s.wire_id == Some(id))
                                            .map(|(local, _)| *local);
                                        if let Some(local_id) = local {
                                            if let Some(sub) = subs.get_mut(&local_id) {
                                                sub.pin(&snapshot);
                                            }
                                            observer.resync(FollowResyncNotice {
                                                host_id: host_id.clone(),
                                                subscription_id: local_id,
                                                snapshot: snapshot_json(&snapshot),
                                                resync: true,
                                            });
                                        }
                                    }
                                }
                            }
                            ControlFrame::Event(ControlEvent { id, seq, event }) => {
                                // find the local subscription whose current wire id is `id`
                                let local = subs
                                    .iter()
                                    .find(|(_, s)| s.wire_id == Some(id))
                                    .map(|(local, _)| *local);
                                if let Some(local_id) = local {
                                    let gap = subs.get(&local_id).is_some_and(|sub| {
                                        seq > sub.after_seq.unwrap_or(0).saturating_add(1)
                                    });
                                    if gap {
                                        // resubscribe from the last applied seq (never from the
                                        // skipping event's seq); drop the old wire subscription first
                                        let old_wire =
                                            subs.get(&local_id).and_then(|sub| sub.wire_id);
                                        if let Some(old) = old_wire {
                                            let _ = write_frame(
                                                &mut conn.writer,
                                                &ControlFrame::Unsubscribe(Unsubscribe { id: old }),
                                                config.write_timeout,
                                            )
                                            .await;
                                        }
                                        if let Some(sub) = subs.get_mut(&local_id) {
                                            let wire_id = conn.alloc_id();
                                            if let Ok(args) = to_wire(&FollowSubscribeArgs {
                                                chat_id: sub.chat_id.clone(),
                                                after_seq: sub.after_seq,
                                                stream: sub.stream.clone(),
                                            }) {
                                                if write_frame(
                                                    &mut conn.writer,
                                                    &ControlFrame::Subscribe(Subscribe {
                                                        id: wire_id,
                                                        topic: "follow".into(),
                                                        args,
                                                    }),
                                                    config.write_timeout,
                                                )
                                                .await
                                                .is_ok()
                                                {
                                                    conn.pending_subscribes.insert(
                                                        wire_id,
                                                        PendingSubscribe::Resubscribe { local_id },
                                                    );
                                                    sub.wire_id = Some(wire_id);
                                                }
                                            }
                                        }
                                    } else {
                                        if let Some(sub) = subs.get_mut(&local_id) {
                                            if sub.after_seq.is_none_or(|after| seq > after) {
                                                sub.after_seq = Some(seq);
                                            }
                                        }
                                        observer.event(FollowEventNotice {
                                            host_id: host_id.clone(),
                                            subscription_id: local_id,
                                            seq,
                                            event: value_to_json(&event)
                                                .unwrap_or(serde_json::Value::Null),
                                        });
                                    }
                                }
                            }
                            ControlFrame::Ping(protocol::Ping { nonce }) => {
                                if write_frame(&mut conn.writer, &ControlFrame::Pong(Pong { nonce }), config.write_timeout).await.is_err() {
                                    fail_all_pending(
                                        &mut conn.pending_calls,
                                        &mut conn.pending_subscribes,
                                        subs,
                                        "the connection closed",
                                    );
                                    return Ended::Lost;
                                }
                            }
                            ControlFrame::Ask(protocol::Ask { id, cmd, args }) => {
                                let asker = Arc::clone(asker);
                                let tx = ask_tx.clone();
                                let args_json = value_to_json(&args).unwrap_or(serde_json::Value::Null);
                                let _ = spawner.spawn("server-ask", move |_| {
                                    let outcome = asker.answer(&cmd, args_json).and_then(|value| {
                                        to_wire(&value).map_err(ControlError::from)
                                    });
                                    let frame = ControlFrame::Reply(Reply {
                                        id,
                                        to: ReplyTo::Ask,
                                        outcome,
                                    });
                                    let _ = tx.send(frame);
                                });
                            }
                            // the reader counted it as a sign of life
                            ControlFrame::Pong(_) => {}
                            other => {
                                log::debug!(target: "control", "ignoring stray control frame {}", other.tag());
                            }
                        }
                        continue;
                    }
                }
            }
        };
        match cmd {
            Command::Shutdown => return Ended::Shutdown,
            Command::Call {
                when: _,
                cmd,
                args,
                expires_at,
                reply,
            } => {
                if expires_at <= std::time::Instant::now() {
                    let _ = reply.send(Err(ControlError::new(
                        ControlErrorCode::Timeout,
                        "the host did not answer in time",
                    )
                    .unsent()));
                    continue;
                }
                let id = conn.alloc_id();
                conn.pending_calls
                    .insert(id, PendingCall { reply, expires_at });
                if write_frame(
                    &mut conn.writer,
                    &ControlFrame::Call(Call { id, cmd, args }),
                    config.write_timeout,
                )
                .await
                .is_err()
                {
                    fail_all_pending(
                        &mut conn.pending_calls,
                        &mut conn.pending_subscribes,
                        subs,
                        "the connection closed",
                    );
                    return Ended::Lost;
                }
            }
            Command::Subscribe {
                chat_id,
                after_seq,
                stream,
                created,
                reply,
            } => {
                if created.elapsed() >= config.call_timeout {
                    let _ = reply.send(Err(ControlError::new(
                        ControlErrorCode::Timeout,
                        "the host did not answer in time",
                    )));
                    continue;
                }
                let local_id = NEXT_SUBSCRIPTION.fetch_add(1, Ordering::Relaxed);
                let wire_id = conn.alloc_id();
                let args = match to_wire(&FollowSubscribeArgs {
                    chat_id: chat_id.clone(),
                    after_seq,
                    stream: stream.clone(),
                }) {
                    Ok(a) => a,
                    Err(e) => {
                        let _ = reply.send(Err(ControlError::from(e)));
                        continue;
                    }
                };
                subs.insert(
                    local_id,
                    Subscription {
                        chat_id,
                        after_seq,
                        stream,
                        wire_id: Some(wire_id),
                    },
                );
                conn.pending_subscribes
                    .insert(wire_id, PendingSubscribe::Initial { local_id, reply });
                if write_frame(
                    &mut conn.writer,
                    &ControlFrame::Subscribe(Subscribe {
                        id: wire_id,
                        topic: "follow".into(),
                        args,
                    }),
                    config.write_timeout,
                )
                .await
                .is_err()
                {
                    fail_all_pending(
                        &mut conn.pending_calls,
                        &mut conn.pending_subscribes,
                        subs,
                        "the connection closed",
                    );
                    return Ended::Lost;
                }
            }
            Command::Unsubscribe { local_id, reply } => {
                let removed = subs.remove(&local_id);
                if let Some(sub) = &removed {
                    if let Some(wire) = sub.wire_id {
                        if write_frame(
                            &mut conn.writer,
                            &ControlFrame::Unsubscribe(Unsubscribe { id: wire }),
                            config.write_timeout,
                        )
                        .await
                        .is_err()
                        {
                            let _ = reply.send(Ok(()));
                            fail_all_pending(
                                &mut conn.pending_calls,
                                &mut conn.pending_subscribes,
                                subs,
                                "the connection closed",
                            );
                            return Ended::Lost;
                        }
                    }
                }
                let _ = reply.send(Ok(()));
            }
        }
    }
}

/// What a command that arrives while no connection is up asks of the connection thread.
#[derive(PartialEq, Eq)]
enum Offline {
    Stop,
    Goon,
}

/// Takes one command while no connection is up: a call or a subscribe waits in the bounded
/// queue, a call that is for now is refused and an unsubscribe is done, both at once.
fn take_offline(
    cmd: Option<Command>,
    queue: &mut VecDeque<Command>,
    subs: &mut HashMap<u64, Subscription>,
    call_timeout: Duration,
) -> Offline {
    match cmd {
        None | Some(Command::Shutdown) => return Offline::Stop,
        Some(Command::Unsubscribe { local_id, reply }) => {
            subs.remove(&local_id);
            let _ = reply.send(Ok(()));
        }
        Some(
            cmd @ Command::Call {
                when: When::Now, ..
            },
        ) => {
            let why = "The server is not connected. Nothing was sent.";
            fail_command(cmd, &ControlError::unavailable(why));
        }
        Some(cmd) => {
            prune_expired_commands(queue, call_timeout);
            if queue.len() >= 256 {
                // bounded offline queue: refuse the oldest caller rather than grow
                if let Some(oldest) = queue.pop_front() {
                    fail_command(oldest, &ControlError::unavailable("the host is offline"));
                }
            }
            queue.push_back(cmd);
        }
    }
    Offline::Goon
}

/// Answers the waiting caller of a command that will not be sent.
fn fail_command(cmd: Command, error: &ControlError) {
    match cmd {
        Command::Call { reply, .. } => {
            let _ = reply.send(Err(error.clone().unsent()));
        }
        Command::Subscribe { reply, .. } => {
            let _ = reply.send(Err(error.clone()));
        }
        Command::Unsubscribe { reply, .. } => {
            let _ = reply.send(Ok(()));
        }
        Command::Shutdown => {}
    }
}

/// The host refused the device token: no attempt can succeed until the desktop is paired again
/// (which replaces this client), so every caller is told that at once.
async fn refuse_until_stopped(rx: &mut UnboundedReceiver<Command>, queue: &mut VecDeque<Command>) {
    let error = ControlError::new(
        ControlErrorCode::Unauthorized,
        "This server no longer knows this computer. Pair it again.",
    );
    for cmd in queue.drain(..) {
        fail_command(cmd, &error);
    }
    while let Some(cmd) = rx.recv().await {
        if matches!(cmd, Command::Shutdown) {
            return;
        }
        fail_command(cmd, &error);
    }
}

/// How soon after a failed attempt a waiting call or subscribe may start the next one, whatever
/// the backoff of idle retries.
const WANTED_RETRY: Duration = Duration::from_secs(1);

/// `backoff` less up to a quarter of it, by `random`: desktops that lost the same host do not all
/// come back in the same instant.
fn jittered(backoff: Duration, random: u8) -> Duration {
    backoff - backoff.mul_f64(f64::from(random) / 255.0 / 4.0)
}

async fn run_connection(
    config: PersistentConfig,
    observer: Arc<dyn ConnectionObserver>,
    asker: Arc<dyn AskHandler>,
    mut rx: UnboundedReceiver<Command>,
    connected: Arc<AtomicBool>,
    spawner: Spawner,
    resolver: Resolver,
) {
    let host_id = config.host_id.clone();
    let mut subs: HashMap<u64, Subscription> = HashMap::new();
    let mut queue: VecDeque<Command> = VecDeque::new();
    let mut backoff = config.backoff_base;
    // when the last attempt or connection ended, and how long an idle retry waits after it
    let mut pause: Option<(tokio::time::Instant, Duration)> = None;
    let mut last_failure: Option<ControlErrorCode> = None;

    'run: loop {
        while let Some((ended_at, delay)) = pause {
            prune_expired_commands(&mut queue, config.call_timeout);
            let wait = if queue.is_empty() {
                delay
            } else {
                delay.min(WANTED_RETRY)
            };
            tokio::select! {
                cmd = rx.recv() => {
                    if take_offline(cmd, &mut queue, &mut subs, config.call_timeout) == Offline::Stop {
                        break 'run;
                    }
                }
                _ = tokio::time::sleep_until(ended_at + wait) => break,
            }
        }
        let attempt = connect_once(&config, resolver);
        tokio::pin!(attempt);
        let outcome = loop {
            tokio::select! {
                done = &mut attempt => break done,
                cmd = rx.recv() => {
                    if take_offline(cmd, &mut queue, &mut subs, config.call_timeout) == Offline::Stop {
                        break 'run;
                    }
                }
            }
        };
        match outcome {
            Ok((conn, welcome)) => {
                backoff = config.backoff_base;
                last_failure = None;
                connected.store(true, Ordering::Release);
                observer.connected(&host_id, &welcome.host_name);
                let ended = connected_loop(
                    conn, &config, &observer, &asker, &mut rx, &mut queue, &mut subs, &spawner,
                )
                .await;
                connected.store(false, Ordering::Release);
                match ended {
                    Ended::Shutdown => break 'run,
                    Ended::Lost => {
                        observer.disconnected(&host_id);
                        // carry live subscriptions over; their wire id is cleared
                        for sub in subs.values_mut() {
                            sub.wire_id = None;
                        }
                    }
                }
            }
            Err(e) if crate::features::server::control::token_refused(&e) => {
                log::warn!(target: "server", "the server refused this computer's pairing");
                observer.refused(&host_id);
                refuse_until_stopped(&mut rx, &mut queue).await;
                break 'run;
            }
            Err(e) => {
                // once per kind of failure: a host that stays off adds no line a minute
                if last_failure != Some(e.code) {
                    last_failure = Some(e.code);
                    log::info!(
                        target: "server",
                        "connecting to the server failed ({})",
                        e.code.as_str()
                    );
                }
            }
        }
        pause = Some((
            tokio::time::Instant::now(),
            jittered(backoff, uuid::Uuid::new_v4().as_bytes()[0]),
        ));
        backoff = (backoff * 2).min(config.backoff_max);
    }
    // wake anyone still waiting when the thread ends
    let closed = ControlError::unavailable("the control connection is closed");
    for cmd in queue.drain(..) {
        fail_command(cmd, &closed);
    }
    // The follows end with this client (the desktop was paired again, the address changed): each is
    // told to start over, which it does on the client that replaces this one. None replaces it when
    // this feature stops or the app quits; the pane, of the Agent feature that is still on, ends
    // its follow when the `agentRemoteChats` entry goes.
    if !spawner.token().is_cancelled() {
        for (subscription_id, sub) in subs {
            observer.resync(FollowResyncNotice {
                host_id: host_id.clone(),
                subscription_id,
                snapshot: refused_resubscribe_snapshot(
                    &sub.chat_id,
                    &config.host_device_id,
                    sub.after_seq,
                ),
                resync: true,
            });
        }
    }
    connected.store(false, Ordering::Release);
    observer.disconnected(&host_id);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control;
    use std::sync::Mutex as StdMutex;

    #[derive(Default)]
    struct Recorder {
        events: StdMutex<Vec<(u64, u64, serde_json::Value)>>,
        resyncs: StdMutex<Vec<(u64, bool)>>,
        connected: StdMutex<Vec<String>>,
        refused: StdMutex<usize>,
    }

    impl ConnectionObserver for Recorder {
        fn connected(&self, _host_id: &str, host_name: &str) {
            self.connected.lock().unwrap().push(host_name.to_string());
        }
        fn disconnected(&self, _host_id: &str) {}
        fn refused(&self, _host_id: &str) {
            *self.refused.lock().unwrap() += 1;
        }
        fn event(&self, notice: FollowEventNotice) {
            self.events
                .lock()
                .unwrap()
                .push((notice.subscription_id, notice.seq, notice.event));
        }
        fn resync(&self, notice: FollowResyncNotice) {
            self.resyncs
                .lock()
                .unwrap()
                .push((notice.subscription_id, notice.resync));
        }
    }

    struct EchoAsk;

    impl AskHandler for EchoAsk {
        fn answer(
            &self,
            command: &str,
            args: serde_json::Value,
        ) -> Result<serde_json::Value, ControlError> {
            if command == "ownership.request" {
                Ok(serde_json::json!({
                    "accepted": true,
                    "markdown": "handed off",
                    "epoch": 4,
                    "argsSeen": args.get("chatId").cloned().unwrap_or(serde_json::Value::Null)
                }))
            } else {
                Err(ControlError::unknown_command())
            }
        }
    }

    /// A call that is for now does not wait for a connection: it is refused at once as one that never
    /// left, and nothing of it stays to be sent. Another one waits.
    #[test]
    fn a_call_for_now_is_never_queued() {
        let (mut queue, mut subs) = (VecDeque::new(), HashMap::new());
        let limit = Duration::from_secs(30);
        let mut offline = |when| {
            let (reply, answer) = sync_channel(1);
            let call = Command::Call {
                when,
                cmd: "secrets.import".into(),
                args: rmpv::Value::Nil,
                expires_at: Instant::now() + limit,
                reply,
            };
            take_offline(Some(call), &mut queue, &mut subs, limit);
            (answer.try_recv().ok(), queue.len())
        };
        let (answer, queued) = offline(When::Now);
        let error = answer.unwrap().unwrap_err();
        assert_eq!(
            error.message,
            "The server is not connected. Nothing was sent."
        );
        assert!(!error.may_be_done() && queued == 0);
        let (answer, queued) = offline(When::Connected);
        assert!(answer.is_none() && queued == 1);
    }

    #[test]
    fn config_debug_redacts_the_pin_and_token() {
        let config = PersistentConfig::production(
            "h1",
            "host-device",
            "127.0.0.1:1",
            "PIN-SENTINEL",
            "d1",
            "Desk",
            "TOKEN-SENTINEL",
        );
        let debug = format!("{config:?}");
        assert!(!debug.contains("PIN-SENTINEL"));
        assert!(!debug.contains("TOKEN-SENTINEL"));
        assert!(debug.contains("<redacted>"));
    }

    /// A tiny in-process TLS control server driving the persistent client through its public
    /// API: auth, a Call reply, Subscribe snapshot + pushed Event, Ask round-trip, reconnect, and
    /// unsubscribe.
    #[test]
    fn persistent_client_multiplexes_calls_subscriptions_asks_and_reconnect() {
        let dir = tempfile::tempdir().unwrap();
        let identity = {
            let _g = crate::device::lock_globals();
            crate::control::identity::load_or_create(dir.path()).unwrap()
        };
        let pin = identity.pin.clone();
        let host_id = identity.host_id.clone();
        let server_cfg =
            crate::control::tls::server_config(&identity.cert_der, &identity.key_der).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let ask_reply = Arc::new(StdMutex::new(None::<serde_json::Value>));
        let ask_reply_server = Arc::clone(&ask_reply);
        let ask_reply_inside = Arc::clone(&ask_reply);
        let server_host_id = host_id.clone();
        let (shutdown_tx, shutdown_rx) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                let acceptor = tokio_rustls::TlsAcceptor::from(server_cfg);
                let mut conn_no = 0usize;
                loop {
                    if shutdown_rx.try_recv().is_ok() {
                        break;
                    }
                    let accepted =
                        tokio::time::timeout(Duration::from_millis(100), listener.accept()).await;
                    let Ok(Ok((tcp, _))) = accepted else {
                        continue;
                    };
                    conn_no += 1;
                    let stream = acceptor.accept(tcp).await.unwrap();
                    let (mut reader, mut writer) = tokio::io::split(stream);
                    let first = protocol::read_frame(&mut reader, MAX_CONTROL_FRAME_BYTES)
                        .await
                        .unwrap()
                        .unwrap();
                    let ControlFrame::Hello(hello) = first else {
                        panic!("expected hello");
                    };
                    assert_eq!(hello.token.as_deref(), Some("test-token"));
                    protocol::write_frame(
                        &mut writer,
                        &ControlFrame::Welcome(protocol::Welcome {
                            v: control::PROTOCOL_VERSION,
                            host_id: server_host_id.clone(),
                            host_name: "Unit Host".into(),
                            host_version: "1".into(),
                            device_id: "host-device".into(),
                            paired: true,
                        }),
                    )
                    .await
                    .unwrap();
                    let mut conn_open = true;
                    while conn_open {
                        if shutdown_rx.try_recv().is_ok() {
                            return;
                        }
                        let frame = match tokio::time::timeout(
                            Duration::from_millis(200),
                            protocol::read_frame(&mut reader, MAX_CONTROL_FRAME_BYTES),
                        )
                        .await
                        {
                            Err(_) => continue,
                            Ok(Err(_)) => break,
                            Ok(Ok(None)) => break,
                            Ok(Ok(Some(frame))) => frame,
                        };
                        match frame {
                            ControlFrame::Call(Call { id, cmd, args }) => {
                                let outcome = if cmd == "host.info" {
                                    Err(ControlError::unavailable("too many calls are running"))
                                } else {
                                    let reply = match cmd.as_str() {
                                        "chat.read" => to_wire(&serde_json::json!({
                                            "markdown": format!(
                                                "read:{}",
                                                crate::ipc::protocol::value_to_json(&args)
                                                    .and_then(|j| j
                                                        .get("chatId")
                                                        .and_then(|v| v.as_str())
                                                        .map(str::to_string))
                                                    .unwrap_or_default()
                                            )
                                        }))
                                        .unwrap(),
                                        _ => rmpv::Value::Map(vec![]),
                                    };
                                    Ok(reply)
                                };
                                protocol::write_frame(
                                    &mut writer,
                                    &ControlFrame::Reply(Reply {
                                        id,
                                        to: ReplyTo::Call,
                                        outcome,
                                    }),
                                )
                                .await
                                .unwrap();
                            }
                            ControlFrame::Subscribe(Subscribe { id, topic, args }) => {
                                assert_eq!(topic, "follow");
                                let parsed: FollowSubscribeArgs =
                                    crate::ipc::protocol::from_value(args).unwrap();
                                let after_seq = parsed.after_seq.unwrap_or(0);
                                let snapshot = to_wire(&serde_json::json!({
                                    "chatId": parsed.chat_id,
                                    "ownerDeviceId": "host-device",
                                    "ownerEpoch": 1,
                                    "state": "idle",
                                    "afterSeq": after_seq,
                                    "events": [],
                                    "resync": parsed.after_seq.is_some()
                                }))
                                .unwrap();
                                protocol::write_frame(
                                    &mut writer,
                                    &ControlFrame::Subscribed(protocol::Subscribed {
                                        id,
                                        snapshot,
                                    }),
                                )
                                .await
                                .unwrap();
                                let seq = after_seq + 1;
                                let event = to_wire(&serde_json::json!({
                                    "type": "notice",
                                    "text": if conn_no == 1 { "pushed" } else { "after reconnect" },
                                    "lasting": false
                                }))
                                .unwrap();
                                protocol::write_frame(
                                    &mut writer,
                                    &ControlFrame::Event(ControlEvent { id, seq, event }),
                                )
                                .await
                                .unwrap();
                                if conn_no == 1 {
                                    let ask = ControlFrame::Ask(protocol::Ask {
                                        id: 77,
                                        cmd: "ownership.request".into(),
                                        args: rmpv::Value::Map(vec![(
                                            rmpv::Value::String("chatId".into()),
                                            rmpv::Value::String("chat-1".into()),
                                        )]),
                                    });
                                    protocol::write_frame(&mut writer, &ask).await.unwrap();
                                    // wait for the desktop's Ask reply before dropping the
                                    // connection to force the reconnect path
                                    loop {
                                        match tokio::time::timeout(
                                            Duration::from_millis(800),
                                            protocol::read_frame(
                                                &mut reader,
                                                MAX_CONTROL_FRAME_BYTES,
                                            ),
                                        )
                                        .await
                                        {
                                            Ok(Ok(Some(ControlFrame::Reply(Reply {
                                                id: 77,
                                                to: ReplyTo::Ask,
                                                outcome,
                                            })))) => {
                                                let Ok(value) = outcome else {
                                                    panic!("ask failed");
                                                };
                                                *ask_reply_server.lock().unwrap() =
                                                    Some(value_to_json(&value).unwrap());
                                                break;
                                            }
                                            Ok(Ok(Some(_))) => {}
                                            _ => break,
                                        }
                                    }
                                    conn_open = false;
                                }
                            }
                            ControlFrame::Ping(protocol::Ping { nonce }) => {
                                protocol::write_frame(
                                    &mut writer,
                                    &ControlFrame::Pong(Pong { nonce }),
                                )
                                .await
                                .unwrap();
                            }
                            _ => {}
                        }
                        if conn_no >= 2 && ask_reply_inside.lock().unwrap().is_some() {
                            // stay connected until the test shuts down
                        }
                    }
                }
            });
        });

        let recorder = Arc::new(Recorder::default());
        let config = PersistentConfig {
            host_id: host_id.clone(),
            host_device_id: "host-device".into(),
            address: addr.to_string(),
            pin: pin.clone(),
            device_id: "desk-1".into(),
            device_name: "Desk".into(),
            token: "test-token".into(),
            connect_timeout: Duration::from_secs(2),
            call_timeout: Duration::from_secs(2),
            write_timeout: Duration::from_secs(2),
            ping_interval: Duration::from_millis(60),
            read_timeout: Duration::from_millis(200),
            backoff_base: Duration::from_millis(40),
            backoff_max: Duration::from_millis(120),
        };
        let observer: Arc<dyn ConnectionObserver> =
            Arc::clone(&recorder) as Arc<dyn ConnectionObserver>;
        let client =
            PersistentClient::start(config, observer, Arc::new(EchoAsk), Spawner::detached())
                .unwrap();

        // typed call over the persistent connection
        let read: serde_json::Value = client
            .call_typed(
                "chat.read",
                Some(&serde_json::json!({"chatId": "chat-1"})),
                None,
            )
            .unwrap();
        assert_eq!(read["markdown"], "read:chat-1");

        // a host Reply error is marked host-answered: AskFailed sees an answer, never silence
        let refused = client
            .call_typed::<serde_json::Value, serde_json::Value>("host.info", None, None)
            .unwrap_err();
        assert_eq!(refused.code, ControlErrorCode::Unavailable);
        assert!(refused.answered, "the persistent client marks Reply errors");
        match super::super::commands::AskFailed::from(refused) {
            super::super::commands::AskFailed::Answered(error) => assert!(error.answered),
            _ => panic!("a host-answered unavailable must be Answered, not Again"),
        }

        // subscribe: snapshot, pushed event and Ask reply; then reconnect resubscribes from last seq
        let (sub_id, snapshot) = client.subscribe("chat-1", None, None).unwrap();
        assert_eq!(snapshot.chat_id, "chat-1");
        assert!(!snapshot.resync);
        let deadline = std::time::Instant::now() + Duration::from_secs(6);
        loop {
            let events = recorder.events.lock().unwrap().clone();
            let resyncs = recorder.resyncs.lock().unwrap().clone();
            let ask = ask_reply.lock().unwrap().clone();
            if let (true, false, Some(answer)) =
                (events.len() >= 2, resyncs.is_empty(), ask.as_ref())
            {
                assert_eq!(events[0].0, sub_id);
                assert_eq!(events[0].1, 1);
                assert_eq!(events[0].2["type"], "notice");
                // after reconnect a snapshot resync (afterSeq was 2) arrives
                assert!(resyncs.iter().any(|(id, _)| *id == sub_id));
                assert_eq!(answer["accepted"], true);
                assert_eq!(answer["argsSeen"], "chat-1");
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "events={events:?} resyncs={resyncs:?} ask={ask:?}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        // unsubscribe stops the subscription and the server sees the frame
        client.unsubscribe(sub_id).unwrap();
        let _ = shutdown_tx.send(());
        client.shutdown();
        let _ = server.join();
        // a closed connection is unreachable, not a host answer
        let closed = client
            .call_typed::<serde_json::Value, serde_json::Value>(
                "host.info",
                None,
                Some(Duration::from_millis(100)),
            )
            .unwrap_err();
        assert!(!closed.answered);
        match super::super::commands::AskFailed::from(closed) {
            super::super::commands::AskFailed::Again(_) => {}
            _ => panic!("a closed connection must map to Again"),
        }
    }

    #[test]
    fn a_gap_resubscribes_from_the_last_applied_seq_not_the_skipped_event() {
        let dir = tempfile::tempdir().unwrap();
        let identity = {
            let _g = crate::device::lock_globals();
            crate::control::identity::load_or_create(dir.path()).unwrap()
        };
        let pin = identity.pin.clone();
        let host_id = identity.host_id.clone();
        let server_cfg =
            crate::control::tls::server_config(&identity.cert_der, &identity.key_der).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let gap_arg = Arc::new(StdMutex::new(None::<Option<u64>>));
        let gap_arg_server = Arc::clone(&gap_arg);
        let server_host_id = host_id.clone();
        let (shutdown_tx, shutdown_rx) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                let acceptor = tokio_rustls::TlsAcceptor::from(server_cfg);
                loop {
                    if shutdown_rx.try_recv().is_ok() {
                        break;
                    }
                    let accepted =
                        tokio::time::timeout(Duration::from_millis(100), listener.accept()).await;
                    let Ok(Ok((tcp, _))) = accepted else {
                        continue;
                    };
                    let stream = acceptor.accept(tcp).await.unwrap();
                    let (mut reader, mut writer) = tokio::io::split(stream);
                    let first = protocol::read_frame(&mut reader, MAX_CONTROL_FRAME_BYTES)
                        .await
                        .unwrap()
                        .unwrap();
                    assert!(matches!(first, ControlFrame::Hello(_)));
                    protocol::write_frame(
                        &mut writer,
                        &ControlFrame::Welcome(protocol::Welcome {
                            v: control::PROTOCOL_VERSION,
                            host_id: server_host_id.clone(),
                            host_name: "Unit Host".into(),
                            host_version: "1".into(),
                            device_id: "host-device".into(),
                            paired: true,
                        }),
                    )
                    .await
                    .unwrap();
                    let frame = protocol::read_frame(&mut reader, MAX_CONTROL_FRAME_BYTES)
                        .await
                        .unwrap()
                        .unwrap();
                    let ControlFrame::Subscribe(Subscribe { id, topic, .. }) = frame else {
                        panic!("expected Subscribe");
                    };
                    assert_eq!(topic, "follow");
                    let snapshot = to_wire(&serde_json::json!({
                        "chatId": "chat-1",
                        "ownerDeviceId": "host-device",
                        "ownerEpoch": 1,
                        "state": "idle",
                        "afterSeq": 0,
                        "events": [],
                        "resync": false
                    }))
                    .unwrap();
                    protocol::write_frame(
                        &mut writer,
                        &ControlFrame::Subscribed(protocol::Subscribed { id, snapshot }),
                    )
                    .await
                    .unwrap();
                    let ev = |text: &str| {
                        to_wire(&serde_json::json!({
                            "type": "notice",
                            "text": text,
                            "lasting": false
                        }))
                        .unwrap()
                    };
                    protocol::write_frame(
                        &mut writer,
                        &ControlFrame::Event(ControlEvent {
                            id,
                            seq: 1,
                            event: ev("one"),
                        }),
                    )
                    .await
                    .unwrap();
                    // seq 2 is skipped: the client must resubscribe from the last applied seq 1
                    protocol::write_frame(
                        &mut writer,
                        &ControlFrame::Event(ControlEvent {
                            id,
                            seq: 3,
                            event: ev("three"),
                        }),
                    )
                    .await
                    .unwrap();
                    loop {
                        let frame = match tokio::time::timeout(
                            Duration::from_secs(2),
                            protocol::read_frame(&mut reader, MAX_CONTROL_FRAME_BYTES),
                        )
                        .await
                        {
                            Ok(Ok(Some(frame))) => frame,
                            _ => break,
                        };
                        match frame {
                            ControlFrame::Unsubscribe(Unsubscribe { id: old }) => {
                                assert_eq!(old, id);
                            }
                            ControlFrame::Subscribe(Subscribe {
                                id: new_id, args, ..
                            }) => {
                                let parsed: FollowSubscribeArgs =
                                    crate::ipc::protocol::from_value(args).unwrap();
                                *gap_arg_server.lock().unwrap() = Some(parsed.after_seq);
                                let snapshot = to_wire(&serde_json::json!({
                                    "chatId": "chat-1",
                                    "ownerDeviceId": "host-device",
                                    "ownerEpoch": 1,
                                    "state": "idle",
                                    "afterSeq": parsed.after_seq.unwrap_or(0),
                                    "events": [],
                                    "resync": true
                                }))
                                .unwrap();
                                protocol::write_frame(
                                    &mut writer,
                                    &ControlFrame::Subscribed(protocol::Subscribed {
                                        id: new_id,
                                        snapshot,
                                    }),
                                )
                                .await
                                .unwrap();
                                break;
                            }
                            _ => continue,
                        }
                    }
                    loop {
                        if shutdown_rx.try_recv().is_ok() {
                            return;
                        }
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                }
            });
        });
        let recorder = Arc::new(Recorder::default());
        let config = PersistentConfig {
            host_id: host_id.clone(),
            host_device_id: "host-device".into(),
            address: addr.to_string(),
            pin: pin.clone(),
            device_id: "desk-1".into(),
            device_name: "Desk".into(),
            token: "test-token".into(),
            connect_timeout: Duration::from_secs(2),
            call_timeout: Duration::from_secs(2),
            write_timeout: Duration::from_secs(2),
            ping_interval: Duration::from_millis(60),
            read_timeout: Duration::from_millis(200),
            backoff_base: Duration::from_millis(40),
            backoff_max: Duration::from_millis(120),
        };
        let observer: Arc<dyn ConnectionObserver> =
            Arc::clone(&recorder) as Arc<dyn ConnectionObserver>;
        let client =
            PersistentClient::start(config, observer, Arc::new(EchoAsk), Spawner::detached())
                .unwrap();
        let (_sub_id, snapshot) = client.subscribe("chat-1", None, None).unwrap();
        assert!(!snapshot.resync);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            if gap_arg.lock().unwrap().is_some() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the client never resubscribed after the gap"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            *gap_arg.lock().unwrap(),
            Some(Some(1)),
            "the gap resubscribe carries the last applied seq, not the skipped event's 3"
        );
        let _ = shutdown_tx.send(());
        client.shutdown();
        let _ = server.join();
    }

    #[test]
    fn a_subscribe_that_times_out_offline_leaks_no_host_subscription() {
        let dir = tempfile::tempdir().unwrap();
        let identity = {
            let _g = crate::device::lock_globals();
            crate::control::identity::load_or_create(dir.path()).unwrap()
        };
        let pin = identity.pin.clone();
        let host_id = identity.host_id.clone();
        let server_cfg =
            crate::control::tls::server_config(&identity.cert_der, &identity.key_der).unwrap();
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = probe.local_addr().unwrap();
        drop(probe);
        let recorder = Arc::new(Recorder::default());
        let config = PersistentConfig {
            host_id: host_id.clone(),
            host_device_id: "host-device".into(),
            address: addr.to_string(),
            pin: pin.clone(),
            device_id: "desk-1".into(),
            device_name: "Desk".into(),
            token: "test-token".into(),
            connect_timeout: Duration::from_millis(200),
            call_timeout: Duration::from_millis(200),
            write_timeout: Duration::from_secs(1),
            ping_interval: Duration::from_millis(100),
            read_timeout: Duration::from_millis(500),
            backoff_base: Duration::from_millis(20),
            backoff_max: Duration::from_millis(80),
        };
        let observer: Arc<dyn ConnectionObserver> =
            Arc::clone(&recorder) as Arc<dyn ConnectionObserver>;
        let client =
            PersistentClient::start(config, observer, Arc::new(EchoAsk), Spawner::detached())
                .unwrap();
        // offline: the subscription waiter times out while the command is still queued
        let err = client.subscribe("chat-1", None, None).unwrap_err();
        assert_eq!(err.code, ControlErrorCode::Timeout, "{err:?}");

        let listener = std::net::TcpListener::bind(addr).unwrap();
        listener.set_nonblocking(true).unwrap();
        let (shutdown_tx, shutdown_rx) = std::sync::mpsc::channel::<()>();
        let seen_subscribes = Arc::new(StdMutex::new(Vec::<String>::new()));
        let seen_server = Arc::clone(&seen_subscribes);
        let server_host_id = host_id.clone();
        let server = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                let acceptor = tokio_rustls::TlsAcceptor::from(server_cfg);
                loop {
                    if shutdown_rx.try_recv().is_ok() {
                        break;
                    }
                    let accepted =
                        tokio::time::timeout(Duration::from_millis(100), listener.accept()).await;
                    let Ok(Ok((tcp, _))) = accepted else {
                        continue;
                    };
                    let stream = acceptor.accept(tcp).await.unwrap();
                    let (mut reader, mut writer) = tokio::io::split(stream);
                    let first = protocol::read_frame(&mut reader, MAX_CONTROL_FRAME_BYTES)
                        .await
                        .unwrap()
                        .unwrap();
                    assert!(matches!(first, ControlFrame::Hello(_)));
                    protocol::write_frame(
                        &mut writer,
                        &ControlFrame::Welcome(protocol::Welcome {
                            v: control::PROTOCOL_VERSION,
                            host_id: server_host_id.clone(),
                            host_name: "Unit Host".into(),
                            host_version: "1".into(),
                            device_id: "host-device".into(),
                            paired: true,
                        }),
                    )
                    .await
                    .unwrap();
                    loop {
                        if shutdown_rx.try_recv().is_ok() {
                            return;
                        }
                        match tokio::time::timeout(
                            Duration::from_millis(100),
                            protocol::read_frame(&mut reader, MAX_CONTROL_FRAME_BYTES),
                        )
                        .await
                        {
                            Ok(Ok(Some(ControlFrame::Subscribe(Subscribe {
                                topic,
                                args,
                                ..
                            })))) => {
                                assert_eq!(topic, "follow");
                                let parsed: FollowSubscribeArgs =
                                    crate::ipc::protocol::from_value(args).unwrap();
                                seen_server.lock().unwrap().push(parsed.chat_id);
                            }
                            Ok(Ok(Some(ControlFrame::Ping(protocol::Ping { nonce })))) => {
                                let _ = protocol::write_frame(
                                    &mut writer,
                                    &ControlFrame::Pong(Pong { nonce }),
                                )
                                .await;
                            }
                            Ok(Ok(Some(_))) => {}
                            Ok(Ok(None)) | Ok(Err(_)) => break,
                            Err(_) => {}
                        }
                    }
                }
            });
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !client.is_connected() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            client.is_connected(),
            "the client connected after going online"
        );
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            seen_subscribes.lock().unwrap().is_empty(),
            "the timed-out subscribe sent no host subscription: {:?}",
            *seen_subscribes.lock().unwrap()
        );
        let _ = shutdown_tx.send(());
        client.shutdown();
        let _ = server.join();
    }

    #[test]
    fn pending_calls_expire_at_the_callers_deadline() {
        let mut pending = HashMap::new();
        let (expired_tx, expired_rx) = sync_channel(1);
        pending.insert(
            1,
            PendingCall {
                reply: expired_tx,
                expires_at: std::time::Instant::now() + Duration::from_millis(1),
            },
        );
        let (live_tx, live_rx) = sync_channel(1);
        pending.insert(
            2,
            PendingCall {
                reply: live_tx,
                expires_at: std::time::Instant::now() + Duration::from_secs(60),
            },
        );
        std::thread::sleep(Duration::from_millis(5));
        expire_pending_calls(&mut pending);
        assert!(!pending.contains_key(&1), "the timed-out call is removed");
        assert!(pending.contains_key(&2), "a live call stays pending");
        let err = expired_rx
            .recv_timeout(Duration::from_millis(10))
            .unwrap()
            .unwrap_err();
        assert_eq!(err.code, ControlErrorCode::Timeout);
        assert!(live_rx.try_recv().is_err());
    }

    #[test]
    fn a_queued_expired_call_is_dropped_before_it_is_sent() {
        let mut queue = VecDeque::new();
        let (expired_tx, expired_rx) = sync_channel(1);
        queue.push_back(Command::Call {
            when: When::Connected,
            cmd: "secrets.put".into(),
            args: rmpv::Value::Map(Vec::new()),
            expires_at: Instant::now() - Duration::from_millis(1),
            reply: expired_tx,
        });
        let (live_tx, live_rx) = sync_channel(1);
        queue.push_back(Command::Call {
            when: When::Connected,
            cmd: "chat.read".into(),
            args: rmpv::Value::Map(Vec::new()),
            expires_at: Instant::now() + Duration::from_secs(60),
            reply: live_tx,
        });
        prune_expired_commands(&mut queue, Duration::from_secs(1));
        assert_eq!(queue.len(), 1, "only the live call stays queued");
        let err = expired_rx
            .recv_timeout(Duration::from_millis(10))
            .unwrap()
            .unwrap_err();
        assert_eq!(err.code, ControlErrorCode::Timeout);
        assert!(live_rx.try_recv().is_err());
    }

    #[test]
    fn an_offline_call_that_timed_out_is_never_sent_when_the_host_comes_up() {
        let dir = tempfile::tempdir().unwrap();
        let identity = {
            let _g = crate::device::lock_globals();
            crate::control::identity::load_or_create(dir.path()).unwrap()
        };
        let pin = identity.pin.clone();
        let host_id = identity.host_id.clone();
        let server_cfg =
            crate::control::tls::server_config(&identity.cert_der, &identity.key_der).unwrap();
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = probe.local_addr().unwrap();
        drop(probe);
        let recorder = Arc::new(Recorder::default());
        let config = PersistentConfig {
            host_id: host_id.clone(),
            host_device_id: "host-device".into(),
            address: addr.to_string(),
            pin: pin.clone(),
            device_id: "desk-1".into(),
            device_name: "Desk".into(),
            token: "test-token".into(),
            connect_timeout: Duration::from_millis(200),
            call_timeout: Duration::from_millis(200),
            write_timeout: Duration::from_secs(1),
            ping_interval: Duration::from_millis(100),
            read_timeout: Duration::from_millis(500),
            backoff_base: Duration::from_millis(20),
            backoff_max: Duration::from_millis(80),
        };
        let observer: Arc<dyn ConnectionObserver> =
            Arc::clone(&recorder) as Arc<dyn ConnectionObserver>;
        let client =
            PersistentClient::start(config, observer, Arc::new(EchoAsk), Spawner::detached())
                .unwrap();
        // host unreachable: the caller is told the call timed out
        let err = client
            .call(
                "side_effect",
                rmpv::Value::Map(Vec::new()),
                Some(Duration::from_millis(80)),
            )
            .unwrap_err();
        assert_eq!(err.code, ControlErrorCode::Timeout, "{err:?}");

        let listener = std::net::TcpListener::bind(addr).unwrap();
        listener.set_nonblocking(true).unwrap();
        let (shutdown_tx, shutdown_rx) = std::sync::mpsc::channel::<()>();
        let seen_calls = Arc::new(StdMutex::new(Vec::<String>::new()));
        let seen_server = Arc::clone(&seen_calls);
        let server_host_id = host_id.clone();
        let server = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                let acceptor = tokio_rustls::TlsAcceptor::from(server_cfg);
                loop {
                    if shutdown_rx.try_recv().is_ok() {
                        break;
                    }
                    let accepted =
                        tokio::time::timeout(Duration::from_millis(80), listener.accept()).await;
                    let Ok(Ok((tcp, _))) = accepted else {
                        continue;
                    };
                    let stream = acceptor.accept(tcp).await.unwrap();
                    let (mut reader, mut writer) = tokio::io::split(stream);
                    let first = protocol::read_frame(&mut reader, MAX_CONTROL_FRAME_BYTES)
                        .await
                        .unwrap()
                        .unwrap();
                    assert!(matches!(first, ControlFrame::Hello(_)));
                    protocol::write_frame(
                        &mut writer,
                        &ControlFrame::Welcome(protocol::Welcome {
                            v: control::PROTOCOL_VERSION,
                            host_id: server_host_id.clone(),
                            host_name: "Unit Host".into(),
                            host_version: "1".into(),
                            device_id: "host-device".into(),
                            paired: true,
                        }),
                    )
                    .await
                    .unwrap();
                    loop {
                        if shutdown_rx.try_recv().is_ok() {
                            return;
                        }
                        match tokio::time::timeout(
                            Duration::from_millis(80),
                            protocol::read_frame(&mut reader, MAX_CONTROL_FRAME_BYTES),
                        )
                        .await
                        {
                            Ok(Ok(Some(ControlFrame::Call(Call { cmd, .. })))) => {
                                seen_server.lock().unwrap().push(cmd);
                            }
                            Ok(Ok(Some(ControlFrame::Ping(protocol::Ping { nonce })))) => {
                                let _ = protocol::write_frame(
                                    &mut writer,
                                    &ControlFrame::Pong(Pong { nonce }),
                                )
                                .await;
                            }
                            Ok(Ok(None)) | Ok(Err(_)) => break,
                            Err(_) => continue,
                            Ok(Ok(Some(_))) => {}
                        }
                    }
                }
            });
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !client.is_connected() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(client.is_connected(), "the client came online");
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            seen_calls.lock().unwrap().is_empty(),
            "the timed-out call never reached the host: {:?}",
            *seen_calls.lock().unwrap()
        );
        let _ = shutdown_tx.send(());
        client.shutdown();
        let _ = server.join();
    }

    /// A Pong write failure while an initial subscribe awaits its snapshot drops that local
    /// subscription (no zombie resubscribe after the reconnect), same as other write failures.
    #[test]
    fn a_pong_write_failure_drops_the_pending_initial_subscribe() {
        let dir = tempfile::tempdir().unwrap();
        let identity = {
            let _g = crate::device::lock_globals();
            crate::control::identity::load_or_create(dir.path()).unwrap()
        };
        let pin = identity.pin.clone();
        let host_id = identity.host_id.clone();
        let server_cfg =
            crate::control::tls::server_config(&identity.cert_der, &identity.key_der).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let server_host_id = host_id.clone();
        let seen = Arc::new(StdMutex::new(Vec::<String>::new()));
        let seen_server = Arc::clone(&seen);
        let connections = Arc::new(StdMutex::new(0usize));
        let connections_server = Arc::clone(&connections);
        let (shutdown_tx, shutdown_rx) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                let acceptor = tokio_rustls::TlsAcceptor::from(server_cfg);
                loop {
                    if shutdown_rx.try_recv().is_ok() {
                        break;
                    }
                    let accepted =
                        tokio::time::timeout(Duration::from_millis(80), listener.accept()).await;
                    let Ok(Ok((tcp, _))) = accepted else {
                        continue;
                    };
                    let conn_no = {
                        let mut n = connections_server.lock().unwrap();
                        *n += 1;
                        *n
                    };
                    let mut stream = acceptor.accept(tcp).await.unwrap();
                    let first = protocol::read_frame(&mut stream, MAX_CONTROL_FRAME_BYTES)
                        .await
                        .unwrap()
                        .unwrap();
                    assert!(matches!(first, ControlFrame::Hello(_)));
                    protocol::write_frame(
                        &mut stream,
                        &ControlFrame::Welcome(protocol::Welcome {
                            v: control::PROTOCOL_VERSION,
                            host_id: server_host_id.clone(),
                            host_name: "Unit Host".into(),
                            host_version: "1".into(),
                            device_id: "host-device".into(),
                            paired: true,
                        }),
                    )
                    .await
                    .unwrap();
                    if conn_no == 1 {
                        // read the initial Subscribe, answer with a Ping, then reset the socket so
                        // the client's Pong write fails
                        let frame = protocol::read_frame(&mut stream, MAX_CONTROL_FRAME_BYTES)
                            .await
                            .unwrap()
                            .unwrap();
                        let ControlFrame::Subscribe(Subscribe { args, .. }) = frame else {
                            panic!("expected Subscribe");
                        };
                        let parsed: FollowSubscribeArgs =
                            crate::ipc::protocol::from_value(args).unwrap();
                        seen_server.lock().unwrap().push(parsed.chat_id);
                        protocol::write_frame(
                            &mut stream,
                            &ControlFrame::Ping(protocol::Ping { nonce: 7 }),
                        )
                        .await
                        .unwrap();
                        #[allow(deprecated)]
                        let _ = stream.get_ref().0.set_linger(Some(Duration::ZERO));
                        drop(stream);
                        continue;
                    }
                    loop {
                        if shutdown_rx.try_recv().is_ok() {
                            return;
                        }
                        match tokio::time::timeout(
                            Duration::from_millis(80),
                            protocol::read_frame(&mut stream, MAX_CONTROL_FRAME_BYTES),
                        )
                        .await
                        {
                            Ok(Ok(Some(ControlFrame::Subscribe(Subscribe { args, .. })))) => {
                                let parsed: FollowSubscribeArgs =
                                    crate::ipc::protocol::from_value(args).unwrap();
                                seen_server.lock().unwrap().push(parsed.chat_id);
                            }
                            Ok(Ok(Some(ControlFrame::Ping(protocol::Ping { nonce })))) => {
                                let _ = protocol::write_frame(
                                    &mut stream,
                                    &ControlFrame::Pong(Pong { nonce }),
                                )
                                .await;
                            }
                            Ok(Ok(None)) | Ok(Err(_)) => break,
                            Err(_) => continue,
                            Ok(Ok(Some(_))) => {}
                        }
                    }
                }
            });
        });
        let recorder = Arc::new(Recorder::default());
        let config = PersistentConfig {
            host_id: host_id.clone(),
            host_device_id: "host-device".into(),
            address: addr.to_string(),
            pin: pin.clone(),
            device_id: "desk-1".into(),
            device_name: "Desk".into(),
            token: "test-token".into(),
            connect_timeout: Duration::from_secs(2),
            call_timeout: Duration::from_secs(2),
            write_timeout: Duration::from_secs(2),
            ping_interval: Duration::from_millis(100),
            read_timeout: Duration::from_millis(200),
            backoff_base: Duration::from_millis(40),
            backoff_max: Duration::from_millis(120),
        };
        let observer: Arc<dyn ConnectionObserver> =
            Arc::clone(&recorder) as Arc<dyn ConnectionObserver>;
        let client =
            PersistentClient::start(config, observer, Arc::new(EchoAsk), Spawner::detached())
                .unwrap();
        let err = client.subscribe("chat-1", None, None).unwrap_err();
        assert_eq!(err.code, ControlErrorCode::Unavailable, "{err:?}");
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while *connections.lock().unwrap() < 2 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            *connections.lock().unwrap(),
            2,
            "the client reconnected after the failed Pong write"
        );
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(
            seen.lock().unwrap().as_slice(),
            ["chat-1".to_string()],
            "reconnect must not resubscribe the dropped initial subscription"
        );
        let _ = shutdown_tx.send(());
        client.shutdown();
        let _ = server.join();
    }

    #[test]
    fn a_failed_initial_subscribe_is_dropped_and_not_resubscribed_on_reconnect() {
        let dir = tempfile::tempdir().unwrap();
        let identity = {
            let _g = crate::device::lock_globals();
            crate::control::identity::load_or_create(dir.path()).unwrap()
        };
        let pin = identity.pin.clone();
        let host_id = identity.host_id.clone();
        let server_cfg =
            crate::control::tls::server_config(&identity.cert_der, &identity.key_der).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let server_host_id = host_id.clone();
        let seen = Arc::new(StdMutex::new(Vec::<String>::new()));
        let seen_server = Arc::clone(&seen);
        let connections = Arc::new(StdMutex::new(0usize));
        let connections_server = Arc::clone(&connections);
        let (shutdown_tx, shutdown_rx) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                let acceptor = tokio_rustls::TlsAcceptor::from(server_cfg);
                loop {
                    if shutdown_rx.try_recv().is_ok() {
                        break;
                    }
                    let accepted =
                        tokio::time::timeout(Duration::from_millis(80), listener.accept()).await;
                    let Ok(Ok((tcp, _))) = accepted else {
                        continue;
                    };
                    let conn_no = {
                        let mut n = connections_server.lock().unwrap();
                        *n += 1;
                        *n
                    };
                    let stream = acceptor.accept(tcp).await.unwrap();
                    let (mut reader, mut writer) = tokio::io::split(stream);
                    let first = protocol::read_frame(&mut reader, MAX_CONTROL_FRAME_BYTES)
                        .await
                        .unwrap()
                        .unwrap();
                    assert!(matches!(first, ControlFrame::Hello(_)));
                    protocol::write_frame(
                        &mut writer,
                        &ControlFrame::Welcome(protocol::Welcome {
                            v: control::PROTOCOL_VERSION,
                            host_id: server_host_id.clone(),
                            host_name: "Unit Host".into(),
                            host_version: "1".into(),
                            device_id: "host-device".into(),
                            paired: true,
                        }),
                    )
                    .await
                    .unwrap();
                    loop {
                        if shutdown_rx.try_recv().is_ok() {
                            return;
                        }
                        match tokio::time::timeout(
                            Duration::from_millis(80),
                            protocol::read_frame(&mut reader, MAX_CONTROL_FRAME_BYTES),
                        )
                        .await
                        {
                            Ok(Ok(Some(ControlFrame::Subscribe(Subscribe { args, .. })))) => {
                                let parsed: FollowSubscribeArgs =
                                    crate::ipc::protocol::from_value(args).unwrap();
                                seen_server.lock().unwrap().push(parsed.chat_id);
                                if conn_no == 1 {
                                    // drop the connection before the snapshot arrives
                                    break;
                                }
                            }
                            Ok(Ok(Some(ControlFrame::Ping(protocol::Ping { nonce })))) => {
                                let _ = protocol::write_frame(
                                    &mut writer,
                                    &ControlFrame::Pong(Pong { nonce }),
                                )
                                .await;
                            }
                            Ok(Ok(None)) | Ok(Err(_)) => break,
                            Err(_) => continue,
                            Ok(Ok(Some(_))) => {}
                        }
                    }
                }
            });
        });
        let recorder = Arc::new(Recorder::default());
        let config = PersistentConfig {
            host_id: host_id.clone(),
            host_device_id: "host-device".into(),
            address: addr.to_string(),
            pin: pin.clone(),
            device_id: "desk-1".into(),
            device_name: "Desk".into(),
            token: "test-token".into(),
            connect_timeout: Duration::from_secs(2),
            call_timeout: Duration::from_secs(2),
            write_timeout: Duration::from_secs(2),
            ping_interval: Duration::from_millis(100),
            read_timeout: Duration::from_millis(200),
            backoff_base: Duration::from_millis(40),
            backoff_max: Duration::from_millis(120),
        };
        let observer: Arc<dyn ConnectionObserver> =
            Arc::clone(&recorder) as Arc<dyn ConnectionObserver>;
        let client =
            PersistentClient::start(config, observer, Arc::new(EchoAsk), Spawner::detached())
                .unwrap();
        let err = client.subscribe("chat-1", None, None).unwrap_err();
        assert_eq!(err.code, ControlErrorCode::Unavailable, "{err:?}");
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while *connections.lock().unwrap() < 2 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            *connections.lock().unwrap(),
            2,
            "the client reconnected after the dropped initial subscribe"
        );
        // give the reconnect a window where a zombie resubscribe would be sent
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(
            seen.lock().unwrap().as_slice(),
            ["chat-1".to_string()],
            "reconnect must not resubscribe the failed initial subscription"
        );
        let _ = shutdown_tx.send(());
        client.shutdown();
        let _ = server.join();
    }

    #[test]
    fn a_call_times_out_in_the_callers_own_bound() {
        let dir = tempfile::tempdir().unwrap();
        let identity = {
            let _g = crate::device::lock_globals();
            crate::control::identity::load_or_create(dir.path()).unwrap()
        };
        let pin = identity.pin.clone();
        let host_id = identity.host_id.clone();
        let server_cfg =
            crate::control::tls::server_config(&identity.cert_der, &identity.key_der).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let server_host_id = host_id.clone();
        let (shutdown_tx, shutdown_rx) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                let acceptor = tokio_rustls::TlsAcceptor::from(server_cfg);
                loop {
                    if shutdown_rx.try_recv().is_ok() {
                        break;
                    }
                    let accepted =
                        tokio::time::timeout(Duration::from_millis(80), listener.accept()).await;
                    let Ok(Ok((tcp, _))) = accepted else {
                        continue;
                    };
                    let stream = acceptor.accept(tcp).await.unwrap();
                    let (mut reader, mut writer) = tokio::io::split(stream);
                    let first = protocol::read_frame(&mut reader, MAX_CONTROL_FRAME_BYTES)
                        .await
                        .unwrap()
                        .unwrap();
                    assert!(matches!(first, ControlFrame::Hello(_)));
                    protocol::write_frame(
                        &mut writer,
                        &ControlFrame::Welcome(protocol::Welcome {
                            v: control::PROTOCOL_VERSION,
                            host_id: server_host_id.clone(),
                            host_name: "Unit Host".into(),
                            host_version: "1".into(),
                            device_id: "host-device".into(),
                            paired: true,
                        }),
                    )
                    .await
                    .unwrap();
                    loop {
                        if shutdown_rx.try_recv().is_ok() {
                            return;
                        }
                        match tokio::time::timeout(
                            Duration::from_millis(80),
                            protocol::read_frame(&mut reader, MAX_CONTROL_FRAME_BYTES),
                        )
                        .await
                        {
                            // "slow" is never answered: the host stalled on that call
                            Ok(Ok(Some(ControlFrame::Call(Call { id, cmd, .. })))) => {
                                if cmd != "slow" {
                                    let _ = protocol::write_frame(
                                        &mut writer,
                                        &ControlFrame::Reply(Reply {
                                            id,
                                            to: ReplyTo::Call,
                                            outcome: Ok(rmpv::Value::String("ok".into())),
                                        }),
                                    )
                                    .await;
                                }
                            }
                            Ok(Ok(Some(ControlFrame::Ping(protocol::Ping { nonce })))) => {
                                let _ = protocol::write_frame(
                                    &mut writer,
                                    &ControlFrame::Pong(Pong { nonce }),
                                )
                                .await;
                            }
                            Ok(Ok(None)) | Ok(Err(_)) => break,
                            Err(_) => continue,
                            Ok(Ok(Some(_))) => {}
                        }
                    }
                }
            });
        });
        let recorder = Arc::new(Recorder::default());
        let config = PersistentConfig {
            host_id: host_id.clone(),
            host_device_id: "host-device".into(),
            address: addr.to_string(),
            pin: pin.clone(),
            device_id: "desk-1".into(),
            device_name: "Desk".into(),
            token: "test-token".into(),
            connect_timeout: Duration::from_secs(2),
            call_timeout: Duration::from_secs(1),
            write_timeout: Duration::from_secs(2),
            ping_interval: Duration::from_millis(100),
            read_timeout: Duration::from_millis(200),
            backoff_base: Duration::from_millis(40),
            backoff_max: Duration::from_millis(120),
        };
        let observer: Arc<dyn ConnectionObserver> =
            Arc::clone(&recorder) as Arc<dyn ConnectionObserver>;
        let client =
            PersistentClient::start(config, observer, Arc::new(EchoAsk), Spawner::detached())
                .unwrap();
        let started = std::time::Instant::now();
        let err = client
            .call(
                "slow",
                rmpv::Value::Map(Vec::new()),
                Some(Duration::from_millis(80)),
            )
            .unwrap_err();
        assert_eq!(err.code, ControlErrorCode::Timeout);
        assert!(
            started.elapsed() < Duration::from_millis(600),
            "{:?}",
            started.elapsed()
        );
        // the connection stays usable after the stuck call expires
        let reply = client
            .call(
                "fast",
                rmpv::Value::Map(Vec::new()),
                Some(Duration::from_secs(1)),
            )
            .unwrap();
        assert_eq!(reply, rmpv::Value::String("ok".into()));
        let _ = shutdown_tx.send(());
        client.shutdown();
        let _ = server.join();
    }
    #[derive(Clone, Copy)]
    enum ResubscribeFailure {
        Gap,
        Reconnect,
    }

    type TestReader = tokio::io::ReadHalf<tokio_rustls::server::TlsStream<tokio::net::TcpStream>>;
    type TestWriter = tokio::io::WriteHalf<tokio_rustls::server::TlsStream<tokio::net::TcpStream>>;

    async fn accept_control(
        acceptor: &tokio_rustls::TlsAcceptor,
        listener: &tokio::net::TcpListener,
        host_id: &str,
    ) -> (TestReader, TestWriter) {
        loop {
            let accepted = tokio::time::timeout(Duration::from_millis(50), listener.accept()).await;
            let Ok(Ok((tcp, _))) = accepted else {
                continue;
            };
            let stream = acceptor.accept(tcp).await.unwrap();
            let (mut reader, mut writer) = tokio::io::split(stream);
            let first = protocol::read_frame(&mut reader, MAX_CONTROL_FRAME_BYTES)
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(first, ControlFrame::Hello(_)));
            protocol::write_frame(
                &mut writer,
                &ControlFrame::Welcome(protocol::Welcome {
                    v: control::PROTOCOL_VERSION,
                    host_id: host_id.to_string(),
                    host_name: "Unit Host".into(),
                    host_version: "1".into(),
                    device_id: "host-device".into(),
                    paired: true,
                }),
            )
            .await
            .unwrap();
            return (reader, writer);
        }
    }

    async fn next_frame_or_ping(
        reader: &mut TestReader,
        writer: &mut TestWriter,
    ) -> Option<ControlFrame> {
        let frame = match tokio::time::timeout(
            Duration::from_millis(80),
            protocol::read_frame(reader, MAX_CONTROL_FRAME_BYTES),
        )
        .await
        {
            Ok(Ok(Some(frame))) => frame,
            Ok(Ok(None)) | Ok(Err(_)) | Err(_) => return None,
        };
        if let ControlFrame::Ping(protocol::Ping { nonce }) = frame {
            let _ = protocol::write_frame(writer, &ControlFrame::Pong(Pong { nonce })).await;
            return None;
        }
        Some(frame)
    }

    async fn expect_subscribe(
        reader: &mut TestReader,
        writer: &mut TestWriter,
        seen: &StdMutex<Vec<(Option<u64>, Option<String>)>>,
    ) -> u64 {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(ControlFrame::Subscribe(Subscribe { id, topic, args })) =
                next_frame_or_ping(reader, writer).await
            {
                assert_eq!(topic, "follow");
                let parsed: FollowSubscribeArgs = crate::ipc::protocol::from_value(args).unwrap();
                seen.lock().unwrap().push((parsed.after_seq, parsed.stream));
                return id;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "no Subscribe frame arrived"
            );
        }
    }

    async fn drain_control(
        reader: &mut TestReader,
        writer: &mut TestWriter,
        seen: &StdMutex<Vec<(Option<u64>, Option<String>)>>,
        window: Duration,
    ) {
        let deadline = tokio::time::Instant::now() + window;
        while tokio::time::Instant::now() < deadline {
            if let Some(ControlFrame::Subscribe(Subscribe { args, .. })) =
                next_frame_or_ping(reader, writer).await
            {
                let parsed: FollowSubscribeArgs = crate::ipc::protocol::from_value(args).unwrap();
                seen.lock().unwrap().push((parsed.after_seq, parsed.stream));
            }
        }
    }

    fn follow_snapshot_frame(id: u64, after_seq: u64, resync: bool) -> ControlFrame {
        ControlFrame::Subscribed(protocol::Subscribed {
            id,
            snapshot: to_wire(&serde_json::json!({
                "chatId": "chat-1",
                "ownerDeviceId": "host-device",
                "ownerEpoch": 1,
                "state": "idle",
                "afterSeq": after_seq,
                "events": [],
                "resync": resync,
            }))
            .unwrap(),
        })
    }

    fn follow_event_frame(id: u64, seq: u64, text: &str) -> ControlFrame {
        ControlFrame::Event(ControlEvent {
            id,
            seq,
            event: to_wire(&serde_json::json!({
                "type": "notice",
                "text": text,
                "lasting": false,
            }))
            .unwrap(),
        })
    }

    fn resubscribe_failure_case(mode: ResubscribeFailure) {
        let dir = tempfile::tempdir().unwrap();
        let identity = {
            let _g = crate::device::lock_globals();
            crate::control::identity::load_or_create(dir.path()).unwrap()
        };
        let pin = identity.pin.clone();
        let host_id = identity.host_id.clone();
        let server_cfg =
            crate::control::tls::server_config(&identity.cert_der, &identity.key_der).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let server_host_id = host_id.clone();
        let subscribes = Arc::new(StdMutex::new(Vec::new()));
        let seen = Arc::clone(&subscribes);
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let (go_tx, go_rx) = tokio::sync::oneshot::channel::<()>();
        let (shutdown_tx, shutdown_rx) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                let acceptor = tokio_rustls::TlsAcceptor::from(server_cfg);
                match mode {
                    ResubscribeFailure::Gap => {
                        {
                            let (mut reader, mut writer) =
                                accept_control(&acceptor, &listener, &server_host_id).await;
                            let old_id = expect_subscribe(&mut reader, &mut writer, &seen).await;
                            protocol::write_frame(
                                &mut writer,
                                &follow_snapshot_frame(old_id, 0, false),
                            )
                            .await
                            .unwrap();
                            protocol::write_frame(
                                &mut writer,
                                &follow_event_frame(old_id, 1, "one"),
                            )
                            .await
                            .unwrap();
                            protocol::write_frame(
                                &mut writer,
                                &follow_event_frame(old_id, 3, "three"),
                            )
                            .await
                            .unwrap();
                            let new_id = expect_subscribe(&mut reader, &mut writer, &seen).await;
                            protocol::write_frame(
                                &mut writer,
                                &ControlFrame::Reply(Reply {
                                    id: new_id,
                                    to: ReplyTo::Call,
                                    outcome: Err(ControlError::new(
                                        ControlErrorCode::NotFound,
                                        "the chat note is gone",
                                    )),
                                }),
                            )
                            .await
                            .unwrap();
                            // an event still in flight on the refused wire id must not reach
                            // the observer nor trigger another resubscribe
                            protocol::write_frame(
                                &mut writer,
                                &follow_event_frame(new_id, 4, "stray"),
                            )
                            .await
                            .unwrap();
                            drain_control(
                                &mut reader,
                                &mut writer,
                                &seen,
                                Duration::from_millis(250),
                            )
                            .await;
                        }
                        {
                            let (mut reader, mut writer) =
                                accept_control(&acceptor, &listener, &server_host_id).await;
                            drain_control(
                                &mut reader,
                                &mut writer,
                                &seen,
                                Duration::from_millis(300),
                            )
                            .await;
                        }
                    }
                    ResubscribeFailure::Reconnect => {
                        {
                            let (mut reader, mut writer) =
                                accept_control(&acceptor, &listener, &server_host_id).await;
                            let old_id = expect_subscribe(&mut reader, &mut writer, &seen).await;
                            protocol::write_frame(
                                &mut writer,
                                &follow_snapshot_frame(old_id, 0, false),
                            )
                            .await
                            .unwrap();
                            let _ = go_rx.await;
                        }
                        {
                            let (mut reader, mut writer) =
                                accept_control(&acceptor, &listener, &server_host_id).await;
                            let new_id = expect_subscribe(&mut reader, &mut writer, &seen).await;
                            protocol::write_frame(
                                &mut writer,
                                &ControlFrame::Reply(Reply {
                                    id: new_id,
                                    to: ReplyTo::Call,
                                    outcome: Err(ControlError::new(
                                        ControlErrorCode::BadRequest,
                                        "the chat is no longer owned here",
                                    )),
                                }),
                            )
                            .await
                            .unwrap();
                            drain_control(
                                &mut reader,
                                &mut writer,
                                &seen,
                                Duration::from_millis(150),
                            )
                            .await;
                        }
                        {
                            let (mut reader, mut writer) =
                                accept_control(&acceptor, &listener, &server_host_id).await;
                            drain_control(
                                &mut reader,
                                &mut writer,
                                &seen,
                                Duration::from_millis(300),
                            )
                            .await;
                        }
                    }
                }
                let _ = done_tx.send(());
                while shutdown_rx.try_recv().is_err() {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            });
        });
        let recorder = Arc::new(Recorder::default());
        let config = PersistentConfig {
            host_id: host_id.clone(),
            host_device_id: "host-device".into(),
            address: addr.to_string(),
            pin: pin.clone(),
            device_id: "desk-1".into(),
            device_name: "Desk".into(),
            token: "test-token".into(),
            connect_timeout: Duration::from_secs(2),
            call_timeout: Duration::from_secs(2),
            write_timeout: Duration::from_secs(2),
            ping_interval: Duration::from_millis(60),
            read_timeout: Duration::from_millis(200),
            backoff_base: Duration::from_millis(40),
            backoff_max: Duration::from_millis(120),
        };
        let observer: Arc<dyn ConnectionObserver> =
            Arc::clone(&recorder) as Arc<dyn ConnectionObserver>;
        let client =
            PersistentClient::start(config, observer, Arc::new(EchoAsk), Spawner::detached())
                .unwrap();
        let first = client.subscribe("chat-1", None, Some("s1".into()));
        let (sub_id, snapshot) = first.unwrap();
        assert!(!snapshot.resync);
        if matches!(mode, ResubscribeFailure::Reconnect) {
            let _ = go_tx.send(());
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(4);
        loop {
            let resyncs = recorder.resyncs.lock().unwrap().clone();
            if resyncs.contains(&(sub_id, true)) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "no resync was surfaced: {resyncs:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        done_rx
            .recv_timeout(Duration::from_secs(4))
            .expect("the host finished watching the reconnects");
        let again = match mode {
            ResubscribeFailure::Gap => Some(1),
            ResubscribeFailure::Reconnect => Some(0),
        };
        // the first names the stream its caller counts in, the second the one of the snapshot
        let expected = vec![(None, Some("s1".to_string())), (again, None)];
        assert_eq!(
            *subscribes.lock().unwrap(),
            expected,
            "the failed resubscribe local subscription is dropped and never retried"
        );
        let expected_events = match mode {
            ResubscribeFailure::Gap => vec![1u64],
            ResubscribeFailure::Reconnect => Vec::new(),
        };
        assert_eq!(
            *recorder
                .events
                .lock()
                .unwrap()
                .iter()
                .map(|e| e.1)
                .collect::<Vec<_>>(),
            expected_events,
            "the skipped event and the stray event on the refused wire id never reached the observer"
        );
        let _ = shutdown_tx.send(());
        client.shutdown();
        let _ = server.join();
    }

    #[test]
    fn an_expired_subscribe_replies_timeout_when_pruned() {
        let mut queue = VecDeque::new();
        let (tx, rx) = sync_channel(1);
        queue.push_back(Command::Subscribe {
            chat_id: "chat-1".into(),
            after_seq: None,
            stream: None,
            created: Instant::now() - Duration::from_secs(5),
            reply: tx,
        });
        prune_expired_commands(&mut queue, Duration::from_millis(100));
        assert!(queue.is_empty());
        let err = rx.recv().unwrap().unwrap_err();
        assert_eq!(err.code, ControlErrorCode::Timeout, "{err:?}");
        assert_eq!(err.message, "the host did not answer in time");
    }

    #[test]
    fn a_failed_gap_resubscribe_surfaces_a_resync_and_drops_the_subscription() {
        resubscribe_failure_case(ResubscribeFailure::Gap);
    }

    #[test]
    fn a_failed_reconnect_resubscribe_surfaces_a_resync_and_drops_the_subscription() {
        resubscribe_failure_case(ResubscribeFailure::Reconnect);
    }

    /// What [`TinyHost`] does with a connection once it has read the Hello.
    #[derive(Clone, Copy, PartialEq)]
    enum Behave {
        /// Welcome, then never reads or answers.
        Silent,
        /// Welcome, then answers every Call and Ping.
        Answer,
        /// The one generic refusal of an unknown device token.
        Refuse,
    }

    struct TinyHost {
        addr: std::net::SocketAddr,
        connections: Arc<std::sync::atomic::AtomicUsize>,
        stop: Arc<AtomicBool>,
        join: Option<std::thread::JoinHandle<()>>,
    }

    impl TinyHost {
        fn start(
            listener: std::net::TcpListener,
            identity: &crate::control::identity::ControlIdentity,
            behave: Behave,
        ) -> Self {
            let addr = listener.local_addr().unwrap();
            listener.set_nonblocking(true).unwrap();
            let server_cfg =
                crate::control::tls::server_config(&identity.cert_der, &identity.key_der).unwrap();
            let host_id = identity.host_id.clone();
            let connections = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let stop = Arc::new(AtomicBool::new(false));
            let (count, halt) = (Arc::clone(&connections), Arc::clone(&stop));
            let join = std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                rt.block_on(async move {
                    let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                    let acceptor = tokio_rustls::TlsAcceptor::from(server_cfg);
                    while !halt.load(Ordering::SeqCst) {
                        let accepted =
                            tokio::time::timeout(Duration::from_millis(20), listener.accept())
                                .await;
                        let Ok(Ok((tcp, _))) = accepted else {
                            continue;
                        };
                        count.fetch_add(1, Ordering::SeqCst);
                        let (acceptor, host_id) = (acceptor.clone(), host_id.clone());
                        tokio::spawn(async move {
                            let Ok(stream) = acceptor.accept(tcp).await else {
                                return;
                            };
                            let (mut reader, mut writer) = tokio::io::split(stream);
                            let _ =
                                protocol::read_frame(&mut reader, MAX_CONTROL_FRAME_BYTES).await;
                            if behave == Behave::Refuse {
                                let refusal = ControlFrame::Reply(Reply {
                                    id: 0,
                                    to: ReplyTo::Call,
                                    outcome: Err(ControlError::unauthorized()),
                                });
                                let _ = protocol::write_frame(&mut writer, &refusal).await;
                                return;
                            }
                            let welcome = ControlFrame::Welcome(protocol::Welcome {
                                v: control::PROTOCOL_VERSION,
                                host_id,
                                host_name: "Unit Host".into(),
                                host_version: "1".into(),
                                device_id: "host-device".into(),
                                paired: true,
                            });
                            let _ = protocol::write_frame(&mut writer, &welcome).await;
                            if behave == Behave::Silent {
                                std::future::pending::<()>().await;
                            }
                            while let Ok(Some(frame)) =
                                protocol::read_frame(&mut reader, MAX_CONTROL_FRAME_BYTES).await
                            {
                                let answer = match frame {
                                    ControlFrame::Ping(protocol::Ping { nonce }) => {
                                        ControlFrame::Pong(Pong { nonce })
                                    }
                                    ControlFrame::Call(Call { id, .. }) => {
                                        ControlFrame::Reply(Reply {
                                            id,
                                            to: ReplyTo::Call,
                                            outcome: Ok(rmpv::Value::Map(vec![])),
                                        })
                                    }
                                    _ => continue,
                                };
                                let _ = protocol::write_frame(&mut writer, &answer).await;
                            }
                        });
                    }
                });
            });
            Self {
                addr,
                connections,
                stop,
                join: Some(join),
            }
        }
    }

    impl Drop for TinyHost {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(join) = self.join.take() {
                let _ = join.join();
            }
        }
    }

    fn tiny_identity(dir: &std::path::Path) -> crate::control::identity::ControlIdentity {
        let _g = crate::device::lock_globals();
        crate::control::identity::load_or_create(dir).unwrap()
    }

    fn quick_config(
        identity: &crate::control::identity::ControlIdentity,
        address: String,
    ) -> PersistentConfig {
        PersistentConfig {
            connect_timeout: Duration::from_secs(2),
            call_timeout: Duration::from_secs(2),
            ..PersistentConfig::production(
                identity.host_id.clone(),
                "host-device",
                address,
                identity.pin.clone(),
                "desk-1",
                "Desk",
                "test-token",
            )
        }
    }

    fn until(limit: Duration, mut check: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + limit;
        while Instant::now() < deadline {
            if check() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        check()
    }

    fn loopback() -> std::net::TcpListener {
        std::net::TcpListener::bind("127.0.0.1:0").unwrap()
    }

    #[test]
    fn a_host_that_stops_answering_is_not_connected() {
        let dir = tempfile::tempdir().unwrap();
        let identity = tiny_identity(dir.path());
        let host = TinyHost::start(loopback(), &identity, Behave::Silent);
        let mut config = quick_config(&identity, host.addr.to_string());
        config.ping_interval = Duration::from_millis(50);
        config.read_timeout = Duration::from_millis(300);
        config.backoff_base = Duration::from_secs(30);
        config.backoff_max = Duration::from_secs(30);
        let client = PersistentClient::start(
            config,
            Arc::new(Recorder::default()),
            Arc::new(EchoAsk),
            Spawner::detached(),
        )
        .unwrap();
        assert!(until(Duration::from_secs(5), || client.is_connected()));
        let lost = until(Duration::from_secs(3), || !client.is_connected());
        client.shutdown();
        assert!(lost, "still connected long after a 300 ms read timeout");
    }

    #[test]
    fn an_answering_host_stays_connected_past_the_read_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let identity = tiny_identity(dir.path());
        let host = TinyHost::start(loopback(), &identity, Behave::Answer);
        let mut config = quick_config(&identity, host.addr.to_string());
        config.ping_interval = Duration::from_millis(100);
        config.read_timeout = Duration::from_millis(1_000);
        let client = PersistentClient::start(
            config,
            Arc::new(Recorder::default()),
            Arc::new(EchoAsk),
            Spawner::detached(),
        )
        .unwrap();
        assert!(until(Duration::from_secs(5), || client.is_connected()));
        let lost = until(Duration::from_secs(3), || !client.is_connected());
        client.shutdown();
        assert!(!lost, "pongs keep an idle connection up");
        assert_eq!(host.connections.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_call_during_the_backoff_reconnects_now() {
        let dir = tempfile::tempdir().unwrap();
        let identity = tiny_identity(dir.path());
        let addr = loopback().local_addr().unwrap();
        let mut config = quick_config(&identity, addr.to_string());
        config.call_timeout = Duration::from_secs(5);
        config.backoff_base = Duration::from_secs(30);
        config.backoff_max = Duration::from_secs(30);
        let client = PersistentClient::start(
            config,
            Arc::new(Recorder::default()),
            Arc::new(EchoAsk),
            Spawner::detached(),
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(400));
        let _host = TinyHost::start(
            std::net::TcpListener::bind(addr).unwrap(),
            &identity,
            Behave::Answer,
        );
        let got = client.call("chat.read", rmpv::Value::Map(vec![]), None);
        client.shutdown();
        assert!(
            got.is_ok(),
            "the host was back but the call failed: {got:?}"
        );
    }

    /// A revoked token: one attempt, the reason is reported, and a call says so at once.
    #[test]
    fn a_refused_token_stops_the_retries_and_reports_why() {
        let dir = tempfile::tempdir().unwrap();
        let identity = tiny_identity(dir.path());
        let host = TinyHost::start(loopback(), &identity, Behave::Refuse);
        let mut config = quick_config(&identity, host.addr.to_string());
        config.backoff_base = Duration::from_millis(20);
        config.backoff_max = Duration::from_millis(20);
        let recorder = Arc::new(Recorder::default());
        let client = PersistentClient::start(
            config,
            Arc::clone(&recorder) as Arc<dyn ConnectionObserver>,
            Arc::new(EchoAsk),
            Spawner::detached(),
        )
        .unwrap();
        let reported = until(Duration::from_secs(5), || {
            *recorder.refused.lock().unwrap() == 1
        });
        std::thread::sleep(Duration::from_millis(400));
        let began = Instant::now();
        let got = client.call("chat.read", rmpv::Value::Map(vec![]), None);
        let waited = began.elapsed();
        client.shutdown();
        assert!(reported, "the refusal was not reported");
        assert_eq!(host.connections.load(Ordering::SeqCst), 1, "it retried");
        let err = got.unwrap_err();
        assert_eq!(err.code, ControlErrorCode::Unauthorized);
        assert!(err.message.contains("Pair it again"), "{}", err.message);
        assert!(waited < Duration::from_secs(1), "{waited:?}");
    }

    /// A stop during a connect that cannot finish returns at once.
    #[test]
    fn a_stop_interrupts_a_connect_in_progress() {
        let dir = tempfile::tempdir().unwrap();
        let identity = tiny_identity(dir.path());
        // completes TCP, never the TLS handshake
        let silent = loopback();
        let mut config = quick_config(&identity, silent.local_addr().unwrap().to_string());
        config.connect_timeout = Duration::from_secs(30);
        let client = PersistentClient::start(
            config,
            Arc::new(Recorder::default()),
            Arc::new(EchoAsk),
            Spawner::detached(),
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(200));
        let began = Instant::now();
        client.shutdown();
        assert!(
            began.elapsed() < Duration::from_secs(2),
            "{:?}",
            began.elapsed()
        );
    }

    /// The system resolver can hang (VPN down, laptop just woken): the attempt keeps its own
    /// limit, and neither it nor a stop waits for the lookup.
    #[test]
    fn a_stalled_name_lookup_outlives_neither_the_attempt_nor_a_stop() {
        fn stalled(_: &str) -> Result<Vec<std::net::SocketAddr>, String> {
            std::thread::sleep(Duration::from_secs(6));
            Err("too late".into())
        }
        let dir = tempfile::tempdir().unwrap();
        let identity = tiny_identity(dir.path());
        let mut config = quick_config(&identity, "nas.example:8443".into());
        config.connect_timeout = Duration::from_millis(200);
        let began = Instant::now();
        let tried = super::super::control::block_on(connect_once(&config, stalled)).unwrap();
        let waited = began.elapsed();
        assert_eq!(tried.err().map(|e| e.code), Some(ControlErrorCode::Timeout));
        assert!(waited < Duration::from_secs(2), "{waited:?}");

        config.connect_timeout = Duration::from_secs(30);
        let client = PersistentClient::start_with(
            config,
            Arc::new(Recorder::default()),
            Arc::new(EchoAsk),
            Spawner::detached(),
            stalled,
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(200));
        let began = Instant::now();
        client.shutdown();
        let waited = began.elapsed();
        assert!(waited < Duration::from_secs(2), "{waited:?}");
    }

    #[test]
    fn the_jitter_only_shortens_the_backoff_and_by_a_quarter_at_most() {
        let base = Duration::from_secs(60);
        assert_eq!(jittered(base, 0), base);
        assert_eq!(jittered(base, 255), Duration::from_secs(45));
        let mid = jittered(base, 128);
        assert!(mid < base && mid > Duration::from_secs(45), "{mid:?}");
    }

    /// One call whose reply reaches the desktop in two halves 300 ms apart.
    fn split_reply_case(ping_interval: Duration) -> Result<serde_json::Value, ControlError> {
        use tokio::io::AsyncWriteExt as _;
        let dir = tempfile::tempdir().unwrap();
        let identity = {
            let _g = crate::device::lock_globals();
            crate::control::identity::load_or_create(dir.path()).unwrap()
        };
        let host_id = identity.host_id.clone();
        let server_cfg =
            crate::control::tls::server_config(&identity.cert_der, &identity.key_der).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let server_host_id = host_id.clone();
        let server = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                let acceptor = tokio_rustls::TlsAcceptor::from(server_cfg);
                let (mut reader, mut writer) =
                    accept_control(&acceptor, &listener, &server_host_id).await;
                let id = loop {
                    match protocol::read_frame(&mut reader, MAX_CONTROL_FRAME_BYTES).await {
                        Ok(Some(ControlFrame::Call(Call { id, .. }))) => break id,
                        Ok(Some(_)) => {}
                        other => panic!("expected the call, got {other:?}"),
                    }
                };
                let bytes = protocol::encode_frame(&ControlFrame::Reply(Reply {
                    id,
                    to: ReplyTo::Call,
                    outcome: Ok(rmpv::Value::String("r".repeat(20_000).into())),
                }))
                .unwrap();
                let half = bytes.len() / 2;
                writer.write_all(&bytes[..half]).await.unwrap();
                writer.flush().await.unwrap();
                tokio::time::sleep(Duration::from_millis(300)).await;
                // a desktop that lost its place has closed by now
                let _ = writer.write_all(&bytes[half..]).await;
                let _ = writer.flush().await;
                tokio::time::sleep(Duration::from_millis(300)).await;
            });
        });
        let mut config = PersistentConfig::production(
            host_id,
            "host-device",
            addr.to_string(),
            identity.pin.clone(),
            "desk-1",
            "Desk",
            "test-token",
        );
        config.ping_interval = ping_interval;
        let client = PersistentClient::start(
            config,
            Arc::new(Recorder::default()),
            Arc::new(EchoAsk),
            Spawner::detached(),
        )
        .unwrap();
        // past the ping interval's immediate first tick
        std::thread::sleep(Duration::from_millis(250));
        let got = client.call(
            "host.info",
            rmpv::Value::Map(Vec::new()),
            Some(Duration::from_secs(3)),
        );
        client.shutdown();
        let _ = server.join();
        got.map(|v| value_to_json(&v).unwrap())
    }

    #[test]
    fn a_reply_that_arrives_in_two_halves_survives_a_ping_in_between() {
        let whole = serde_json::json!("r".repeat(20_000));
        assert_eq!(split_reply_case(Duration::from_secs(30)).unwrap(), whole);
        assert_eq!(split_reply_case(Duration::from_millis(50)).unwrap(), whole);
    }
}
