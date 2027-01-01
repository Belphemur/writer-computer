//! Reusable fakes for the gateway core tests and the feature's end-to-end scenario suite: no
//! network, no disk outside temp dirs.

use super::agent::{
    AgentNotification, AgentOpen, AgentPort, AgentSink, HostMessage, NotAnswered,
    OwnershipRequestResult, SendRefused, TurnState,
};
use super::config::{self, GatewayConfig, SettingsWriter};
use super::engine::Engine;
use super::transport::{
    ConnectionMode, EmojiEntry, EventId, FetchFailed, FileHandle, GatewayTransport, InviteEvent,
    JoinedRoom, LoginInfo, LoginRequest, MessageEvent, ReactionEvent, RoomFile, SasInfo,
    TransportError, TransportErrorKind, TransportEvent, TransportStatus,
};
use crate::agent::backend::AgentModel;
use crate::agent::cards::{
    self, CardBlock, CardChoice, CardEnd, CardKind, CardOffer, CardPlace, CardReply, CardView,
    ClosedCard, OpenCard,
};
use crate::agent::events::{ContextRef, Question};
use crate::agent::files::{FileKind, FileRefused, NewFile};
use crate::config::ConfigValue;
use crate::features::scope::CancelToken;
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// How the fake answers for a file.
#[derive(Clone)]
pub enum FakeFile {
    Bytes(Vec<u8>),
    Fails(TransportErrorKind),
    /// Comes after [`FakeTransport::put_file`] gave its bytes: until then a fetch of it runs until
    /// its time is over or it is stopped.
    Waits,
}

#[derive(Default)]
struct FakeTransportState {
    status: TransportStatus,
    mode: ConnectionMode,
    events: VecDeque<TransportEvent>,
    echoes: Vec<TransportEvent>,
    sent: Vec<(String, String)>,
    edits: Vec<(String, String, String)>,
    /// `(message, reaction)` of every reaction the bot put there, in order.
    reactions: Vec<(EventId, String)>,
    fail_reactions: usize,
    reaction_error: Option<TransportErrorKind>,
    reaction_attempts: usize,
    joined: Vec<String>,
    left: Vec<String>,
    declined: Vec<String>,
    fail_joins: usize,
    fail_leaves: usize,
    leave_error: Option<TransportErrorKind>,
    leave_attempts: usize,
    unencrypted_joins: HashSet<String>,
    created: Vec<(String, String)>,
    join_messages: HashMap<String, Vec<MessageEvent>>,
    next_room: u64,
    next_event: u64,
    fail_sends: usize,
    /// The next sends store the event and then answer with a network error (a slow homeserver).
    lose_answers: usize,
    /// Every device trusted at pairing, with how many messages had been sent before it.
    trusted: Vec<(String, String, usize)>,
    fail_trusts: usize,
    /// `device id -> its key` where it is not `key-<device id>`.
    device_keys: HashMap<String, String>,
    forgotten: Vec<(String, String)>,
    fail_forgets: usize,
    /// The next logins begin a new crypto store.
    new_store: bool,
    /// Rooms with members besides the bot and the inviter.
    shared_rooms: HashSet<String>,
    fail_member_checks: usize,
    /// Every send answers this error until cleared.
    send_error: Option<TransportErrorKind>,
    fail_creates: usize,
    send_attempts: usize,
    /// The transaction id of every send attempt, failed ones too.
    send_txns: Vec<String>,
    /// `transaction id -> event id` of the sends that were taken: a repeated one answers the
    /// stored event, as a homeserver does.
    taken: HashMap<String, EventId>,
    tags: Vec<(String, String, bool)>,
    typing: Vec<(String, bool)>,
    pending_sas: Option<SasInfo>,
    verification_accepted: u32,
    verification_rejected: u32,
    login_requests: Vec<LoginRequest>,
    login_fail: bool,
    login_user: Option<String>,
    /// The working session before the last successful login (restored by `rollback_login`).
    login_snapshot: Option<TransportStatus>,
    mode_history: Vec<ConnectionMode>,
    sync_calls: u32,
    sync_gate: Option<Arc<SyncGate>>,
    op_gate: Option<(BlockedOp, Arc<SyncGate>)>,
    allowlist: Vec<String>,
    /// By event id.
    files: HashMap<EventId, FakeFile>,
    /// The event and the limit of every fetch that was begun.
    fetches: Vec<(EventId, u64)>,
    /// How many run now, and the most that ever did.
    fetching: (usize, usize),
    /// How long the last fetch was given.
    within: Duration,
    /// Devices that are not verified any more.
    unverified: HashSet<String>,
    /// Test-controlled membership answers for `is_joined`: absent means joined (the default
    /// state right after `/new` binds the room).
    members: HashMap<(String, String), bool>,
}

/// A transport call a test can park on a barrier while another thread checks that no engine lock
/// is held across the I/O.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockedOp {
    Login,
    SendMessage,
    CreateRoom,
    JoinRoom,
    LeaveRoom,
    DeclineInvite,
    EditMessage,
    SendReaction,
    AcceptVerification,
    RejectVerification,
}

/// A barrier a test can park `sync_once` on (to prove the engine lock is not held across it).
pub struct SyncGate {
    entered: (std::sync::Mutex<bool>, std::sync::Condvar),
    release: (std::sync::Mutex<bool>, std::sync::Condvar),
}

impl SyncGate {
    fn new() -> Self {
        Self {
            entered: (std::sync::Mutex::new(false), std::sync::Condvar::new()),
            release: (std::sync::Mutex::new(false), std::sync::Condvar::new()),
        }
    }

    fn park(&self) {
        {
            let mut g = self.entered.0.lock().unwrap();
            *g = true;
            self.entered.1.notify_all();
        }
        let (released, told) = &self.release;
        let wait = told.wait_timeout_while(
            released.lock().unwrap(),
            crate::test_script::PATIENCE,
            |released| !*released,
        );
        // whoever should let it go may be the one that is parked here
        assert!(*wait.unwrap().0, "nobody released the gate");
    }

    /// Has someone reached the barrier?
    pub fn is_entered(&self) -> bool {
        *self.entered.0.lock().unwrap()
    }

    /// Wait until `sync_once` reached the barrier.
    pub fn wait_entered(&self) {
        let mut g = self.entered.0.lock().unwrap();
        while !*g {
            g = self.entered.1.wait(g).unwrap();
        }
    }

    /// Let the parked `sync_once` continue.
    pub fn release(&self) {
        let mut g = self.release.0.lock().unwrap();
        *g = true;
        self.release.1.notify_all();
    }
}

pub struct FakeTransport {
    inner: Mutex<FakeTransportState>,
}

