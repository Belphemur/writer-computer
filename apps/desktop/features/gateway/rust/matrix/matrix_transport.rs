//! The `matrix-sdk` 0.21 adapter behind the core's [`GatewayTransport`] seam
//! (SPECs/server-mode-spec.md §6.2–§6.3, §6.10). This is the only module importing
//! `matrix_sdk` and `matrix_sdk_base`; the core never sees the SDK types.
//!
//! One `MatrixTransport` owns a current-thread tokio runtime and the SDK client (persisted in
//! the sqlite store + `session.json` under `<data-dir>/gateway/matrix/`, 0700/0600). Its
//! synchronous trait methods `block_on` one SDK call each; the gateway worker thread calls them
//! sequentially. Event handlers collect decrypted events in a queue that `sync_once` drains.
//! Fail-closed attribution: an event is only marked `device_verified` after
//! `EncryptionInfo.sender`/`sender_device` and `encryption().get_device(...).is_verified()`
//! agree (never `verification_state`, which stayed Unverified after SAS in the phase-6 spike).

use super::gate::{
    invite_encrypted, invite_is_direct, invite_sender, joined_gate, require_encrypted,
};
use super::sas::sas_info;
use crate::agent::files::{claimed_kind, FileKind};
use crate::features::gateway::core::store::write_private;
use crate::features::gateway::core::transport::{
    ConnectionMode, EventId, FetchFailed, FileHandle, GatewayTransport, InviteEvent, JoinedRoom,
    LoginInfo, LoginRequest, MembershipEvent, MessageEvent, ReactionEvent, RoomFile, RoomId,
    SasInfo, TransportError, TransportErrorKind, TransportEvent, TransportStatus,
};
use crate::features::scope::CancelToken;
use crate::host_secret::{HostSecret, MATRIX_SESSION};
use matrix_sdk::authentication::matrix::MatrixSession;
use matrix_sdk::config::{RequestConfig, SyncSettings, SyncToken};
use matrix_sdk::deserialized_responses::{AlgorithmInfo, EncryptionInfo};
use matrix_sdk::encryption::verification::{
    SasVerification, VerificationRequest, VerificationRequestState,
};
use matrix_sdk::encryption::LocalTrust;
use matrix_sdk::ruma::api::auth_scheme::SendAccessToken;
use matrix_sdk::ruma::api::client::room::create_room::v3::{
    Request as CreateRoomRequest, RoomPreset,
};
use matrix_sdk::ruma::api::client::{authenticated_media, media};
use matrix_sdk::ruma::api::error::{ErrorKind as RumaErrorKind, StandardErrorBody};
use matrix_sdk::ruma::api::{Metadata as _, OutgoingRequestExt as _};
use matrix_sdk::ruma::events::reaction::ReactionEventContent;
use matrix_sdk::ruma::events::relation::Annotation;
use matrix_sdk::ruma::events::room::member::{MembershipState, OriginalSyncRoomMemberEvent};
use matrix_sdk::ruma::events::room::message::{MessageType, Relation, SyncRoomMessageEvent};
use matrix_sdk::ruma::events::room::redaction::SyncRoomRedactionEvent;
use matrix_sdk::ruma::events::room::{EncryptedFile, MediaSource};
use matrix_sdk::ruma::events::{
    room::encryption::RoomEncryptionEventContent, AnyStrippedStateEvent, AnyToDeviceEvent,
    InitialStateEvent, SyncMessageLikeEvent,
};
use matrix_sdk::ruma::{
    DeviceId, DeviceKeyAlgorithm, OwnedDeviceId, OwnedEventId, OwnedRoomId, OwnedTransactionId,
    OwnedUserId, UserId,
};
use matrix_sdk::{Client, EncryptionState, Room, RoomMemberships, RoomState};
use matrix_sdk_base::crypto::AttachmentDecryptor;
use parking_lot::{Mutex, RwLock};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// The passphrase of an SDK store made before each login had its own ([`SavedSession`]). It keeps no
/// secret: such a store has it until the next login.
const OLD_STORE_PASSPHRASE: &str = "writer-gateway-store-v1";
/// How long one sync pass long-polls; the gateway worker ticks every couple of hundred ms.
const SYNC_TIMEOUT: Duration = Duration::from_secs(1);
/// The bound on every non-sync SDK call made from the gateway worker: below the feature
/// scope's 5 s stop join ([`crate::close::STEP_LIMIT`]), so a stalled homeserver never keeps
/// the worker thread alive past the join.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(4);
/// A join that took longer than this has no sync of its own behind it: the homeserver is slow, and
/// the next pass brings the first messages.
const JOIN_SYNC_AFTER_MAX: Duration = Duration::from_millis(1500);
/// How long the homeserver part of one login attempt may take (password or token) in
/// production: a stalled homeserver never holds the login lock for later attempts. The local
/// store build runs before this bound (its sqlite PBKDF2 cannot be cancelled).
pub(crate) const LOGIN_TIMEOUT_BOUND: Duration = Duration::from_secs(30);
#[cfg(not(test))]
const LOGIN_TIMEOUT: Duration = LOGIN_TIMEOUT_BOUND;
#[cfg(test)]
const LOGIN_TIMEOUT: Duration = Duration::from_secs(2);
/// How long setting up the bot's cross-signing keys after a login may take: with the login's own
/// bound it stays below what the desktop waits for the answer.
const CROSS_SIGNING_TIMEOUT: Duration = Duration::from_secs(8);

/// How often a file on its way is asked whether it is still wanted: a stop, a new login and a chat that
/// ended wait no longer than this for it.
const FETCH_LOOK: Duration = Duration::from_millis(50);

/// The SDK client's request limits: one bounded timeout and one attempt (`retry_limit(1)` means no
/// retry). The core's outbox is the one place that tries again.
fn request_config() -> RequestConfig {
    RequestConfig::new().timeout(REQUEST_TIMEOUT).retry_limit(1)
}

/// The event content of one message: `body` as the plain text, and its Markdown rendered with
/// every raw `<` outside code escaped (`render::escape_raw_html`). Sends and edits both use it.
pub(crate) fn message_content(
    body: &str,
) -> matrix_sdk::ruma::events::room::message::RoomMessageEventContent {
    use matrix_sdk::ruma::events::room::message::{FormattedBody, RoomMessageEventContent};
    let safe = crate::features::gateway::core::render::escape_raw_html(body);
    match FormattedBody::markdown(safe) {
        Some(html) => RoomMessageEventContent::text_html(body, html.body),
        None => RoomMessageEventContent::text_plain(body),
    }
}

/// Run one request future on `rt` with a hard wall-clock bound; a timeout is a class-only
/// `Network` error.
fn bounded_call<T>(
    rt: &tokio::runtime::Runtime,
    timeout: Duration,
    future: impl std::future::Future<Output = Result<T, TransportError>>,
) -> Result<T, TransportError> {
    rt.block_on(async move {
        match tokio::time::timeout(timeout, future).await {
            Ok(result) => result,
            Err(_) => Err(err(TransportErrorKind::Network, "request timed out")),
        }
    })
}

/// Total verification work one sync pass may spend: below the feature scope's 5 s stop join even
/// with a 1 s sync long-poll and many queued verification flows behind a stalled homeserver.
const VERIFICATION_PASS_BUDGET: Duration = Duration::from_millis(1500);

/// One sync pass's verification budget: each SDK step gets the smaller of the per-call 4 s bound
/// and what remains of the pass budget; a timeout stops further attempts for that pass.
#[derive(Debug)]
struct VerificationBudget {
    remaining: Duration,
    timed_out: bool,
}

impl VerificationBudget {
    fn new(budget: Duration) -> Self {
        Self {
            remaining: budget,
            timed_out: false,
        }
    }

    /// Timeout for the next SDK call, or `None` once the pass budget is spent or a call timed out.
    fn next_call(&self) -> Option<Duration> {
        if self.timed_out || self.remaining.is_zero() {
            return None;
        }
        Some(self.remaining.min(REQUEST_TIMEOUT))
    }

    /// Charge one finished call; a timeout ends verification work for the pass.
    fn record(&mut self, elapsed: Duration, timed_out: bool) {
        self.remaining = self.remaining.saturating_sub(elapsed);
        if timed_out {
            self.timed_out = true;
            self.remaining = Duration::ZERO;
        }
    }
}

/// One in-room verification SDK call under the pass budget and the same 4 s bound as every other
/// request; a timeout is a class-only `network` warning and `None`.
async fn verification_call<T>(
    budget: &mut VerificationBudget,
    step: &'static str,
    future: impl std::future::Future<Output = T>,
) -> Option<T> {
    let allowance = budget.next_call()?;
    let started = std::time::Instant::now();
    match tokio::time::timeout(allowance, future).await {
        Ok(value) => {
            budget.record(started.elapsed(), false);
            Some(value)
        }
        Err(_) => {
            budget.record(started.elapsed(), true);
            log::warn!(target: "gateway", "gateway: verification {step} timed out");
            None
        }
    }
}

/// One pending incoming verification request; unknown flows are retried up to the cap.
#[derive(Debug, Clone)]
struct IncomingVerification {
    user: OwnedUserId,
    flow: String,
    attempts: u32,
}

/// Bounds on the incoming verification retry vector: deduped on (user, flow), capped and
/// dropped after a few failed lookups so an attacker or stale request cannot grow it forever.
const VERIFICATION_INCOMING_MAX: usize = 32;
const VERIFICATION_INCOMING_MAX_ATTEMPTS: u32 = 4;
/// Cap on the accepted verification-request vector (incoming is bounded too); the oldest
/// request is dropped when full and terminal requests are pruned every pass.
const VERIFICATION_REQUESTS_MAX: usize = 32;

/// The terminal-state fact the request-vector cap needs; implemented for the SDK handle and test
/// fakes.
trait VerificationRequestEntry {
    fn is_terminal(&self) -> bool;
}

impl VerificationRequestEntry for VerificationRequest {
    fn is_terminal(&self) -> bool {
        matches!(
            self.state(),
            VerificationRequestState::Done | VerificationRequestState::Cancelled(_)
        )
    }
}

/// Prune terminal requests and keep the vector bounded: drop the oldest non-terminal entry when
/// the cap is reached before pushing the new one.
fn push_verification_request<T: VerificationRequestEntry>(requests: &mut Vec<T>, request: T) {
    requests.retain(|r| !r.is_terminal());
    if requests.len() >= VERIFICATION_REQUESTS_MAX {
        requests.remove(0);
    }
    requests.push(request);
}

#[derive(Default)]
struct VerificationState {
    incoming: Vec<IncomingVerification>,
    requests: Vec<VerificationRequest>,
    tried_start: HashSet<String>,
    sas: Option<SasVerification>,
    info: Option<SasInfo>,
    /// The flow id the pending SAS belongs to: accept/reject act only on that flow.
    flow: Option<String>,
}

impl VerificationState {
    fn push_incoming(&mut self, user: OwnedUserId, flow: String, attempts: u32) {
        if self
            .incoming
            .iter()
            .any(|i| i.user == user && i.flow == flow)
        {
            return;
        }
        if self.incoming.len() >= VERIFICATION_INCOMING_MAX {
            self.incoming.remove(0);
        }
        self.incoming.push(IncomingVerification {
            user,
            flow,
            attempts,
        });
    }

    fn queue_incoming(&mut self, user: OwnedUserId, flow: String) {
        self.push_incoming(user, flow, 0);
    }

    /// Put a failed lookup back only while it is under the retry cap.
    fn retry_incoming(&mut self, user: OwnedUserId, flow: String, attempts: u32) {
        if attempts < VERIFICATION_INCOMING_MAX_ATTEMPTS {
            self.push_incoming(user, flow, attempts);
        }
    }

    fn push_request(&mut self, request: VerificationRequest) {
        push_verification_request(&mut self.requests, request);
    }

    fn prune_terminal_requests(&mut self) {
        self.requests
            .retain(|r| !VerificationRequestEntry::is_terminal(r));
    }
}

/// Is `user` in the gateway allowlist (verification requests are gated on it)?
fn user_allowed(allowlist: &HashSet<String>, user: &str) -> bool {
    allowlist.contains(user)
}

/// Clear the pending SAS only when it is still the flow `flow` (a newer flow is never wiped).
fn clear_flow_if(v: &mut VerificationState, flow: &str) {
    if v.flow.as_deref() == Some(flow) {
        v.sas = None;
        v.info = None;
        v.flow = None;
        v.tried_start.clear();
    }
}

/// Bounded on-disk replay guard (issue #121 G3, decision 5; replay identity corrected
/// 2026-12-25): a fingerprint of every decrypted message the bot accepted. The key is the outer
/// event id plus room + sender + plaintext content hash, so two distinct events carrying the
/// same text both pass (a repeated `1` answer or `ok` in one chat room) while a re-delivered
/// event is dropped. Residual: a homeserver that rewrites the outer event id around a replayed
/// ciphertext defeats the guard (the same trust anchor as the plaintext reaction ruling).
/// Bounded FIFO, saved 0600 under `<data-dir>/gateway/matrix/`.
pub(crate) const REPLAY_SET_MAX: usize = 1024;

/// The one replay fingerprint builder: event id, room, sender and the content hash.
fn replay_fingerprint(event_id: &str, room_id: &str, sender: &str, content_hash: &str) -> String {
    format!("{event_id}\u{1f}{room_id}\u{1f}{sender}\u{1f}{content_hash}")
}

#[derive(Default)]
pub(crate) struct ReplaySet {
    entries: HashSet<String>,
    order: VecDeque<String>,
    dirty: bool,
}

impl ReplaySet {
    pub(crate) fn from_saved(saved: Vec<String>) -> Self {
        let mut set = Self::default();
        for key in saved {
            if set.entries.insert(key.clone()) {
                set.order.push_back(key);
            }
        }
        while set.order.len() > REPLAY_SET_MAX {
            if let Some(old) = set.order.pop_front() {
                set.entries.remove(&old);
            }
        }
        set
    }

    /// Record `key`; `true` when it was fresh (not seen before), `false` for a replay.
    pub(crate) fn record(&mut self, key: String) -> bool {
        if self.entries.contains(&key) {
            return false;
        }
        self.entries.insert(key.clone());
        self.order.push_back(key);
        while self.order.len() > REPLAY_SET_MAX {
            if let Some(old) = self.order.pop_front() {
                self.entries.remove(&old);
            }
        }
        self.dirty = true;
        true
    }

    pub(crate) fn saved(&self) -> Vec<String> {
        self.order.iter().cloned().collect()
    }

    pub(crate) fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }
}

/// The pre-login state kept until the host settings write confirms a login, so a failed write
/// can restore the working session/store/status.
struct LoginBackup {
    backup: PathBuf,
    had_old_store: bool,
    keep_store: bool,
    old_homeserver: Option<Vec<u8>>,
    old_session: Option<String>,
    old_status: TransportStatus,
    /// What the cross-signing upload of a password login is confirmed with.
    password: Option<String>,
}

/// Serializes a login's store/session/client swap against every operation that uses the client:
/// operations take the shared lock, the swap takes the exclusive lock; `switching` makes new
/// sync passes return empty at once while a login is in flight (so a stalled homeserver never
/// blocks the worker thread).
#[derive(Default)]
struct Lifecycle {
    switching: AtomicBool,
    gate: RwLock<()>,
}

struct SwitchGuard {
    life: Arc<Lifecycle>,
}

impl Drop for SwitchGuard {
    fn drop(&mut self) {
        self.life.switching.store(false, Ordering::SeqCst);
    }
}

impl Lifecycle {
    fn begin_switch(self: &Arc<Self>) -> SwitchGuard {
        self.switching.store(true, Ordering::SeqCst);
        SwitchGuard {
            life: Arc::clone(self),
        }
    }

    fn is_switching(&self) -> bool {
        self.switching.load(Ordering::SeqCst)
    }
}

impl SwitchGuard {
    fn lock(&self) -> parking_lot::RwLockWriteGuard<'_, ()> {
        self.life.gate.write()
    }
}

/// Counts event handlers currently running, so a sync pass can wait for the handlers its sync
/// response spawned to finish instead of sleeping a fixed window.
#[derive(Default)]
struct HandlerTracker {
    active: AtomicUsize,
}

struct HandlerTicket(Arc<HandlerTracker>);

impl HandlerTracker {
    fn enter(self: &Arc<Self>) -> HandlerTicket {
        self.active.fetch_add(1, Ordering::SeqCst);
        HandlerTicket(Arc::clone(self))
    }

    fn active(&self) -> usize {
        self.active.load(Ordering::SeqCst)
    }
}