impl Default for FakeTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeTransport {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(FakeTransportState {
                mode: ConnectionMode::Idle,
                ..Default::default()
            }),
        }
    }

    pub fn set_join_messages(&self, room: &str, messages: Vec<MessageEvent>) {
        self.inner
            .lock()
            .join_messages
            .insert(room.to_string(), messages);
    }

    pub fn fail_next_sends(&self, n: usize) {
        self.inner.lock().fail_sends = n;
    }

    /// The next `n` sends are stored by the homeserver but answered with a network error.
    pub fn lose_next_answers(&self, n: usize) {
        self.inner.lock().lose_answers = n;
    }

    pub fn trusted(&self) -> Vec<(String, String, usize)> {
        self.inner.lock().trusted.clone()
    }

    /// The next `n` attempts to trust a device fail (a transient network error).
    pub fn fail_next_trusts(&self, n: usize) {
        self.inner.lock().fail_trusts = n;
    }

    /// The homeserver names `key` for `device` from now on.
    pub fn set_device_key(&self, device: &str, key: &str) {
        let mut g = self.inner.lock();
        g.device_keys.insert(device.into(), key.into());
    }

    pub fn forgotten(&self) -> Vec<(String, String)> {
        self.inner.lock().forgotten.clone()
    }

    /// The next `n` attempts to take a device's trust back fail.
    pub fn fail_next_forgets(&self, n: usize) {
        self.inner.lock().fail_forgets = n;
    }

    pub fn set_new_store(&self, new_store: bool) {
        self.inner.lock().new_store = new_store;
    }

    /// `room` has members besides the bot and the user who invited it.
    pub fn set_shared_room(&self, room: &str) {
        self.inner.lock().shared_rooms.insert(room.to_string());
    }

    /// Make the next `n` member checks fail (a transient network error).
    pub fn fail_next_member_checks(&self, n: usize) {
        self.inner.lock().fail_member_checks = n;
    }

    /// Every send answers `kind` until cleared.
    pub fn fail_sends_with(&self, kind: Option<TransportErrorKind>) {
        self.inner.lock().send_error = kind;
    }

    pub fn fail_next_creates(&self, n: usize) {
        self.inner.lock().fail_creates = n;
    }

    pub fn send_txns(&self) -> Vec<String> {
        self.inner.lock().send_txns.clone()
    }

    pub fn set_login_fail(&self, fail: bool) {
        self.inner.lock().login_fail = fail;
    }

    /// Make the transport report a different logged-in user than the requested one.
    pub fn set_login_user(&self, user: &str) {
        self.inner.lock().login_user = Some(user.to_string());
    }

    /// Toggle the logged-in status (reconcile/login gating).
    pub fn set_logged_in(&self, logged_in: bool) {
        self.inner.lock().status.logged_in = logged_in;
    }

    pub fn set_sas(&self, sas: Option<SasInfo>) {
        self.inner.lock().pending_sas = sas;
    }

    pub fn last_event_id(&self) -> Option<String> {
        let g = self.inner.lock();
        (g.next_event > 0).then(|| format!("$e{}", g.next_event))
    }

    pub fn sent(&self) -> Vec<(String, String)> {
        self.inner.lock().sent.clone()
    }

    pub fn take_sent(&self) -> Vec<(String, String)> {
        std::mem::take(&mut self.inner.lock().sent)
    }

    /// The `set_typing` calls since the last look.
    pub fn take_typing(&self) -> Vec<(String, bool)> {
        std::mem::take(&mut self.inner.lock().typing)
    }

    pub fn edits(&self) -> Vec<(String, String, String)> {
        self.inner.lock().edits.clone()
    }

    pub fn reactions(&self) -> Vec<(EventId, String)> {
        self.inner.lock().reactions.clone()
    }

    pub fn reaction_attempts(&self) -> usize {
        self.inner.lock().reaction_attempts
    }

    /// The next `n` reactions of the bot are not taken (a transient network error).
    pub fn fail_next_reactions(&self, n: usize) {
        self.inner.lock().fail_reactions = n;
    }

    /// Every reaction of the bot answers `kind` until cleared.
    pub fn fail_reactions_with(&self, kind: Option<TransportErrorKind>) {
        self.inner.lock().reaction_error = kind;
    }

    pub fn joined(&self) -> Vec<String> {
        self.inner.lock().joined.clone()
    }

    pub fn left(&self) -> Vec<String> {
        self.inner.lock().left.clone()
    }

    pub fn declined(&self) -> Vec<String> {
        self.inner.lock().declined.clone()
    }

    /// Make the next `n` joins fail (a transient network error).
    pub fn fail_next_joins(&self, n: usize) {
        self.inner.lock().fail_joins = n;
    }

    /// Make the next `n` leaves fail (a transient network error).
    pub fn fail_next_leaves(&self, n: usize) {
        self.inner.lock().fail_leaves = n;
    }

    /// Make every leave fail with `kind` until cleared (a persistent class failure).
    pub fn fail_leaves_with(&self, kind: TransportErrorKind) {
        self.inner.lock().leave_error = Some(kind);
    }

    pub fn clear_leave_error(&self) {
        self.inner.lock().leave_error = None;
    }

    pub fn leave_attempts(&self) -> usize {
        self.inner.lock().leave_attempts
    }

    /// Make joining `room` fail closed as an unencrypted room (the adapter's post-join gate).
    pub fn set_join_unencrypted(&self, room: &str) {
        self.inner.lock().unencrypted_joins.insert(room.to_string());
    }

    pub fn created(&self) -> Vec<(String, String)> {
        self.inner.lock().created.clone()
    }

    pub fn send_attempts(&self) -> usize {
        self.inner.lock().send_attempts
    }

    pub fn mode(&self) -> ConnectionMode {
        self.inner.lock().mode
    }

    pub fn sync_calls(&self) -> u32 {
        self.inner.lock().sync_calls
    }

    /// Park the next `sync_once` on a barrier until the returned gate is released.
    pub fn block_sync(&self) -> Arc<SyncGate> {
        let gate = Arc::new(SyncGate::new());
        self.inner.lock().sync_gate = Some(Arc::clone(&gate));
        gate
    }

    /// Park the next `op` call on a barrier until the returned gate is released.
    pub fn block_op(&self, op: BlockedOp) -> Arc<SyncGate> {
        let gate = Arc::new(SyncGate::new());
        self.inner.lock().op_gate = Some((op, Arc::clone(&gate)));
        gate
    }

    /// Queue one transport event for the next `sync_once`.
    pub fn queue_event(&self, event: TransportEvent) {
        self.inner.lock().events.push_back(event);
    }

    /// The bot's own messages since the last sync: a homeserver puts them in the timeline.
    pub fn take_echoes(&self) -> Vec<TransportEvent> {
        std::mem::take(&mut self.inner.lock().echoes)
    }

    fn park_op(&self, op: BlockedOp) {
        let gate = {
            let g = self.inner.lock();
            g.op_gate
                .as_ref()
                .filter(|(kind, _)| *kind == op)
                .map(|(_, gate)| Arc::clone(gate))
        };
        if let Some(gate) = gate {
            gate.park();
        }
    }

    pub fn login_requests(&self) -> Vec<LoginRequest> {
        self.inner.lock().login_requests.clone()
    }

    pub fn allowlist(&self) -> Vec<String> {
        self.inner.lock().allowlist.clone()
    }

    /// Set the answer `is_joined(room, user)` returns (`false`: the user left or never joined).
    pub fn set_joined(&self, room: &str, user: &str, joined: bool) {
        self.inner
            .lock()
            .members
            .insert((room.to_string(), user.to_string()), joined);
    }

    pub fn put_file(&self, event_id: &str, file: FakeFile) {
        self.inner.lock().files.insert(event_id.into(), file);
    }

    pub fn fetches(&self) -> Vec<(EventId, u64)> {
        self.inner.lock().fetches.clone()
    }

    /// How many files are being fetched now, and the most that were at one time.
    pub fn fetching(&self) -> (usize, usize) {
        self.inner.lock().fetching
    }

    /// How long the last fetch was given.
    pub fn within(&self) -> Duration {
        self.inner.lock().within
    }

    /// The device is not verified any more.
    pub fn distrust(&self, device: &str) {
        self.inner.lock().unverified.insert(device.to_string());
    }

    pub fn verification(&self) -> (u32, u32) {
        let g = self.inner.lock();
        (g.verification_accepted, g.verification_rejected)
    }
}

impl GatewayTransport for FakeTransport {
    fn status(&self) -> TransportStatus {
        self.inner.lock().status.clone()
    }

    fn set_mode(&self, mode: ConnectionMode) -> Result<(), TransportError> {
        let mut g = self.inner.lock();
        g.mode = mode;
        g.mode_history.push(mode);
        Ok(())
    }

    fn login(&self, request: LoginRequest) -> Result<LoginInfo, TransportError> {
        self.inner.lock().login_requests.push(request.clone());
        self.park_op(BlockedOp::Login);
        let mut g = self.inner.lock();
        if g.login_fail {
            return Err(TransportError::new(
                TransportErrorKind::Auth,
                "login refused",
            ));
        }
        let user_id = g.login_user.clone().unwrap_or_else(|| request.user.clone());
        let info = LoginInfo {
            user_id: user_id.clone(),
            device_id: "BOTDEV".into(),
            verify_again: g.new_store,
        };
        g.login_snapshot = Some(g.status.clone());
        g.status.logged_in = true;
        g.status.user_id = Some(info.user_id.clone());
        g.status.device_id = Some(info.device_id.clone());
        Ok(info)
    }

    fn confirm_login(&self) {
        self.inner.lock().login_snapshot = None;
    }

    fn rollback_login(&self) -> Result<(), TransportError> {
        let mut g = self.inner.lock();
        if let Some(previous) = g.login_snapshot.take() {
            g.status = previous;
        }
        Ok(())
    }

    fn sync_once(&self) -> Result<Vec<TransportEvent>, TransportError> {
        let gate = self.inner.lock().sync_gate.clone();
        if let Some(gate) = gate {
            gate.park();
        }
        let mut g = self.inner.lock();
        g.sync_calls += 1;
        if g.mode == ConnectionMode::Idle {
            return Ok(Vec::new());
        }
        let echoes = std::mem::take(&mut g.echoes);
        Ok(echoes.into_iter().chain(g.events.drain(..)).collect())
    }

    fn create_encrypted_room(&self, name: &str, invite: &str) -> Result<String, TransportError> {
        self.park_op(BlockedOp::CreateRoom);
        let mut g = self.inner.lock();
        if g.fail_creates > 0 {
            g.fail_creates -= 1;
            return Err(TransportError::new(
                TransportErrorKind::Network,
                "create failed",
            ));
        }
        g.next_room += 1;
        let room = format!("!r{}", g.next_room);
        g.created.push((name.to_string(), invite.to_string()));
        Ok(room)
    }

    fn is_joined(&self, room_id: &str, user_id: &str) -> Result<bool, TransportError> {
        Ok(self
            .inner
            .lock()
            .members
            .get(&(room_id.to_string(), user_id.to_string()))
            .copied()
            .unwrap_or(true))
    }

    fn join_room(
        &self,
        room_id: &str,
        direct_with: Option<&str>,
    ) -> Result<JoinedRoom, TransportError> {
        self.park_op(BlockedOp::JoinRoom);
        let mut g = self.inner.lock();
        if g.unencrypted_joins.contains(room_id) {
            return Err(TransportError::new(
                TransportErrorKind::Refused,
                "unencrypted room",
            ));
        }
        if g.fail_joins > 0 {
            g.fail_joins -= 1;
            return Err(TransportError::new(
                TransportErrorKind::Network,
                "join failed",
            ));
        }
        if direct_with.is_some() && g.fail_member_checks > 0 {
            g.fail_member_checks -= 1;
            return Err(TransportError::new(
                TransportErrorKind::Network,
                "member check failed",
            ));
        }
        g.joined.push(room_id.to_string());
        Ok(JoinedRoom {
            messages: g.join_messages.remove(room_id).unwrap_or_default(),
            is_direct: direct_with.is_some() && !g.shared_rooms.contains(room_id),
        })
    }

    fn leave_room(&self, room_id: &str) -> Result<(), TransportError> {
        self.park_op(BlockedOp::LeaveRoom);
        let mut g = self.inner.lock();
        g.leave_attempts += 1;
        if let Some(kind) = g.leave_error {
            return Err(TransportError::new(kind, "leave failed"));
        }
        if g.fail_leaves > 0 {
            g.fail_leaves -= 1;
            return Err(TransportError::new(
                TransportErrorKind::Network,
                "leave failed",
            ));
        }
        g.left.push(room_id.to_string());
        Ok(())
    }

    fn decline_invite(&self, room_id: &str) -> Result<(), TransportError> {
        self.park_op(BlockedOp::DeclineInvite);
        let mut g = self.inner.lock();
        g.declined.push(room_id.to_string());
        g.left.push(room_id.to_string());
        Ok(())
    }

    fn trust_pairing_device(
        &self,
        user_id: &str,
        device_id: &str,
        key: &str,
    ) -> Result<(), TransportError> {
        let mut g = self.inner.lock();
        if g.fail_trusts > 0 {
            g.fail_trusts -= 1;
            return Err(TransportError::new(
                TransportErrorKind::Network,
                "trust failed",
            ));
        }
        let own = g.device_keys.get(device_id).cloned();
        if own.unwrap_or_else(|| format!("key-{device_id}")) != key {
            return Err(TransportError::new(
                TransportErrorKind::Refused,
                "another device key",
            ));
        }
        let sent = g.sent.len();
        g.trusted
            .push((user_id.to_string(), device_id.to_string(), sent));
        Ok(())
    }

    fn forget_pairing_device(&self, user_id: &str, device_id: &str) -> Result<(), TransportError> {
        let mut g = self.inner.lock();
        if g.fail_forgets > 0 {
            g.fail_forgets -= 1;
            return Err(TransportError::new(
                TransportErrorKind::Internal,
                "device store",
            ));
        }
        g.forgotten.push((user_id.into(), device_id.into()));
        Ok(())
    }

    fn device_verified(&self, _user_id: &str, device_id: &str) -> Result<bool, TransportError> {
        Ok(!self.inner.lock().unverified.contains(device_id))
    }

    fn send_message(
        &self,
        room_id: &str,
        body: &str,
        txn_id: &str,
    ) -> Result<EventId, TransportError> {
        self.park_op(BlockedOp::SendMessage);
        let mut g = self.inner.lock();
        g.send_attempts += 1;
        // a homeserver answers a transaction it already took with the same event
        let taken = g.taken.get(txn_id).cloned();
        g.send_txns.push(txn_id.to_string());
        if let Some(id) = taken {
            return Ok(id);
        }
        if let Some(kind) = g.send_error {
            return Err(TransportError::new(kind, "send failed"));
        }
        if g.fail_sends > 0 {
            g.fail_sends -= 1;
            return Err(TransportError::new(
                TransportErrorKind::Network,
                "send failed",
            ));
        }
        g.next_event += 1;
        let id = format!("$e{}", g.next_event);
        g.sent.push((room_id.to_string(), body.to_string()));
        g.echoes.push(TransportEvent::Echo {
            room_id: room_id.to_string(),
            event_id: id.clone(),
        });
        g.taken.insert(txn_id.to_string(), id.clone());
        if g.lose_answers > 0 {
            g.lose_answers -= 1;
            return Err(TransportError::new(
                TransportErrorKind::Network,
                "the answer was lost",
            ));
        }
        Ok(id)
    }