impl Drop for HandlerTicket {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The bound on waiting for the handlers a sync pass spawned (a slow device query must not hold
/// the worker thread forever).
const HANDLER_DRAIN_MAX: Duration = Duration::from_millis(100);

/// Wait (bounded) until the handlers spawned by the sync pass have finished: yield to let newly
/// spawned tasks report themselves active, then wait for `active == 0` to hold through one more
/// scheduler turn.
async fn drain_handlers(inner: &Arc<Inner>, max: Duration) {
    let deadline = tokio::time::Instant::now() + max;
    tokio::task::yield_now().await;
    loop {
        if inner.handlers.active() == 0 {
            tokio::task::yield_now().await;
            if inner.handlers.active() == 0 {
                return;
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

/// Clear the per-session queues and verification/pairing state on an account switch (or a
/// rollback), so no event from the previous account reaches the engine.
fn clear_session_state(inner: &Inner) {
    inner.events.lock().clear();
    *inner.verification.lock() = VerificationState::default();
    *inner.pairing_room.lock() = None;
    inner.invite_ok.lock().clear();
    *inner.creates.lock() = CreateWatch::default();
}

/// The most that is read of an answer that is no file: what it says went wrong is a few words.
const REFUSAL_MAX: u64 = 64 * 1024;

/// The request the SDK makes for the file at `source` (`media::DefaultMediaFetcher`). `within` is its
/// whole time: without it the client's own [`REQUEST_TIMEOUT`] would cut a large file.
async fn file_request(
    client: &Client,
    source: &MediaSource,
    within: Duration,
) -> Result<matrix_sdk::reqwest::Request, FetchFailed> {
    let bad = || FetchFailed::Failed(err(TransportErrorKind::Rejected, "no address of a file"));
    let uri = match source {
        MediaSource::Plain(uri) => uri,
        MediaSource::Encrypted(file) => &file.url,
    };
    let versions = client.supported_versions().await;
    let versions = versions.map_err(|e| sdk_failed(e.into()))?;
    let (server, token) = (client.homeserver(), client.access_token());
    let token = SendAccessToken::IfRequired(token.as_deref().unwrap_or_default());
    let by = || Cow::Borrowed(&versions);
    type Authenticated = authenticated_media::get_content::v1::Request;
    let request = if Authenticated::PATH_BUILDER.is_supported(&versions) {
        let request = Authenticated::from_uri(uri).map_err(|_| bad())?;
        request.try_into_http_request::<Vec<u8>>(server.as_str(), token, by())
    } else {
        #[allow(deprecated)]
        let request = media::get_content::v3::Request::from_url(uri).map_err(|_| bad())?;
        request.try_into_http_request::<Vec<u8>>(server.as_str(), token, by())
    };
    let request = matrix_sdk::reqwest::Request::try_from(request.map_err(|_| bad())?);
    let mut request = request.map_err(|_| bad())?;
    *request.timeout_mut() = Some(within);
    Ok(request)
}

fn sdk_failed(e: matrix_sdk::Error) -> FetchFailed {
    FetchFailed::Failed(map_sdk(&e))
}

/// An error of the connection has the address in its text: only its class is kept.
fn network_failed(_: matrix_sdk::reqwest::Error) -> FetchFailed {
    FetchFailed::Failed(err(TransportErrorKind::Network, "network"))
}

/// The body of `answer`, never more than `limit` bytes of it, whether it says how long it is or not.
/// What it says reserves no memory.
async fn body_within(
    answer: &mut matrix_sdk::reqwest::Response,
    limit: u64,
) -> Result<Vec<u8>, FetchFailed> {
    if answer.content_length().is_some_and(|said| said > limit) {
        return Err(FetchFailed::TooLarge);
    }
    let mut bytes = Vec::new();
    while let Some(part) = answer.chunk().await.map_err(network_failed)? {
        if (bytes.len() + part.len()) as u64 > limit {
            return Err(FetchFailed::TooLarge);
        }
        bytes.extend_from_slice(&part);
    }
    Ok(bytes)
}

/// What the homeserver says instead of a file, classified as every other answer of it.
async fn refusal(mut answer: matrix_sdk::reqwest::Response) -> FetchFailed {
    let body = body_within(&mut answer, REFUSAL_MAX).await;
    let said: Option<StandardErrorBody> = body.ok().and_then(|b| serde_json::from_slice(&b).ok());
    let kind = said.as_ref().map(|said| &said.kind);
    FetchFailed::Failed(map_answer(answer.status().as_u16(), kind))
}

/// Decrypt what `file` names and check it against the hash its sender gave, as the SDK does.
fn unsealed(sealed: &[u8], file: EncryptedFile) -> Result<Vec<u8>, FetchFailed> {
    let mut reader = sealed;
    let mut reader =
        AttachmentDecryptor::new(&mut reader, file.into()).map_err(|e| sdk_failed(e.into()))?;
    let mut bytes = Vec::with_capacity(sealed.len());
    // the hash is checked at the end: nothing of a file that fails is given on
    reader
        .read_to_end(&mut bytes)
        .map_err(|e| sdk_failed(e.into()))?;
    Ok(bytes)
}

/// Download and decrypt the file at `source` with one request. The SDK's own download has no limit that
/// could be set, and with its progress observed it reserves what the `Content-Length` says, so a wrong
/// one ends the process: Writer reads the bytes itself and the SDK only decrypts them. They are in
/// memory alone. `stop` is looked at while they come, and leaving drops the connection.
async fn download(
    client: &Client,
    source: MediaSource,
    limit: u64,
    within: Duration,
    stop: impl Fn() -> bool,
) -> Result<Vec<u8>, FetchFailed> {
    let bytes = async {
        let request = file_request(client, &source, within).await?;
        let answer = client.http_client().raw().execute(request).await;
        let mut answer = answer.map_err(network_failed)?;
        if !answer.status().is_success() {
            return Err(refusal(answer).await);
        }
        let bytes = body_within(&mut answer, limit).await?;
        match source {
            MediaSource::Plain(_) => Ok(bytes),
            MediaSource::Encrypted(file) => unsealed(&bytes, *file),
        }
    };
    tokio::pin!(bytes);
    loop {
        tokio::select! {
            done = &mut bytes => return done,
            () = tokio::time::sleep(FETCH_LOOK) => {}
        }
        if stop() {
            let stopped = err(TransportErrorKind::Network, "the download was stopped");
            return Err(FetchFailed::Failed(stopped));
        }
    }
}

/// Rooms the homeserver may have made although its answer never came (`createRoom` has no
/// transaction id to repeat). The engine was told the room failed, so one that turns up later is
/// left instead of staying as an invitation to a room nobody answers in.
#[derive(Default)]
struct CreateWatch {
    /// A creation is running: a new room in this sync may be its answer on the way.
    in_flight: bool,
    /// After a lost answer: every joined room that is accounted for. Kept for the session (the
    /// SDK's own retry can make a second room), so later creations are added to it.
    known: Option<HashSet<OwnedRoomId>>,
    /// The names of the rooms whose answer was lost.
    lost: HashSet<String>,
}

/// One joined room as [`orphan_rooms`] reads it.
struct RoomFacts {
    id: OwnedRoomId,
    made_by_bot: bool,
    name: Option<String>,
}

/// The joined rooms that a lost `createRoom` answer explains: made by the bot under that name.
fn orphan_rooms(watch: &CreateWatch, joined: Vec<RoomFacts>) -> Vec<OwnedRoomId> {
    let Some(known) = watch.known.as_ref().filter(|_| !watch.in_flight) else {
        return Vec::new();
    };
    let lost = |r: &RoomFacts| {
        r.name
            .as_ref()
            .is_some_and(|name| watch.lost.contains(name))
    };
    joined
        .into_iter()
        .filter(|r| r.made_by_bot && lost(r) && !known.contains(&r.id))
        .map(|r| r.id)
        .collect()
}

async fn leave_orphan_rooms(inner: &Inner, client: &Client) {
    if inner.creates.lock().known.is_none() {
        return;
    }
    let joined = client
        .joined_rooms()
        .iter()
        .map(|room| RoomFacts {
            id: room.room_id().to_owned(),
            made_by_bot: room
                .creators()
                .is_some_and(|c| c.iter().any(|u| u == room.own_user_id())),
            name: room.name(),
        })
        .collect();
    let orphans = orphan_rooms(&inner.creates.lock(), joined);
    for id in orphans {
        let Some(room) = client.get_room(&id) else {
            continue;
        };
        let left = tokio::time::timeout(VERIFICATION_PASS_BUDGET, room.leave()).await;
        // a leave that failed is tried again on the next pass; one timeout ends this pass
        if !left.is_ok_and(|result| leave_outcome(result).is_ok()) {
            return;
        }
        log::info!(target: "gateway", "gateway: left a room whose creation answer was lost");
    }
}

struct Inner {
    store_dir: PathBuf,
    session: HostSecret,
    homeserver_file: PathBuf,
    host_name: String,
    client: Mutex<Option<Client>>,
    status: Mutex<TransportStatus>,
    events: Mutex<VecDeque<TransportEvent>>,
    mode: Mutex<ConnectionMode>,
    invite_ok: Mutex<HashMap<String, bool>>,
    pairing_room: Mutex<Option<String>>,
    allowlist: Mutex<HashSet<String>>,
    verification: Mutex<VerificationState>,
    replay: Mutex<ReplaySet>,
    login_backup: Mutex<Option<LoginBackup>>,
    creates: Mutex<CreateWatch>,
    lifecycle: Arc<Lifecycle>,
    handlers: Arc<HandlerTracker>,
}

pub struct MatrixTransport {
    inner: Arc<Inner>,
    rt: tokio::runtime::Runtime,
}

impl std::fmt::Debug for MatrixTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MatrixTransport").finish_non_exhaustive()
    }
}

/// Can this member use the room: joined, or invited and not in it yet (the room's link still works
/// for them). Absent or any other state (leave, ban, knock) cannot.
fn member_can_use(membership: Option<&MembershipState>) -> bool {
    matches!(
        membership,
        Some(MembershipState::Join | MembershipState::Invite)
    )
}

/// The login as it is kept (`host_secret::MATRIX_SESSION`).
#[derive(serde::Serialize, serde::Deserialize)]
struct SavedSession {
    #[serde(flatten)]
    session: MatrixSession,
    /// The passphrase of the SDK's store, made with the login so that the two are replaced in one
    /// write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    store_passphrase: Option<String>,
}

impl SavedSession {
    fn parse(text: &str) -> Option<Self> {
        serde_json::from_str(text).ok()
    }
}

/// 244 random bits.
fn new_store_passphrase() -> String {
    let half = || uuid::Uuid::new_v4().simple();
    format!("{}{}", half(), half())
}

fn err(kind: TransportErrorKind, detail: impl Into<String>) -> TransportError {
    TransportError::new(kind, detail)
}

/// The one place the answers of a homeserver are classified (issue #121 G7/M1), by status and by the
/// `errcode` in it: only a token error is `Auth` and logs the bot out; a room-level 403 `M_FORBIDDEN`
/// (an unlisted user's invite, a send the room refuses) is `Refused` and never ends the session. A 4xx
/// is final only as the homeserver's own answer, which names an `errcode`: a proxy's page in front of it
/// says nothing about the request.
fn map_answer(code: u16, kind: Option<&RumaErrorKind>) -> TransportError {
    let token_error = matches!(
        kind,
        Some(RumaErrorKind::UnknownToken(_)) | Some(RumaErrorKind::MissingToken)
    );
    let own_answer = kind.is_some();
    match code {
        401 | 403 if token_error => err(TransportErrorKind::Auth, "token refused"),
        401 => err(TransportErrorKind::Auth, "authentication refused"),
        429 => err(TransportErrorKind::RateLimited, "rate limited"),
        // a proxy's size limit is as final as the homeserver's
        413 => err(TransportErrorKind::Rejected, "too large"),
        408 => err(TransportErrorKind::Network, "timed out"),
        403 if own_answer => err(TransportErrorKind::Refused, "forbidden"),
        400..=499 if own_answer => err(TransportErrorKind::Rejected, "request rejected"),
        _ => err(TransportErrorKind::Network, "homeserver error"),
    }
}

/// The class of an error of the SDK: [`map_answer`] for what a homeserver answered.
fn map_sdk(e: &matrix_sdk::Error) -> TransportError {
    if matches!(e, matrix_sdk::Error::AuthenticationRequired) {
        return err(TransportErrorKind::Auth, "authentication required");
    }
    if let Some(api) = e.as_client_api_error() {
        return map_answer(api.status_code.as_u16(), api.error_kind());
    }
    match e {
        matrix_sdk::Error::Timeout => err(TransportErrorKind::Network, "timed out"),
        matrix_sdk::Error::Http(_) => err(TransportErrorKind::Network, "network"),
        matrix_sdk::Error::Url(_) => {
            err(TransportErrorKind::Unconfigured, "invalid homeserver url")
        }
        _ => err(TransportErrorKind::Internal, "sdk error"),
    }
}

/// Login's own refusal (a wrong password is 403 `M_FORBIDDEN` too) is always an `Auth` class
/// answer; only the session's normal calls distinguish token errors from room refusals.
fn map_login_sdk(e: &matrix_sdk::Error) -> TransportError {
    if let Some(api) = e.as_client_api_error() {
        if matches!(api.status_code.as_u16(), 401 | 403) {
            return err(TransportErrorKind::Auth, "login refused");
        }
    }
    map_sdk(e)
}

/// A leave's outcome (M7): a room that the homeserver says is gone (404), one the bot may not leave
/// (403 — the SDK already treats Forbidden as left) or an unknown room counts as done; every
/// transient error (a proxy's 404 too) is returned so the engine's retry runs.
fn leave_outcome(result: Result<(), matrix_sdk::Error>) -> Result<(), TransportError> {
    match result {
        Ok(()) => Ok(()),
        Err(e) => {
            if let Some(api) = e.as_client_api_error() {
                let code = api.status_code.as_u16();
                if api.error_kind().is_some() && (code == 404 || code == 403) {
                    return Ok(());
                }
            }
            Err(map_sdk(&e))
        }
    }
}

fn record_error(inner: &Inner, e: &TransportError) {
    let mut st = inner.status.lock();
    st.last_error = Some(e.kind.class().to_string());
    if e.kind == TransportErrorKind::Auth {
        st.logged_in = false;
    }
}

fn clear_error(inner: &Inner) {
    inner.status.lock().last_error = None;
}

/// Refuse any symlink among the Matrix store files (everything under the matrix folder): the gateway never reads or writes through a link.
fn refuse_matrix_store(inner: &Inner) -> Result<(), TransportError> {
    let mut stack = vec![inner.store_dir.clone()];
    while let Some(path) = stack.pop() {
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(err(
                    TransportErrorKind::Internal,
                    "the matrix store must not be a symlink",
                ))
            }
            Ok(meta) if meta.is_dir() => {
                for entry in std::fs::read_dir(&path).into_iter().flatten().flatten() {
                    stack.push(entry.path());
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn read_homeserver(inner: &Inner) -> Option<String> {
    if crate::features::gateway::core::store::refuse_symlink(&inner.homeserver_file).is_err() {
        return None;
    }
    std::fs::read_to_string(&inner.homeserver_file)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn write_homeserver(inner: &Inner, homeserver: &str) -> Result<(), TransportError> {
    write_private(&inner.homeserver_file, homeserver.trim().as_bytes()).map_err(|_| {
        err(
            TransportErrorKind::Internal,
            "homeserver could not be stored",
        )
    })
}

/// Decision 8 (issue #121): share room keys only with devices trusted by their user identity
/// (never the SDK default that shares with every unverified device of a room member). The SDK
/// does not re-export the strategy type, so it is decoded through its own serde representation.
fn trusted_devices_strategy<T: serde::de::DeserializeOwned>() -> T {
    serde_json::from_str("\"OnlyTrustedDevices\"").expect("the SDK parses its own strategy")
}

async fn build_client_at(
    store: &Path,
    homeserver: &str,
    passphrase: &str,
) -> Result<Client, TransportError> {
    Client::builder()
        .homeserver_url(homeserver)
        .disable_well_known_lookup(true)
        .sqlite_store(store, Some(passphrase))
        .request_config(request_config())
        .with_room_key_recipient_strategy(trusted_devices_strategy())
        .build()
        .await
        .map_err(|_| {
            err(
                TransportErrorKind::Unconfigured,
                "client could not be built",
            )
        })
}

async fn room_is_encrypted(room: &Room) -> bool {
    match room.encryption_state() {
        EncryptionState::Unknown => room
            .latest_encryption_state()
            .await
            .is_ok_and(require_encrypted),
        state => require_encrypted(state),
    }
}

/// The sender, device and device key an event claims: the decrypted `EncryptionInfo` when present,
/// else the fallback sender with no device (which fails closed: unverified).
fn attribution_fields(
    fallback_sender: &UserId,
    info: Option<&EncryptionInfo>,
) -> (OwnedUserId, Option<OwnedDeviceId>, Option<String>) {
    let Some(info) = info else {
        return (fallback_sender.to_owned(), None, None);
    };
    let key = match &info.algorithm_info {
        AlgorithmInfo::MegolmV1AesSha2 {
            sender_claimed_keys,
            ..
        } => sender_claimed_keys
            .get(&DeviceKeyAlgorithm::Ed25519)
            .cloned(),
        _ => None,
    };
    (info.sender.clone(), info.sender_device.clone(), key)
}

async fn is_verified(
    client: &Client,
    user: &UserId,
    device: &DeviceId,
) -> Result<bool, matrix_sdk::encryption::CryptoStoreError> {
    let device = client.encryption().get_device(user, device).await?;
    Ok(device.is_some_and(|d| d.is_verified()))
}

async fn attribution(
    client: &Client,
    fallback_sender: &UserId,
    info: Option<&EncryptionInfo>,
) -> (String, Option<String>, Option<String>, bool) {
    let (sender, device, key) = attribution_fields(fallback_sender, info);
    let verified = match &device {
        Some(device) => is_verified(client, &sender, device).await.unwrap_or(false),
        None => false,
    };
    let device = device.map(|d| d.to_string());
    (sender.to_string(), device, key, verified)
}

/// An in-room verification request (`m.key.verification.request` sent as a room message): its
/// flow id is the event id (issue #121 M2). Pure so tests can pin the shape without a homeserver.
fn in_room_verification_flow(ev: &SyncRoomMessageEvent) -> Option<(OwnedUserId, String)> {
    let SyncRoomMessageEvent::Original(original) = ev else {
        return None;
    };
    matches!(
        original.content.msgtype,
        MessageType::VerificationRequest(_)
    )
    .then(|| (original.sender.clone(), original.event_id.to_string()))
}

/// Try to give the bot its own cross-signing identity so a normal client can verify it (issue
/// #121 M2). Password login can answer the UIAA upload; with a bare access token only an
/// existing identity is usable (no private keys exist in a fresh token store).
async fn ensure_cross_signing(client: &Client, password: Option<&str>) {
    use matrix_sdk::ruma::api::client::uiaa::{AuthData, Password, UserIdentifier};
    let auth = password
        .zip(client.user_id().map(|u| u.to_owned()))
        .map(|(pw, user)| {
            AuthData::Password(Password::new(UserIdentifier::from(user), pw.to_string()))
        });
    match client
        .encryption()
        .bootstrap_cross_signing_if_needed(auth)
        .await
    {
        Ok(()) => {}
        Err(e) => {
            let class = map_sdk(&e).kind.class();
            log::warn!(target: "gateway", "gateway: cross-signing bootstrap skipped ({class})");
        }
    }
}

/// Is this event an edit (`m.replace`)? Edits are ignored and counted (issue #121 G16/M10).
fn is_edit_event(ev: &SyncRoomMessageEvent) -> bool {
    matches!(
        ev,
        SyncRoomMessageEvent::Original(original)
            if matches!(
                original.content.relates_to,
                Some(matrix_sdk::ruma::events::room::message::Relation::Replacement(_))
            )
    )
}

/// What a room message is to the gateway: text it reads, a picture or PDF the agent may read, or an
/// attachment it can only say it does not read. Everything else (notices, emotes, locations...) is
/// `None`: answering a notice could set two bots talking to each other. Not `Debug`: a source holds
/// the key of its file.
enum Incoming {
    Text(String),
    File {
        caption: String,
        kind: FileKind,
        size: Option<u64>,
        source: MediaSource,
    },
    Attachment,
}

fn incoming_kind(msgtype: &MessageType) -> Option<Incoming> {
    match msgtype {
        MessageType::Text(text) => Some(Incoming::Text(text.body.clone())),
        MessageType::Image(image) => Some(Incoming::File {
            caption: image.caption().unwrap_or_default().to_string(),
            kind: FileKind::Image,
            size: image.info.as_ref().and_then(|i| i.size).map(u64::from),
            source: image.source.clone(),
        }),
        MessageType::File(file) => {
            let info = file.info.as_ref();
            let mimetype = info.and_then(|i| i.mimetype.as_deref());
            let Some(kind) = claimed_kind(mimetype, file.filename()) else {
                return Some(Incoming::Attachment);
            };
            Some(Incoming::File {
                caption: file.caption().unwrap_or_default().to_string(),
                kind,
                size: info.and_then(|i| i.size).map(u64::from),
                source: file.source.clone(),
            })
        }
        MessageType::Audio(_) | MessageType::Video(_) => Some(Incoming::Attachment),
        _ => None,
    }
}

/// Does this member list hold the bot and `user`, and nobody else?
fn only_the_pair<'a>(
    members: impl Iterator<Item = &'a UserId>,
    bot: &UserId,
    user: &UserId,
) -> bool {
    let ids: HashSet<&UserId> = members.collect();
    ids.len() == 2 && ids.contains(bot) && ids.contains(user)
}

/// Are the bot and `user_id` the only joined or invited members of `room`?
async fn is_private_with(room: &Room, user_id: &str) -> Result<bool, TransportError> {
    let user: OwnedUserId = user_id
        .parse()
        .map_err(|_| err(TransportErrorKind::Refused, "invalid user id"))?;
    let members = room
        .members(RoomMemberships::ACTIVE)
        .await
        .map_err(|e| map_sdk(&e))?;
    Ok(only_the_pair(
        members.iter().map(|m| m.user_id()),
        room.own_user_id(),
        &user,
    ))
}

/// Let `device` receive the bot's room keys while it is still unverified: `Ignored` is the SDK's
/// "share with it, do not call it verified" (`OnlyTrustedDevices` withholds the key from an
/// `Unset` device; `is_verified()` stays false, so commands still need the verification). A
/// device that already has a trust state keeps it. One whose own key is not `key` is another device
/// under the same id.
async fn share_keys_with(
    client: &Client,
    user: &UserId,
    device: &DeviceId,
    key: &str,
) -> Result<(), TransportError> {
    let store = |_| err(TransportErrorKind::Internal, "device store");
    let encryption = client.encryption();
    let mut found = encryption.get_device(user, device).await.map_err(store)?;
    if found.is_none() {
        // not in the store yet: ask the homeserver for this user's devices
        encryption
            .request_user_identity(user)
            .await
            .map_err(|e| map_sdk(&e))?;
        found = encryption.get_device(user, device).await.map_err(store)?;
    }
    // a device that just sent a message is known to the homeserver: it is late, not absent
    let found = found.ok_or_else(|| err(TransportErrorKind::Network, "unknown device"))?;
    if found.ed25519_key().map(|own| own.to_base64()).as_deref() != Some(key) {
        return Err(err(TransportErrorKind::Refused, "another device key"));
    }
    if !found.is_verified() && found.local_trust_state() == LocalTrust::Unset {
        found
            .set_local_trust(LocalTrust::Ignored)
            .await
            .map_err(store)?;
    }
    Ok(())
}

/// Has this store seen a sync? Before the first one (a new login) it knows no room, whatever the
/// homeserver has.
async fn has_synced(client: &Client) -> bool {
    matches!(
        client
            .state_store()
            .get_kv_data(matrix_sdk::store::StateStoreDataKey::SyncToken)
            .await,
        Ok(Some(_))
    )
}

/// The room `room_id` of the store. One that is not there is refused only once the store has seen
/// a sync.
async fn find_room(client: &Client, room_id: &str) -> Result<Room, TransportError> {
    let id: OwnedRoomId = room_id
        .parse()
        .map_err(|_| err(TransportErrorKind::Refused, "invalid room id"))?;
    match client.get_room(&id) {
        Some(room) => Ok(room),
        None if has_synced(client).await => Err(err(TransportErrorKind::Refused, "unknown room")),
        None => Err(err(TransportErrorKind::Network, "not synced yet")),
    }
}

fn register_handlers(inner: &Arc<Inner>, client: &Client) {
    // messages
    {
        let inner = Arc::clone(inner);
        let client_c = client.clone();
        client.add_event_handler(
            move |ev: SyncRoomMessageEvent, info: Option<EncryptionInfo>, room: Room| {
                let inner = Arc::clone(&inner);
                let client = client_c.clone();
                async move {
                    let _ticket = inner.handlers.enter();
                    if let Some((sender, flow)) = in_room_verification_flow(&ev) {
                        // in-room verification requests (Element Web's flow): allowlist-gated in
                        // an encrypted room; flow id = event id, handled by drive_verification
                        if room_is_encrypted(&room).await
                            && user_allowed(&inner.allowlist.lock(), sender.as_ref())
                        {
                            inner.verification.lock().queue_incoming(sender, flow);
                        }
                        return;
                    }
                    let SyncRoomMessageEvent::Original(original) = ev else {
                        return;
                    };
                    if original.sender == room.own_user_id() {
                        if !is_edit_event(&SyncRoomMessageEvent::Original(original.clone())) {
                            inner.events.lock().push_back(TransportEvent::Echo {
                                room_id: room.room_id().to_string(),
                                event_id: original.event_id.to_string(),
                            });
                        }
                        return;
                    }
                    // edits (`m.replace`) are ignored and counted, never run as a new turn or
                    // answer to an open question (issue #121 G16/M10, decision 7)
                    if is_edit_event(&SyncRoomMessageEvent::Original(original.clone())) {
                        inner.events.lock().push_back(TransportEvent::Ignored);
                        return;
                    }
                    let Some(incoming) = incoming_kind(&original.content.msgtype) else {
                        inner.events.lock().push_back(TransportEvent::Ignored);
                        return;
                    };
                    if info.is_none() || !room_is_encrypted(&room).await {
                        inner.events.lock().push_back(TransportEvent::Ignored);
                        return;
                    }
                    let (sender, sender_device, sender_key, device_verified) =
                        attribution(&client, &original.sender, info.as_ref()).await;
                    // G3 replay guard: the per-message identity (outer event id) plus the
                    // authenticated plaintext hash; a homeserver that rewrites the event id is
                    // the documented residual
                    let content = serde_json::to_string(&original.content).unwrap_or_default();
                    let content_hash = crate::hash::sha256_hex(content.as_bytes());
                    let fingerprint = replay_fingerprint(
                        original.event_id.as_ref(),
                        room.room_id().as_str(),
                        &sender,
                        &content_hash,
                    );
                    if !inner.replay.lock().record(fingerprint) {
                        log::info!(target: "gateway", "gateway: replayed event dropped");
                        return;
                    }
                    let (room_id, event_id) =
                        (room.room_id().to_string(), original.event_id.to_string());
                    let reply_to = match &original.content.relates_to {
                        Some(Relation::Reply(reply)) => {
                            Some(reply.in_reply_to.event_id.to_string())
                        }
                        _ => None,
                    };
                    let event = |body| MessageEvent {
                        room_id: room_id.clone(),
                        event_id: event_id.clone(),
                        sender,
                        sender_device,
                        sender_key,
                        device_verified,
                        encrypted: true,
                        body,
                        sent_at: Some(u64::from(original.origin_server_ts.get())),
                        reply_to,
                    };
                    let event = match incoming {
                        Incoming::Text(body) => TransportEvent::Message(event(body)),
                        Incoming::File {
                            caption,
                            kind,
                            size,
                            source,
                        } => TransportEvent::Attachment {
                            message: event(caption),
                            file: Some(RoomFile {
                                room_id: room_id.clone(),
                                event_id: event_id.clone(),
                                kind,
                                size,
                                handle: FileHandle::new(source),
                            }),
                        },
                        Incoming::Attachment => TransportEvent::Attachment {
                            message: event(String::new()),
                            file: None,
                        },
                    };
                    inner.events.lock().push_back(event);
                }
            },
        );
    }
    // reactions: Matrix reactions are never encrypted (matrix-sdk 0.21 does not encrypt
    // `m.reaction`). The owner ruling (issue #121 G1) keeps them as the approval gesture, so a
    // plaintext reaction is accepted only inside an encrypted room and attributed by its sender
    // user id against the allowlist (no device proof exists or is required; the residual risk is
    // a homeserver forging/replaying a reaction from the allowlisted user id, recorded in the
    // spec and ADR). Every other event kind still needs EncryptionInfo + a verified device.
    {
        let inner = Arc::clone(inner);
        client.add_event_handler(
            move |ev: SyncMessageLikeEvent<ReactionEventContent>, room: Room| {
                let inner = Arc::clone(&inner);
                async move {
                    let _ticket = inner.handlers.enter();
                    let SyncMessageLikeEvent::Original(original) = ev else {
                        return;
                    };
                    // the choices the bot itself puts on a card
                    if original.sender == room.own_user_id() {
                        return;
                    }
                    if !room_is_encrypted(&room).await
                        || !user_allowed(&inner.allowlist.lock(), original.sender.as_ref())
                    {
                        inner.events.lock().push_back(TransportEvent::Ignored);
                        return;
                    }
                    let sender = original.sender.to_string();
                    inner
                        .events
                        .lock()
                        .push_back(TransportEvent::Reaction(ReactionEvent {
                            room_id: room.room_id().to_string(),
                            event_id: original.event_id.to_string(),
                            target_event_id: original.content.relates_to.event_id.to_string(),
                            sender,
                            sender_device: None,
                            device_verified: false,
                            encrypted: false,
                            key: original.content.relates_to.key,
                        }));
                }
            },
        );
    }
    // a reaction taken back: only the id of what was removed, which the engine knows or does not
    {
        let inner = Arc::clone(inner);
        client.add_event_handler(move |ev: SyncRoomRedactionEvent, room: Room| {
            let inner = Arc::clone(&inner);
            async move {
                let _ticket = inner.handlers.enter();
                let SyncRoomRedactionEvent::Original(original) = ev else {
                    return;
                };
                if !user_allowed(&inner.allowlist.lock(), original.sender.as_ref()) {
                    return;
                }
                let rules = room.clone_info().room_version_rules_or_default();
                let removed = original.redacts(&rules.redaction).to_string();
                inner.events.lock().push_back(TransportEvent::EventRemoved {
                    room_id: room.room_id().to_string(),
                    removed_event_id: removed,
                    sender: original.sender.to_string(),
                });
            }
        });
    }
    // membership
    {
        let inner = Arc::clone(inner);
        client.add_event_handler(move |ev: OriginalSyncRoomMemberEvent, room: Room| {
            let inner = Arc::clone(&inner);
            async move {
                let _ticket = inner.handlers.enter();
                let encrypted = room_is_encrypted(&room).await;
                let left = matches!(
                    ev.content.membership,
                    MembershipState::Leave | MembershipState::Ban
                );
                inner
                    .events
                    .lock()
                    .push_back(TransportEvent::Membership(MembershipEvent {
                        room_id: room.room_id().to_string(),
                        user_id: ev.state_key.to_string(),
                        left,
                        sender: ev.sender.to_string(),
                        sender_device: None,
                        device_verified: false,
                        encrypted,
                    }));
            }
        });
    }
    // incoming verification requests (to-device)
    {
        let inner = Arc::clone(inner);
        client.add_event_handler(move |ev: AnyToDeviceEvent| {
            let inner = Arc::clone(&inner);
            async move {
                let _ticket = inner.handlers.enter();
                if let AnyToDeviceEvent::KeyVerificationRequest(request) = ev {
                    let sender = request.sender;
                    // only an allowlisted user's verification request is considered
                    if user_allowed(&inner.allowlist.lock(), sender.as_ref()) {
                        let flow = request.content.transaction_id.to_string();
                        inner.verification.lock().queue_incoming(sender, flow);
                    }
                }
            }
        });
    }
}

async fn ensure_client(inner: &Arc<Inner>) -> Result<Client, TransportError> {
    refuse_matrix_store(inner)?;
    if let Some(client) = inner.client.lock().clone() {
        return Ok(client);
    }
    let homeserver = read_homeserver(inner)
        .ok_or_else(|| err(TransportErrorKind::Unconfigured, "no homeserver configured"))?;
    let unusable = |why: &str| {
        let e = err(TransportErrorKind::Auth, why);
        record_error(inner, &e);
        e
    };
    let saved = match inner.session.read() {
        Ok(Some(text)) => {
            Some(SavedSession::parse(&text).ok_or_else(|| unusable("session is corrupt"))?)
        }
        Ok(None) => None,
        Err(_) => return Err(unusable("session could not be read")),
    };
    let passphrase = saved
        .as_ref()
        .and_then(|s| s.store_passphrase.as_deref())
        .unwrap_or(OLD_STORE_PASSPHRASE);
    let client = build_client_at(&inner.store_dir.join("store"), &homeserver, passphrase)
        .await
        .inspect_err(|e| record_error(inner, e))?;
    if let Some(SavedSession { session, .. }) = saved {
        client.restore_session(session).await.map_err(|e| {
            let mapped = map_sdk(&e);
            record_error(inner, &mapped);
            mapped
        })?;
        {
            let mut st = inner.status.lock();
            st.logged_in = true;
            st.user_id = client.user_id().map(|u| u.to_string());
            st.device_id = client.device_id().map(|d| d.to_string());
        }
    } else {
        // no saved session yet: an unconfigured client (login will create the session)
    }
    register_handlers(inner, &client);
    *inner.client.lock() = Some(client.clone());
    Ok(client)
}

fn shape_sas(inner: &Inner) {
    let mut v = inner.verification.lock();
    if v.sas
        .as_ref()
        .is_some_and(|s| s.is_done() || s.is_cancelled())
    {
        v.sas = None;
        v.info = None;
        v.flow = None;
        v.requests.clear();
        v.incoming.clear();
        v.tried_start.clear();
        return;
    }
    if let Some(sas) = &v.sas {
        if let (Some(emojis), Some(decimals)) = (sas.emoji(), sas.decimals()) {
            v.info = Some(sas_info(
                emojis,
                decimals,
                Some(sas.other_user_id().to_string()),
                Some(sas.other_device().device_id().to_string()),
                v.flow.clone(),
            ));
        }
    } else {
        v.info = None;
    }
}

/// One pass's attempt to start a `Ready` request's SAS. The flow is latched as started only
/// once the SDK returned the SAS; a timeout or an empty answer releases the latch so a later
/// pass retries instead of bricking verification until restart.
async fn start_ready_sas<S, F, Fut>(
    verification: &Mutex<VerificationState>,
    budget: &mut VerificationBudget,
    flow: &str,
    start: F,
) -> Option<S>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<Option<S>, matrix_sdk::Error>>,
{
    let first = {
        let mut v = verification.lock();
        v.sas.is_none() && v.tried_start.insert(flow.to_string())
    };
    if !first {
        return None;
    }
    match verification_call(budget, "start_sas", start()).await {
        Some(Ok(Some(sas))) => Some(sas),
        _ => {
            verification.lock().tried_start.remove(flow);
            None
        }
    }
}

/// One pass's attempt to accept a `Transitioned` request's SAS under the pass budget. `true`
/// only when the accept call succeeded; a timeout or error leaves the request queued for a
/// later pass so the SAS handle is never stored unaccepted.
async fn accept_transitioned_sas(
    verification: &Mutex<VerificationState>,
    budget: &mut VerificationBudget,
    flow: &str,
    accept: impl std::future::Future<Output = Result<(), matrix_sdk::Error>>,
) -> bool {
    if verification.lock().sas.is_some() {
        verification.lock().requests.retain(|r| r.flow_id() != flow);
        return false;
    }
    matches!(
        verification_call(budget, "sas_accept", accept).await,
        Some(Ok(()))
    )
}

async fn drive_verification(inner: &Arc<Inner>, client: &Client) {
    inner.verification.lock().prune_terminal_requests();
    let allowlist = inner.allowlist.lock().clone();
    let incoming: Vec<IncomingVerification> = {
        let mut v = inner.verification.lock();
        std::mem::take(&mut v.incoming)
            .into_iter()
            .filter(|i| user_allowed(&allowlist, i.user.as_ref()))
            .collect()
    };
    let mut budget = VerificationBudget::new(VERIFICATION_PASS_BUDGET);
    let mut retry = Vec::new();
    let mut deferred = Vec::new();
    for item in incoming {
        let IncomingVerification {
            user,
            flow,
            attempts,
        } = item;
        if budget.next_call().is_none() {
            deferred.push((user, flow, attempts));
            continue;
        }
        let found = verification_call(
            &mut budget,
            "lookup",
            client.encryption().get_verification_request(&user, &flow),
        )
        .await;
        match found {
            Some(Some(request)) => {
                if !user_allowed(&allowlist, request.other_user_id().as_ref()) {
                    continue;
                }
                if matches!(request.state(), VerificationRequestState::Requested { .. }) {
                    let _ = verification_call(&mut budget, "accept", request.accept()).await;
                }
                let mut v = inner.verification.lock();
                if !v.requests.iter().any(|r| r.flow_id() == flow) {
                    v.push_request(request);
                }
            }
            Some(None) | None => retry.push((user, flow, attempts + 1)),
        }
    }
    {
        let mut v = inner.verification.lock();
        for (user, flow, attempts) in retry {
            v.retry_incoming(user, flow, attempts);
        }
        for (user, flow, attempts) in deferred {
            v.push_incoming(user, flow, attempts);
        }
        v.requests
            .retain(|r| user_allowed(&allowlist, r.other_user_id().as_ref()));
    }
    let requests = inner.verification.lock().requests.clone();
    for request in requests {
        if budget.next_call().is_none() {
            break;
        }
        let flow = request.flow_id().to_string();
        match request.state() {
            VerificationRequestState::Ready { .. } => {
                if let Some(sas) = start_ready_sas(&inner.verification, &mut budget, &flow, || {
                    request.start_sas()
                })
                .await
                {
                    let mut v = inner.verification.lock();
                    if v.sas.is_none() {
                        v.sas = Some(sas);
                        v.flow = Some(flow.clone());
                    }
                    v.requests.retain(|r| r.flow_id() != flow);
                }
            }
            VerificationRequestState::Transitioned { verification } => {
                if let Some(sas) = verification.sas() {
                    let accepted = accept_transitioned_sas(
                        &inner.verification,
                        &mut budget,
                        &flow,
                        sas.accept(),
                    )
                    .await;
                    if accepted {
                        let mut v = inner.verification.lock();
                        if v.sas.is_none() {
                            v.sas = Some(sas);
                            v.flow = Some(flow.clone());
                        }
                        v.requests.retain(|r| r.flow_id() != flow);
                    }
                }
            }
            VerificationRequestState::Requested { .. } => {
                let _ = verification_call(&mut budget, "accept", request.accept()).await;
            }
            VerificationRequestState::Done | VerificationRequestState::Cancelled(_) => {
                let mut v = inner.verification.lock();
                v.requests.retain(|r| r.flow_id() != flow);
                v.tried_start.remove(&flow);
            }
            _ => {}
        }
    }
    shape_sas(inner);
}

/// The invite event an invited room's stripped state describes, if it names a sender.
fn invite_from_stripped(
    bot: &str,
    room_id: &str,
    events: &[matrix_sdk::ruma::serde::Raw<AnyStrippedStateEvent>],
) -> Option<InviteEvent> {
    let encrypted = invite_encrypted(events);
    let sender = invite_sender(events, bot)?;
    let is_direct = invite_is_direct(events, bot, &sender);
    Some(InviteEvent {
        room_id: room_id.to_string(),
        sender,
        encrypted,
        is_direct,
    })
}

async fn scan_invites(
    inner: &Arc<Inner>,
    client: &Client,
    response: &matrix_sdk::sync::SyncResponse,
) {
    let bot = client.user_id().map(|u| u.to_string()).unwrap_or_default();
    for (room_id, invited) in &response.rooms.invited {
        let events: &[matrix_sdk::ruma::serde::Raw<AnyStrippedStateEvent>] =
            &invited.invite_state.events;
        let Some(event) = invite_from_stripped(&bot, room_id.as_ref(), events) else {
            continue;
        };
        inner
            .invite_ok
            .lock()
            .insert(event.room_id.clone(), event.encrypted);
        // a sync carries an invite once, when it changes: the engine keeps the one it is joining
        // and decides on every other (pairing room live, allowlist, join cap).
        inner.events.lock().push_back(TransportEvent::Invite(event));
    }
}

/// Events per room one sync returns: enough for what was written while the host was down. Older
/// ones are reported as a gap.
const TIMELINE_LIMIT: u32 = 100;

fn sync_settings(wait: Duration) -> SyncSettings {
    let mut filter = matrix_sdk::ruma::api::client::filter::FilterDefinition::default();
    filter.room.timeline.limit = Some(TIMELINE_LIMIT.into());
    SyncSettings::new()
        .filter(filter.into())
        .timeout(wait)
        .token(SyncToken::ReusePrevious)
}

/// Does this timeline hold `user`'s own join?
fn joins(events: &[matrix_sdk::deserialized_responses::TimelineEvent], user: &str) -> bool {
    events.iter().any(|event| {
        let raw = event.raw();
        let field = |name: &str| raw.get_field::<String>(name).ok().flatten();
        let membership = || {
            let content = raw
                .get_field::<serde_json::Value>("content")
                .ok()
                .flatten()?;
            Some(content.get("membership")?.as_str()? == "join")
        };
        field("type").as_deref() == Some("m.room.member")
            && field("state_key").as_deref() == Some(user)
            && membership() == Some(true)
    })
}

/// Tell the core when a sync left out a room's older events. A homeserver also marks a room the
/// bot has just joined or made as limited: nothing was missed there.
fn queue_gap(inner: &Inner, room_id: &str, bot: &str, timeline: &matrix_sdk::sync::Timeline) {
    if timeline.limited && !joins(&timeline.events, bot) {
        inner.events.lock().push_back(TransportEvent::Gap {
            room_id: room_id.to_string(),
        });
    }
}

/// One sync that waits up to `wait` for something new. It is never cut short from outside: a sync
/// dropped between its store and its handlers would lose the messages it brought.
async fn do_sync(inner: &Arc<Inner>, wait: Duration) -> Result<(), TransportError> {
    let client = ensure_client(inner).await?;
    // the first sync of a session has nothing to continue from: every long room is cut there
    let continued = has_synced(&client).await;
    let response = client.sync_once(sync_settings(wait)).await.map_err(|e| {
        let mapped = map_sdk(&e);
        record_error(inner, &mapped);
        mapped
    })?;
    clear_error(inner);
    scan_invites(inner, &client, &response).await;
    leave_orphan_rooms(inner, &client).await;
    let bot = client.user_id().map(|u| u.to_string()).unwrap_or_default();
    for (room_id, joined) in response.rooms.joined.iter().filter(|_| continued) {
        queue_gap(inner, room_id.as_str(), &bot, &joined.timeline);
    }
    drive_verification(inner, &client).await;
    drain_handlers(inner, HANDLER_DRAIN_MAX).await;
    flush_replay(inner);
    Ok(())
}

/// The saved replay set. A damaged file must not keep the gateway down until someone deletes it by
/// hand: the set starts empty and dirty, so the next sync pass writes a good file. What that costs
/// is the history from before the restart (one old message could be replayed once).
fn load_replay(path: &Path) -> ReplaySet {
    let raw = match std::fs::read(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return ReplaySet::default(),
        Err(_) => return reset_replay("unreadable"),
    };
    match serde_json::from_slice::<Vec<String>>(&raw) {
        Ok(saved) => ReplaySet::from_saved(saved),
        Err(_) => reset_replay("corrupt"),
    }
}

fn reset_replay(why: &str) -> ReplaySet {
    log::warn!(target: "gateway", "gateway: replay.json is {why}, starting with an empty set");
    ReplaySet {
        dirty: true,
        ..ReplaySet::default()
    }
}

/// Persist the bounded replay set (0600, symlinks refused) when a message was newly recorded.
fn flush_replay(inner: &Inner) {
    let dirty = {
        let mut r = inner.replay.lock();
        r.take_dirty()
    };
    if !dirty {
        return;
    }
    let saved = inner.replay.lock().saved();
    let bytes = match serde_json::to_vec(&saved) {
        Ok(b) => b,
        Err(_) => return,
    };
    if let Err(e) = write_private(&inner.store_dir.join("replay.json"), &bytes) {
        log::warn!(target: "gateway", "gateway: replay store not saved ({e})");
    }
}

fn drain_filtered(inner: &Inner) -> Vec<TransportEvent> {
    let mode = *inner.mode.lock();
    let pairing_room = inner.pairing_room.lock().clone();
    let mut out = Vec::new();
    let mut queue = inner.events.lock();
    let events: Vec<TransportEvent> = queue.drain(..).collect();
    for event in events {
        let keep = match event {
            TransportEvent::Invite(_) => true,
            _ if mode == ConnectionMode::Full => true,
            _ if mode == ConnectionMode::PairingOnly => {
                let room = match &event {
                    TransportEvent::Message(m) | TransportEvent::Attachment { message: m, .. } => {
                        Some(m.room_id.as_str())
                    }
                    TransportEvent::Reaction(r) => Some(r.room_id.as_str()),
                    TransportEvent::Membership(m) => Some(m.room_id.as_str()),
                    TransportEvent::Gap { room_id }
                    | TransportEvent::Echo { room_id, .. }
                    | TransportEvent::EventRemoved { room_id, .. } => Some(room_id.as_str()),
                    TransportEvent::Invite(_) | TransportEvent::Ignored => None,
                };
                room.is_some() && pairing_room.as_deref() == room
            }
            _ => false,
        };
        if keep {
            out.push(event);
        }
    }
    out
}

impl MatrixTransport {
    /// [`Self::over`] on a host whose secrets are files.
    #[cfg(test)]
    pub fn new(data_dir: &Path, host_name: String) -> Result<Self, String> {
        Self::over(data_dir, host_name, None)
    }

    /// Build the adapter for one host data dir and host name, with the login in `store` when the
    /// host has an encrypted one. No connection is opened yet.
    pub fn over(
        data_dir: &Path,
        host_name: String,
        store: Option<Arc<crate::plugin_secrets::PluginSecrets>>,
    ) -> Result<Self, String> {
        let gateway_dir = data_dir.join("gateway");
        crate::features::gateway::core::store::ensure_gateway_dir(&gateway_dir)?;
        let store_dir = gateway_dir.join("matrix");
        crate::features::gateway::core::store::ensure_gateway_dir(&store_dir)?;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .thread_name("gateway-matrix")
            .build()
            .map_err(|_| "the matrix runtime could not be started".to_string())?;
        let replay_path = store_dir.join("replay.json");
        crate::features::gateway::core::store::refuse_symlink(&replay_path)
            .map_err(|_| "the matrix store must not be a symlink".to_string())?;
        let replay = load_replay(&replay_path);
        let inner = Arc::new(Inner {
            session: HostSecret::new(MATRIX_SESSION, data_dir, store),
            homeserver_file: store_dir.join("homeserver"),
            store_dir,
            host_name,
            client: Mutex::new(None),
            status: Mutex::new(TransportStatus::default()),
            events: Mutex::new(VecDeque::new()),
            mode: Mutex::new(ConnectionMode::Idle),
            invite_ok: Mutex::new(HashMap::new()),
            pairing_room: Mutex::new(None),
            allowlist: Mutex::new(HashSet::new()),
            verification: Mutex::new(VerificationState::default()),
            replay: Mutex::new(replay),
            login_backup: Mutex::new(None),
            creates: Mutex::new(CreateWatch::default()),
            lifecycle: Arc::new(Lifecycle::default()),
            handlers: Arc::new(HandlerTracker::default()),
        });
        // a symlinked store file makes the adapter unusable rather than following it
        if let Err(e) = refuse_matrix_store(&inner) {
            return Err(format!("the matrix store is unusable ({})", e.kind.class()));
        }
        // restore a persisted session eagerly, if any (no network): status reports logged-in
        if !matches!(inner.session.read(), Ok(None)) && read_homeserver(&inner).is_some() {
            if let Err(e) = rt.block_on(ensure_client(&inner)) {
                log::warn!(
                    target: "gateway",
                    "gateway: matrix session restore failed ({})",
                    e.kind.class()
                );
            }
        }
        Ok(Self { inner, rt })
    }

    fn bounded<T>(
        &self,
        future: impl std::future::Future<Output = Result<T, TransportError>>,
    ) -> Result<T, TransportError> {
        let _operation = self.inner.lifecycle.gate.read();
        bounded_call(&self.rt, REQUEST_TIMEOUT, future)
    }

    async fn require_room(&self, room_id: &str) -> Result<Room, TransportError> {
        let client = self
            .inner
            .client
            .lock()
            .clone()
            .ok_or_else(|| err(TransportErrorKind::Unconfigured, "not logged in"))?;
        let room = find_room(&client, room_id).await?;
        if !room_is_encrypted(&room).await {
            return Err(err(TransportErrorKind::Refused, "unencrypted room"));
        }
        Ok(room)
    }
}

/// Whether a re-login reuses the existing crypto store: only when the saved session names the
/// same account and device (issue #121 M11).
fn keep_session_store(
    old: Option<&SavedSession>,
    new_session: &MatrixSession,
    store_exists: bool,
) -> bool {
    if !store_exists {
        return false;
    }
    old.is_some_and(|old| {
        old.session.meta.user_id == new_session.meta.user_id
            && old.session.meta.device_id == new_session.meta.device_id
    })
}

/// Puts back the login there was before a login that did not stand.
fn put_session_back(inner: &Inner, old: Option<&str>) -> Result<(), TransportError> {
    match old {
        Some(text) => inner.session.write(text),
        None => inner.session.remove(),
    }
    .map_err(|_| err(TransportErrorKind::Internal, "session rollback"))
}

/// Does the access token's `/account/whoami` user name the bot the caller asked to log in as?
/// Both must parse as Matrix user ids and be equal; anything else fails closed.
fn token_user_matches(requested: &str, whoami: &str) -> bool {
    match (
        requested.trim().parse::<OwnedUserId>(),
        whoami.trim().parse::<OwnedUserId>(),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

impl GatewayTransport for MatrixTransport {
    fn status(&self) -> TransportStatus {
        self.inner.status.lock().clone()
    }

    fn set_mode(&self, mode: ConnectionMode) -> Result<(), TransportError> {
        *self.inner.mode.lock() = mode;
        if mode == ConnectionMode::Idle {
            self.inner.events.lock().clear();
            *self.inner.pairing_room.lock() = None;
        }
        if mode != ConnectionMode::PairingOnly {
            *self.inner.pairing_room.lock() = None;
        }
        Ok(())
    }

    // The exclusive lifecycle guard is intentionally held across the local store/client build
    // awaits: every client operation takes the shared guard first, so no other client can touch
    // the store while the swap installs (no lock ordering, no async lock needed).
    #[allow(clippy::await_holding_lock)]
    fn login(&self, request: LoginRequest) -> Result<LoginInfo, TransportError> {
        let inner = Arc::clone(&self.inner);
        let homeserver = request.homeserver.trim().to_string();
        let user = request.user.trim().to_string();
        self.rt.block_on(async move {
            let switch = inner.lifecycle.begin_switch();
            refuse_matrix_store(&inner)?;
            // read before anything is changed: a store that does not answer is not "no login"
            let old_session = inner
                .session
                .read()
                .map_err(|_| err(TransportErrorKind::Internal, "session could not be read"))?;
            let passphrase = new_store_passphrase();
            // A temporary client/store under <data-dir>/gateway/: the working client, the
            // persistent store, session.json, the homeserver file and (through the engine) the
            // settings are only replaced once the login really succeeded.
            let gateway_dir = inner
                .store_dir
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| inner.store_dir.clone());
            let temp_dir = gateway_dir.join(format!("matrix-login-{}", uuid::Uuid::new_v4()));
            crate::features::gateway::core::store::ensure_gateway_dir(&temp_dir)
                .map_err(|_| err(TransportErrorKind::Internal, "matrix login folder"))?;
            let temp_store = temp_dir.join("store");
            let login = async {
                // The SDK's sqlite store open runs synchronous PBKDF2 key derivation that a
                // tokio timeout cannot cancel, so the client build is outside the homeserver
                // timeout; the bound covers the network work only.
                let client = build_client_at(&temp_store, &homeserver, &passphrase).await?;
                let result =
                    tokio::time::timeout(LOGIN_TIMEOUT, async {
                        let display_name = format!("Writer {}", inner.host_name);
                        if let Some(password) = &request.password {
                            client
                                .matrix_auth()
                                .login_username(&user, password)
                                .initial_device_display_name(&display_name)
                                .send()
                                .await
                                .map(|_| ())
                                .map_err(|e| map_login_sdk(&e))?;
                        } else if let Some(token) = &request.access_token {
                            // access-token login needs the device id: ask the homeserver's whoami
                            let url = format!(
                                "{}/_matrix/client/v3/account/whoami",
                                homeserver.trim_end_matches('/')
                            );
                            let http = reqwest::Client::builder()
                                .timeout(REQUEST_TIMEOUT)
                                .connect_timeout(REQUEST_TIMEOUT)
                                .build()
                                .map_err(|_| err(TransportErrorKind::Internal, "whoami client"))?;
                            let response =
                                http.get(url).bearer_auth(token).send().await.map_err(|_| {
                                    err(TransportErrorKind::Network, "whoami failed")
                                })?;
                            if !response.status().is_success() {
                                return Err(if matches!(response.status().as_u16(), 401 | 403) {
                                    err(TransportErrorKind::Auth, "token refused")
                                } else {
                                    err(TransportErrorKind::Refused, "whoami refused")
                                });
                            }
                            let body: serde_json::Value = response
                                .json()
                                .await
                                .map_err(|_| err(TransportErrorKind::Internal, "whoami answer"))?;
                            let user_id: OwnedUserId = body
                                .get("user_id")
                                .and_then(|v| v.as_str())
                                .ok_or_else(|| err(TransportErrorKind::Auth, "no user id"))?
                                .parse()
                                .map_err(|_| err(TransportErrorKind::Auth, "invalid user id"))?;
                            if !token_user_matches(&user, user_id.as_str()) {
                                return Err(err(
                                    TransportErrorKind::Refused,
                                    "token belongs to another user",
                                ));
                            }
                            let device_id: OwnedDeviceId = body
                                .get("device_id")
                                .and_then(|v| v.as_str())
                                .ok_or_else(|| err(TransportErrorKind::Auth, "no device id"))?
                                .into();
                            let session = MatrixSession {
                                meta: matrix_sdk::SessionMeta { user_id, device_id },
                                tokens: matrix_sdk::SessionTokens {
                                    access_token: token.clone(),
                                    refresh_token: None,
                                },
                            };
                            client
                                .restore_session(session)
                                .await
                                .map_err(|e| map_sdk(&e))?;
                        } else {
                            return Err(err(TransportErrorKind::Refused, "missing credential"));
                        }
                        let session = client.matrix_auth().session().ok_or_else(|| {
                            err(TransportErrorKind::Auth, "no session after login")
                        })?;
                        let user_id = client
                            .user_id()
                            .map(|u| u.to_string())
                            .ok_or_else(|| err(TransportErrorKind::Auth, "no user id"))?;
                        let device_id = client
                            .device_id()
                            .map(|d| d.to_string())
                            .ok_or_else(|| err(TransportErrorKind::Auth, "no device id"))?;
                        Ok::<_, TransportError>((session, user_id, device_id))
                    })
                    .await
                    .unwrap_or_else(|_| Err(err(TransportErrorKind::Network, "login timed out")));
                drop(client);
                result
            };
            let login = login.await;
            let (session, user_id, device_id) = match login {
                Ok(v) => v,
                Err(e) => {
                    let _ = std::fs::remove_dir_all(&temp_dir);
                    // the working session and its status stay exactly as they were
                    inner.status.lock().last_error = Some(e.kind.class().to_string());
                    return Err(e);
                }
            };
            // exclusive against every in-flight sync/op until the swap is installed
            let _switch_write = switch.lock();
            let real_store = inner.store_dir.join("store");
            let backup = inner
                .store_dir
                .join(format!("store.prev-{}", uuid::Uuid::new_v4()));
            let old_homeserver = std::fs::read(&inner.homeserver_file).ok();
            let old_saved = old_session.as_deref().and_then(SavedSession::parse);
            let old_status = inner.status.lock().clone();
            let had_old_store = real_store.exists();
            let keep_store = keep_session_store(old_saved.as_ref(), &session, had_old_store);
            let saved = SavedSession {
                session,
                // a store that is kept keeps its own
                store_passphrase: match keep_store {
                    true => old_saved.and_then(|old| old.store_passphrase),
                    false => Some(passphrase),
                },
            };
            if keep_store {
                // same account and device: keep the crypto store (and its verified keys) and
                // replace only the token (issue #121 M11)
                let _ = std::fs::remove_dir_all(&temp_dir);
            } else {
                if had_old_store {
                    std::fs::rename(&real_store, &backup)
                        .map_err(|_| err(TransportErrorKind::Internal, "matrix store swap"))?;
                }
                if std::fs::rename(&temp_store, &real_store).is_err() {
                    if had_old_store {
                        let _ = std::fs::rename(&backup, &real_store);
                    }
                    let _ = std::fs::remove_dir_all(&temp_dir);
                    return Err(err(TransportErrorKind::Internal, "matrix store swap"));
                }
                let _ = std::fs::remove_dir_all(&temp_dir);
            }
            // stop using the old client before a second client opens the (possibly same) store
            let old_client = inner.client.lock().take();
            drop(old_client);
            let had_old_session = old_session.is_some();
            let had_old_homeserver = old_homeserver.is_some();
            let prepare = async {
                write_homeserver(&inner, &homeserver)?;
                let text = serde_json::to_string(&saved)
                    .map_err(|_| err(TransportErrorKind::Internal, "session encode"))?;
                inner
                    .session
                    .write(&text)
                    .map_err(|_| err(TransportErrorKind::Internal, "session store"))?;
                let passphrase = saved.store_passphrase.as_deref();
                let client = build_client_at(
                    &real_store,
                    &homeserver,
                    passphrase.unwrap_or(OLD_STORE_PASSPHRASE),
                )
                .await?;
                client
                    .restore_session(saved.session)
                    .await
                    .map_err(|e| map_sdk(&e))?;
                Ok::<_, TransportError>(client)
            }
            .await;
            let client = match prepare {
                Ok(client) => client,
                Err(e) => {
                    // roll the store, session and homeserver files back; the old client stayed
                    if !keep_store {
                        let _ = std::fs::remove_dir_all(&real_store);
                        if had_old_store {
                            let _ = std::fs::rename(&backup, &real_store);
                        }
                    }
                    match old_homeserver {
                        Some(bytes) => {
                            let _ = write_private(&inner.homeserver_file, &bytes);
                        }
                        None => {
                            let _ = std::fs::remove_file(&inner.homeserver_file);
                        }
                    }
                    let _ = put_session_back(&inner, old_session.as_deref());
                    if had_old_session && had_old_homeserver {
                        let _ = ensure_client(&inner).await;
                    }
                    inner.status.lock().last_error = Some(e.kind.class().to_string());
                    return Err(e);
                }
            };
            register_handlers(&inner, &client);
            *inner.client.lock() = Some(client);
            clear_session_state(&inner);
            {
                let mut st = inner.status.lock();
                st.logged_in = true;
                st.user_id = Some(user_id.clone());
                st.device_id = Some(device_id.clone());
                st.last_error = None;
            }
            *inner.login_backup.lock() = Some(LoginBackup {
                backup,
                had_old_store,
                keep_store,
                old_homeserver,
                old_session,
                old_status,
                password: request.password,
            });
            Ok(LoginInfo {
                user_id,
                device_id,
                verify_again: (had_old_session || had_old_store) && !keep_store,
            })
        })
    }

    fn confirm_login(&self) {
        let inner = &self.inner;
        let backup = inner.login_backup.lock().take();
        let Some(b) = backup else {
            return;
        };
        if b.had_old_store && !b.keep_store {
            let _ = std::fs::remove_dir_all(&b.backup);
        }
        // Only now is it settled which store the bot keeps. Keys made on any other one would be
        // published and then deleted, and the server would name an identity the bot does not have.
        let _operation = inner.lifecycle.gate.read();
        let client = inner.client.lock().clone();
        if let Some(client) = client {
            let set_up = bounded_call(&self.rt, CROSS_SIGNING_TIMEOUT, async {
                ensure_cross_signing(&client, b.password.as_deref()).await;
                Ok(())
            });
            if set_up.is_err() {
                log::warn!(target: "gateway", "gateway: cross-signing setup timed out");
            }
        }
    }

    fn rollback_login(&self) -> Result<(), TransportError> {
        let inner = Arc::clone(&self.inner);
        let backup = inner.login_backup.lock().take();
        let Some(b) = backup else {
            return Ok(());
        };
        // a download under way lets go of the old client at once
        let switch = inner.lifecycle.begin_switch();
        let _write = switch.lock();
        // stop using the new client before touching the store/session files
        *inner.client.lock() = None;
        let real_store = inner.store_dir.join("store");
        if !b.keep_store {
            let _ = std::fs::remove_dir_all(&real_store);
            if b.had_old_store {
                std::fs::rename(&b.backup, &real_store)
                    .map_err(|_| err(TransportErrorKind::Internal, "matrix store rollback"))?;
            }
        } else if b.backup.exists() {
            let _ = std::fs::remove_dir_all(&b.backup);
        }
        let had_old_homeserver = b.old_homeserver.is_some();
        let had_old_session = b.old_session.is_some();
        match b.old_homeserver {
            Some(bytes) => {
                write_private(&inner.homeserver_file, &bytes)
                    .map_err(|_| err(TransportErrorKind::Internal, "homeserver rollback"))?;
            }
            None => {
                let _ = std::fs::remove_file(&inner.homeserver_file);
            }
        }
        put_session_back(&inner, b.old_session.as_deref())?;
        clear_session_state(&inner);
        if had_old_session && had_old_homeserver {
            if let Err(e) = self.rt.block_on(ensure_client(&inner)) {
                let mut st = inner.status.lock();
                *st = b.old_status;
                st.last_error = Some(e.kind.class().to_string());
                return Err(e);
            }
        }
        *inner.status.lock() = b.old_status;
        Ok(())
    }

    fn sync_once(&self) -> Result<Vec<TransportEvent>, TransportError> {
        let inner = Arc::clone(&self.inner);
        if inner.lifecycle.is_switching() {
            return Ok(Vec::new());
        }
        if *inner.mode.lock() == ConnectionMode::Idle {
            return Ok(Vec::new());
        }
        if !inner.status.lock().logged_in {
            return Err(err(TransportErrorKind::Auth, "not logged in"));
        }
        let _operation = self.inner.lifecycle.gate.read();
        self.rt
            .block_on(async move { do_sync(&inner, SYNC_TIMEOUT).await })?;
        Ok(drain_filtered(&self.inner))
    }

    fn create_encrypted_room(&self, name: &str, invite: &str) -> Result<RoomId, TransportError> {
        let inner = Arc::clone(&self.inner);
        let lost_name = name.to_string();
        let name = name.to_string();
        let invite = invite.to_string();
        let joined_before: HashSet<OwnedRoomId> = {
            let client = self.inner.client.lock().clone();
            let rooms = client.map(|c| c.joined_rooms()).unwrap_or_default();
            rooms.iter().map(|r| r.room_id().to_owned()).collect()
        };
        self.inner.creates.lock().in_flight = true;
        let created = self.bounded(async move {
            let client = ensure_client(&inner).await?;
            let invite_user: OwnedUserId = invite
                .parse()
                .map_err(|_| err(TransportErrorKind::Refused, "invalid user id"))?;
            let mut request = CreateRoomRequest::new();
            request.initial_state = vec![InitialStateEvent::with_empty_state_key(
                RoomEncryptionEventContent::with_recommended_defaults(),
            )
            .to_raw_any()];
            request.invite = vec![invite_user];
            request.preset = Some(RoomPreset::PrivateChat);
            request.name = Some(name);
            let room = client.create_room(request).await.map_err(|e| {
                let mapped = map_sdk(&e);
                record_error(&inner, &mapped);
                mapped
            })?;
            if !joined_gate(room.latest_encryption_state().await) {
                let _ = room.leave().await;
                let _ = room.forget().await;
                let e = err(TransportErrorKind::Refused, "encryption not enabled");
                record_error(&inner, &e);
                return Err(e);
            }
            Ok(room.room_id().to_string())
        });
        let mut watch = self.inner.creates.lock();
        watch.in_flight = false;
        match &created {
            Ok(id) => {
                if let (Some(known), Ok(id)) = (watch.known.as_mut(), id.parse()) {
                    known.insert(id);
                }
            }
            Err(e) if e.kind == TransportErrorKind::Network => {
                watch.known.get_or_insert(joined_before);
                watch.lost.insert(lost_name);
            }
            Err(_) => {}
        }
        drop(watch);
        created
    }

    fn is_joined(&self, room_id: &str, user_id: &str) -> Result<bool, TransportError> {
        let inner = Arc::clone(&self.inner);
        let room_id = room_id.to_string();
        let user_id = user_id.to_string();
        self.bounded(async move {
            let client = ensure_client(&inner).await?;
            let uid: OwnedUserId = user_id
                .parse()
                .map_err(|_| err(TransportErrorKind::Refused, "invalid user id"))?;
            let room = find_room(&client, &room_id).await?;
            let member = room.get_member(&uid).await.map_err(|e| {
                let mapped = map_sdk(&e);
                record_error(&inner, &mapped);
                mapped
            })?;
            Ok(member_can_use(member.as_ref().map(|m| m.membership())))
        })
    }

    fn trust_pairing_device(
        &self,
        user_id: &str,
        device_id: &str,
        key: &str,
    ) -> Result<(), TransportError> {
        let inner = Arc::clone(&self.inner);
        self.bounded(async move {
            let client = ensure_client(&inner).await?;
            let user: OwnedUserId = user_id
                .parse()
                .map_err(|_| err(TransportErrorKind::Refused, "invalid user id"))?;
            share_keys_with(&client, &user, device_id.into(), key).await
        })
    }

    fn forget_pairing_device(&self, user_id: &str, device_id: &str) -> Result<(), TransportError> {
        let inner = Arc::clone(&self.inner);
        self.bounded(async move {
            let store = |_| err(TransportErrorKind::Internal, "device store");
            let client = ensure_client(&inner).await?;
            let user: OwnedUserId = user_id
                .parse()
                .map_err(|_| err(TransportErrorKind::Refused, "invalid user id"))?;
            let device = client
                .encryption()
                .get_device(&user, device_id.into())
                .await;
            match device.map_err(store)? {
                // only what the pairing gave: a trust set another way is not this one's to take
                Some(device) if device.local_trust_state() == LocalTrust::Ignored => device
                    .set_local_trust(LocalTrust::Unset)
                    .await
                    .map_err(store),
                _ => Ok(()),
            }
        })
    }

    fn device_verified(&self, user_id: &str, device_id: &str) -> Result<bool, TransportError> {
        let inner = Arc::clone(&self.inner);
        self.bounded(async move {
            let client = ensure_client(&inner).await?;
            let user: OwnedUserId = user_id
                .parse()
                .map_err(|_| err(TransportErrorKind::Refused, "invalid user id"))?;
            is_verified(&client, &user, device_id.into())
                .await
                .map_err(|_| err(TransportErrorKind::Internal, "device store"))
        })
    }

    fn join_room(
        &self,
        room_id: &str,
        direct_with: Option<&str>,
    ) -> Result<JoinedRoom, TransportError> {
        let inner = Arc::clone(&self.inner);
        let room_id = room_id.to_string();
        let started = std::time::Instant::now();
        let is_direct = self.bounded(async {
            // kept until the join is through: a join that timed out is tried again
            let allowed = inner
                .invite_ok
                .lock()
                .get(&room_id)
                .copied()
                .unwrap_or(false);
            if !allowed {
                return Err(err(
                    TransportErrorKind::Refused,
                    "invite was not an encrypted invite",
                ));
            }
            let client = ensure_client(&inner).await?;
            let rid: matrix_sdk::ruma::OwnedRoomId = room_id
                .parse()
                .map_err(|_| err(TransportErrorKind::Refused, "invalid room id"))?;
            let room = client
                .get_room(&rid)
                .ok_or_else(|| err(TransportErrorKind::Refused, "unknown invite"))?;
            if room.state() != RoomState::Joined {
                room.join().await.map_err(|e| {
                    let mapped = map_sdk(&e);
                    record_error(&inner, &mapped);
                    mapped
                })?;
            }
            // the stripped invite's flag is not trusted alone: verify the joined room's state
            if !joined_gate(room.latest_encryption_state().await) {
                let _ = room.leave().await;
                let _ = room.forget().await;
                let e = err(TransportErrorKind::Refused, "unencrypted room");
                record_error(&inner, &e);
                return Err(e);
            }
            if *inner.mode.lock() == ConnectionMode::PairingOnly {
                *inner.pairing_room.lock() = Some(room_id.clone());
            }
            // before the invite is forgotten and the first messages are taken: a check that cannot
            // be made fails the join, and the engine makes the same call again
            match direct_with {
                Some(user) => is_private_with(&room, user).await,
                None => Ok(false),
            }
        })?;
        // The join is through. Its first messages usually come with a sync at once; when that one
        // fails they come with the next pass.
        if started.elapsed() < JOIN_SYNC_AFTER_MAX {
            let _operation = inner.lifecycle.gate.read();
            let _ = self.rt.block_on(do_sync(&inner, Duration::ZERO));
        }
        inner.invite_ok.lock().remove(&room_id);
        // newest events after the join: collect this room's decrypted messages, keep the
        // last 10, and leave every other queued event for the next sync drain
        let mut messages: Vec<MessageEvent> = Vec::new();
        inner.events.lock().retain(|event| match event {
            TransportEvent::Message(m) if m.room_id == room_id && m.encrypted => {
                messages.push(m.clone());
                false
            }
            _ => true,
        });
        if messages.len() > 10 {
            messages = messages.split_off(messages.len() - 10);
        }
        Ok(JoinedRoom {
            messages,
            is_direct,
        })
    }

    fn leave_room(&self, room_id: &str) -> Result<(), TransportError> {
        let inner = Arc::clone(&self.inner);
        if inner.pairing_room.lock().as_deref() == Some(room_id) {
            *inner.pairing_room.lock() = None;
        }
        inner.invite_ok.lock().remove(room_id);
        let room_id = room_id.to_string();
        self.bounded(async move {
            let client = match inner.client.lock().clone() {
                Some(c) => c,
                None => {
                    // no session/client to leave with: a real room was not left, so the caller
                    // keeps its persisted pairing room and retries
                    return Err(err(
                        TransportErrorKind::Unconfigured,
                        "no matrix session to leave the room",
                    ));
                }
            };
            let rid: matrix_sdk::ruma::OwnedRoomId = match room_id.parse() {
                Ok(r) => r,
                Err(_) => return Err(err(TransportErrorKind::Refused, "invalid room id")),
            };
            let Some(room) = client.get_room(&rid) else {
                return Ok(());
            };
            if room.state() == RoomState::Joined || room.state() == RoomState::Invited {
                if let Err(e) = leave_outcome(room.leave().await) {
                    record_error(&inner, &e);
                    return Err(e);
                }
            }
            let _ = room.forget().await;
            Ok(())
        })
    }

    fn decline_invite(&self, room_id: &str) -> Result<(), TransportError> {
        // leave + forget (idempotent, NotFound ignored) and clear the invite bookkeeping; with
        // no session there is nothing to leave, so declining stays harmless
        match self.leave_room(room_id) {
            Err(e) if e.kind == TransportErrorKind::Unconfigured => Ok(()),
            other => other,
        }
    }

    fn send_message(
        &self,
        room_id: &str,
        body: &str,
        txn_id: &str,
    ) -> Result<EventId, TransportError> {
        let inner = Arc::clone(&self.inner);
        let room_id = room_id.to_string();
        let content = message_content(body);
        let txn_id: OwnedTransactionId = txn_id.into();
        self.bounded(async move {
            let room = self.require_room(&room_id).await?;
            let sent = room
                .send(content)
                .with_transaction_id(txn_id)
                .await
                .map_err(|e| {
                    let mapped = map_sdk(&e);
                    record_error(&inner, &mapped);
                    mapped
                })?;
            Ok(sent.response.event_id.to_string())
        })
    }

    fn send_reaction(
        &self,
        room_id: &str,
        event_id: &str,
        key: &str,
        txn_id: &str,
    ) -> Result<(), TransportError> {
        let inner = Arc::clone(&self.inner);
        let room_id = room_id.to_string();
        let key = key.to_string();
        let event_id: Result<OwnedEventId, _> = event_id.parse();
        let txn_id: OwnedTransactionId = txn_id.into();
        self.bounded(async move {
            let room = self.require_room(&room_id).await?;
            let event_id =
                event_id.map_err(|_| err(TransportErrorKind::Refused, "invalid event id"))?;
            let content = ReactionEventContent::new(Annotation::new(event_id, key));
            room.send(content)
                .with_transaction_id(txn_id)
                .await
                .map_err(|e| {
                    let mapped = map_sdk(&e);
                    record_error(&inner, &mapped);
                    mapped
                })?;
            Ok(())
        })
    }

    fn fetch_file(
        &self,
        file: &RoomFile,
        limit: u64,
        within: Duration,
        cancel: &CancelToken,
    ) -> Result<Vec<u8>, FetchFailed> {
        let failed = |kind, detail: &str| FetchFailed::Failed(err(kind, detail));
        let inner = &self.inner;
        if inner.lifecycle.is_switching() {
            return Err(failed(TransportErrorKind::Network, "a login is under way"));
        }
        let _operation = inner.lifecycle.gate.read();
        let source = file.handle.get::<MediaSource>().cloned();
        let source = source.ok_or_else(|| failed(TransportErrorKind::Rejected, "unknown file"))?;
        let client = inner.client.lock().clone();
        let client =
            client.ok_or_else(|| failed(TransportErrorKind::Unconfigured, "not logged in"))?;
        // a login waits for the lock this holds: it is let go when one begins
        let stop = || cancel.is_cancelled() || inner.lifecycle.is_switching();
        self.rt.block_on(async {
            let bytes = download(&client, source, limit, within, stop);
            match tokio::time::timeout(within, bytes).await {
                Ok(done) => done,
                Err(_) => Err(failed(
                    TransportErrorKind::Network,
                    "the download timed out",
                )),
            }
        })
    }

    fn edit_message(
        &self,
        room_id: &str,
        event_id: &str,
        body: &str,
    ) -> Result<(), TransportError> {
        let inner = Arc::clone(&self.inner);
        let room_id = room_id.to_string();
        let event_id = event_id.to_string();
        let content = message_content(body);
        self.bounded(async move {
            let room = self.require_room(&room_id).await?;
            let eid: OwnedEventId = event_id
                .parse()
                .map_err(|_| err(TransportErrorKind::Refused, "invalid event id"))?;
            let content = room
                .make_edit_event(
                    &eid,
                    matrix_sdk::room::edit::EditedContent::RoomMessage(content.into()),
                )
                .await
                .map_err(|e| match e {
                    // the original event could not be fetched: the edit itself was not refused
                    matrix_sdk::room::edit::EditError::Fetch(e) => map_sdk(&e),
                    _ => err(TransportErrorKind::Refused, "edit refused"),
                })?;
            room.send(content).await.map_err(|e| {
                let mapped = map_sdk(&e);
                record_error(&inner, &mapped);
                mapped
            })?;
            Ok(())
        })
    }

    fn set_room_tag(&self, room_id: &str, tag: &str, on: bool) -> Result<(), TransportError> {
        let result: Result<(), TransportError> = self.bounded(async move {
            let room = self.require_room(room_id).await?;
            let user_tag: matrix_sdk::ruma::events::tag::UserTagName =
                format!("u.{tag}")
                    .parse()
                    .map_err(|_| err(TransportErrorKind::Refused, "invalid tag"))?;
            let name = matrix_sdk::ruma::events::tag::TagName::User(user_tag);
            if on {
                let _ = room
                    .set_tag(name, matrix_sdk::ruma::events::tag::TagInfo::new())
                    .await;
            } else {
                let _ = room.remove_tag(name).await;
            }
            Ok(())
        });
        result
    }

    fn set_typing(&self, room_id: &str, on: bool) {
        // the SDK sends only when the notice changes or is about to expire
        if let Ok(room) = self.bounded(self.require_room(room_id)) {
            // runs beside the next request or sync pass, never in front of one
            self.rt.spawn(async move {
                let _ = tokio::time::timeout(REQUEST_TIMEOUT, room.typing_notice(on)).await;
            });
        }
    }

    fn set_allowlist(&self, users: &[String]) {
        *self.inner.allowlist.lock() = users.iter().cloned().collect();
    }

    fn pending_sas(&self) -> Option<SasInfo> {
        self.inner.verification.lock().info.clone()
    }

    fn accept_verification(&self, flow: &str) -> Result<(), TransportError> {
        let (current, sas) = {
            let v = self.inner.verification.lock();
            match (v.flow.clone(), v.sas.clone()) {
                (Some(current), sas) => {
                    if current != flow {
                        return Err(err(
                            TransportErrorKind::Refused,
                            "verification flow mismatch",
                        ));
                    }
                    match sas {
                        Some(sas) => (current, sas),
                        None => return Ok(()),
                    }
                }
                (None, _) => return Ok(()),
            }
        };
        self.bounded(async move { sas.confirm().await.map_err(|e| map_sdk(&e)) })?;
        clear_flow_if(&mut self.inner.verification.lock(), &current);
        Ok(())
    }

    fn reject_verification(&self, flow: &str) -> Result<(), TransportError> {
        let (current, sas) = {
            let v = self.inner.verification.lock();
            match (v.flow.clone(), v.sas.clone()) {
                (Some(current), sas) => {
                    if current != flow {
                        return Err(err(
                            TransportErrorKind::Refused,
                            "verification flow mismatch",
                        ));
                    }
                    match sas {
                        Some(sas) => (current, sas),
                        None => return Ok(()),
                    }
                }
                (None, _) => return Ok(()),
            }
        };
        let _ = self.bounded(async move { sas.cancel().await.map_err(|e| map_sdk(&e)) });
        clear_flow_if(&mut self.inner.verification.lock(), &current);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::api_tests::{self, Media, TestApi};
    use super::*;

    fn session_file(t: &MatrixTransport) -> PathBuf {
        t.inner.store_dir.join("session.json")
    }

    #[test]
    fn a_corrupt_persisted_session_surfaces_an_auth_error_in_status() {
        let dir = tempfile::tempdir().unwrap();
        let matrix = dir.path().join("gateway").join("matrix");
        std::fs::create_dir_all(&matrix).unwrap();
        std::fs::write(matrix.join("homeserver"), b"https://m.example").unwrap();
        std::fs::write(matrix.join("session.json"), b"{bad").unwrap();
        let t = MatrixTransport::new(dir.path(), "writer-server".into()).unwrap();
        assert!(!t.status().logged_in);
        assert_eq!(t.status().last_error.as_deref(), Some("auth"));
    }

    #[test]
    fn bounded_call_times_out_to_a_network_error_and_passes_answers_through() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let started = std::time::Instant::now();
        let e = bounded_call(&rt, Duration::from_millis(20), async {
            tokio::time::sleep(Duration::from_secs(30)).await;
            Ok::<(), TransportError>(())
        })
        .unwrap_err();
        assert_eq!(e.kind, TransportErrorKind::Network);
        assert!(started.elapsed() < Duration::from_secs(2));
        let ok = bounded_call(&rt, Duration::from_millis(50), async {
            Ok::<u8, TransportError>(7)
        })
        .unwrap();
        assert_eq!(ok, 7);
    }

    #[test]
    fn a_member_can_use_a_room_once_joined_or_invited() {
        assert!(member_can_use(Some(&MembershipState::Join)));
        assert!(member_can_use(Some(&MembershipState::Invite)));
        assert!(!member_can_use(Some(&MembershipState::Leave)));
        assert!(!member_can_use(Some(&MembershipState::Ban)));
        assert!(!member_can_use(Some(&MembershipState::Knock)));
        assert!(!member_can_use(None));
    }

    #[test]
    fn map_sdk_classifies_errors_without_leaking_messages() {
        let e = map_sdk(&matrix_sdk::Error::AuthenticationRequired);
        assert_eq!(e.kind, TransportErrorKind::Auth);
        let e = map_sdk(&matrix_sdk::Error::Timeout);
        assert_eq!(e.kind, TransportErrorKind::Network);
        let e = map_sdk(&matrix_sdk::Error::AuthenticationRequired);
        assert_eq!(e.kind, TransportErrorKind::Auth);
    }

    #[test]
    fn a_notice_is_never_answered_and_an_attachment_is_told_apart() {
        let kind = |value: serde_json::Value| {
            incoming_kind(&serde_json::from_value::<MessageType>(value).unwrap())
        };
        let text = kind(serde_json::json!({"msgtype": "m.text", "body": "hi"}));
        assert!(matches!(text, Some(Incoming::Text(body)) if body == "hi"));
        for (attachment, name) in [
            ("m.file", "x"),
            ("m.file", "notes.zip"),
            ("m.audio", "x.png"),
            ("m.video", "x.png"),
        ] {
            let value = serde_json::json!({
                "msgtype": attachment, "body": name, "url": "mxc://m.example/x"
            });
            assert!(
                matches!(kind(value), Some(Incoming::Attachment)),
                "{attachment} {name}"
            );
        }
        for other in ["m.notice", "m.emote"] {
            let value = serde_json::json!({"msgtype": other, "body": "x"});
            assert!(kind(value).is_none(), "{other}");
        }
    }

    #[test]
    fn a_picture_or_pdf_is_told_by_what_is_said_of_it_and_a_name_is_no_caption() {
        use serde_json::json;
        let file = |mut value: serde_json::Value| {
            value["url"] = json!("mxc://m.example/x");
            match incoming_kind(&serde_json::from_value::<MessageType>(value).unwrap()) {
                Some(Incoming::File {
                    caption,
                    kind,
                    size,
                    ..
                }) => Some((kind, caption, size)),
                _ => None,
            }
        };
        let (image, pdf) = (FileKind::Image, FileKind::Document);
        for (value, expected) in [
            (
                json!({"msgtype": "m.image", "body": "a.jpg", "info": {"size": 7}}),
                Some((image, "", Some(7))),
            ),
            (
                json!({"msgtype": "m.image", "body": "what is it?", "filename": "a.jpg"}),
                Some((image, "what is it?", None)),
            ),
            (
                json!({"msgtype": "m.image", "body": "a.jpg", "filename": "a.jpg"}),
                Some((image, "", None)),
            ),
            (
                json!({"msgtype": "m.file", "body": "read it", "filename": "A.PDF"}),
                Some((pdf, "read it", None)),
            ),
            (
                json!({"msgtype": "m.file", "body": "scan", "info": {"mimetype": "application/pdf"}}),
                Some((pdf, "", None)),
            ),
            (
                json!({"msgtype": "m.file", "body": "IMG.HEIC", "info": {"mimetype": "image/heic"}}),
                Some((image, "", None)),
            ),
            (
                json!({"msgtype": "m.file", "body": "a.zip", "info": {"mimetype": "application/zip"}}),
                None,
            ),
            (
                json!({"msgtype": "m.file", "body": "a.png", "info": {"mimetype": "application/pdf"}}),
                Some((pdf, "", None)),
            ),
            (
                json!({"msgtype": "m.file", "body": "IMG.HEIC"}),
                Some((image, "", None)),
            ),
        ] {
            let said = expected.map(|(kind, caption, size)| (kind, caption.to_string(), size));
            assert_eq!(file(value.clone()), said, "{value}");
        }
    }

    #[test]
    fn a_direct_room_holds_the_bot_and_the_user_only() {
        let ids: Vec<OwnedUserId> = ["@bot:m.example", "@alice:m.example", "@bob:m.example"]
            .iter()
            .map(|u| u.parse().unwrap())
            .collect();
        let (bot, alice) = (&ids[0], &ids[1]);
        let pair =
            |members: &[OwnedUserId]| only_the_pair(members.iter().map(AsRef::as_ref), bot, alice);
        assert!(pair(&ids[..2]));
        assert!(!pair(&ids), "a third member");
        assert!(!pair(&ids[..1]), "the user is not there");
        assert!(!pair(&[ids[0].clone(), ids[2].clone()]), "someone else");
    }

    const BOT: &str = "@bot:m.example";
    const ALICE: &str = "@alice:m.example";

    fn login_request(api: &TestApi, token: Option<&str>) -> LoginRequest {
        LoginRequest {
            homeserver: api.url.clone(),
            user: BOT.into(),
            password: token.is_none().then(|| "pw".into()),
            access_token: token.map(str::to_string),
        }
    }

    /// A logged-in adapter against the canned API.
    fn logged_in(api: &TestApi, dir: &Path) -> MatrixTransport {
        let t = MatrixTransport::new(dir, "writer-server".into()).unwrap();
        t.login(login_request(api, Some("@bot:m.example/BOTDEV")))
            .unwrap();
        t.confirm_login();
        t.set_mode(ConnectionMode::Full).unwrap();
        t
    }

    /// Alice's `device` with new keys made in `store`: the homeserver now names these for its id.
    fn phone(t: &MatrixTransport, api: &TestApi, store: &Path, device: &str) -> Client {
        t.rt.block_on(async {
            let client = build_client_at(store, &api.url, "phone").await.unwrap();
            let session = MatrixSession {
                meta: matrix_sdk::SessionMeta {
                    user_id: ALICE.parse().unwrap(),
                    device_id: device.into(),
                },
                tokens: matrix_sdk::SessionTokens {
                    access_token: format!("{ALICE}/{device}"),
                    refresh_token: None,
                },
            };
            client.restore_session(session).await.unwrap();
            client.sync_once(sync_settings(SYNC_TIMEOUT)).await.unwrap();
            client
        })
    }

    /// [`phone`], for a test that needs only the device's own key.
    fn publish_device(t: &MatrixTransport, api: &TestApi, store: &Path, device: &str) -> String {
        let client = phone(t, api, store, device);
        t.rt.block_on(client.encryption().ed25519_key()).unwrap()
    }

    fn got_room_key(api: &TestApi, device: &str) -> bool {
        api.take_to_device(ALICE, device)
            .contains(&"m.room.encrypted".to_string())
    }

    #[test]
    fn a_new_crypto_store_trusts_the_paired_device_again_by_its_key_only() {
        let api = TestApi::start();
        let (bot_dir, phones) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let t = MatrixTransport::new(bot_dir.path(), "writer-server".into()).unwrap();
        let room = "!dm:m.example";
        let members = vec![api_tests::member(BOT), api_tests::member(ALICE)];
        api.set_members(members.clone());
        let [key, _] = ["PHONE", "OTHER"]
            .map(|device| publish_device(&t, &api, &phones.path().join(device), device));
        // a password login makes a new device and so a new crypto store
        let login = || {
            t.login(login_request(&api, None)).unwrap();
            t.confirm_login();
            t.set_mode(ConnectionMode::Full).unwrap();
            // the new store knows no room yet: that is no refusal of the room
            let early = t.send_message(room, "early", "t0").unwrap_err();
            assert_eq!(early.kind, TransportErrorKind::Network);
            api.queue_sync(api_tests::joined_room(room, ALICE, &members));
            t.sync_once().unwrap();
            let unknown = t.send_message("!nowhere:m.example", "x", "t0").unwrap_err();
            assert_eq!(unknown.kind, TransportErrorKind::Refused);
        };
        login();
        t.trust_pairing_device(ALICE, "PHONE", &key).unwrap();
        t.send_message(room, "Paired.", "t1").unwrap();
        assert!(got_room_key(&api, "PHONE"));

        login();
        t.send_message(room, "to nobody", "t2").unwrap();
        assert!(!got_room_key(&api, "PHONE"), "a new store trusts no device");
        t.trust_pairing_device(ALICE, "PHONE", &key).unwrap();
        t.send_message(room, "to the phone", "t3").unwrap();
        assert!(got_room_key(&api, "PHONE"));
        assert!(!got_room_key(&api, "OTHER"));

        // the homeserver names other keys for the same device id, to a new store that was begun
        // because the session file is gone
        publish_device(&t, &api, &phones.path().join("impostor"), "PHONE");
        std::fs::remove_file(session_file(&t)).unwrap();
        login();
        let e = t.trust_pairing_device(ALICE, "PHONE", &key).unwrap_err();
        assert_eq!(e.kind, TransportErrorKind::Refused);
        t.send_message(room, "to nobody", "t4").unwrap();
        assert!(!got_room_key(&api, "PHONE"));
    }

    #[test]
    fn the_pairing_device_gets_the_room_key_and_stays_unverified() {
        let api = TestApi::start();
        let (bot_dir, phone_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let t = logged_in(&api, bot_dir.path());
        // the user's two devices, both unknown to the bot: they only publish their keys
        let [key, _] = ["PHONE", "OTHER"]
            .map(|device| publish_device(&t, &api, &phone_dir.path().join(device), device));
        let room = "!dm:m.example";
        let members = vec![api_tests::member(BOT), api_tests::member(ALICE)];
        api.set_members(members.clone());
        api.queue_sync(api_tests::joined_room(room, ALICE, &members));
        t.sync_once().unwrap();
        let private =
            t.rt.block_on(async { is_private_with(&t.require_room(room).await?, ALICE).await });
        assert!(private.unwrap());

        // before pairing neither device is given the key
        t.send_message(room, "nobody reads this", "t1").unwrap();
        for device in ["PHONE", "OTHER"] {
            let got = api.take_to_device(ALICE, device);
            assert!(!got.contains(&"m.room.encrypted".to_string()), "{got:?}");
        }
        t.trust_pairing_device(ALICE, "PHONE", &key).unwrap();
        t.send_message(room, "Paired.", "t2").unwrap();
        let got = api.take_to_device(ALICE, "PHONE");
        assert!(got.contains(&"m.room.encrypted".to_string()), "{got:?}");
        let got = api.take_to_device(ALICE, "OTHER");
        assert!(!got.contains(&"m.room.encrypted".to_string()), "{got:?}");

        let client = t.inner.client.lock().clone().unwrap();
        let alice: OwnedUserId = ALICE.parse().unwrap();
        let phone = || {
            t.rt.block_on(client.encryption().get_device(&alice, "PHONE".into()))
                .unwrap()
                .unwrap()
        };
        assert!(
            !phone().is_verified(),
            "commands still need the verification"
        );
        assert_eq!(phone().local_trust_state(), LocalTrust::Ignored);
        let ghost = t.trust_pairing_device(ALICE, "GHOST", &key).unwrap_err();
        assert_eq!(ghost.kind, TransportErrorKind::Network, "it may still come");
        // what the pairing gave is taken back when the user is removed
        t.forget_pairing_device(ALICE, "PHONE").unwrap();
        assert_eq!(phone().local_trust_state(), LocalTrust::Unset);
        t.forget_pairing_device(ALICE, "GHOST").unwrap();
    }

    const DM: &str = "!dm:m.example";

    /// A room of Alice's phone and the bot in which each reads the other.
    struct Dm {
        api: TestApi,
        t: MatrixTransport,
        phone: Client,
        dirs: [tempfile::TempDir; 2],
    }

    impl Dm {
        fn new() -> Self {
            let api = TestApi::start();
            let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
            let t = logged_in(&api, dirs[0].path());
            t.set_allowlist(&[ALICE.to_string()]);
            let phone = phone(&t, &api, dirs[1].path(), "PHONE");
            let members = vec![api_tests::member(BOT), api_tests::member(ALICE)];
            api.set_members(members.clone());
            api.queue_sync(api_tests::joined_room(DM, ALICE, &members));
            t.sync_once().unwrap();
            api.queue_sync(api_tests::joined_room(DM, ALICE, &members));
            let bot = t.inner.client.lock().clone().unwrap();
            t.rt.block_on(async {
                phone.sync_once(sync_settings(SYNC_TIMEOUT)).await.unwrap();
                let key = bot.encryption().ed25519_key().await.unwrap();
                let user: OwnedUserId = BOT.parse().unwrap();
                share_keys_with(&phone, &user, "BOTDEV".into(), &key)
                    .await
                    .unwrap();
            });
            Self {
                api,
                t,
                phone,
                dirs,
            }
        }

        /// The phone sends this content, encrypted; what the bot makes of it.
        fn say(&self, content: serde_json::Value) -> Vec<TransportEvent> {
            let id: OwnedRoomId = DM.parse().unwrap();
            let room = self.phone.get_room(&id).unwrap();
            let sent = async { room.send_raw("m.room.message", content).await };
            self.t.rt.block_on(sent).unwrap();
            let mut answer = self.api.timeline(DM, ALICE, &self.api.last_sent());
            let keys = self.api.to_device_events(BOT, "BOTDEV");
            answer["to_device"] = serde_json::json!({ "events": keys });
            self.api.queue_sync(answer);
            self.t.sync_once().unwrap()
        }

        /// The one file the bot sees in what the phone sends.
        fn file(&self, content: serde_json::Value) -> (MessageEvent, RoomFile) {
            let mut events = self.say(content);
            match (events.len(), events.pop()) {
                (1, Some(TransportEvent::Attachment { message, file })) => (message, file.unwrap()),
                (n, last) => panic!("{n} events, {last:?}"),
            }
        }

        /// What the phone uploads, encrypted: the `file` of a message.
        fn upload(&self, bytes: &[u8]) -> serde_json::Value {
            let mut reader = std::io::Cursor::new(bytes.to_vec());
            let file = self
                .t
                .rt
                .block_on(async { self.phone.upload_encrypted_file(&mut reader).await.unwrap() });
            serde_json::to_value(file).unwrap()
        }

        /// A picture at an address with no key, as a client may send even in an encrypted room.
        fn plain(&self, id: &str, media: Media) -> RoomFile {
            self.api.put_media(id, media);
            let url = format!("mxc://m.example/{id}");
            self.file(serde_json::json!({"msgtype": "m.image", "body": "a.png", "url": url}))
                .1
        }

        fn fetch(&self, file: &RoomFile, limit: u64) -> Result<Vec<u8>, FetchFailed> {
            let cancel = CancelToken::default();
            self.t
                .fetch_file(file, limit, crate::test_script::PATIENCE, &cancel)
        }

        fn downloads(&self) -> usize {
            self.api.count("media/download/")
        }
    }

    fn failed(result: Result<Vec<u8>, FetchFailed>) -> TransportErrorKind {
        match result {
            Err(FetchFailed::Failed(e)) => e.kind,
            other => panic!("{:?}", other.map(|bytes| bytes.len())),
        }
    }

    #[test]
    fn an_encrypted_picture_and_pdf_come_with_their_words_and_are_fetched_only_when_asked() {
        let dm = Dm::new();
        let marker = "zqMARKERqz";
        let bytes = [b"\x89PNG\r\n\x1a\n", marker.as_bytes()].concat();
        let lines = crate::git::log_tests::logged(|| {
            for (msgtype, kind) in [("m.image", FileKind::Image), ("m.file", FileKind::Document)] {
                let sealed = dm.upload(&bytes);
                let before = dm.downloads();
                let (message, file) = dm.file(serde_json::json!({
                    "msgtype": msgtype, "body": format!("look {marker}"), "file": sealed,
                    "filename": format!("{marker}.pdf"), "info": {"size": bytes.len()},
                }));
                assert_eq!(message.body, format!("look {marker}"));
                assert!(message.encrypted);
                assert_eq!(message.sender, ALICE);
                assert_eq!(message.sender_device.as_deref(), Some("PHONE"));
                assert_eq!((file.kind, file.size), (kind, Some(bytes.len() as u64)));
                assert_eq!(file.event_id, message.event_id);
                let seen = format!("{file:?}");
                assert!(!seen.contains(marker) && !seen.contains("mxc"), "{seen}");
                assert_eq!(dm.downloads(), before, "nothing comes by itself");
                assert_eq!(dm.fetch(&file, 1_000).unwrap(), bytes);
                assert_eq!(dm.downloads(), before + 1, "one request");
                // and again, as nothing of it is kept
                assert_eq!(dm.fetch(&file, 1_000).unwrap(), bytes);
                assert_eq!(dm.downloads(), before + 2);
            }
        });
        let lines = serde_json::json!(lines).to_string();
        assert!(
            !lines.contains(marker) && !lines.contains("mxc:"),
            "{lines}"
        );
        // what the homeserver holds is not what was sent, and nothing of it is on the disk here
        for entry in walk(dm.dirs[0].path()) {
            let held = std::fs::read(&entry).unwrap();
            let found = held.windows(marker.len()).any(|w| w == marker.as_bytes());
            assert!(!found, "{}", entry.display());
        }
    }

    fn walk(dir: &Path) -> Vec<PathBuf> {
        let mut files = Vec::new();
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                files.extend(walk(&path));
            } else {
                files.push(path);
            }
        }
        files
    }

    /// A room's rules are the ones of a text: an event that is not encrypted is dropped.
    #[test]
    fn a_picture_that_was_not_encrypted_is_ignored_and_never_fetched() {
        let dm = Dm::new();
        dm.api.put_media("open", Media::Bytes(b"x".to_vec()));
        let event = serde_json::json!({
            "type": "m.room.message", "sender": ALICE, "event_id": "$open", "origin_server_ts": 3,
            "content": {"msgtype": "m.image", "body": "a.png", "url": "mxc://m.example/open"},
        });
        dm.api
            .queue_sync(serde_json::json!({"rooms": {"join": {DM: {"timeline": {
                "events": [event], "limited": false, "prev_batch": "p",
            }}}}}));
        let events = dm.t.sync_once().unwrap();
        assert!(
            matches!(&events[..], [TransportEvent::Ignored]),
            "{events:?}"
        );
        assert_eq!(dm.downloads(), 0);
    }

    #[test]
    fn a_file_the_homeserver_changed_is_no_file() {
        let dm = Dm::new();
        let sealed = dm.upload(b"what was sent");
        for id in dm.api.media_ids() {
            dm.api
                .put_media(&id, Media::Bytes(b"what was not".to_vec()));
        }
        let content = serde_json::json!({"msgtype": "m.image", "body": "a.png", "file": sealed});
        let (_, file) = dm.file(content);
        let before = dm.downloads();
        // a class that `incoming::fetch` does not try again
        assert_eq!(failed(dm.fetch(&file, 1_000)), TransportErrorKind::Internal);
        assert_eq!(dm.downloads(), before + 1);
    }

    /// No more than the limit is taken, whatever the homeserver says of the size, and what is too large
    /// is not asked for again.
    #[test]
    fn a_download_is_cut_at_the_limit_whatever_the_homeserver_says_of_its_size() {
        let dm = Dm::new();
        let large = vec![7; 3_000_000];
        let whole = dm.plain("fits", Media::Unsized(large.clone()));
        assert_eq!(dm.fetch(&whole, 3_000_000).unwrap().len(), large.len());
        for (id, media) in [
            ("said", Media::Bytes(large.clone())),
            ("unsaid", Media::Unsized(large.clone())),
            ("lie", Media::Says(1_000_000_000_000_000)),
            // it never ends: only who counts what came leaves
            ("endless", Media::Endless(vec![7; 2_000])),
        ] {
            let (file, before) = (dm.plain(id, media), dm.downloads());
            let got = dm.fetch(&file, 1_000);
            assert!(matches!(got, Err(FetchFailed::TooLarge)), "{id}");
            assert_eq!(dm.downloads(), before + 1, "{id}");
        }
    }

    #[test]
    fn an_encrypted_file_is_cut_at_the_limit_too() {
        let dm = Dm::new();
        let sealed = dm.upload(&vec![7; 2_000]);
        let content = serde_json::json!({"msgtype": "m.image", "body": "a.png", "file": sealed});
        let (_, file) = dm.file(content);
        let before = dm.downloads();
        assert!(matches!(dm.fetch(&file, 1_999), Err(FetchFailed::TooLarge)));
        assert_eq!(dm.downloads(), before + 1);
        assert_eq!(dm.fetch(&file, 2_000).unwrap(), vec![7; 2_000]);
        // one that never ends, in the place of the encrypted one
        for id in dm.api.media_ids() {
            dm.api.put_media(&id, Media::Endless(vec![7; 3_000]));
        }
        assert!(matches!(dm.fetch(&file, 2_000), Err(FetchFailed::TooLarge)));
    }

    /// An answer that is no file is classified as the SDK's own requests are, and its length says
    /// nothing about the file.
    #[test]
    fn an_answer_that_is_no_file_says_why_and_is_never_too_large() {
        use TransportErrorKind::{Auth, Network, RateLimited, Refused, Rejected};
        let dm = Dm::new();
        let own = |code: &str| format!(r#"{{"errcode":"{code}","error":"zqMARKERqz"}}"#);
        let page = "<html>".repeat(20_000);
        let lines = crate::git::log_tests::logged(|| {
            for (status, body, kind) in [
                (404, own("M_NOT_FOUND"), Rejected),
                (403, own("M_FORBIDDEN"), Refused),
                (401, own("M_UNKNOWN_TOKEN"), Auth),
                (429, own("M_LIMIT_EXCEEDED"), RateLimited),
                (404, "a proxy's page".into(), Network),
                (502, page, Network),
            ] {
                let file = dm.plain("no", Media::Status(status, body));
                let before = dm.downloads();
                assert_eq!(failed(dm.fetch(&file, 10)), kind, "{status}");
                assert_eq!(dm.downloads(), before + 1, "{status}");
            }
        });
        let lines = serde_json::json!(lines).to_string();
        assert!(!lines.contains("zqMARKERqz"), "{lines}");
    }

    /// The SDK's client gives every request [`REQUEST_TIMEOUT`]; a file has the time it was given.
    #[test]
    fn the_request_for_a_file_has_the_files_time() {
        let dm = Dm::new();
        let client = dm.t.inner.client.lock().clone().unwrap();
        let source = MediaSource::Plain("mxc://m.example/x".into());
        let within = REQUEST_TIMEOUT * 15;
        let request = dm.t.rt.block_on(file_request(&client, &source, within));
        assert_eq!(request.unwrap().timeout(), Some(&within));
    }

    /// What the homeserver would say the second time does not matter: it is asked once.
    #[test]
    fn a_homeserver_that_would_answer_the_second_time_differently_is_not_asked_twice() {
        let dm = Dm::new();
        for (id, second) in [
            ("lie", Media::Says(1_000_000_000_000_000)),
            ("endless", Media::Endless(vec![7; 2_000])),
        ] {
            let turns = Media::Turns(vec![Media::Bytes(b"x".to_vec()), second]);
            let (file, before) = (dm.plain(id, turns), dm.downloads());
            assert_eq!(dm.fetch(&file, 1_000).unwrap(), b"x", "{id}");
            assert_eq!(dm.downloads(), before + 1, "{id}");
        }
    }

    /// One that never ends stops at its time, when its chat ends, and when a login needs the client;
    /// the room goes on meanwhile.
    #[test]
    fn a_download_that_never_ends_is_let_go() {
        let dm = Dm::new();
        let file = dm.plain("slow", Media::Stalled);
        let cancel = CancelToken::default();
        let short = Duration::from_millis(60);
        let kind = failed(dm.t.fetch_file(&file, 5_000, short, &cancel));
        assert_eq!(kind, TransportErrorKind::Network);

        let started = dm.downloads();
        let running = |n: usize| {
            crate::serve::feature_tests::wait_for("the download", || dm.downloads() == n);
        };
        let long = crate::test_script::PATIENCE * 10;
        std::thread::scope(|scope| {
            let fetching = scope.spawn(|| failed(dm.t.fetch_file(&file, 5_000, long, &cancel)));
            running(started + 1);
            let said = dm.say(serde_json::json!({"msgtype": "m.text", "body": "meanwhile"}));
            assert!(
                matches!(&said[..], [TransportEvent::Message(m)] if m.body == "meanwhile"),
                "{said:?}"
            );
            assert!(!fetching.is_finished());
            cancel.cancel();
            assert_eq!(fetching.join().unwrap(), TransportErrorKind::Network);

            let open = CancelToken::default();
            let fetching = scope.spawn({
                let (dm, file) = (&dm, &file);
                move || failed(dm.t.fetch_file(file, 5_000, long, &open))
            });
            running(started + 2);
            dm.t.login(login_request(&dm.api, None)).unwrap();
            assert_eq!(fetching.join().unwrap(), TransportErrorKind::Network);
        });
        assert_eq!(dm.downloads(), started + 2);
    }

    /// The adapter keeps no way to a file: the key is in the handle alone, and a handle to nothing is
    /// not asked for.
    #[test]
    fn the_way_to_a_file_goes_with_who_holds_it() {
        let dm = Dm::new();
        let mut file = dm.plain("one", Media::Bytes(b"x".to_vec()));
        let held = file.handle.clone();
        assert_eq!(dm.fetch(&file, 10).unwrap(), b"x");
        file.handle = FileHandle::default();
        assert_ne!(held, file.handle);
        let before = dm.downloads();
        assert_eq!(failed(dm.fetch(&file, 10)), TransportErrorKind::Rejected);
        assert_eq!(dm.downloads(), before);
    }

    #[test]
    fn a_device_is_asked_again_whether_it_is_verified() {
        let dm = Dm::new();
        let alice: OwnedUserId = ALICE.parse().unwrap();
        assert!(!dm.t.device_verified(ALICE, "PHONE").unwrap());
        assert!(!dm.t.device_verified(ALICE, "GHOST").unwrap());
        assert!(dm.t.device_verified("nobody", "PHONE").is_err());
        let bot = dm.t.inner.client.lock().clone().unwrap();
        let trust = |trust| {
            dm.t.rt.block_on(async {
                let encryption = bot.encryption();
                let phone = encryption.get_device(&alice, "PHONE".into()).await;
                phone
                    .unwrap()
                    .unwrap()
                    .set_local_trust(trust)
                    .await
                    .unwrap();
            });
        };
        trust(LocalTrust::Verified);
        assert!(dm.t.device_verified(ALICE, "PHONE").unwrap());
        trust(LocalTrust::BlackListed);
        assert!(!dm.t.device_verified(ALICE, "PHONE").unwrap());
    }

    #[test]
    fn the_sync_behind_a_join_is_never_cut_short() {
        let api = TestApi::start();
        let dir = tempfile::tempdir().unwrap();
        let t = logged_in(&api, dir.path());
        let room = "!dm:m.example";
        let members = [api_tests::member(BOT), api_tests::member(ALICE)];
        api.set_members(members.to_vec());
        api.queue_sync(api_tests::invited_room(room, ALICE, BOT));
        assert_eq!(t.sync_once().unwrap().len(), 1);
        // a homeserver that answers late, with the invitation to another room in the answer
        api.slow_syncs(Duration::from_millis(1_800));
        api.queue_sync(api_tests::invited_room("!next:m.example", ALICE, BOT));
        let joined = t.join_room(room, Some(ALICE)).unwrap();
        assert!(joined.is_direct);
        api.slow_syncs(Duration::ZERO);
        let events = t.sync_once().unwrap();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, TransportEvent::Invite(i) if i.room_id == "!next:m.example")),
            "{events:?}"
        );
    }

    #[test]
    fn cross_signing_is_set_up_once_and_only_on_the_store_that_stays() {
        let api = TestApi::start();
        let dir = tempfile::tempdir().unwrap();
        let t = MatrixTransport::new(dir.path(), "writer-server".into()).unwrap();
        let published = || api.count("device_signing/upload");
        // a login that is rolled back (its settings could not be saved) publishes nothing
        t.login(login_request(&api, None)).unwrap();
        assert_eq!(published(), 0, "the store may still be thrown away");
        t.rollback_login().unwrap();
        assert_eq!(published(), 0);

        let first = t.login(login_request(&api, None)).unwrap();
        assert!(!first.verify_again, "nothing was verified before");
        t.confirm_login();
        assert_eq!(published(), 1);

        // a token login for the same device keeps the store, and so its keys
        let token = format!("{BOT}/{}", first.device_id);
        let same = t.login(login_request(&api, Some(&token))).unwrap();
        t.confirm_login();
        assert!(!same.verify_again);
        assert_eq!(published(), 1, "the kept store already has the keys");

        // a password login is a new device: the user is told to verify it again
        let new = t.login(login_request(&api, None)).unwrap();
        t.confirm_login();
        assert_ne!(new.device_id, first.device_id);
        assert!(new.verify_again);

        // also when the store was there but its session file was not
        std::fs::remove_file(session_file(&t)).unwrap();
        assert!(t.login(login_request(&api, None)).unwrap().verify_again);
    }

    #[test]
    fn a_room_whose_creation_answer_was_lost_is_left_when_it_turns_up() {
        let api = TestApi::start();
        let dir = tempfile::tempdir().unwrap();
        let t = logged_in(&api, dir.path());
        api.queue_sync(api_tests::joined_room(
            "!before:m.example",
            BOT,
            &[api_tests::member(BOT)],
        ));
        t.sync_once().unwrap();
        api.lose_create_answers();
        let named = |name: &str| {
            api_tests::state_event("m.room.name", "", BOT, serde_json::json!({"name": name}))
        };
        let lost = t.create_encrypted_room("chat", ALICE);
        assert_eq!(lost.unwrap_err().kind, TransportErrorKind::Network);
        for (room, creator) in [("!lost:m.example", BOT), ("!theirs:m.example", ALICE)] {
            api.queue_sync(api_tests::joined_room(
                room,
                creator,
                &[api_tests::member(BOT), named("chat")],
            ));
            t.sync_once().unwrap();
        }
        // the bot account made it, under a name no lost answer had
        api.queue_sync(api_tests::joined_room(
            "!own:m.example",
            BOT,
            &[api_tests::member(BOT), named("notes")],
        ));
        t.sync_once().unwrap();
        let left = |room: &str| api.count(&format!("{room}/leave"));
        assert_eq!(left("lost:m.example"), 1);
        assert_eq!(left("before:m.example"), 0, "it was there before");
        assert_eq!(left("theirs:m.example"), 0, "somebody else made it");
        assert_eq!(left("own:m.example"), 0, "not a room whose answer was lost");
    }

    #[test]
    fn a_damaged_replay_file_starts_empty_and_is_rewritten() {
        let dir = tempfile::tempdir().unwrap();
        let matrix = dir.path().join("gateway/matrix");
        std::fs::create_dir_all(&matrix).unwrap();
        let file = matrix.join("replay.json");
        std::fs::write(&file, b"{bad").unwrap();
        let t = MatrixTransport::new(dir.path(), "writer-server".into()).unwrap();
        assert!(t.inner.replay.lock().saved().is_empty());
        flush_replay(&t.inner);
        assert_eq!(std::fs::read(&file).unwrap(), b"[]");
    }

    #[test]
    fn the_adapter_builds_offline_and_is_idle_until_a_session_exists() {
        let dir = tempfile::tempdir().unwrap();
        let t = MatrixTransport::new(dir.path(), "writer-server".into()).unwrap();
        let store = dir.path().join("gateway").join("matrix");
        assert!(store.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&store).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
        let st = t.status();
        assert!(!st.logged_in);
        assert!(st.last_error.is_none());
        assert!(t.pending_sas().is_none());
        t.set_mode(ConnectionMode::Idle).unwrap();
        assert!(t.sync_once().unwrap().is_empty());
        assert!(t.accept_verification("flow-none").is_ok());
        assert!(t.reject_verification("flow-none").is_ok());
    }

    fn sample_message(room: &str) -> TransportEvent {
        TransportEvent::Message(MessageEvent {
            room_id: room.into(),
            event_id: "$e".into(),
            sender: "@a:m.example".into(),
            sender_device: None,
            sender_key: None,
            device_verified: false,
            encrypted: true,
            body: "x".into(),
            sent_at: None,
            reply_to: None,
        })
    }

    #[test]
    fn a_limited_timeline_is_reported_once_and_never_for_a_room_just_joined() {
        let dir = tempfile::tempdir().unwrap();
        let t = MatrixTransport::new(dir.path(), "writer-server".into()).unwrap();
        let event = |value: serde_json::Value| {
            matrix_sdk::deserialized_responses::TimelineEvent::from_plaintext(
                matrix_sdk::ruma::serde::Raw::from_json(
                    serde_json::value::to_raw_value(&value).unwrap(),
                ),
            )
        };
        let member = |user: &str| {
            event(serde_json::json!({
                "type": "m.room.member", "state_key": user, "sender": user, "event_id": "$m",
                "origin_server_ts": 1, "content": {"membership": "join"}
            }))
        };
        let timeline = |limited: bool, events: Vec<_>| matrix_sdk::sync::Timeline {
            limited,
            prev_batch: None,
            events,
        };
        let bot = "@bot:m.example";
        queue_gap(&t.inner, "!whole", bot, &timeline(false, vec![]));
        queue_gap(&t.inner, "!new", bot, &timeline(true, vec![member(bot)]));
        queue_gap(
            &t.inner,
            "!cut",
            bot,
            &timeline(true, vec![member("@alice:m.example")]),
        );
        *t.inner.mode.lock() = ConnectionMode::Full;
        let out = drain_filtered(&t.inner);
        assert_eq!(out.len(), 1);
        assert!(matches!(&out[0], TransportEvent::Gap { room_id } if room_id == "!cut"));
    }

    fn sample_invite() -> TransportEvent {
        TransportEvent::Invite(InviteEvent {
            room_id: "!inv".into(),
            sender: "@a:m.example".into(),
            encrypted: true,
            is_direct: true,
        })
    }

    #[test]
    fn drain_filtered_keeps_only_the_pairing_room_in_pairing_only_mode() {
        let dir = tempfile::tempdir().unwrap();
        let t = MatrixTransport::new(dir.path(), "writer-server".into()).unwrap();
        // Full keeps every event
        *t.inner.mode.lock() = ConnectionMode::Full;
        t.inner
            .events
            .lock()
            .extend([sample_message("!a"), sample_message("!b"), sample_invite()]);
        assert_eq!(drain_filtered(&t.inner).len(), 3);
        // PairingOnly keeps only the pairing room's events and invites
        *t.inner.mode.lock() = ConnectionMode::PairingOnly;
        *t.inner.pairing_room.lock() = Some("!pair".into());
        t.inner.events.lock().extend([
            sample_message("!pair"),
            sample_message("!other"),
            sample_invite(),
        ]);
        let out = drain_filtered(&t.inner);
        assert_eq!(out.len(), 2);
        assert!(out
            .iter()
            .any(|e| matches!(e, TransportEvent::Message(m) if m.room_id == "!pair")));
        assert!(out.iter().any(|e| matches!(e, TransportEvent::Invite(_))));
        // Idle drops non-invites
        *t.inner.mode.lock() = ConnectionMode::Idle;
        t.inner
            .events
            .lock()
            .extend([sample_message("!pair"), sample_invite()]);
        let out = drain_filtered(&t.inner);
        assert_eq!(out.len(), 1);
        assert!(matches!(out[0], TransportEvent::Invite(_)));
    }

    fn raw_stripped(
        value: serde_json::Value,
    ) -> matrix_sdk::ruma::serde::Raw<AnyStrippedStateEvent> {
        matrix_sdk::ruma::serde::Raw::from_json(serde_json::value::to_raw_value(&value).unwrap())
    }

    fn stripped_invite(
        encrypted: bool,
        direct: bool,
        extra_member: bool,
    ) -> Vec<matrix_sdk::ruma::serde::Raw<AnyStrippedStateEvent>> {
        let mut events = vec![
            raw_stripped(serde_json::json!({
                "type": "m.room.member",
                "state_key": "@bot:m.example",
                "sender": "@alice:m.example",
                "content": {"membership": "invite", "is_direct": direct}
            })),
            raw_stripped(serde_json::json!({
                "type": "m.room.member",
                "state_key": "@alice:m.example",
                "sender": "@alice:m.example",
                "content": {"membership": "join"}
            })),
        ];
        if encrypted {
            events.push(raw_stripped(serde_json::json!({
                "type": "m.room.encryption",
                "state_key": "",
                "sender": "@alice:m.example",
                "content": {"algorithm": "m.megolm.v1.aes-sha2"}
            })));
        }
        if extra_member {
            events.push(raw_stripped(serde_json::json!({
                "type": "m.room.member",
                "state_key": "@bob:m.example",
                "sender": "@alice:m.example",
                "content": {"membership": "invite"}
            })));
        }
        events
    }

    #[test]
    fn invite_from_stripped_reads_encryption_sender_and_directness() {
        let events = stripped_invite(true, true, false);
        let inv = invite_from_stripped("@bot:m.example", "!r", &events).unwrap();
        assert!(inv.encrypted);
        assert!(inv.is_direct);
        assert_eq!(inv.sender, "@alice:m.example");
        assert_eq!(inv.room_id, "!r");
        // unencrypted invite: flagged, never accepted by the engine
        let inv = invite_from_stripped(
            "@bot:m.example",
            "!r",
            &stripped_invite(false, false, false),
        )
        .unwrap();
        assert!(!inv.encrypted);
        // a third member makes it a group room
        let inv = invite_from_stripped("@bot:m.example", "!r", &stripped_invite(true, false, true))
            .unwrap();
        assert!(!inv.is_direct);
        // no bot invite event: no sender, no event
        let no_sender = vec![raw_stripped(serde_json::json!({
            "type": "m.room.member",
            "state_key": "@alice:m.example",
            "sender": "@alice:m.example",
            "content": {"membership": "join"}
        }))];
        assert!(invite_from_stripped("@bot:m.example", "!r", &no_sender).is_none());
    }

    #[test]
    fn attribution_fields_take_the_decrypted_sender_or_fail_closed() {
        use matrix_sdk::deserialized_responses::{VerificationLevel, VerificationState};
        let fallback: OwnedUserId = "@fallback:m.example".parse().unwrap();
        let (sender, device, key) = attribution_fields(&fallback, None);
        assert_eq!(sender, fallback);
        assert!(
            device.is_none(),
            "no encryption info: no device, fail closed"
        );
        assert!(key.is_none());
        let info = EncryptionInfo {
            sender: "@alice:m.example".parse().unwrap(),
            sender_device: Some("DEV".into()),
            forwarder: None,
            algorithm_info: AlgorithmInfo::MegolmV1AesSha2 {
                curve25519_key: String::new(),
                sender_claimed_keys: [(DeviceKeyAlgorithm::Ed25519, "its key".into())].into(),
                session_id: None,
            },
            verification_state: VerificationState::Unverified(
                VerificationLevel::UnverifiedIdentity,
            ),
        };
        let (sender, device, key) = attribution_fields(&fallback, Some(&info));
        assert_eq!(sender, "@alice:m.example");
        assert_eq!(device.map(|d| d.to_string()), Some("DEV".to_string()));
        assert_eq!(key.as_deref(), Some("its key"));
    }

    #[test]
    fn verification_requests_are_gated_by_the_allowlist_and_only_the_current_flow_clears() {
        let mut allowlist = HashSet::new();
        allowlist.insert("@alice:m.example".to_string());
        assert!(user_allowed(&allowlist, "@alice:m.example"));
        assert!(!user_allowed(&allowlist, "@bob:m.example"));
        let mut v = VerificationState {
            flow: Some("flow-a".into()),
            info: Some(SasInfo {
                emojis: Vec::new(),
                decimals: [0, 0, 0],
                emoji_line: String::new(),
                description_line: String::new(),
                user_id: Some("@alice:m.example".into()),
                device_id: Some("DEV".into()),
                flow_id: Some("flow-a".into()),
            }),
            ..Default::default()
        };
        // a newer/different flow's accept/reject never clears this flow's SAS
        clear_flow_if(&mut v, "flow-b");
        assert!(v.info.is_some());
        assert_eq!(v.flow.as_deref(), Some("flow-a"));
        clear_flow_if(&mut v, "flow-a");
        assert!(v.info.is_none());
        assert!(v.flow.is_none());
    }

    #[test]
    fn set_allowlist_replaces_the_users() {
        let dir = tempfile::tempdir().unwrap();
        let t = MatrixTransport::new(dir.path(), "writer-server".into()).unwrap();
        t.set_allowlist(&["@alice:m.example".into()]);
        assert!(t.inner.allowlist.lock().contains("@alice:m.example"));
        assert!(!t.inner.allowlist.lock().contains("@bob:m.example"));
    }

    /// On a server with an encrypted store the login and the passphrase of the SDK's store are in it
    /// and in no file; the next start restores from it. A login made with the old passphrase opens
    /// its store as before.
    #[test]
    fn a_login_is_kept_in_the_encrypted_store_with_a_passphrase_of_its_own() {
        use crate::plugin_secrets::{MemoryBackend, PluginSecrets};
        let api = TestApi::start();
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(PluginSecrets::new(Box::new(MemoryBackend::default())));
        let open = || {
            let store = Some(Arc::clone(&store));
            MatrixTransport::over(dir.path(), "writer-server".into(), store).unwrap()
        };
        let saved = || {
            let text = store.host_entry(MATRIX_SESSION.key).unwrap();
            SavedSession::parse(&text.unwrap()).unwrap()
        };
        let t = open();
        t.login(login_request(&api, Some("@bot:m.example/BOTDEV")))
            .unwrap();
        t.confirm_login();
        assert!(!session_file(&t).exists());
        let first = saved().store_passphrase.unwrap();
        assert_eq!(first.len(), 64);
        // the same device keeps its store and so its passphrase; another gets both new
        t.login(login_request(&api, Some("@bot:m.example/BOTDEV")))
            .unwrap();
        t.confirm_login();
        assert_eq!(saved().store_passphrase.as_deref(), Some(first.as_str()));
        drop(t);
        let again = open();
        assert!(again.status().logged_in, "{:?}", again.status().last_error);
        again
            .login(login_request(&api, Some("@bot:m.example/OTHER")))
            .unwrap();
        again.confirm_login();
        assert_ne!(saved().store_passphrase.unwrap(), first);
        drop(again);

        // a login of the released image, moved in
        let old = tempfile::tempdir().unwrap();
        let text = {
            let t = logged_in(&api, old.path());
            let session = SavedSession::parse(&t.inner.session.read().unwrap().unwrap()).unwrap();
            *t.inner.client.lock() = None;
            let real = t.inner.store_dir.join("store");
            std::fs::remove_dir_all(&real).unwrap();
            t.rt.block_on(build_client_at(&real, &api.url, OLD_STORE_PASSPHRASE))
                .unwrap();
            serde_json::to_string(&session.session).unwrap()
        };
        std::fs::write(old.path().join(MATRIX_SESSION.file), text).unwrap();
        let t = MatrixTransport::new(old.path(), "writer-server".into()).unwrap();
        assert!(t.status().logged_in, "{:?}", t.status().last_error);
    }

    #[cfg(unix)]
    #[test]
    fn token_login_checks_the_whoami_user_against_the_requested_one() {
        assert!(token_user_matches("@bot:m.example", "@bot:m.example"));
        assert!(token_user_matches(" @bot:m.example ", "@bot:m.example"));
        assert!(!token_user_matches("@bot:m.example", "@other:m.example"));
        assert!(!token_user_matches("not-a-user", "@bot:m.example"));
        assert!(!token_user_matches("@bot:m.example", "not-a-user"));
    }

    #[test]
    fn symlinked_matrix_store_files_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let t = MatrixTransport::new(dir.path(), "writer-server".into()).unwrap();
        let outside = dir.path().join("outside");
        std::fs::write(&outside, "b").unwrap();
        let _ = std::fs::remove_file(&t.inner.homeserver_file);
        std::os::unix::fs::symlink(&outside, &t.inner.homeserver_file).unwrap();
        assert!(refuse_matrix_store(&t.inner).is_err());
        // a symlinked session file is refused too
        let dir2 = tempfile::tempdir().unwrap();
        let t2 = MatrixTransport::new(dir2.path(), "writer-server".into()).unwrap();
        let outside2 = dir2.path().join("outside2");
        std::fs::write(&outside2, "s").unwrap();
        let _ = std::fs::remove_file(session_file(&t2));
        std::os::unix::fs::symlink(&outside2, session_file(&t2)).unwrap();
        assert!(refuse_matrix_store(&t2.inner).is_err());
        // building the adapter over a symlinked store file is refused
        let dir3 = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir3.path().join("gateway/matrix")).unwrap();
        let outside3 = dir3.path().join("outside3");
        std::fs::write(&outside3, "h").unwrap();
        std::os::unix::fs::symlink(&outside3, dir3.path().join("gateway/matrix/homeserver"))
            .unwrap();
        assert!(MatrixTransport::new(dir3.path(), "writer-server".into()).is_err());
        // a symlinked replay.json is refused before it is read (never "corrupt")
        let dir4 = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir4.path().join("gateway/matrix")).unwrap();
        let outside4 = dir4.path().join("outside4");
        std::fs::write(&outside4, "{bad").unwrap();
        std::os::unix::fs::symlink(&outside4, dir4.path().join("gateway/matrix/replay.json"))
            .unwrap();
        let err = MatrixTransport::new(dir4.path(), "writer-server".into())
            .expect_err("a symlinked replay.json is refused");
        assert!(err.contains("symlink"), "{err}");
        assert!(!err.contains("corrupt"), "{err}");
    }

    #[test]
    fn a_failed_login_leaves_the_working_store_session_and_homeserver_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let t = MatrixTransport::new(dir.path(), "writer-server".into()).unwrap();
        std::fs::write(&t.inner.homeserver_file, b"https://old.example").unwrap();
        std::fs::write(session_file(&t), b"old-session-bytes").unwrap();
        let before_status = t.status();
        let err = t
            .login(LoginRequest {
                homeserver: "http://127.0.0.1:1".into(),
                user: "@bot:old.example".into(),
                password: Some("pw".into()),
                access_token: None,
            })
            .unwrap_err();
        assert_eq!(err.kind, TransportErrorKind::Network);
        assert_eq!(
            std::fs::read(&t.inner.homeserver_file).unwrap(),
            b"https://old.example"
        );
        assert_eq!(
            std::fs::read(session_file(&t)).unwrap(),
            b"old-session-bytes"
        );
        assert_eq!(t.status().logged_in, before_status.logged_in);
        // the temporary login folder is cleaned up
        let leftovers: Vec<_> = std::fs::read_dir(dir.path().join("gateway"))
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("matrix-login-"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn declining_an_invite_clears_the_invite_bookkeeping() {
        let dir = tempfile::tempdir().unwrap();
        let t = MatrixTransport::new(dir.path(), "writer-server".into()).unwrap();
        t.inner.invite_ok.lock().insert("!r".into(), true);
        t.decline_invite("!r").unwrap();
        assert!(t.inner.invite_ok.lock().is_empty());
    }

    fn api_error(status: u16, body: &str) -> matrix_sdk::Error {
        use matrix_sdk::ruma::api::error::{
            Error as RumaError, ErrorBody, FromHttpResponseError, StandardErrorBody,
        };
        let value: serde_json::Value = serde_json::from_str(body).unwrap();
        let kind =
            serde_json::from_value(serde_json::json!({"errcode": value["errcode"]})).unwrap();
        let message = value["error"].as_str().unwrap_or("x").to_string();
        let api = RumaError::new(
            matrix_sdk::ruma::exports::http::StatusCode::from_u16(status).unwrap(),
            ErrorBody::Standard(StandardErrorBody::new(kind, message)),
        );
        let wrapped: matrix_sdk::RumaApiError = api.into();
        matrix_sdk::Error::Http(Box::new(matrix_sdk::HttpError::Api(Box::new(
            FromHttpResponseError::Server(wrapped),
        ))))
    }

    #[test]
    fn a_room_403_is_refused_and_never_logs_the_gateway_out() {
        let dir = tempfile::tempdir().unwrap();
        let t = MatrixTransport::new(dir.path(), "writer-server".into()).unwrap();
        t.inner.status.lock().logged_in = true;
        let e = map_sdk(&api_error(403, r#"{"errcode":"M_FORBIDDEN","error":"x"}"#));
        assert_eq!(e.kind, TransportErrorKind::Refused);
        record_error(&t.inner, &e);
        assert!(t.status().logged_in, "a room 403 ended the session");
        let e = map_sdk(&api_error(
            401,
            r#"{"errcode":"M_UNKNOWN_TOKEN","error":"x"}"#,
        ));
        assert_eq!(e.kind, TransportErrorKind::Auth);
        record_error(&t.inner, &e);
        assert!(!t.status().logged_in);
        // login's own 403 (wrong password) stays an auth failure
        let e = map_login_sdk(&api_error(
            403,
            r#"{"errcode":"M_FORBIDDEN","error":"Invalid password"}"#,
        ));
        assert_eq!(e.kind, TransportErrorKind::Auth);
    }

    #[test]
    fn only_an_answer_of_the_homeserver_itself_is_final_for_a_send() {
        use TransportErrorKind::{Network, RateLimited, Refused, Rejected};
        let api = TestApi::start();
        let dir = tempfile::tempdir().unwrap();
        let t = logged_in(&api, dir.path());
        let room = "!dm:m.example";
        let members = vec![api_tests::member(BOT)];
        api.set_members(members.clone());
        api.queue_sync(api_tests::joined_room(room, BOT, &members));
        t.sync_once().unwrap();
        let html = "<html>not here</html>";
        for (status, body, kind) in [
            (403, r#"{"errcode":"M_FORBIDDEN","error":"x"}"#, Refused),
            (404, html, Network),
            (403, html, Network),
            (408, html, Network),
            (
                429,
                r#"{"errcode":"M_LIMIT_EXCEEDED","error":"x"}"#,
                RateLimited,
            ),
            (502, html, Network),
            (413, html, Rejected),
            (413, r#"{"errcode":"M_TOO_LARGE","error":"x"}"#, Rejected),
            (400, r#"{"errcode":"M_BAD_JSON","error":"x"}"#, Rejected),
            (404, r#"{"errcode":"M_NOT_FOUND","error":"x"}"#, Rejected),
        ] {
            api.fail(Some(("/send/", status, body)));
            let e = t.send_message(room, "hi", "t").unwrap_err();
            assert_eq!(e.kind, kind, "{status} {body}");
        }
        api.fail(None);
        t.send_message(room, "hi", "t").unwrap();
        // the same for a leave: only the homeserver can say that the bot is not in the room
        api.fail(Some(("/leave", 404, html)));
        assert_eq!(t.leave_room(room).unwrap_err().kind, Network);
    }

    /// What a typed answer is held against: the bot's own encrypted message comes back in the room's
    /// timeline and is reported at its place, once.
    #[test]
    fn a_message_of_the_bot_is_reported_when_it_is_in_the_timeline() {
        let (api, dir) = (TestApi::start(), tempfile::tempdir().unwrap());
        let t = logged_in(&api, dir.path());
        let room = "!c:m.example";
        let members = [api_tests::member(BOT)];
        api.set_members(members.to_vec());
        api.queue_sync(api_tests::joined_room(room, BOT, &members));
        t.sync_once().unwrap();
        let id = t.send_message(room, "Permission: Edit", "t").unwrap();
        api.queue_sync(api.timeline(room, BOT, &id));
        let echo = TransportEvent::Echo {
            room_id: room.into(),
            event_id: id.clone(),
        };
        assert_eq!(t.sync_once().unwrap(), [echo]);
        // a closed card is an edit of its message, not a new one
        t.edit_message(room, &id, "Permission: Edit").unwrap();
        let edit = api.last_sent();
        assert_ne!(edit, id);
        api.queue_sync(api.timeline(room, BOT, &edit));
        assert_eq!(t.sync_once().unwrap(), []);
    }

    #[test]
    fn leave_outcome_ignores_a_gone_room_and_returns_transient_errors() {
        assert!(leave_outcome(Ok(())).is_ok());
        assert!(leave_outcome(Err(api_error(
            404,
            r#"{"errcode":"M_NOT_FOUND","error":"x"}"#
        )))
        .is_ok());
        assert!(leave_outcome(Err(api_error(
            403,
            r#"{"errcode":"M_FORBIDDEN","error":"x"}"#
        )))
        .is_ok());
        let e = leave_outcome(Err(api_error(
            500,
            r#"{"errcode":"M_UNKNOWN","error":"boom"}"#,
        )))
        .unwrap_err();
        assert_eq!(e.kind, TransportErrorKind::Network);
    }

    #[test]
    fn token_login_against_a_stalled_server_is_bounded() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let stop2 = std::sync::Arc::clone(&stop);
        let accepted = std::sync::Arc::new(std::sync::Mutex::new(None::<std::time::Instant>));
        let accepted2 = std::sync::Arc::clone(&accepted);
        let _t = std::thread::spawn(move || {
            while !stop2.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        *accepted2.lock().unwrap() = Some(std::time::Instant::now());
                        std::thread::sleep(Duration::from_secs(5));
                        drop(stream);
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10))
                    }
                    Err(_) => break,
                }
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let m = MatrixTransport::new(dir.path(), "writer-server".into()).unwrap();
        let e = m
            .login(LoginRequest {
                homeserver: format!("http://{addr}"),
                user: "@bot:m.example".into(),
                password: None,
                access_token: Some("tok".into()),
            })
            .unwrap_err();
        let returned = std::time::Instant::now();
        assert_eq!(e.kind, TransportErrorKind::Network);
        let accepted_at = accepted
            .lock()
            .unwrap()
            .expect("the login request reached the stalled server");
        let network_elapsed = returned.duration_since(accepted_at);
        assert!(
            network_elapsed < Duration::from_secs(4),
            "the stalled-server login took {network_elapsed:?} after the request reached it"
        );
        // The test timeout is the configured bound; production keeps the 30 s bound.
        assert!(LOGIN_TIMEOUT <= Duration::from_secs(2));
        assert!(LOGIN_TIMEOUT_BOUND >= Duration::from_secs(30));
        stop.store(true, Ordering::SeqCst);
    }

    #[test]
    fn verification_accept_and_reject_require_the_pending_flow() {
        let dir = tempfile::tempdir().unwrap();
        let t = MatrixTransport::new(dir.path(), "writer-server".into()).unwrap();
        t.inner.verification.lock().flow = Some("flow-a".into());
        let e = t.accept_verification("flow-b").unwrap_err();
        assert_eq!(e.kind, TransportErrorKind::Refused);
        let e = t.reject_verification("flow-b").unwrap_err();
        assert_eq!(e.kind, TransportErrorKind::Refused);
        assert!(t.accept_verification("flow-a").is_ok());
        assert!(t.reject_verification("flow-a").is_ok());
        assert_eq!(
            t.inner.verification.lock().flow.as_deref(),
            Some("flow-a"),
            "a mismatched flow never clears the pending one"
        );
    }

    #[test]
    fn unknown_verification_flows_are_bounded_deduped_and_dropped_after_retries() {
        let user: OwnedUserId = "@alice:m.example".parse().unwrap();
        let mut v = VerificationState::default();
        for _ in 0..100 {
            v.queue_incoming(user.clone(), "flow-1".into());
        }
        assert_eq!(v.incoming.len(), 1, "same (user, flow) is deduped");
        for i in 0..100 {
            v.queue_incoming(user.clone(), format!("flow-{i}"));
        }
        assert_eq!(
            v.incoming.len(),
            VERIFICATION_INCOMING_MAX,
            "distinct flows stay bounded"
        );
        // a flow that never resolves is dropped after the retry cap
        let mut v = VerificationState::default();
        v.queue_incoming(user.clone(), "stuck".into());
        let mut attempts = 0;
        while let Some(item) = v.incoming.pop() {
            attempts = item.attempts + 1;
            v.retry_incoming(item.user, item.flow, attempts);
            if attempts > VERIFICATION_INCOMING_MAX_ATTEMPTS + 2 {
                break;
            }
        }
        assert!(v.incoming.is_empty(), "stuck flow was not dropped");
        assert!(attempts <= VERIFICATION_INCOMING_MAX_ATTEMPTS + 1);
        assert_eq!(attempts, VERIFICATION_INCOMING_MAX_ATTEMPTS);
    }

    #[test]
    fn leave_room_without_a_session_reports_unconfigured_and_decline_stays_harmless() {
        let dir = tempfile::tempdir().unwrap();
        let t = MatrixTransport::new(dir.path(), "writer-server".into()).unwrap();
        let e = t.leave_room("!orphan").unwrap_err();
        assert_eq!(e.kind, TransportErrorKind::Unconfigured);
        t.inner.invite_ok.lock().insert("!inv".into(), true);
        t.decline_invite("!inv").unwrap();
        assert!(t.inner.invite_ok.lock().is_empty());
    }

    struct FakeRequest {
        flow: String,
        terminal: bool,
    }

    impl VerificationRequestEntry for FakeRequest {
        fn is_terminal(&self) -> bool {
            self.terminal
        }
    }

    #[test]
    fn accepted_verification_requests_are_capped_and_terminal_ones_pruned() {
        let mut requests: Vec<FakeRequest> = Vec::new();
        for i in 0..VERIFICATION_REQUESTS_MAX + 10 {
            push_verification_request(
                &mut requests,
                FakeRequest {
                    flow: format!("flow-{i}"),
                    terminal: false,
                },
            );
        }
        assert_eq!(requests.len(), VERIFICATION_REQUESTS_MAX);
        assert_eq!(requests.first().unwrap().flow, "flow-10");
        assert!(requests.iter().all(|r| r.flow != "flow-0"));
        // a terminal request is pruned when the next one arrives
        push_verification_request(
            &mut requests,
            FakeRequest {
                flow: "done".into(),
                terminal: true,
            },
        );
        push_verification_request(
            &mut requests,
            FakeRequest {
                flow: "next".into(),
                terminal: false,
            },
        );
        assert!(requests.len() <= VERIFICATION_REQUESTS_MAX);
        assert!(requests.iter().all(|r| r.flow != "done"));
        assert_eq!(requests.last().unwrap().flow, "next");
    }

    #[test]
    fn the_replay_set_is_bounded_and_drops_a_repeated_fingerprint() {
        let mut set = ReplaySet::default();
        assert!(set.record("a".into()));
        assert!(!set.record("a".into()));
        for i in 0..REPLAY_SET_MAX + 10 {
            assert!(set.record(format!("k{i}")));
        }
        assert_eq!(set.saved().len(), REPLAY_SET_MAX);
        assert!(
            !set.record("k30".into()),
            "an entry inside the window stays"
        );
        // reloading the saved list keeps the same answers
        let mut reloaded = ReplaySet::from_saved(set.saved());
        let last = format!("k{}", REPLAY_SET_MAX + 9);
        assert!(!reloaded.record(last));
    }

    #[test]
    fn identical_messages_from_distinct_events_are_admitted_and_a_redelivery_is_dropped() {
        // two legitimate `1` answers in the same room are distinct events: both pass
        let content_hash = crate::hash::sha256_hex(b"\"1\"");
        let first = replay_fingerprint("$e1", "!room:m.example", "@alice:m.example", &content_hash);
        let second =
            replay_fingerprint("$e2", "!room:m.example", "@alice:m.example", &content_hash);
        assert_ne!(first, second);
        let mut set = ReplaySet::default();
        assert!(set.record(first.clone()), "first message admitted");
        assert!(
            set.record(second.clone()),
            "second identical message admitted"
        );
        assert!(!set.record(first), "same event id re-delivered is dropped");
        assert!(
            !set.record(second),
            "second event id re-delivered is dropped"
        );
        // a replayed ciphertext under a rewritten event id is the documented residual
        let rewritten =
            replay_fingerprint("$e3", "!room:m.example", "@alice:m.example", &content_hash);
        assert!(set.record(rewritten));
    }

    #[test]
    fn drain_handlers_waits_for_a_slow_handler_and_is_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let t = MatrixTransport::new(dir.path(), "writer-server".into()).unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let started = std::time::Instant::now();
        rt.block_on(async {
            let inner = Arc::clone(&t.inner);
            tokio::spawn(async move {
                let _ticket = inner.handlers.enter();
                tokio::time::sleep(Duration::from_millis(30)).await;
            });
            drain_handlers(&t.inner, Duration::from_millis(500)).await;
        });
        let elapsed = started.elapsed();
        assert!(elapsed >= Duration::from_millis(25), "{elapsed:?}");
        assert!(elapsed < Duration::from_millis(500), "{elapsed:?}");
        // a handler that never finishes hits the bound instead of hanging the sync pass
        let holder = t.inner.handlers.enter();
        let started = std::time::Instant::now();
        rt.block_on(async {
            drain_handlers(&t.inner, Duration::from_millis(20)).await;
        });
        let elapsed = started.elapsed();
        assert!(elapsed >= Duration::from_millis(15), "{elapsed:?}");
        assert!(elapsed < Duration::from_millis(250), "{elapsed:?}");
        drop(holder);
    }

    #[test]
    fn verification_call_bounds_a_never_resolving_sdk_future_and_passes_answers_through() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let started = std::time::Instant::now();
        let mut budget = VerificationBudget::new(Duration::from_millis(20));
        let bounded: Option<()> = rt.block_on(async {
            verification_call(&mut budget, "test", std::future::pending::<()>()).await
        });
        assert!(bounded.is_none());
        assert!(budget.timed_out);
        assert!(budget.next_call().is_none());
        assert!(started.elapsed() < Duration::from_secs(2));
        let mut budget = VerificationBudget::new(Duration::from_millis(50));
        let value: Option<u8> =
            rt.block_on(async { verification_call(&mut budget, "test", async { 7 }).await });
        assert_eq!(value, Some(7));
    }

    #[test]
    fn verification_pass_budget_bounds_ready_requests_and_stops_after_a_timeout() {
        // several Ready requests with a real SDK call each stay within one pass budget
        let mut budget = VerificationBudget::new(Duration::from_millis(1_000));
        let mut calls = 0;
        let mut total = Duration::ZERO;
        for _ in 0..8 {
            let Some(allowance) = budget.next_call() else {
                break;
            };
            assert!(allowance <= REQUEST_TIMEOUT);
            calls += 1;
            let elapsed = Duration::from_millis(400).min(allowance);
            total += elapsed;
            budget.record(elapsed, elapsed == allowance);
        }
        assert_eq!(calls, 3, "two full calls and a trimmed third");
        assert_eq!(total, Duration::from_millis(1_000));
        assert!(budget.next_call().is_none());
        // a call above the pass budget still gets at most the 4 s per-call bound
        assert_eq!(
            VerificationBudget::new(Duration::from_secs(10)).next_call(),
            Some(REQUEST_TIMEOUT)
        );
        // one timed-out start_sas stops further attempts in the same pass
        let mut budget = VerificationBudget::new(Duration::from_millis(1_000));
        let allowance = budget.next_call().unwrap();
        budget.record(allowance, true);
        assert!(budget.timed_out);
        assert!(budget.next_call().is_none());
    }

    #[test]
    fn a_timed_out_start_sas_retries_on_a_later_pass_and_sets_the_sas() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let state = Mutex::new(VerificationState::default());
        // pass 1: start_sas stalls past the pass budget; the flow is not latched
        let mut budget = VerificationBudget::new(Duration::from_millis(20));
        let sas: Option<u32> = rt.block_on(start_ready_sas(&state, &mut budget, "flow-1", || {
            std::future::pending::<Result<Option<u32>, matrix_sdk::Error>>()
        }));
        assert!(sas.is_none());
        assert!(budget.timed_out);
        assert!(!state.lock().tried_start.contains("flow-1"));
        // pass 2: the same flow is retried and its SAS is returned to be stored
        let mut budget = VerificationBudget::new(Duration::from_millis(20));
        let sas: Option<u32> =
            rt.block_on(start_ready_sas(&state, &mut budget, "flow-1", || async {
                Ok(Some(7))
            }));
        assert_eq!(sas, Some(7));
        assert!(state.lock().tried_start.contains("flow-1"));
    }

    #[test]
    fn a_timed_out_sas_accept_is_not_stored_and_retries_on_a_later_pass() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let state = Mutex::new(VerificationState::default());
        // pass 1: the accept call stalls; nothing is published
        let mut budget = VerificationBudget::new(Duration::from_millis(20));
        let accepted = rt.block_on(accept_transitioned_sas(
            &state,
            &mut budget,
            "flow-1",
            std::future::pending::<Result<(), matrix_sdk::Error>>(),
        ));
        assert!(!accepted);
        assert!(budget.timed_out);
        {
            let v = state.lock();
            assert!(v.sas.is_none(), "a timed-out SAS must not be stored");
            assert!(v.flow.is_none(), "a timed-out SAS binds no flow");
        }
        // pass 2: the accept succeeds and the SAS handle is published
        let mut budget = VerificationBudget::new(Duration::from_millis(20));
        let accepted = rt.block_on(accept_transitioned_sas(
            &state,
            &mut budget,
            "flow-1",
            async { Ok(()) },
        ));
        assert!(accepted);
    }

    #[test]
    fn a_login_switch_waits_for_an_in_flight_operation_and_blocks_new_syncs() {
        let life = Arc::new(Lifecycle::default());
        // an in-flight sync holds the shared operation lock
        let operation = life.gate.read();
        assert!(!life.is_switching());
        let switch = life.begin_switch();
        assert!(life.is_switching());
        // while switching, sync_once returns empty without touching the client
        let acquired = Arc::new(AtomicBool::new(false));
        let life2 = Arc::clone(&life);
        let acquired2 = Arc::clone(&acquired);
        let handle = std::thread::spawn(move || {
            let _write = life2.gate.write();
            acquired2.store(true, Ordering::SeqCst);
        });
        std::thread::sleep(Duration::from_millis(20));
        assert!(
            !acquired.load(Ordering::SeqCst),
            "switch overlapped the sync"
        );
        drop(operation);
        handle.join().unwrap();
        assert!(acquired.load(Ordering::SeqCst));
        drop(switch);
        assert!(!life.is_switching());
    }

    #[test]
    fn an_account_switch_clears_queued_events_and_verification_state() {
        let dir = tempfile::tempdir().unwrap();
        let t = MatrixTransport::new(dir.path(), "writer-server".into()).unwrap();
        t.inner.events.lock().push_back(sample_message("!old"));
        {
            let mut v = t.inner.verification.lock();
            v.push_incoming("@a:m.example".parse().unwrap(), "flow-1".into(), 0);
            v.flow = Some("flow-1".into());
        }
        *t.inner.pairing_room.lock() = Some("!pair".into());
        t.inner.invite_ok.lock().insert("!inv".into(), true);
        clear_session_state(&t.inner);
        assert!(t.inner.events.lock().is_empty());
        {
            let v = t.inner.verification.lock();
            assert!(v.incoming.is_empty());
            assert!(v.flow.is_none());
            assert!(v.requests.is_empty());
        }
        assert!(t.inner.pairing_room.lock().is_none());
        assert!(t.inner.invite_ok.lock().is_empty());
    }

    #[test]
    fn a_relogin_for_the_same_account_and_device_keeps_the_crypto_store() {
        let session = |user: &str, device: &str| MatrixSession {
            meta: matrix_sdk::SessionMeta {
                user_id: user.parse().unwrap(),
                device_id: device.into(),
            },
            tokens: matrix_sdk::SessionTokens {
                access_token: "t".into(),
                refresh_token: None,
            },
        };
        // as an earlier version kept it: with no passphrase of its own
        let old = serde_json::to_string(&session("@bot:m.example", "DEV")).unwrap();
        let old = SavedSession::parse(&old).unwrap();
        assert_eq!(old.store_passphrase, None);
        assert!(keep_session_store(
            Some(&old),
            &session("@bot:m.example", "DEV"),
            true
        ));
        assert!(!keep_session_store(
            Some(&old),
            &session("@bot:m.example", "OTHER"),
            true
        ));
        assert!(!keep_session_store(
            Some(&old),
            &session("@other:m.example", "DEV"),
            true
        ));
        assert!(!keep_session_store(
            None,
            &session("@bot:m.example", "DEV"),
            true
        ));
        assert!(!keep_session_store(
            Some(&old),
            &session("@bot:m.example", "DEV"),
            false
        ));
    }

    #[test]
    fn in_room_verification_requests_carry_the_event_id_as_their_flow() {
        let request: SyncRoomMessageEvent = serde_json::from_value(serde_json::json!({
            "type": "m.room.message",
            "event_id": "$verify-1",
            "sender": "@alice:m.example",
            "origin_server_ts": 1,
            "content": {
                "msgtype": "m.key.verification.request",
                "body": "Please verify",
                "methods": ["m.sas.v1"],
                "to": "@bot:m.example",
                "from_device": "ALICEDEV",
                "transaction_id": "tx-1"
            }
        }))
        .unwrap();
        let (sender, flow) = in_room_verification_flow(&request).expect("a request");
        assert_eq!(sender.as_str(), "@alice:m.example");
        assert_eq!(flow, "$verify-1");
        // ordinary text messages are not verification requests
        let text: SyncRoomMessageEvent = serde_json::from_value(serde_json::json!({
            "type": "m.room.message",
            "event_id": "$m1",
            "sender": "@alice:m.example",
            "origin_server_ts": 1,
            "content": {"msgtype": "m.text", "body": "hi"}
        }))
        .unwrap();
        assert!(in_room_verification_flow(&text).is_none());
        // the allowlist gate is shared with to-device requests
        let mut allowlist = HashSet::new();
        allowlist.insert("@alice:m.example".to_string());
        assert!(user_allowed(&allowlist, sender.as_ref()));
        assert!(!user_allowed(&allowlist, "@mallory:m.example"));
    }

    #[test]
    fn edits_are_ignored_and_counted() {
        let ev: SyncRoomMessageEvent = serde_json::from_value(serde_json::json!({
            "type": "m.room.message", "event_id": "$e2", "sender": "@alice:m.example",
            "origin_server_ts": 1,
            "content": {"msgtype": "m.text", "body": "* fixed text",
                "m.new_content": {"msgtype": "m.text", "body": "fixed text"},
                "m.relates_to": {"rel_type": "m.replace", "event_id": "$e1"}}
        }))
        .unwrap();
        assert!(is_edit_event(&ev));
        let plain: SyncRoomMessageEvent = serde_json::from_value(serde_json::json!({
            "type": "m.room.message", "event_id": "$e3", "sender": "@alice:m.example",
            "origin_server_ts": 1,
            "content": {"msgtype": "m.text", "body": "fixed text"}
        }))
        .unwrap();
        assert!(!is_edit_event(&plain));
    }
}