    fn send_reaction(
        &self,
        _room_id: &str,
        event_id: &str,
        key: &str,
        txn_id: &str,
    ) -> Result<(), TransportError> {
        self.park_op(BlockedOp::SendReaction);
        let mut g = self.inner.lock();
        g.reaction_attempts += 1;
        if g.taken.contains_key(txn_id) {
            return Ok(());
        }
        if let Some(kind) = g.reaction_error {
            return Err(TransportError::new(kind, "reaction failed"));
        }
        if g.fail_reactions > 0 {
            g.fail_reactions -= 1;
            return Err(TransportError::new(
                TransportErrorKind::Network,
                "reaction failed",
            ));
        }
        let one = (event_id.to_string(), key.to_string());
        if g.reactions.contains(&one) {
            return Err(TransportError::new(
                TransportErrorKind::Rejected,
                "it is there already",
            ));
        }
        g.reactions.push(one);
        g.taken.insert(txn_id.to_string(), String::new());
        Ok(())
    }

    fn fetch_file(
        &self,
        file: &RoomFile,
        limit: u64,
        within: Duration,
        cancel: &CancelToken,
    ) -> Result<Vec<u8>, FetchFailed> {
        {
            let mut g = self.inner.lock();
            g.fetches.push((file.event_id.clone(), limit));
            g.within = within;
            g.fetching.0 += 1;
            g.fetching.1 = g.fetching.1.max(g.fetching.0);
        }
        let failed = |kind| Err(FetchFailed::Failed(TransportError::new(kind, "fetch")));
        let end = std::time::Instant::now() + within;
        let lost = file.handle.get::<()>().is_some();
        let answer = loop {
            if lost {
                break failed(TransportErrorKind::Rejected);
            }
            let now = self.inner.lock().files.get(&file.event_id).cloned();
            match now {
                Some(FakeFile::Bytes(bytes)) if bytes.len() as u64 > limit => {
                    break Err(FetchFailed::TooLarge)
                }
                Some(FakeFile::Bytes(bytes)) => break Ok(bytes),
                Some(FakeFile::Fails(kind)) => break failed(kind),
                None => break failed(TransportErrorKind::Rejected),
                Some(FakeFile::Waits) => {
                    let over = std::time::Instant::now() >= end;
                    if over || !cancel.sleep(Duration::from_millis(2)) {
                        break failed(TransportErrorKind::Network);
                    }
                }
            }
        };
        self.inner.lock().fetching.0 -= 1;
        answer
    }

    fn edit_message(
        &self,
        room_id: &str,
        event_id: &str,
        body: &str,
    ) -> Result<(), TransportError> {
        self.park_op(BlockedOp::EditMessage);
        self.inner
            .lock()
            .edits
            .push((room_id.to_string(), event_id.to_string(), body.to_string()));
        Ok(())
    }

    fn set_room_tag(&self, room_id: &str, tag: &str, on: bool) -> Result<(), TransportError> {
        self.inner
            .lock()
            .tags
            .push((room_id.to_string(), tag.to_string(), on));
        Ok(())
    }

    fn set_typing(&self, room_id: &str, on: bool) {
        self.inner.lock().typing.push((room_id.to_string(), on));
    }

    fn pending_sas(&self) -> Option<SasInfo> {
        self.inner.lock().pending_sas.clone()
    }

    fn set_allowlist(&self, users: &[String]) {
        self.inner.lock().allowlist = users.to_vec();
    }

    fn accept_verification(&self, flow: &str) -> Result<(), TransportError> {
        self.park_op(BlockedOp::AcceptVerification);
        let mut g = self.inner.lock();
        if let Some(sas) = &g.pending_sas {
            if sas.flow_id.as_deref() != Some(flow) {
                return Err(TransportError::new(
                    TransportErrorKind::Refused,
                    "verification flow mismatch",
                ));
            }
        }
        g.verification_accepted += 1;
        g.pending_sas = None;
        Ok(())
    }

    fn reject_verification(&self, flow: &str) -> Result<(), TransportError> {
        self.park_op(BlockedOp::RejectVerification);
        let mut g = self.inner.lock();
        if let Some(sas) = &g.pending_sas {
            if sas.flow_id.as_deref() != Some(flow) {
                return Err(TransportError::new(
                    TransportErrorKind::Refused,
                    "verification flow mismatch",
                ));
            }
        }
        g.verification_rejected += 1;
        g.pending_sas = None;
        Ok(())
    }
}

#[derive(Default)]
struct FakeAgentState {
    opened: Vec<AgentOpen>,
    open_slots: HashSet<String>,
    sinks: HashMap<String, AgentSink>,
    sends: Vec<(String, String)>,
    /// The id and the files of each of `sends`.
    sent_files: Vec<(String, Vec<NewFile>)>,
    /// What each of `sends` names in the vault.
    sent_context: Vec<Vec<ContextRef>>,
    /// Where a send with files waits until it is let go.
    send_gate: Option<Arc<SyncGate>>,
    /// What [`AgentPort::takes_files`] says, and what a send with files is refused for.
    takes_files: Option<FileRefused>,
    refuse_files: Option<FileRefused>,
    asked_for: Vec<Vec<FileKind>>,
    cancels: Vec<String>,
    /// `(chat, card)` of every card nobody answered yet.
    open_cards: Vec<(String, String)>,
    answers: Vec<(String, String, CardReply)>,
    models: Vec<(String, Option<String>)>,
    excerpts: HashMap<String, Vec<String>>,
    excerpt_calls: Vec<String>,
    excerpt_gate: Option<Arc<SyncGate>>,
    agents: Vec<String>,
    default_agent: String,
    models_list: HashMap<String, Vec<AgentModel>>,
    ownership_requests: Vec<(String, String, String)>,
    ownership_result: OwnershipRequestResult,
    ownership_gate: Option<Arc<SyncGate>>,
    mode_applied: usize,
    /// What asking the backend's program for its models answers (`None`: it cannot be asked).
    fetched_models: Option<Vec<AgentModel>>,
    model_fetches: Vec<String>,
    /// Chats whose last message has not been answered by a `TurnFinished`.
    running: HashSet<String>,
    waiting: HashSet<String>,
    unsent: HashSet<String>,
    send_error: Option<String>,
    waiting_cards: Vec<super::agent::WaitingCard>,
    /// Answers are not taken, for this reason.
    refuse_answers: Option<NotAnswered>,
}

#[derive(Default)]
pub struct FakeAgent {
    inner: Mutex<FakeAgentState>,
}

impl FakeAgent {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(FakeAgentState {
                agents: vec!["claude".into(), "opencode".into()],
                default_agent: "claude".into(),
                ownership_result: OwnershipRequestResult::Offline,
                ..Default::default()
            }),
        }
    }

    pub fn notify(&self, chat_id: &str, notification: AgentNotification) {
        let sink = {
            let mut g = self.inner.lock();
            match &notification {
                AgentNotification::CardOpened(card) => {
                    let one = (chat_id.to_string(), card.id.clone());
                    if !g.open_cards.contains(&one) {
                        g.open_cards.push(one);
                    }
                }
                AgentNotification::CardClosed(card) => {
                    g.open_cards
                        .retain(|(c, id)| c != chat_id || *id != card.id);
                }
                _ => {}
            }
            if matches!(notification, AgentNotification::TurnFinished { .. }) {
                g.running.remove(chat_id);
            }
            g.sinks.get(chat_id).cloned()
        };
        if let Some(sink) = sink {
            sink(notification);
        }
    }

    /// Whether a message waits behind the running turn.
    pub fn set_waiting(&self, chat_id: &str, waiting: bool) {
        let mut g = self.inner.lock();
        if waiting {
            g.waiting.insert(chat_id.to_string());
        } else {
            g.waiting.remove(chat_id);
        }
    }

    /// The message that waited was given back: its turn was ended for a take-over.
    pub fn give_back(&self, chat_id: &str) {
        let mut g = self.inner.lock();
        g.waiting.remove(chat_id);
        g.unsent.insert(chat_id.to_string());
    }

    /// Every send is refused with this error until cleared.
    pub fn set_send_error(&self, error: Option<&str>) {
        self.inner.lock().send_error = error.map(str::to_string);
    }

    /// The cards of the host's other chats.
    pub fn set_waiting_cards(&self, cards: Vec<super::agent::WaitingCard>) {
        self.inner.lock().waiting_cards = cards;
    }

    /// Answers are not taken (`None`: they are again).
    pub fn refuse_answers(&self, why: Option<NotAnswered>) {
        self.inner.lock().refuse_answers = why;
    }

    /// The cards the fake backend raised and that are not closed.
    pub fn open_cards(&self) -> Vec<(String, String)> {
        self.inner.lock().open_cards.clone()
    }

    /// The agent stops waiting for every card of the chat, and says so.
    fn drop_cards(&self, chat_id: &str) {
        let (sink, gone) = {
            let mut g = self.inner.lock();
            let (gone, open) = std::mem::take(&mut g.open_cards)
                .into_iter()
                .partition(|(c, _)| c == chat_id);
            g.open_cards = open;
            (g.sinks.get(chat_id).cloned(), gone)
        };
        let gone: Vec<(String, String)> = gone;
        for (_, id) in gone {
            if let Some(sink) = &sink {
                sink(closed(&id, CardEnd::Gone));
            }
        }
    }

    pub fn set_ownership_result(&self, result: OwnershipRequestResult) {
        self.inner.lock().ownership_result = result;
    }

    /// Park `request_ownership` on a barrier until the returned gate is released.
    pub fn block_ownership(&self) -> Arc<SyncGate> {
        let gate = Arc::new(SyncGate::new());
        self.inner.lock().ownership_gate = Some(Arc::clone(&gate));
        gate
    }

    /// Is `chat_id` currently registered as open (mirrors `HostAgent.opens`)?
    pub fn is_chat_open(&self, chat_id: &str) -> bool {
        self.inner.lock().open_slots.contains(chat_id)
    }

    pub fn ownership_requests(&self) -> Vec<(String, String, String)> {
        self.inner.lock().ownership_requests.clone()
    }

    pub fn opened(&self) -> Vec<AgentOpen> {
        self.inner.lock().opened.clone()
    }

    pub fn sends(&self) -> Vec<(String, String)> {
        self.inner.lock().sends.clone()
    }

    /// The id and the files of each of [`Self::sends`].
    pub fn sent_files(&self) -> Vec<(String, Vec<NewFile>)> {
        self.inner.lock().sent_files.clone()
    }

    /// What each of [`Self::sends`] names in the vault.
    pub fn sent_context(&self) -> Vec<Vec<ContextRef>> {
        self.inner.lock().sent_context.clone()
    }

    /// Park every send with files on a barrier until the returned gate is released.
    pub fn block_files(&self) -> Arc<SyncGate> {
        let gate = Arc::new(SyncGate::new());
        self.inner.lock().send_gate = Some(Arc::clone(&gate));
        gate
    }

    /// The chat's turn is over, and nobody has heard of it yet.
    pub fn cancel_quietly(&self, chat_id: &str) {
        self.inner.lock().running.remove(chat_id);
    }

    /// The model is known to read no such file.
    pub fn set_takes_files(&self, refused: Option<FileRefused>) {
        self.inner.lock().takes_files = refused;
    }

    /// A send with files is refused, whatever [`AgentPort::takes_files`] said.
    pub fn refuse_files(&self, why: Option<FileRefused>) {
        self.inner.lock().refuse_files = why;
    }

    /// The kinds each [`AgentPort::takes_files`] asked about.
    pub fn asked_for(&self) -> Vec<Vec<FileKind>> {
        self.inner.lock().asked_for.clone()
    }

    pub fn cancels(&self) -> Vec<String> {
        self.inner.lock().cancels.clone()
    }

    pub fn answers(&self) -> Vec<(String, String, CardReply)> {
        self.inner.lock().answers.clone()
    }

    /// Each is an id, or `<alias>=<the id it resolves to>`.
    pub fn set_fetched_models(&self, models: &[&str]) {
        self.inner.lock().fetched_models = Some(models.iter().map(|m| listed_model(m)).collect());
    }

    /// The backends whose program was asked for its models.
    pub fn model_fetches(&self) -> Vec<String> {
        self.inner.lock().model_fetches.clone()
    }

    /// How often the engine told the port the permission mode changed.
    pub fn mode_applied(&self) -> usize {
        self.inner.lock().mode_applied
    }

    pub fn models(&self) -> Vec<(String, Option<String>)> {
        self.inner.lock().models.clone()
    }

    pub fn set_excerpt(&self, chat_id: &str, lines: Vec<String>) {
        self.inner
            .lock()
            .excerpts
            .insert(chat_id.to_string(), lines);
    }

    /// The turn ids whose excerpt was read (through the changes store).
    pub fn excerpt_calls(&self) -> Vec<String> {
        self.inner.lock().excerpt_calls.clone()
    }

    /// Park the next excerpt read on a barrier (proves the read runs outside the engine lock).
    pub fn block_excerpt(&self) -> Arc<SyncGate> {
        let gate = Arc::new(SyncGate::new());
        self.inner.lock().excerpt_gate = Some(Arc::clone(&gate));
        gate
    }

    pub fn set_models_list(&self, backend: &str, models: Vec<String>) {
        let models = models.iter().map(|m| listed_model(m)).collect();
        self.inner
            .lock()
            .models_list
            .insert(backend.to_string(), models);
    }
}

fn listed_model(spec: &str) -> AgentModel {
    let (id, resolves_to) = match spec.split_once('=') {
        Some((id, full)) => (id, Some(full.to_string())),
        None => (spec, None),
    };
    AgentModel {
        id: id.into(),
        resolves_to,
        label: id.into(),
        description: None,
        supports_effort: false,
        effort_levels: Vec::new(),
        images: None,
        pdfs: None,
    }
}

impl AgentPort for FakeAgent {
    fn open(&self, request: AgentOpen, sink: AgentSink) {
        let mut g = self.inner.lock();
        g.sinks.insert(request.chat_id.clone(), sink);
        g.open_slots.insert(request.chat_id.clone());
        g.opened.push(request);
    }

    fn is_open(&self, chat_id: &str) -> bool {
        self.inner.lock().open_slots.contains(chat_id)
    }

    fn turn_state(&self, chat_id: &str) -> TurnState {
        let g = self.inner.lock();
        TurnState {
            running: g.running.contains(chat_id),
            waiting: g.waiting.contains(chat_id),
            unsent: g.unsent.contains(chat_id),
        }
    }

    fn told_unsent(&self, chat_id: &str) {
        self.inner.lock().unsent.remove(chat_id);
    }

    fn request_ownership(
        &self,
        chat_id: &str,
        host_device_id: &str,
        owner_device_id: &str,
        _cancel: &CancelToken,
    ) -> OwnershipRequestResult {
        let (gate, result) = {
            let mut g = self.inner.lock();
            g.ownership_requests.push((
                chat_id.to_string(),
                host_device_id.to_string(),
                owner_device_id.to_string(),
            ));
            (g.ownership_gate.clone(), g.ownership_result.clone())
        };
        if let Some(gate) = gate {
            gate.park();
        }
        result
    }

    fn takes_files(&self, _chat_id: &str, kinds: &[FileKind]) -> Result<(), FileRefused> {
        let mut g = self.inner.lock();
        g.asked_for.push(kinds.to_vec());
        g.takes_files.clone().map_or(Ok(()), Err)
    }

    fn send(&self, chat_id: &str, message: HostMessage) -> Result<Vec<ContextRef>, SendRefused> {
        let gate = self.inner.lock().send_gate.clone();
        if let Some(gate) = gate.filter(|_| !message.files.is_empty()) {
            gate.park();
        }
        let mut g = self.inner.lock();
        if !g.open_slots.contains(chat_id) {
            return Err(SendRefused::Failed("chat is not open".into()));
        }
        if let Some(error) = &g.send_error {
            return Err(SendRefused::Failed(error.clone()));
        }
        if let Some(why) = g.refuse_files.clone().filter(|_| !message.files.is_empty()) {
            return Err(SendRefused::File(why));
        }
        let at = |file: &NewFile| FileKind::Image.context_ref(format!("assets/{}", file.name));
        let saved = message.files.iter().map(at).collect();
        g.sends.push((chat_id.to_string(), message.text));
        g.sent_files.push((message.id, message.files));
        g.sent_context.push(message.context);
        g.running.insert(chat_id.to_string());
        Ok(saved)
    }

    fn cancel(&self, chat_id: &str) -> Result<bool, String> {
        self.drop_cards(chat_id);
        let mut g = self.inner.lock();
        g.cancels.push(chat_id.to_string());
        Ok(g.running.remove(chat_id))
    }

    fn close_chat(&self, chat_id: &str) {
        self.drop_cards(chat_id);
        let mut g = self.inner.lock();
        g.cancels.push(chat_id.to_string());
        g.open_slots.remove(chat_id);
        g.sinks.remove(chat_id);
    }

    fn answer_card(
        &self,
        chat_id: &str,
        card_id: &str,
        reply: &CardReply,
    ) -> Result<(), NotAnswered> {
        let sink = {
            let mut g = self.inner.lock();
            if let Some(why) = g.refuse_answers {
                return Err(why);
            }
            let one = (chat_id.to_string(), card_id.to_string());
            let Some(at) = g.open_cards.iter().position(|c| *c == one) else {
                return Err(NotAnswered::Closed);
            };
            g.open_cards.remove(at);
            g.answers.push((one.0, one.1, reply.clone()));
            g.sinks.get(chat_id).cloned()
        };
        let end = match reply {
            CardReply::Chose(CardChoice::Yes | CardChoice::YesStricter) => CardEnd::Allowed,
            CardReply::Chose(CardChoice::ForChat) => CardEnd::AllowedForChat,
            CardReply::Chose(CardChoice::Always) => CardEnd::AlwaysAllowed,
            CardReply::Chose(CardChoice::No) => CardEnd::Denied,
            CardReply::Chose(CardChoice::Mute) => CardEnd::Skipped,
            CardReply::Chose(CardChoice::Option(_)) | CardReply::Picked(_) => CardEnd::Answered {
                text: "picked".into(),
            },
        };
        if let Some(sink) = sink {
            sink(closed_at(card_id, end, Some(CardPlace::Room)));
        }
        Ok(())
    }

    fn waiting_cards(
        &self,
        shown: &std::collections::BTreeSet<super::cards::CardKey>,
    ) -> Vec<super::agent::WaitingCard> {
        let mut all = self.inner.lock().waiting_cards.clone();
        all.retain(|c| !shown.contains(&(c.chat_id.clone(), c.card_id.clone())));
        all
    }

    fn set_model(&self, chat_id: &str, model: Option<&str>) -> Result<(), String> {
        self.inner
            .lock()
            .models
            .push((chat_id.to_string(), model.map(str::to_string)));
        Ok(())
    }

    fn permission_mode(&self) -> String {
        "manual".into()
    }

    fn apply_permission_mode(&self) {
        self.inner.lock().mode_applied += 1;
    }

    fn changes_excerpt(&self, chat_id: &str, turn_id: &str) -> Option<Vec<String>> {
        let gate = {
            let mut g = self.inner.lock();
            g.excerpt_calls.push(turn_id.to_string());
            g.excerpt_gate.clone()
        };
        if let Some(gate) = gate {
            gate.park();
        }
        self.inner.lock().excerpts.get(chat_id).cloned()
    }

    fn default_agent(&self) -> String {
        self.inner.lock().default_agent.clone()
    }

    fn list_agents(&self) -> Vec<String> {
        self.inner.lock().agents.clone()
    }

    fn list_models(&self, backend: Option<&str>) -> Vec<AgentModel> {
        let g = self.inner.lock();
        g.models_list
            .get(backend.unwrap_or(&g.default_agent))
            .cloned()
            .unwrap_or_default()
    }

    fn fetch_models(&self, backend: &str) -> Result<Vec<AgentModel>, String> {
        let mut g = self.inner.lock();
        g.model_fetches.push(backend.to_string());
        g.fetched_models
            .clone()
            .ok_or_else(|| "the program was not found".into())
    }
}

#[derive(Default)]
pub struct RecordingSettings {
    pub strings: Mutex<Vec<(String, String)>>,
    /// The host's stored allowlist; `None` when nothing was stored.
    pub allowlist: Mutex<Option<ConfigValue>>,
    pub fail: Mutex<bool>,
}

impl SettingsWriter for RecordingSettings {
    fn set_string(&self, key: &str, value: &str) -> Result<(), String> {
        if *self.fail.lock() {
            return Err("settings write failed".into());
        }
        self.strings
            .lock()
            .push((key.to_string(), value.to_string()));
        Ok(())
    }

    fn allow_user(&self, user: &str, listed: bool) -> Result<bool, String> {
        if *self.fail.lock() {
            return Err("settings write failed".into());
        }
        let mut stored = self.allowlist.lock();
        let (allowed, list) = config::with_user(stored.as_ref(), user, listed);
        if list.is_some() {
            *stored = list;
        }
        Ok(allowed)
    }

    fn allows(&self, user: &str) -> bool {
        config::lists(self.allowlist.lock().as_ref(), user)
    }
}

impl RecordingSettings {
    pub fn set_allowlist(&self, users: &[String]) {
        *self.allowlist.lock() = Some(ConfigValue::List(users.to_vec()));
    }

    pub fn listed(&self) -> Vec<String> {
        match &*self.allowlist.lock() {
            Some(ConfigValue::List(users)) => users.clone(),
            _ => Vec::new(),
        }
    }
}

pub struct Harness {
    pub engine: Engine,
    pub transport: Arc<FakeTransport>,
    pub agent: Arc<FakeAgent>,
    pub settings: Arc<RecordingSettings>,
    pub queue: Arc<Mutex<VecDeque<(String, AgentNotification)>>>,
    pub data: tempfile::TempDir,
    _vault: tempfile::TempDir,
    pub root: PathBuf,
}

impl Harness {
    pub fn new(config: GatewayConfig) -> Self {
        let data = tempfile::tempdir().unwrap();
        let vault = tempfile::tempdir().unwrap();
        let root = vault.path().canonicalize().unwrap();
        let transport = Arc::new(FakeTransport::new());
        let agent = Arc::new(FakeAgent::new());
        let settings = Arc::new(RecordingSettings::default());
        settings.set_allowlist(&config.allowlist);
        let queue: Arc<Mutex<VecDeque<(String, AgentNotification)>>> =
            Arc::new(Mutex::new(VecDeque::new()));
        let engine = Self::start(
            config,
            data.path(),
            root.clone(),
            transport.clone(),
            agent.clone(),
            settings.clone(),
            &queue,
        );
        Self {
            engine,
            transport,
            agent,
            settings,
            queue,
            data,
            _vault: vault,
            root,
        }
    }

    fn start(
        config: GatewayConfig,
        data: &Path,
        root: PathBuf,
        transport: Arc<FakeTransport>,
        agent: Arc<FakeAgent>,
        settings: Arc<RecordingSettings>,
        queue: &Arc<Mutex<VecDeque<(String, AgentNotification)>>>,
    ) -> Engine {
        let queue = Arc::clone(queue);
        Engine::new(
            config,
            data,
            root,
            "serve".into(),
            "host-device-1".into(),
            transport,
            agent,
            Some(settings),
            Arc::new(|_: &Path| {}),
            Arc::new(move |chat: String, n: AgentNotification| {
                queue.lock().push_back((chat, n));
            }),
        )
        .unwrap()
    }

    /// A host restart: a new engine and a new agent on the same data folder and session.
    pub fn restart(&mut self) {
        self.restart_with(self.engine.config().clone());
    }

    /// [`Self::restart`] after the settings were changed while the host was off.
    pub fn restart_with(&mut self, config: GatewayConfig) {
        self.agent = Arc::new(FakeAgent::new());
        self.engine = Self::start(
            config,
            self.data.path(),
            self.root.clone(),
            self.transport.clone(),
            self.agent.clone(),
            self.settings.clone(),
            &self.queue,
        );
    }

    /// Tick once a second for `seconds` after `from`; returns the last time.
    pub fn run_for(&mut self, from: u64, seconds: u64) -> u64 {
        for i in 1..=seconds {
            self.tick(from + i * 1_000);
        }
        from + seconds * 1_000
    }

    pub fn configured() -> Self {
        Self::new(GatewayConfig {
            homeserver: "https://m.example".into(),
            bot_user: "@bot:m.example".into(),
            ..Default::default()
        })
    }

    /// Log in the fake transport through the engine.
    pub fn login(&mut self) {
        self.engine
            .login(
                LoginRequest {
                    homeserver: "https://m.example".into(),
                    user: "@bot:m.example".into(),
                    password: Some("pw".into()),
                    access_token: None,
                },
                1,
            )
            .unwrap();
    }

    /// Drain the agent notification queue into the engine and run queued I/O actions.
    pub fn drain(&mut self, now: u64) {
        loop {
            let next = self.queue.lock().pop_front();
            match next {
                Some((chat, n)) => self.engine.on_agent_notification(&chat, n, now),
                None => {
                    // an answer that is given says at once how its card ended
                    self.pump(now);
                    if self.queue.lock().is_empty() {
                        break;
                    }
                }
            }
        }
    }

    pub fn pump(&mut self, now: u64) {
        self.engine.pump_local(now);
    }

    /// Drain and pump until `done` holds (an off-pump thread's result arrived), bounded.
    pub fn drain_until(&mut self, now: u64, mut done: impl FnMut(&Self) -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            self.drain(now);
            if done(self) {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for the engine"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    pub fn notify(&mut self, chat: &str, n: AgentNotification, now: u64) {
        self.agent.notify(chat, n);
        self.drain(now);
    }

    /// `event` comes after everything the bot has sent.
    pub fn push(&mut self, event: TransportEvent, now: u64) {
        for echo in self.transport.take_echoes() {
            self.engine.handle_transport_event(echo, now);
        }
        self.push_late(event, now);
    }

    /// `event` was sent before the bot's newest messages, and is read after they were posted.
    pub fn push_late(&mut self, event: TransportEvent, now: u64) {
        self.engine.handle_transport_event(event, now);
        self.drain(now);
    }

    pub fn tick(&mut self, now: u64) {
        self.engine.tick(now);
        self.drain(now);
    }

    pub fn make_project(&self, rel: &str, name: &str) {
        let dir = self.root.join(rel);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("project.md"),
            format!("---\ncopilot-project-id: {name}-id\ncopilot-project-name: {name}\n---\n"),
        )
        .unwrap();
    }

    pub fn bound_message(room: &str, sender: &str, body: &str) -> TransportEvent {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = format!("$m{}", NEXT.fetch_add(1, Ordering::Relaxed));
        Self::bound_message_with_id(room, sender, body, &id)
    }

    /// A picture or PDF with a caption (or none), as the adapter reports one.
    pub fn file(
        room: &str,
        sender: &str,
        caption: &str,
        event_id: &str,
        kind: FileKind,
    ) -> TransportEvent {
        let TransportEvent::Message(message) =
            Self::bound_message_with_id(room, sender, caption, event_id)
        else {
            unreachable!()
        };
        TransportEvent::Attachment {
            message,
            file: Some(RoomFile {
                room_id: room.into(),
                event_id: event_id.into(),
                kind,
                size: None,
                handle: FileHandle::new(event_id.to_string()),
            }),
        }
    }

    /// One bound message with a chosen event id (replay tests reuse the id across deliveries).
    pub fn bound_message_with_id(
        room: &str,
        sender: &str,
        body: &str,
        event_id: &str,
    ) -> TransportEvent {
        TransportEvent::Message(MessageEvent {
            room_id: room.into(),
            event_id: event_id.into(),
            sender: sender.into(),
            sender_device: Some("USERDEV".into()),
            sender_key: Some("key-USERDEV".into()),
            device_verified: true,
            encrypted: true,
            body: body.into(),
            sent_at: None,
            reply_to: None,
        })
    }

    pub fn reaction(room: &str, target: &str, key: &str) -> TransportEvent {
        TransportEvent::Reaction(ReactionEvent {
            room_id: room.into(),
            event_id: "$react".into(),
            target_event_id: target.into(),
            sender: "@alice:m.example".into(),
            sender_device: None,
            device_verified: false,
            encrypted: false,
            key: key.into(),
        })
    }

    pub fn reaction_from(room: &str, target: &str, key: &str, sender: &str) -> TransportEvent {
        TransportEvent::Reaction(ReactionEvent {
            room_id: room.into(),
            event_id: "$react".into(),
            target_event_id: target.into(),
            sender: sender.into(),
            sender_device: None,
            device_verified: false,
            encrypted: false,
            key: key.into(),
        })
    }

    /// Alice's reaction with an id of its own, so that it can be taken back.
    pub fn reaction_as(room: &str, target: &str, key: &str, id: &str) -> TransportEvent {
        let TransportEvent::Reaction(mut r) = Self::reaction(room, target, key) else {
            unreachable!()
        };
        r.event_id = id.into();
        TransportEvent::Reaction(r)
    }

    pub fn removed(room: &str, event_id: &str) -> TransportEvent {
        TransportEvent::EventRemoved {
            room_id: room.into(),
            removed_event_id: event_id.into(),
            sender: "@alice:m.example".into(),
        }
    }

    pub fn invite(room: &str, sender: &str, encrypted: bool) -> TransportEvent {
        Self::invite_direct(room, sender, encrypted, true)
    }

    pub fn invite_direct(
        room: &str,
        sender: &str,
        encrypted: bool,
        is_direct: bool,
    ) -> TransportEvent {
        TransportEvent::Invite(InviteEvent {
            room_id: room.into(),
            sender: sender.into(),
            encrypted,
            is_direct,
        })
    }
}

pub const YES: CardReply = CardReply::Chose(CardChoice::Yes);
pub const NO: CardReply = CardReply::Chose(CardChoice::No);

pub fn offers(all: &[(CardChoice, &str)]) -> Vec<CardOffer> {
    all.iter()
        .map(|(choice, label)| CardOffer {
            choice: *choice,
            label: (*label).into(),
        })
        .collect()
}

/// A card with nothing but its title, its blocks and its answers.
pub fn card(id: &str, kind: CardKind, view: CardView) -> OpenCard {
    OpenCard {
        kind,
        id: id.into(),
        view,
        questions: Vec::new(),
        shell: false,
        input: serde_json::Value::Null,
    }
}

/// A permission card, as the agent core shows one.
pub fn ask(id: &str, tool: &str, input: serde_json::Value, shell: bool) -> AgentNotification {
    let shown = match input.get("command").and_then(|c| c.as_str()) {
        Some(command) if shell => command.to_string(),
        _ => serde_json::to_string_pretty(&input).unwrap(),
    };
    let view = CardView {
        title: format!("Permission: {tool}"),
        blocks: vec![cards::code("", &shown)],
        offers: offers(&[(CardChoice::Yes, "allow once"), (CardChoice::No, "deny")]),
        wants: Vec::new(),
    };
    AgentNotification::CardOpened(OpenCard {
        shell,
        input,
        ..card(id, CardKind::Permission, view)
    })
}

pub fn asks(id: &str, questions: Vec<Question>) -> AgentNotification {
    let view = cards::question_view(&questions[0], 1, questions.len());
    AgentNotification::CardOpened(OpenCard {
        questions,
        ..card(id, CardKind::Question, view)
    })
}

/// A request for secrets the host does not have.
pub fn wants(id: &str, names: &[&str]) -> AgentNotification {
    let view = CardView {
        title: format!("The agent needs {}", names.join(", ")),
        blocks: vec![CardBlock::Text {
            text: cards::ENTER_ON_DESKTOP.into(),
        }],
        offers: offers(&[
            (CardChoice::No, "not now"),
            (CardChoice::Mute, "don't ask again in this chat"),
        ]),
        wants: names.iter().map(|n| n.to_string()).collect(),
    };
    AgentNotification::CardOpened(card(id, CardKind::Secret, view))
}

pub fn closed_at(id: &str, end: CardEnd, place: Option<CardPlace>) -> AgentNotification {
    AgentNotification::CardClosed(ClosedCard {
        id: id.into(),
        end,
        place,
    })
}

/// The card ended by itself.
pub fn closed(id: &str, end: CardEnd) -> AgentNotification {
    closed_at(id, end, None)
}

/// What a room gets from a pairing in a direct chat, and the one place the welcome is spelled out.
pub fn paired_and_welcome() -> Vec<String> {
    vec![
        "Paired.".to_string(),
        format!(
            "Welcome to Writer. Commands work once your device is verified.\n\n{}",
            super::commands::help_text(true)
        ),
    ]
}

/// The pairing rooms the bot has not left yet, in order.
pub fn pairing_rooms(state: &super::store::GatewayState) -> Vec<&str> {
    state.pairing_rooms.iter().map(String::as_str).collect()
}

/// Standard sample pairing: issue a code, join the pairing room and consume it, leaving
/// `@alice` allowed with `!ctrl` as her control room. Returns the pairing code.
pub fn pair_alice(h: &mut Harness, now: u64) -> String {
    h.login();
    let issued = h.engine.issue_pairing_code(now).unwrap();
    let code = issued.code.clone();
    let msg = MessageEvent {
        room_id: "!ctrl".into(),
        event_id: "$pair".into(),
        sender: "@alice:m.example".into(),
        sender_device: Some("PHONE".into()),
        sender_key: Some("key-PHONE".into()),
        device_verified: false,
        encrypted: true,
        body: format!("/pair {code}"),
        sent_at: None,
        reply_to: None,
    };
    h.transport.set_join_messages("!ctrl", vec![msg]);
    h.push(Harness::invite("!ctrl", "@alice:m.example", true), now);
    code
}

pub fn emoji_entry(symbol: &str, description: &str) -> EmojiEntry {
    EmojiEntry {
        symbol: symbol.into(),
        description: description.into(),
    }
}

pub fn sample_sas() -> SasInfo {
    SasInfo {
        emojis: vec![emoji_entry("🐶", "Dog")],
        decimals: [1, 2, 3],
        emoji_line: "🐶".into(),
        description_line: "Dog".into(),
        user_id: Some("@alice:m.example".into()),
        device_id: Some("USERDEV".into()),
        flow_id: Some("flow-1".into()),
    }
}

pub fn sample_question() -> Question {
    Question {
        question: "Which?".into(),
        header: "Pick".into(),
        multi_select: false,
        options: vec![
            crate::agent::events::QuestionOption {
                label: "One".into(),
                description: String::new(),
                preview: None,
            },
            crate::agent::events::QuestionOption {
                label: "Two".into(),
                description: String::new(),
                preview: None,
            },
        ],
    }
}

/// A bare host with the feature registry installed and the vault open (no gateway feature
/// started): the host port the runtime tests drive.
pub fn bare_host(data: &std::path::Path, root: &std::path::Path) -> crate::serve::ServeHost {
    bare_host_with(data, root, &[])
}

pub fn bare_host_with(
    data: &std::path::Path,
    root: &std::path::Path,
    extra: &[(&str, crate::config::ConfigValue)],
) -> crate::serve::ServeHost {
    let mut settings = crate::config::Settings::new_with_schema(
        data.to_path_buf(),
        crate::features::HostKind::Host,
    )
    .unwrap();
    settings
        .set_global(
            "workspace.device-name",
            crate::config::ConfigValue::String("writer-server".into()),
        )
        .unwrap();
    for (key, value) in extra {
        settings.set_global(key, value.clone()).unwrap();
    }
    let host =
        crate::serve::ServeHost::new(data.to_path_buf(), root.to_path_buf(), settings).unwrap();
    host.start_features(crate::features::Boot::none()).unwrap();
    crate::workspace::open_host(&host, crate::serve::SERVE_LABEL, root).unwrap();
    host
}
