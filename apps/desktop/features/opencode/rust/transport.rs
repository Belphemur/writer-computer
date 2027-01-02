//! [`OpencodeTransport`]: one chat's `Transport` over the window's [`OpencodeServer`] (spec
//! `SPECs/opencode-backend-spec.md` section 5).
//!
//! The contract with the `Session`: only `start` and `unqueue` may block. Everything else here
//! returns at once and queues a [`Cmd`] to the transport's worker, a task on the server's
//! runtime that runs them in order (a prompt and the interrupt that follows it stay in order). A
//! second task maps what the server says ([`MapState`], pure) and pushes it into the chat's
//! inbound channel, tagged with the generation of the start it belongs to.
//!
//! - **Session**: created at the first send (nothing is made for a chat that never speaks) or
//!   opened again on a resume; its id is OpenCode's own and travels in `SessionStarted`.
//! - **Messages**: a stable `msg_` id derived from the receipt, so the `Session`'s re-send after
//!   a crash is the same item (spec A8). Steer is a steering prompt plus `interrupt?resume=true`.
//! - **Permissions**: the mode's rules and agent come from a [`Policy`] (phase 3 gives the real
//!   one); a deny always carries a message, because without one the turn ends.
//! - **Failures**: an unreachable server ends the generation (the `Session` restarts it and the
//!   same message is sent again); an answer of 4xx is an error card.
//!
//! Never logged: text, ids of files, paths, error bodies.

use super::client::{ApiError, Client, LONG, SHORT};
use super::config;
use super::in_force;
use super::opencode_api::{self as api, *};
use super::opencode_events::MapState;
use super::server::{ChatInput, Connection, OpencodeServer, ServerError, StartStatus};
use crate::agent::events::*;
use crate::agent::files::{FileKind, FilePart};
use crate::agent::permission_update::{allow_rules, updated_permissions, AllowRule};
use crate::agent::shell_gate::{Asked, ShellGate};
use crate::agent::transport::*;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

static PHRASES: Phrases = Phrases {
    not_found: "The opencode program was not found",
    exited_idle: "OpenCode stopped while idle; it restarts on the next message",
    connection_lost: "Connection to OpenCode lost, resuming",
    ended_in_turn: "OpenCode stopped during the turn",
    keeps_exiting: "OpenCode keeps stopping; send a message to try again",
    no_answer: "OpenCode did not answer",
};

/// What the permission modes mean to OpenCode (phase 3's builder implements it from Writer's
/// own rules; tests bring a fixed one).
pub trait Policy: Send + Sync {
    /// The session's rules in `mode`, always set on the session before a prompt (empty outside of
    /// Plan: an empty list is what clears the rules of the mode before).
    fn session_rules(&self, mode: AgentPermissionMode) -> Vec<Value>;
    /// The rules a sub-agent's session gets as soon as it exists (it inherits its parent's, which
    /// can allow more than its role may).
    fn child_rules(&self, mode: AgentPermissionMode) -> Option<Vec<Value>>;
    /// The agent that carries `mode`.
    fn agent(&self, mode: AgentPermissionMode) -> Option<String>;
    /// The agents that are Writer's: the server may run these and no other (the transport checks
    /// the server's list once the session exists). Empty: nothing is checked.
    fn known_agents(&self) -> Vec<String> {
        Vec::new()
    }
    /// Why the chat may not start on `model`, `None` when it may (a model the user switched off).
    /// A chat that names none runs on the server's own default: Writer resolves a blank model
    /// before the start (one resolver, the web's), never here.
    /// Why a model of this provider may not run (the user switched the provider off), for the
    /// models of the roles and tiers as well as the chat's own.
    fn refuse_provider(&self, _model: &ModelRef) -> Option<String> {
        None
    }

    fn refuse_model(&self, _model: &ModelRef) -> Option<String> {
        None
    }
    /// Writer answers this request `once` itself, no card (the mode accepts it: everything in
    /// `auto`; edits under accept-edits; the chat's own memory folder; a shell command that only
    /// reads). Never as an OpenCode session rule: a session-level allow beats a role's own deny
    /// (spec 10.9).
    fn auto_allow(&self, ask: &Ask<'_>) -> bool;
    /// The tool the card of `ask` is about, when the request must be put to the user every time it
    /// is not answered by the mode: no saved rule or "for this chat" answers it and none is offered.
    fn asks_every_time<'a>(&self, _ask: &Ask<'a>) -> Option<&'a str> {
        None
    }
    /// What `ask` is to the shell gate: the command the agent typed (the call's own input, or the
    /// inner call's arguments under a codemode script), when it is a shell request outside Plan
    /// (the server denies the shell there).
    fn shell_call(&self, _ask: &Ask<'_>) -> ShellCall {
        ShellCall::NotShell
    }
    /// `input`, the input of a shell call, with `command` as the command it runs: what the card of
    /// a rewritten command shows.
    fn with_command(&self, _input: Option<&Value>, _command: &str) -> Option<Value> {
        None
    }
    /// Is `action` the shell tool's permission action?
    fn is_shell(&self, _action: &str) -> bool {
        false
    }
    /// Do the resources of a request for `action` name files or folders?
    fn opens_files(&self, _action: &str) -> bool {
        false
    }
    /// The text of Writer's OpenCode config file for this launch (spec section 8), `Ok(None)`
    /// when the policy does not own the file (the transport then leaves it as it is). Written
    /// before the server starts and again at every start: a change is a location reload. An
    /// error (a policy that cannot say what Writer's agents are) fails the start, at once.
    fn config(&self, _launch: &LaunchConfig) -> Result<Option<String>, String> {
        Ok(None)
    }
}

/// What a request is to the shell gate (`Policy::shell_call`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShellCall {
    /// Not a shell request (or one in Plan).
    NotShell,
    /// A shell request whose command the agent typed is known.
    Typed(String),
    /// A shell request whose command the app has not seen: the usual rules decide.
    Unseen,
}

/// Whose request it is: the chat's own session, or a sub-agent session the chat launched (known
/// to the child registry, so never another chat's).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asker<'a> {
    Own,
    /// The agent name the server gave the session at creation (`None` when it named none).
    SubAgent(Option<&'a str>),
}

/// One request of the chat's own session or of one of its sub-agents, as a [`Policy`] decides on it.
pub struct Ask<'a> {
    pub from: Asker<'a>,
    pub mode: AgentPermissionMode,
    /// OpenCode's permission action (`edit`, `shell`, ...).
    pub action: &'a str,
    pub resources: &'a [String],
    /// The vault root (canonical).
    pub root: &'a Path,
    /// The session's working directory: a relative resource is relative to it, as far as known.
    pub cwd: &'a Path,
    /// The chat's memory folder (setting `agent.memory` = `vault`), absolute.
    pub memory: Option<&'a Path>,
    /// The tool call that raised the request, by the name the server gave it (`execute` for an
    /// inner call of a codemode script), `None` when the call is not known.
    pub via: Option<&'a str>,
    /// That call's own input, when the server has shown it: for a shell call, the whole command,
    /// which the request's `resources` may not say all of.
    pub input: Option<&'a Value>,
    /// The arguments the permission itself carries (`metadata.input`): for an inner call of a
    /// codemode script, the inner call's own (`input` is then the script's `code`).
    pub args: Option<&'a Value>,
    /// Nobody is at the app: a chat of the gateway.
    pub unattended: bool,
}

/// What Writer answers to a permission request itself.
enum Reply {
    Once(String),
    Reject { id: String, message: String },
}

impl Reply {
    /// The request, the decision and the message of the answer.
    fn parts(self) -> (String, &'static str, Option<String>) {
        match self {
            Reply::Once(id) => (id, "once", None),
            Reply::Reject { id, message } => (id, "reject", Some(message)),
        }
    }
}

/// What becomes of a permission request.
enum Answer {
    Reply(Reply),
    /// The user's: the card. `about` is [`Policy::asks_every_time`]'s tool.
    Card {
        about: Option<String>,
    },
}

/// What [`TInner::permission_step`] found.
enum Step {
    /// Writer does not answer it: the card.
    Card {
        about: Option<String>,
    },
    Reply(Reply),
    /// A shell request with a known command: the gate decides.
    Gate(Box<GateStep>),
}

struct GateStep {
    id: String,
    /// The tool call that raised it, to show a rewritten command on its card.
    call: Option<String>,
    gate: ShellGate,
    /// The command as the agent typed it.
    typed: String,
    resources: Vec<String>,
    /// The mode, the chat's rules or a read-only command already allow it (the usual rules): kept
    /// for a request the gate leaves to the user.
    covered: bool,
    gateway: bool,
}

/// What the gate found wrong.
#[derive(Clone, Copy)]
enum Problem {
    Agents,
    Mcp,
    Permissions,
}

/// How long the server may take to put Writer's configuration in force (about a second in the
/// spike), in all: the agent list is looked at, a quarter of a second apart, until then. A test
/// that needs the deadline to fall gives its chat a shorter one ([`Waits`]); the others keep this
/// one, so a slow machine cannot turn a settling reload into a refusal.
const AGENT_DEADLINE: Duration = Duration::from_millis(20_000);
/// A poll interval only sets how soon a change is seen, never whether it is: short in the tests.
const AGENT_POLL: Duration = Duration::from_millis(if cfg!(test) { 10 } else { 250 });
/// How long a posted message may wait for its session's `session.execution.started` (or the inbox
/// `delivered` of its id) before the turn is ended with an error that says what to look at (a
/// server that took the prompt and never ran it, or a start blocked behind the user's own servers).
const START_STALL: Duration = Duration::from_secs(90);
/// The waits of one chat's transport: production values by default, shorter ones only for a test
/// that needs a wait to run out.
#[derive(Clone, Copy)]
pub struct Waits {
    /// The start watchdog's wait ([`START_STALL`]).
    pub stall: Duration,
    /// The configuration gate's wait ([`AGENT_DEADLINE`]).
    pub gate: Duration,
}

impl Default for Waits {
    fn default() -> Self {
        Self {
            stall: START_STALL,
            gate: AGENT_DEADLINE,
        }
    }
}

/// What a chat is told when the server took the message and never started it.
const NOT_STARTED: &str = "OpenCode took the message but did not start it. Check that a provider is connected, then send again.";

/// The server's agent list once it holds `agent` (any list when `None`): a server that has just
/// started answers with its built-in agents for a moment before Writer's file is in force, so
/// the list is polled. `Ok(None)` at `until`; an error of the request itself is the error. The
/// one wait, for a chat's start and for a title call.
pub(super) async fn agents_when_loaded(
    client: &Client,
    agent: Option<&str>,
    until: tokio::time::Instant,
) -> Result<Option<Vec<serde_json::Value>>, ApiError> {
    while tokio::time::Instant::now() < until {
        let Ok(list) = tokio::time::timeout_at(until, client.get(&api::AGENTS, &[])).await else {
            break;
        };
        let agents = list?["data"].as_array().cloned().unwrap_or_default();
        if agent.is_none_or(|s| agents.iter().any(|a| a["id"] == s)) {
            return Ok(Some(agents));
        }
        tokio::time::sleep(AGENT_POLL).await;
    }
    Ok(None)
}
/// The name of Writer's own instruction entry of a session.
pub const INSTRUCTION_KEY: &str = "writer";
/// What a skipped question tells the model.
const SKIPPED: &str = "The user skipped this question.";
/// What a declined request tells the model when the user wrote nothing.
const DECLINED: &str = "The user declined this request.";

/// How [`TInner::ready`] reconciles the session's model.
#[derive(Clone, Copy)]
enum ModelSync<'a> {
    /// A session just created with the model in its create body: nothing to set.
    Created,
    /// A resumed session: the model `GET /api/session/{id}` reported it runs, reconciled with
    /// Writer's configured model before anything prompts or is announced.
    Resumed(Option<&'a ModelRef>),
}

enum Cmd {
    /// A resumed chat: check the session still exists and read back what the stream missed.
    Open {
        gen: u64,
    },
    Send(SendCmd),
    Interrupt {
        gen: u64,
    },
    Permission {
        id: String,
        decision: &'static str,
        message: Option<String>,
        /// Rules the user asked to keep for this session only.
        session_rules: Vec<AllowRule>,
        /// "Accept edits from now on": the chat's mode changes.
        accept_edits: bool,
    },
    Question {
        id: String,
        answers: Option<Vec<QuestionAnswer>>,
    },
    Model {
        gen: u64,
    },
    Mode {
        gen: u64,
    },
    Discard {
        receipt: String,
    },
    Reload {
        gen: u64,
    },
    Close {
        gen: u64,
        how: Close,
    },
    /// The transport is dropped: what was queued before has run, the worker ends.
    Stop,
}

struct SendCmd {
    gen: u64,
    /// The `Session`'s id of the message (OpenCode's own is `id`).
    receipt: String,
    text: String,
    files: Vec<Value>,
    delivery: Option<&'static str>,
    steer: bool,
    start: bool,
}

#[derive(Default)]
struct TState {
    gen: u64,
    /// The generation that already got its `Ended`.
    ended: Option<u64>,
    session: Option<String>,
    /// The id to open on the next resume start.
    resume: Option<String>,
    map: Option<MapState>,
    key: u64,
    mode: Option<AgentPermissionMode>,
    /// The model Writer asks for (`None`: the server's own default).
    model: Option<ModelRef>,
    /// The model the session is known to run: what `SessionStarted` reports, never a request the
    /// server did not take.
    server_model: Option<ModelRef>,
    /// The session's model is not known to be Writer's choice on this session (a resume before
    /// it was read or set, or a refused live change): no prompt goes before it is.
    model_pending: bool,
    /// A resume whose `ready` failed owes the held ids, the seed or the resync and the pending
    /// requests: `Some(fresh)` where `fresh` is the transport's first look at the session (seed,
    /// not resync). The next send that gets past the gates runs it before its prompt.
    recovery_pending: Option<bool>,
    system_prompt: Option<String>,
    memory: Option<PathBuf>,
    /// What the user allowed for this chat only (`{action, resource}`): Writer answers a matching
    /// request of the chat's own session itself.
    kept: Vec<AllowRule>,
    /// Ids are global on the server: a message id another session holds is a 409. The receipt a
    /// message was re-sent under then (a fresh one), by the receipt it was first given.
    alias: HashMap<String, String>,
    /// The way back: a fresh receipt's original, for what the server says of the message.
    unalias: HashMap<String, String>,
    /// The generation a `SessionStarted` was sent for.
    announced: Option<u64>,
    /// The session's rules of the current mode are not known to be set (the last attempt failed,
    /// or the mode changed while the server was away): no prompt goes before they are.
    rules_pending: bool,
    /// The gate found what runs is not what Writer switched on: the server of this start is
    /// stopped once the card that says so was sent (stopping first would end the chat unexplained).
    stop_after_refusal: bool,
    /// Message ids the server already holds (inbox and message list), read when a chat is
    /// resumed: a re-send of one of them is not posted again (spec A8).
    held: Option<HashSet<String>>,
    /// Inbox ids the server delivered (a cancel of one of them is a no-op).
    delivered: HashSet<String>,
    /// The start watchdog armed for the message posted last: disarmed by the session's
    /// `execution.started` or the inbox `delivered`, an interrupt, the turn's end or the chat's.
    watch: Option<u64>,
    watch_seq: u64,
    /// The generation whose `start` is waiting on the server (set around `ensure_started`).
    starting: Option<u64>,
    /// The chat's shell gate (`LaunchConfig::shell_gate`): the one decision every shell request is
    /// answered from. `None` only where a test brings no gate.
    gate: Option<ShellGate>,
}

/// A caller of `unqueue` waiting for the server's word on one inbox item.
struct Waiter {
    receipt: String,
    tx: Sender<bool>,
}

struct TInner {
    server: Arc<OpencodeServer>,
    inbound: Sender<Inbound>,
    root: PathBuf,
    cwd: PathBuf,
    policy: Arc<dyn Policy>,
    cmd: UnboundedSender<Cmd>,
    st: Mutex<TState>,
    waiters: Mutex<HashMap<String, Waiter>>,
    waits: Waits,
    /// A test fires the start watchdog itself (no clock) and counts its wakes that found it
    /// disarmed.
    #[cfg(test)]
    fire_watch: Arc<tokio::sync::Notify>,
    #[cfg(test)]
    stale_wakes: std::sync::atomic::AtomicUsize,
}

pub struct OpencodeTransport {
    inner: Arc<TInner>,
}

impl OpencodeTransport {
    pub fn new(init: TransportInit, server: Arc<OpencodeServer>, policy: Arc<dyn Policy>) -> Self {
        Self::with_waits(init, server, policy, Waits::default())
    }

    /// `new` with the waits given.
    pub fn with_waits(
        init: TransportInit,
        server: Arc<OpencodeServer>,
        policy: Arc<dyn Policy>,
        waits: Waits,
    ) -> Self {
        let (cmd, cmd_rx) = unbounded_channel();
        let (ev, ev_rx) = unbounded_channel();
        let sink: super::server::Sink = {
            let ev = ev;
            Arc::new(move |input| {
                let _ = ev.send(input);
            })
        };
        let key = server.register(sink);
        let inner = Arc::new(TInner {
            server: Arc::clone(&server),
            inbound: init.inbound,
            root: init.root,
            cwd: init.cwd,
            policy,
            cmd,
            st: Mutex::new(TState {
                key,
                ..TState::default()
            }),
            waiters: Mutex::default(),
            waits,
            #[cfg(test)]
            fire_watch: Arc::default(),
            #[cfg(test)]
            stale_wakes: std::sync::atomic::AtomicUsize::new(0),
        });
        let io = Arc::clone(server.io());
        // both tasks own the chat until their channel closes: the commands queued before a drop
        // still run (the worker ends on `Stop`, the events task when its sink is released)
        io.spawn(worker(Arc::clone(&inner), cmd_rx));
        io.spawn(events(Arc::clone(&inner), ev_rx));
        Self { inner }
    }

    fn queue(&self, cmd: Cmd) {
        let _ = self.inner.cmd.send(cmd);
    }

    /// Wakes the start watchdog now, as if its wait had run out.
    #[cfg(test)]
    pub(super) fn fire_watchdog(&self) {
        self.inner.fire_watch.notify_one();
    }

    /// How many times the watchdog woke and found itself disarmed.
    #[cfg(test)]
    pub(super) fn stale_wakes(&self) -> usize {
        self.inner
            .stale_wakes
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Whether the start watchdog is armed.
    #[cfg(test)]
    pub(super) fn watching(&self) -> bool {
        self.inner.st.lock().watch.is_some()
    }

    fn gen(&self) -> u64 {
        self.inner.st.lock().gen
    }
}

impl Drop for OpencodeTransport {
    fn drop(&mut self) {
        let key = {
            let mut st = self.inner.st.lock();
            st.watch = None;
            st.key
        };
        self.inner.server.release(key);
        let _ = self.inner.cmd.send(Cmd::Stop);
    }
}

fn file_value(f: &FilePart) -> Value {
    let kind = match f.kind {
        FileKind::Image => "image",
        FileKind::Document => "document",
    };
    json!({
        "uri": format!("data:{};base64,{}", f.media_type, f.data),
        "source": {"type": "inline"},
        "name": kind,
    })
}

/// The model a start asks for, `None` when the chat names none.
fn requested_model(req: &StartRequest<'_>) -> Option<ModelRef> {
    req.launch
        .settings
        .model
        .as_deref()
        .and_then(ModelRef::parse)
}

impl Transport for OpencodeTransport {
    fn phrases(&self) -> &'static Phrases {
        &PHRASES
    }

    /// The server's key opens the plugin's route; the shell never has it (the wrapper unsets it), so
    /// there is no shell route for OpenCode.
    fn serve_plugin_call(
        &self,
        session: &str,
        call: &str,
        tool: &str,
        digest: &str,
    ) -> Option<String> {
        self.inner
            .server
            .serve_plugin_call(session, call, tool, digest)
    }

    fn plugin_call_ready<'a>(
        &'a self,
        session: &'a str,
        call: &'a str,
        presented: Option<(&'a str, &'a str)>,
    ) -> crate::ipc::BoxFuture<'a, ()> {
        Box::pin(
            self.inner
                .server
                .plugin_call_ready(session, call, presented),
        )
    }

    /// UNMEASURED (the probe of the real server has not been run): the plugin's `writer tool` may
    /// sit under an extra plugin-host level, so a few are allowed (the levels of a server's
    /// confinement are added by the route, not here). For OpenCode the process tree is
    /// only a coarse filter: the one server runs every chat and its shell can run Writer's binary
    /// too, so what really decides is the call bound to a running tool part, its tool and its
    /// input (`plugin_calls`, ADR note D6).
    fn agent_levels(&self) -> usize {
        3
    }

    fn shared_backend_pid(&self) -> Option<u32> {
        self.inner.server.pid()
    }

    /// One `opencode serve` per window and vault runs every chat: no process of its own.
    fn holds_own_process(&self) -> bool {
        false
    }

    fn tool_route(&self, key: &str) -> Option<crate::ipc::ToolRoute> {
        self.inner
            .server
            .owns_tool_key(key)
            .then_some(crate::ipc::ToolRoute::Agent)
    }

    fn start(&self, req: &StartRequest<'_>) -> Result<(), SpawnError> {
        let failed = |e: ServerError| match e {
            ServerError::NotFound => SpawnError::NotFound,
            ServerError::Closed => SpawnError::Gone,
            ServerError::Unsupported { .. } => SpawnError::Failed {
                kind: AgentErrorKind::SpawnFailed,
                message: e.to_string(),
                retryable: false,
            },
            ServerError::Failed(m) => SpawnError::Failed {
                kind: AgentErrorKind::SpawnFailed,
                message: m,
                retryable: true,
            },
        };
        // the config file first: a server that starts reads it, one that is up reads it again
        // when it changed (a role, the MCP server, a new instruction file)
        let config =
            self.inner
                .policy
                .config(req.launch)
                .map_err(|message| SpawnError::Failed {
                    kind: AgentErrorKind::SpawnFailed,
                    message,
                    retryable: false,
                })?;
        // this chat's skills join the other live chats' in the file (one server, one config)
        let key = self.inner.st.lock().key;
        self.inner.server.set_chat_skills(
            key,
            super::server::ChatSkills {
                user: super::config::launch_paths(req.launch.user_skills.as_slice()),
                bundle: super::config::launch_paths(&req.launch.skills),
            },
        );
        if let Some(text) = config {
            self.inner.server.apply_config(&text).map_err(failed)?;
        }
        if let Some(why) = requested_model(req).and_then(|m| self.inner.policy.refuse_model(&m)) {
            return Err(SpawnError::Invalid(why));
        }
        // the models of the roles (their tiers) run on the same providers
        if let Some(why) = req
            .launch
            .agents
            .as_deref()
            .and_then(|a| serde_json::from_str::<Value>(a).ok())
            .and_then(|roles| {
                roles.as_object()?.values().find_map(|d| {
                    let m = ModelRef::parse(d["model"].as_str()?)?;
                    self.inner.policy.refuse_provider(&m)
                })
            })
        {
            return Err(SpawnError::Invalid(why));
        }
        self.inner.st.lock().starting = Some(req.gen);
        let started = self.inner.server.ensure_started();
        self.inner.st.lock().starting = None;
        let _conn: Connection = started.map_err(failed)?;
        {
            let mut st = self.inner.st.lock();
            st.gen = req.gen;
            st.ended = None;
            let s = &req.launch.settings;
            st.mode = Some(s.permission_mode);
            st.system_prompt = req.launch.system_prompt.clone();
            st.memory = req.launch.memory_dir.clone();
            st.gate = req.launch.shell_gate.clone();
            st.model = model_from_config(s.model.as_deref(), s.effort);
            st.server_model = None;
            st.model_pending = false;
            st.recovery_pending = None;
            st.resume = (req.resume && st.session.is_none()).then(|| req.session_id.to_string());
        }
        self.inner.push(req.gen, Message::Started { pid: None });
        if req.resume {
            self.queue(Cmd::Open { gen: req.gen });
        }
        Ok(())
    }

    fn send(&self, msg: &Outbound<'_>) -> Receipt {
        let (receipt, delivery, steer, start) = match msg.delivery {
            Delivery::Start { receipt } => (receipt.to_string(), None, false, true),
            Delivery::Steer { receipt } => (receipt.to_string(), Some("steer"), true, false),
            // "joins the running turn at the next boundary" (`Delivery::Queued`): OpenCode's
            // `steer` lands after the running tool, as Claude takes a queued line; its `queue`
            // would wait for the whole turn to end. Only steer-now also cuts the step.
            Delivery::Queued { receipt } => (receipt.to_string(), Some("steer"), false, false),
        };
        let id = self.inner.wire_id(&receipt);
        self.queue(Cmd::Send(SendCmd {
            gen: self.gen(),
            receipt: receipt.clone(),
            text: msg.text.to_string(),
            files: msg.files.iter().map(file_value).collect(),
            delivery,
            steer,
            start,
        }));
        Receipt {
            message_id: receipt,
            backend_id: id,
        }
    }

    fn unqueue(&self, receipt: &str, wait: Duration) -> Result<bool, Unanswered> {
        let (Some(session), Some(conn)) = (
            self.inner.st.lock().session.clone(),
            self.inner.server.connection(),
        ) else {
            // no session or no server: nothing waits anywhere
            return Ok(false);
        };
        let inbox = self.inner.wire_id(receipt);
        if self.inner.st.lock().delivered.contains(&inbox) {
            return Ok(false);
        }
        // the DELETE answers 204 whether or not it cancelled: the outcome is the first of
        // `inbox.cancelled` (gone) and `inbox.delivered` (taken), read by the events task, which
        // also says `Unqueued` in stream order, even for an answer that comes after this call
        // gave up
        let (tx, rx) = channel();
        self.inner.waiters.lock().insert(
            inbox.clone(),
            Waiter {
                receipt: receipt.to_string(),
                tx,
            },
        );
        // the event may have come between the check above and the waiter: nobody would answer it
        if self.inner.st.lock().delivered.contains(&inbox) {
            self.inner.waiters.lock().remove(&inbox);
            return Ok(false);
        }
        let started = Instant::now();
        let client = conn.client.clone();
        let id = inbox.clone();
        let sent = conn.client.io().call(
            async move {
                client
                    .request(
                        &api::INBOX_CANCEL,
                        &[("sessionID", &session), ("inboxID", &id)],
                        &[],
                        None,
                        SHORT,
                    )
                    .await
            },
            wait,
        );
        match sent {
            Some(Ok(_)) => {}
            // the server refused the call: nothing is waiting for it
            Some(Err(ApiError::Status { .. })) => {
                self.inner.waiters.lock().remove(&inbox);
                return Ok(false);
            }
            Some(Err(_)) | None => return Err(Unanswered),
        }
        rx.recv_timeout(wait.saturating_sub(started.elapsed()))
            .map_err(|_| Unanswered)
    }

    fn discard(&self, receipt: &str) {
        self.queue(Cmd::Discard {
            receipt: receipt.to_string(),
        });
    }

    fn interrupt(&self) {
        self.queue(Cmd::Interrupt { gen: self.gen() });
    }

    fn answer_permission(&self, request_id: &str, reply: PermissionReply<'_>) {
        let (decision, message, session_rules, accept_edits) = match reply {
            PermissionReply::Allow {
                persist,
                rules,
                suggestions,
                ..
            } => match persist {
                // a shell command never becomes OpenCode's saved rule: Writer's own rule, kept by the
                // `Session`, is the only "Always allow" of the shell (ADR 2026-12-02, point 3)
                Some(PermissionPersist::Project) if self.inner.is_shell_request(request_id) => {
                    ("once", None, Vec::new(), false)
                }
                // no rule was offered (`Policy::asks_every_time`): OpenCode would save its own
                Some(PermissionPersist::Project) if !self.inner.offers_rule(request_id) => {
                    ("once", None, Vec::new(), false)
                }
                // for ever, for this project: OpenCode's saved rule
                Some(PermissionPersist::Project) => ("always", None, Vec::new(), false),
                // for this chat only: Writer's own rules (spec 10.9), the ticked ones of the
                // request's suggestions
                Some(PermissionPersist::Session) => {
                    ("once", None, kept_rules(suggestions, rules), false)
                }
                Some(PermissionPersist::AcceptEdits) => ("once", None, Vec::new(), true),
                None => ("once", None, Vec::new(), false),
            },
            PermissionReply::Deny { message } => (
                "reject",
                Some(
                    if message.trim().is_empty() {
                        DECLINED
                    } else {
                        message
                    }
                    .to_string(),
                ),
                Vec::new(),
                false,
            ),
        };
        self.queue(Cmd::Permission {
            id: request_id.to_string(),
            decision,
            message,
            session_rules,
            accept_edits,
        });
    }

    fn answer_question(&self, request_id: &str, answers: Option<&[QuestionAnswer]>) -> bool {
        let known = self
            .inner
            .st
            .lock()
            .map
            .as_ref()
            .is_some_and(|m| m.form_session(request_id).is_some());
        if known {
            self.queue(Cmd::Question {
                id: request_id.to_string(),
                answers: answers.map(<[QuestionAnswer]>::to_vec),
            });
        }
        known
    }

    fn set_model(&self, change: &ModelChange) -> LiveChange {
        {
            let mut st = self.inner.st.lock();
            if change.model_changed || change.model.is_none() {
                // a blank model ("Agent default") is resolved by the web before a live switch
                // (spec A22); the transport never picks one itself
                st.model = model_from_config(change.model.as_deref(), change.effort);
            } else if change.effort_changed {
                if let Some(m) = st.model.as_mut() {
                    m.variant = effort_arg(change.effort);
                }
            }
        }
        self.queue(Cmd::Model { gen: self.gen() });
        LiveChange::Applied
    }

    fn set_permission_mode(&self, mode: AgentPermissionMode) {
        {
            let mut st = self.inner.st.lock();
            st.mode = Some(mode);
            // set on the session before the next prompt, whoever gets there first
            st.rules_pending = true;
        }
        self.queue(Cmd::Mode { gen: self.gen() });
    }

    fn reload(&self) {
        self.queue(Cmd::Reload { gen: self.gen() });
    }

    fn close(&self, how: Close) {
        self.queue(Cmd::Close {
            gen: self.gen(),
            how,
        });
    }
}

/// The rules Writer keeps for a chat: what the card's "this chat" choice selects among the
/// request's own suggestions, read through the one conversion every backend shares
/// (`permission_update`), never from anything the card sends but the ticked rules.
pub(super) fn kept_rules(suggestions: &[Value], ticked: Option<&[String]>) -> Vec<AllowRule> {
    allow_rules(&updated_permissions(
        suggestions,
        Some(PermissionPersist::Session),
        ticked,
    ))
}

impl TInner {
    /// Is the pending request `request_id` the shell's?
    fn is_shell_request(&self, request_id: &str) -> bool {
        self.st
            .lock()
            .map
            .as_ref()
            .and_then(|m| m.permission_action(request_id))
            .is_some_and(|a| self.policy.is_shell(a))
    }

    /// Did the card of the pending request `request_id` offer a rule to keep?
    fn offers_rule(&self, request_id: &str) -> bool {
        self.st
            .lock()
            .map
            .as_ref()
            .is_some_and(|m| m.permission_offers_rule(request_id))
    }

    fn push(&self, gen: u64, message: Message) {
        let _ = self.inbound.send(Inbound { gen, message });
    }

    /// OpenCode's id of the message the `Session` knows by `receipt`.
    fn wire_id(&self, receipt: &str) -> String {
        let st = self.st.lock();
        message_id_for(st.alias.get(receipt).map_or(receipt, String::as_str))
    }

    /// The `Session`'s receipt for one the server named (the original of a re-sent message).
    fn original(&self, receipt: Option<String>) -> Option<String> {
        let r = receipt?;
        Some(self.st.lock().unalias.get(&r).cloned().unwrap_or(r))
    }

    fn push_mapped(&self, gen: u64, mut m: Mapped) {
        if m.events
            .iter()
            .any(|e| matches!(e, AgentEvent::TurnFinished { .. }))
        {
            self.st.lock().watch = None;
        }
        m.taken = self.original(m.taken.take());
        m.accepted = self.original(m.accepted.take());
        if m.events.is_empty() && m.tasks.is_empty() && m.taken.is_none() && m.accepted.is_none() {
            return;
        }
        self.push(gen, Message::Mapped(m));
    }

    fn events(&self, gen: u64, events: Vec<AgentEvent>) {
        self.push_mapped(
            gen,
            Mapped {
                events,
                ..Mapped::default()
            },
        );
    }

    /// The last message of a generation, once.
    fn end(&self, gen: u64, ended: Ended) {
        {
            let mut st = self.st.lock();
            if st.ended == Some(gen) || st.gen != gen {
                return;
            }
            st.ended = Some(gen);
        }
        self.push(gen, Message::Ended(ended));
    }

    fn gone(&self, gen: u64) {
        self.end(
            gen,
            Ended {
                code: None,
                signal: None,
                session_unknown: false,
            },
        );
    }

    /// A failed call on the live path.
    fn failed(&self, gen: u64, e: ApiError, finishes_turn: bool) {
        if e.is_down() || self.server.connection().is_none() {
            return self.gone(gen);
        }
        let kind = match &e {
            ApiError::Status { status: 401, .. } => AgentErrorKind::Auth,
            ApiError::Status { status: 429, .. } => AgentErrorKind::RateLimit,
            _ => AgentErrorKind::Api,
        };
        log::warn!(target: "opencode", "opencode: a call failed ({e}), the turn ends");
        self.fail_with(gen, kind, e.to_string(), finishes_turn);
    }

    /// An error card, ending the turn when it was a start; the server is stopped afterwards when
    /// the gate asked for it.
    fn fail_with(&self, gen: u64, kind: AgentErrorKind, message: String, finishes_turn: bool) {
        let mut events = vec![AgentEvent::Error {
            kind,
            message: message.clone(),
            retryable: false,
        }];
        if finishes_turn {
            events.push(AgentEvent::TurnFinished {
                reason: TurnFinishReason::Error,
                duration_ms: 0,
                api_duration_ms: None,
                num_turns: None,
                is_error: true,
                result: None,
                session_id: self.st.lock().session.clone(),
                errors: vec![message],
                turn_id: None,
            });
        }
        self.events(gen, events);
        if std::mem::take(&mut self.st.lock().stop_after_refusal) {
            let server = Arc::clone(&self.server);
            self.server.io().spawn(async move {
                // the process takes a while to end: never on the runtime's own thread
                let _ = tokio::task::spawn_blocking(move || server.stop_process()).await;
            });
        }
    }

    fn client(&self) -> Option<Client> {
        self.server.connection().map(|c| c.client)
    }

    /// The generation is the live one: a command of an older start, or of one that ended, is
    /// dropped (the `Session` has moved on, and a send of a failed start must not make a session).
    fn current(&self, gen: u64) -> bool {
        let st = self.st.lock();
        st.gen == gen && st.ended != Some(gen)
    }

    async fn run(self: &Arc<Self>, cmd: Cmd) {
        let gated = match &cmd {
            Cmd::Open { gen }
            | Cmd::Interrupt { gen }
            | Cmd::Model { gen }
            | Cmd::Mode { gen }
            | Cmd::Reload { gen } => Some(*gen),
            Cmd::Send(s) => Some(s.gen),
            _ => None,
        };
        if gated.is_some_and(|g| !self.current(g)) {
            return;
        }
        match cmd {
            Cmd::Open { gen } => self.open(gen).await,
            Cmd::Send(s) => self.send(s).await,
            Cmd::Interrupt { gen } => {
                self.st.lock().watch = None;
                if let Some((client, session)) = self.live() {
                    if let Err(e) = interrupt(&client, &session, false).await {
                        self.failed(gen, e, false);
                    }
                }
            }
            Cmd::Permission {
                id,
                decision,
                message,
                session_rules,
                accept_edits,
            } => {
                self.permission(id, decision, message, session_rules, accept_edits)
                    .await
            }
            Cmd::Stop => {}
            Cmd::Question { id, answers } => self.question(id, answers).await,
            Cmd::Model { gen } => self.model(gen).await,
            Cmd::Mode { gen } => self.mode(gen).await,
            Cmd::Discard { receipt } => {
                if let Some((client, session)) = self.live() {
                    let id = self.wire_id(&receipt);
                    let _ = client
                        .request(
                            &api::INBOX_CANCEL,
                            &[("sessionID", &session), ("inboxID", &id)],
                            &[],
                            None,
                            SHORT,
                        )
                        .await;
                }
            }
            Cmd::Reload { gen } => {
                // read again at the server's idle moment (another chat may be mid-turn)
                if let Err(e) = self.server.reload_when_idle().await {
                    if e.is_down() {
                        return self.gone(gen);
                    }
                }
                // the chat starts again and opens its session: the server re-read its config
                self.end(
                    gen,
                    Ended {
                        code: Some(0),
                        signal: None,
                        session_unknown: false,
                    },
                );
            }
            Cmd::Close { gen, how } => {
                if how != Close::Graceful {
                    if let Some((client, session)) = self.live() {
                        let _ = interrupt(&client, &session, false).await;
                    }
                }
                self.end(
                    gen,
                    Ended {
                        code: Some(0),
                        signal: None,
                        session_unknown: false,
                    },
                );
            }
        }
    }

    fn live(&self) -> Option<(Client, String)> {
        let session = self.st.lock().session.clone()?;
        Some((self.client()?, session))
    }

    /// Makes the session run `wanted`, the model Writer resolved for the chat (spec A22: the
    /// web resolves a blank model to Writer's first enabled one before a start or live switch;
    /// Rust never picks a model). `actual` is the model the server reported on the session when
    /// it was just read; `None` when it is not known (a retry), so the model is set without
    /// guessing. A model the server refuses is an error that says it could not be applied: the
    /// session never goes on silently on another.
    async fn sync_model(
        &self,
        client: &Client,
        session: &str,
        wanted: &ModelRef,
        actual: Option<&ModelRef>,
    ) -> Result<(), ApiError> {
        if actual.is_none_or(|a| !same_model(a, wanted)) {
            client
                .send(
                    &api::MODEL_SET,
                    &[("sessionID", session)],
                    &SetModelBody {
                        model: wanted.clone(),
                    },
                    SHORT,
                )
                .await
                .map_err(|e| match e {
                    ApiError::Status { .. } => ApiError::Refused(format!(
                        "The model {} could not be applied to this chat",
                        wanted.slug()
                    )),
                    other => other,
                })?;
        }
        let mut st = self.st.lock();
        st.server_model = Some(wanted.clone());
        // a model selected while the request was in flight is not on the session yet: the next
        // send (or the queued live switch) sets it before any prompt
        st.model_pending = st.model.as_ref() != Some(wanted);
        Ok(())
    }

    /// Sets the session's rules and agent of the current mode (no prompt may go before this
    /// worked: Plan must hold from the first prompt, also for a session resumed after a mode
    /// change made while the server was away).
    async fn apply_mode(&self, client: &Client, session: &str) -> Result<(), ApiError> {
        let mode = self.st.lock().mode.unwrap_or(AgentPermissionMode::Manual);
        self.st.lock().rules_pending = true;
        // the agent list is Writer's own before any session is given an agent of it
        self.ensure_in_force(client).await?;
        client
            .request(
                &api::SESSION_PATCH,
                &[("sessionID", session)],
                &[],
                serde_json::to_value(PatchSessionBody {
                    permissions: self.policy.session_rules(mode),
                })
                .ok(),
                SHORT,
            )
            .await?;
        if let Some(agent) = self.policy.agent(mode) {
            client
                .send(
                    &api::AGENT_SET,
                    &[("sessionID", session)],
                    &SetAgentBody { agent },
                    SHORT,
                )
                .await?;
        }
        self.st.lock().rules_pending = false;
        Ok(())
    }

    /// The session exists: own it, start its mapper, set its rules, reconcile its model on a
    /// resume, tell the pane. An error means the rules are not set, the agents are not Writer's
    /// or the model could not be applied: the caller refuses the turn (`rules_pending` or
    /// `model_pending` stays, so a later send tries again before it prompts, and announces the
    /// session then; the agent check is made again too, it is a gate every prompt passes).
    async fn ready(
        &self,
        gen: u64,
        client: &Client,
        session: &str,
        sync: ModelSync<'_>,
    ) -> Result<(), ApiError> {
        let key = {
            let mut st = self.st.lock();
            st.session = Some(session.to_string());
            if st.map.is_none() {
                // the codemode tool's inner calls are rows of their own: the mapper needs the
                // table's name for it, or it reads every `metadata.toolCalls` as a plain result
                let codemode =
                    super::adapter::table().name_of(crate::agent::tool_table::Role::Codemode);
                st.map = Some(MapState::new(session).with_codemode(codemode));
            }
            st.key
        };
        self.server.own(key, session);
        let resumed_actual = match sync {
            ModelSync::Resumed(actual) => Some(actual),
            ModelSync::Created => None,
        };
        let wanted = {
            let mut st = self.st.lock();
            let wanted = st.model.clone();
            if let Some(actual) = resumed_actual {
                if wanted.is_some() {
                    st.model_pending = true;
                } else {
                    // nothing configured (e.g. a blank model never resolved by the web): the
                    // transport does not pick one (spec A22); report the session's own model
                    st.server_model = actual.cloned();
                    st.model_pending = false;
                }
            }
            wanted
        };
        self.apply_mode(client, session).await?;
        if let (Some(actual), Some(wanted)) = (resumed_actual, wanted) {
            self.sync_model(client, session, &wanted, actual).await?;
        }
        self.announce(gen, client, session).await;
        Ok(())
    }

    /// The server runs Writer's configuration and nothing else: the one "config in force" gate,
    /// once per start of the server (a refusal leaves it shut for the next send). The user's own
    /// OpenCode config is loaded, so the file Writer wrote is not proof; the server is asked:
    ///
    /// - (a) its agents are Writer's own, OpenCode's hidden system agents aside; the others are
    ///   disabled by name (the file is rewritten and read again, once);
    /// - (b) `GET /api/mcp` lists only Writer's server and the ones switched on; any other that is
    ///   not `disabled` is put under the lever by name (once), and one that still runs stops the
    ///   server and refuses the start;
    /// - (c) the resolved permissions of Writer's agents are Writer's lists, followed by nothing
    ///   but denies (`in_force.rs`).
    ///
    /// Any other enabled agent or server would run with rules Writer did not write, so the start
    /// is refused. One deadline covers the whole wait, each request included: the location boots
    /// a moment after the server is up and a reload takes a moment to settle.
    async fn ensure_in_force(&self, client: &Client) -> Result<(), ApiError> {
        let Some(conn) = self.server.connection() else {
            return Err(ApiError::Refused("OpenCode is not running".into()));
        };
        if self.server.in_force(conn.epoch) {
            return Ok(());
        }
        let began = Instant::now();
        let wait = self.waits.gate;
        log::info!(target: "opencode", "opencode: checking that the server runs Writer's configuration (waits up to {} ms)", wait.as_millis());
        let checked = self.check_in_force(client).await;
        log::info!(
            target: "opencode",
            "opencode: the configuration check {} after {} ms",
            if checked.is_ok() { "passed" } else { "failed" },
            began.elapsed().as_millis()
        );
        checked?;
        self.server.mark_in_force(conn.epoch);
        Ok(())
    }

    /// The file written again with what was learned, and read again. `true`: it changed (the
    /// answers of the server are about to), so the next look polls instead of refusing.
    async fn rewrite_and_reload(&self) -> Result<bool, ApiError> {
        match self.server.rewrite() {
            Ok(true) => {
                if let Err(e) = self.server.reload_now().await {
                    // the process still runs the old file: stopped once the card is out (`failed`)
                    self.st.lock().stop_after_refusal = true;
                    return Err(e);
                }
                Ok(true)
            }
            Ok(false) => Ok(false),
            Err(e) => Err(ApiError::Refused(e.to_string())),
        }
    }

    async fn check_in_force(&self, client: &Client) -> Result<(), ApiError> {
        let ours = self.policy.known_agents();
        let mode = self.st.lock().mode.unwrap_or(AgentPermissionMode::Manual);
        let sentinel = self.policy.agent(mode);
        let until = tokio::time::Instant::now() + self.waits.gate;
        // what is wrong now, for the refusal when the deadline comes, and whether a reload is
        // settling (then the answer may still change)
        let mut problem: Option<Problem> = None;
        let (mut learned_agents, mut learned_mcp, mut settling) = (false, false, false);
        // a rewrite was made: the process may still run the old file, so a refusal stops it
        let mut rewrote = false;
        while tokio::time::Instant::now() < until {
            // the gate's own deadline is a refusal with the reason, never `ApiError::Timeout`: that
            // reads as "the server is down" and ends the chat with no card
            let Some(agents) = agents_when_loaded(client, sentinel.as_deref(), until).await? else {
                break;
            };
            // (a) needs Writer's agent names; (b) and (c) never wait on them
            let foreign = if ours.is_empty() {
                Vec::new()
            } else {
                config::foreign_agents(&agents, &ours)
            };
            if !foreign.is_empty() {
                problem = Some(Problem::Agents);
                if !learned_agents {
                    learned_agents = true;
                    self.server.learn_agents(foreign);
                    settling = self.rewrite_and_reload().await?;
                    rewrote |= settling;
                }
                if !settling {
                    break;
                }
                tokio::time::sleep(AGENT_POLL).await;
                continue;
            }
            let Ok(mcp) = tokio::time::timeout_at(until, client.get(&api::MCP, &[])).await else {
                break;
            };
            let mcp = mcp?;
            let expect = self.server.expectation();
            let running = in_force::mcp_violations(&mcp, &expect.mcp_allowed);
            if !running.is_empty() {
                problem = Some(Problem::Mcp);
                if !learned_mcp {
                    learned_mcp = true;
                    self.server.learn_mcp(running);
                    settling = self.rewrite_and_reload().await?;
                    rewrote |= settling;
                }
                if !settling {
                    break;
                }
                tokio::time::sleep(AGENT_POLL).await;
                continue;
            }
            if in_force::permissions_in_force(&agents, &expect).is_some() {
                problem = Some(Problem::Permissions);
                if !settling {
                    break;
                }
                tokio::time::sleep(AGENT_POLL).await;
                continue;
            }
            return Ok(());
        }
        if rewrote {
            // what runs may not be what the file says: no process of this start is kept, once the
            // card is out (`failed`), so the next start reads the file
            self.st.lock().stop_after_refusal = true;
        }
        Err(ApiError::Refused(match problem {
            Some(Problem::Agents) => "OpenCode has agents Writer did not configure; Writer will not run a chat with them".into(),
            Some(Problem::Mcp) => {
                // what runs is not what the user switched on: no server of this start is kept
                self.st.lock().stop_after_refusal = true;
                "OpenCode started MCP servers that are not switched on; Writer will not run a chat with them".into()
            }
            Some(Problem::Permissions) => "OpenCode's permissions for Writer's agents are not the ones Writer wrote; Writer will not run a chat with them".into(),
            None => "OpenCode did not load Writer's configuration".into(),
        }))
    }

    /// Puts Writer's instructions on the session. `false`: the server is gone (the chat is told);
    /// any other failure is an error card and the chat goes on without them.
    async fn put_instructions(
        &self,
        gen: u64,
        client: &Client,
        session: &str,
        prompt: String,
    ) -> bool {
        let body = InstructionBody { value: prompt };
        let put = client
            .send(
                &api::INSTRUCTION_PUT,
                &[("sessionID", session), ("key", INSTRUCTION_KEY)],
                &body,
                SHORT,
            )
            .await;
        if let Err(e) = put {
            // the agent would run without Writer's instructions: say so
            if e.is_down() {
                self.gone(gen);
                return false;
            }
            self.events(
                gen,
                vec![AgentEvent::Error {
                    kind: AgentErrorKind::Api,
                    message: "Writer's instructions could not be set for this chat".into(),
                    retryable: false,
                }],
            );
        }
        true
    }

    /// Writer's instructions on the session, then `SessionStarted`: once per generation, as soon
    /// as the rules are in place (the first `ready`, or the send that retried them).
    async fn announce(&self, gen: u64, client: &Client, session: &str) {
        let prompt = {
            let mut st = self.st.lock();
            if st.announced == Some(gen) {
                return;
            }
            st.announced = Some(gen);
            st.system_prompt.clone()
        };
        let began = Instant::now();
        log::info!(target: "opencode", "opencode: announcing the session (instructions, models, skills, commands, MCP servers)");
        if let Some(prompt) = prompt {
            if !self.put_instructions(gen, client, session, prompt).await {
                return;
            }
        }
        let limits = self.limits(client).await;
        let names = |v: Result<Value, ApiError>| -> Vec<String> {
            v.ok()
                .and_then(|v| v.get("data").cloned())
                .and_then(|d| d.as_array().cloned())
                .map(|a| {
                    a.iter()
                        .filter_map(|i| i["name"].as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default()
        };
        let skills = names(client.get(&api::SKILLS, &[]).await);
        let commands = names(client.get(&api::COMMANDS, &[]).await);
        let mcp = client
            .get(&api::MCP, &[])
            .await
            .map(api::mcp_statuses)
            .unwrap_or_default();
        let (model, mode, version) = {
            let mut st = self.st.lock();
            if let Some(m) = st.map.as_mut() {
                m.set_limits(limits);
            }
            (
                st.server_model
                    .as_ref()
                    .or(st.model.as_ref())
                    .map(ModelRef::slug),
                st.mode,
                self.server.connection().map(|c| c.version),
            )
        };
        log::info!(target: "opencode", "opencode: the session is announced after {} ms", began.elapsed().as_millis());
        self.events(
            gen,
            vec![AgentEvent::SessionStarted {
                session_id: session.to_string(),
                model,
                cwd: self.cwd.to_string_lossy().into_owned(),
                permission_mode: mode.and_then(|m| {
                    serde_json::to_value(m)
                        .ok()
                        .and_then(|v| v.as_str().map(String::from))
                }),
                tools: Vec::new(),
                slash_commands: commands,
                skills,
                mcp_servers: mcp,
                cli_version: version,
            }],
        );
    }

    /// The context window of every model (`model.updated` changes them).
    async fn limits(&self, client: &Client) -> HashMap<String, u64> {
        match client.get(&api::MODELS, &[]).await {
            Ok(v) => context_limits(&v),
            Err(_) => HashMap::new(),
        }
    }

    async fn open(&self, gen: u64) {
        let Some(client) = self.client() else {
            return self.gone(gen);
        };
        let Some(id) = ({
            let st = self.st.lock();
            st.session.clone().or_else(|| st.resume.clone())
        }) else {
            return;
        };
        match client.get(&api::SESSION_GET, &[("sessionID", &id)]).await {
            Ok(v) => {
                let actual = serde_json::from_value::<Data<SessionInfo>>(v)
                    .ok()
                    .and_then(|d| d.data.model);
                let fresh = self.st.lock().map.is_none();
                if let Err(e) = self
                    .ready(gen, &client, &id, ModelSync::Resumed(actual.as_ref()))
                    .await
                {
                    // the session is ours but its rules or model are not set: nothing is prompted
                    // and what the resume still owes (held ids, seed or resync, pending requests)
                    // runs on the send that gets past the gates
                    self.st.lock().recovery_pending = Some(fresh);
                    return self.failed(gen, e, false);
                }
                self.read_held(&client, &id).await;
                if fresh {
                    // a new process of this app: the history is the chat note's, not re-sent
                    self.seed(gen, &client, &id).await;
                } else {
                    // what the stream could not say while the server was away
                    self.resync(gen).await;
                }
            }
            Err(e) if e.is_not_found() => {
                self.st.lock().resume = None;
                self.end(
                    gen,
                    Ended {
                        code: None,
                        signal: None,
                        session_unknown: true,
                    },
                );
            }
            Err(e) => self.failed(gen, e, false),
        }
    }

    /// The message ids the server holds (waiting in the inbox, or in the transcript): the
    /// `Session`'s re-send of one of them after a restart is not posted again.
    async fn read_held(&self, client: &Client, session: &str) {
        let mut held = HashSet::new();
        for route in [&api::INBOX, &api::MESSAGES] {
            if let Ok(v) = client.get(route, &[("sessionID", session)]).await {
                for item in v["data"].as_array().into_iter().flatten() {
                    if let Some(id) = item["id"].as_str() {
                        held.insert(id.to_string());
                    }
                }
            }
        }
        self.st.lock().held = Some(held);
    }

    /// A chat resumed in a fresh transport: mark the history, show the running turn.
    async fn seed(&self, gen: u64, client: &Client, session: &str) {
        match client.get(&api::MESSAGES, &[("sessionID", session)]).await {
            Ok(v) => {
                let m = self.st.lock().map.as_mut().map(|m| m.seed(&v));
                if let Some(m) = m {
                    self.push_mapped(gen, m);
                }
            }
            Err(e) => return self.failed(gen, e, false),
        }
        self.pending(client, session).await;
    }

    /// Creates the session of a chat that has none.
    async fn create(&self, gen: u64, client: &Client) -> Result<String, ApiError> {
        let (model, mode) = {
            let st = self.st.lock();
            (
                st.model.clone(),
                st.mode.unwrap_or(AgentPermissionMode::Manual),
            )
        };
        let body = CreateSessionBody {
            location: Location {
                directory: self.cwd.to_string_lossy().into_owned(),
            },
            model,
            agent: self.policy.agent(mode),
            permissions: Some(self.policy.session_rules(mode)).filter(|r| !r.is_empty()),
            parentID: None,
        };
        log::info!(target: "opencode", "opencode: creating the session");
        let began = Instant::now();
        let v = client.send(&api::SESSION_CREATE, &[], &body, SHORT).await?;
        let created: Data<SessionInfo> = serde_json::from_value(v)
            .map_err(|_| ApiError::Transport("unreadable reply".into()))?;
        let id = created.data.id;
        self.ready(gen, client, &id, ModelSync::Created).await?;
        log::info!(target: "opencode", "opencode: the session is ready after {} ms", began.elapsed().as_millis());
        Ok(id)
    }

    /// A send the server did not take. A start ends its turn; a queued or steered line is
    /// forgotten by the `Session` (it is told so, and its chip with it), or it would wait for an
    /// echo that never comes.
    fn refuse(&self, s: &SendCmd, e: ApiError) {
        let gen = s.gen;
        let down = e.is_down() || self.server.connection().is_none();
        self.failed(gen, e, s.start);
        if !s.start && !down {
            self.events(
                gen,
                vec![AgentEvent::SteerUndelivered {
                    message_id: s.receipt.clone(),
                }],
            );
            self.push(
                gen,
                Message::Unqueued {
                    receipt: s.receipt.clone(),
                },
            );
        }
    }

    async fn send(self: &Arc<Self>, s: SendCmd) {
        let gen = s.gen;
        let Some(client) = self.client() else {
            return self.gone(gen);
        };
        let known = self.st.lock().session.clone();
        let session = match known {
            Some(id) => id,
            None => match self.create(gen, &client).await {
                Ok(id) => id,
                Err(e) => return self.refuse(&s, e),
            },
        };
        // Plan (or any mode) is on the session before the first prompt, or the turn is refused;
        // a model a resume could not apply is tried again before any prompt too
        let (rules_pending, model_pending) = {
            let st = self.st.lock();
            (st.rules_pending, st.model_pending)
        };
        if rules_pending || model_pending {
            if rules_pending {
                if let Err(e) = self.apply_mode(&client, &session).await {
                    return self.refuse(&s, e);
                }
            }
            if model_pending {
                let Some(wanted) = self.st.lock().model.clone() else {
                    return self.refuse(
                        &s,
                        ApiError::Refused(
                            "No model is selected for this chat; choose one to continue".into(),
                        ),
                    );
                };
                if let Err(e) = self.sync_model(&client, &session, &wanted, None).await {
                    return self.refuse(&s, e);
                }
            }
            self.announce(gen, &client, &session).await;
        }
        // a resume whose ready failed finishes here, before its prompt: what the server holds,
        // the history (or the stream's resync) and the requests still waiting
        let recovery = self.st.lock().recovery_pending.take();
        if let Some(fresh) = recovery {
            self.read_held(&client, &session).await;
            if fresh {
                self.seed(gen, &client, &session).await;
            } else {
                self.resync(gen).await;
            }
        }
        // the id as of now: an earlier send of this receipt may have been given a fresh one
        let wire = self.wire_id(&s.receipt);
        // the server holds it already (a re-send after a restart): one delivery
        if self
            .st
            .lock()
            .held
            .as_mut()
            .is_some_and(|h| h.remove(&wire))
        {
            return;
        }
        let mut body = PromptBody {
            id: Some(wire),
            text: s.text.clone(),
            files: s.files.clone(),
            delivery: s.delivery.map(String::from),
        };
        // armed before the post: the server can say it started before the reply is read
        if s.start {
            self.arm_watch(gen, session.clone());
        }
        let mut sent = client
            .send(&api::PROMPT, &[("sessionID", &session)], &body, LONG)
            .await;
        // ids are global on the server: one that another session holds (the chat's earlier session
        // was lost and this is a new one) is this message under a fresh id, tracked back to the
        // receipt the `Session` knows it by
        if matches!(&sent, Err(e) if e.is_conflict()) {
            let fresh = uuid::Uuid::new_v4().to_string();
            {
                let mut st = self.st.lock();
                let original = st
                    .unalias
                    .get(&s.receipt)
                    .cloned()
                    .unwrap_or(s.receipt.clone());
                st.alias.insert(s.receipt.clone(), fresh.clone());
                st.unalias.insert(fresh.clone(), original);
            }
            body.id = Some(message_id_for(&fresh));
            sent = client
                .send(&api::PROMPT, &[("sessionID", &session)], &body, LONG)
                .await;
        }
        if let Err(e) = sent {
            self.st.lock().watch = None;
            return self.refuse(&s, e);
        }
        if s.start {
            log::info!(target: "opencode", "opencode: the server took the message, waiting for its turn to start");
        }
        if s.steer {
            // the steering input waits for the running step to be cut
            if let Err(e) = interrupt(&client, &session, true).await {
                self.failed(gen, e, false);
            }
        }
    }

    /// Arms the start watchdog for the message about to be posted: when the session has not said
    /// `execution.started` (or the inbox `delivered`) after the chat's stall wait, the turn ends
    /// with an error that says what to look at, and the session is cut off so a late start does
    /// not run on its own. Disarmed by those events, an interrupt, the turn's end and the chat's.
    /// The task holds the chat weakly: a chat that is gone gets no card.
    fn arm_watch(self: &Arc<Self>, gen: u64, session: String) {
        let token = {
            let mut st = self.st.lock();
            st.watch_seq += 1;
            st.watch = Some(st.watch_seq);
            st.watch_seq
        };
        let (weak, stall) = (Arc::downgrade(self), self.waits.stall);
        #[cfg(test)]
        let fire = Arc::clone(&self.fire_watch);
        self.server.io().spawn(async move {
            #[cfg(test)]
            tokio::select! {
                () = tokio::time::sleep(stall) => {}
                () = fire.notified() => {}
            }
            #[cfg(not(test))]
            tokio::time::sleep(stall).await;
            let Some(me) = weak.upgrade() else { return };
            {
                let mut st = me.st.lock();
                if st.watch != Some(token) {
                    #[cfg(test)]
                    me.stale_wakes
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    return;
                }
                st.watch = None;
            }
            if !me.current(gen) {
                return;
            }
            log::warn!(
                target: "opencode",
                "opencode: no execution started {} ms after the message was posted, the turn is ended",
                stall.as_millis()
            );
            me.fail_with(gen, AgentErrorKind::Api, NOT_STARTED.into(), true);
            if let Some(client) = me.client() {
                let _ = interrupt(&client, &session, false).await;
            }
        });
    }

    async fn permission(
        &self,
        id: String,
        decision: &'static str,
        message: Option<String>,
        session_rules: Vec<AllowRule>,
        accept_edits: bool,
    ) {
        let (session, gen) = {
            let st = self.st.lock();
            (
                st.map
                    .as_ref()
                    .and_then(|m| m.permission_session(&id))
                    .map(String::from)
                    .or_else(|| st.session.clone()),
                st.gen,
            )
        };
        let (Some(client), Some(session)) = (self.client(), session) else {
            return;
        };
        if !session_rules.is_empty() {
            self.st.lock().kept.extend(session_rules);
        }
        if accept_edits {
            self.st.lock().mode = Some(AgentPermissionMode::AcceptEdits);
            self.mode(gen).await;
        }
        let body = PermissionReplyBody {
            decision: decision.to_string(),
            message,
        };
        match client
            .send(
                &api::PERMISSION_REPLY,
                &[("sessionID", &session), ("requestID", &id)],
                &body,
                SHORT,
            )
            .await
        {
            Ok(_) => {}
            // a reject with a message settled its siblings too: they are gone already
            Err(e) if e.is_not_found() => {}
            Err(e) => self.failed(gen, e, false),
        }
    }

    async fn question(&self, id: String, answers: Option<Vec<QuestionAnswer>>) {
        let (target, gen) = {
            let st = self.st.lock();
            (
                st.map.as_ref().and_then(|m| match &answers {
                    Some(a) => m.answer_body(&id, a),
                    None => m.form_session(&id).map(|s| (s.to_string(), Value::Null)),
                }),
                st.gen,
            )
        };
        let (Some(client), Some((session, body))) = (self.client(), target) else {
            return;
        };
        let args = [("sessionID", session.as_str()), ("formID", id.as_str())];
        let done = match answers {
            Some(_) => {
                client
                    .send(
                        &api::FORM_REPLY,
                        &args,
                        &FormReplyBody { answer: body },
                        SHORT,
                    )
                    .await
            }
            None => {
                // the asker is told, and the turn goes on
                client
                    .request(
                        &api::FORM_CANCEL,
                        &args,
                        &[("message", SKIPPED)],
                        None,
                        SHORT,
                    )
                    .await
            }
        };
        match done {
            Ok(_) => {}
            Err(e) if e.is_not_found() => {}
            Err(e) => self.failed(gen, e, false),
        }
    }

    async fn model(&self, gen: u64) {
        let Some((client, session)) = self.live() else {
            // no session yet: the create uses it
            return;
        };
        let Some(wanted) = self.st.lock().model.clone() else {
            // a blank model is resolved by the web before a live switch (spec A22): the
            // transport never picks one, and never keeps the old model silently
            self.st.lock().model_pending = true;
            self.push(gen, Message::Refused);
            return;
        };
        if let Err(e) = self.sync_model(&client, &session, &wanted, None).await {
            if e.is_down() {
                return self.gone(gen);
            }
            // never go on prompting on the old model: the next send retries before it prompts
            self.st.lock().model_pending = true;
            self.push(gen, Message::Refused);
            return;
        }
        // clearing the last pending gate must not lose this generation's one announcement
        self.announce(gen, &client, &session).await;
    }

    async fn mode(&self, gen: u64) {
        // no session or no server: the change stays pending, and `ready` of the next start
        // (resumed or new) sets it before any prompt
        let Some((client, session)) = self.live() else {
            return;
        };
        if let Err(e) = self.apply_mode(&client, &session).await {
            if e.is_down() {
                return self.gone(gen);
            }
            return self.push(gen, Message::Refused);
        }
        // every sub-agent already running follows the mode too
        let children: Vec<String> = self
            .st
            .lock()
            .map
            .as_ref()
            .map(|m| m.children().map(String::from).collect())
            .unwrap_or_default();
        for child in children {
            self.child_rules(gen, &client, &child).await;
        }
    }

    /// The strict rules of a sub-agent's session. When they cannot be set the child must not run
    /// on what it inherited: it is interrupted, and the chat says why.
    async fn child_rules(&self, gen: u64, client: &Client, child: &str) {
        let mode = self.st.lock().mode.unwrap_or(AgentPermissionMode::Manual);
        let Some(rules) = self.policy.child_rules(mode) else {
            return;
        };
        let patch = client
            .request(
                &api::SESSION_PATCH,
                &[("sessionID", child)],
                &[],
                serde_json::to_value(PatchSessionBody { permissions: rules }).ok(),
                SHORT,
            )
            .await;
        if let Err(e) = patch {
            if e.is_down() {
                return;
            }
            let _ = interrupt(client, child, false).await;
            self.events(
                gen,
                vec![AgentEvent::Error {
                    kind: AgentErrorKind::Api,
                    message: "A sub-agent was stopped: its permissions could not be set".into(),
                    retryable: false,
                }],
            );
        }
    }

    /// Reads back what the stream missed: the message lists of the chat and of every sub-agent,
    /// and the requests still waiting.
    async fn resync(&self, gen: u64) {
        let Some((client, session)) = self.live() else {
            return self.gone(gen);
        };
        match client.get(&api::MESSAGES, &[("sessionID", &session)]).await {
            Ok(v) => {
                let m = self.st.lock().map.as_mut().map(|m| m.resync(&v));
                if let Some(m) = m {
                    self.push_mapped(gen, m);
                }
            }
            Err(e) => return self.failed(gen, e, false),
        }
        // the launch blocks of that list linked the children: their own lists come next
        let children: Vec<String> = self
            .st
            .lock()
            .map
            .as_ref()
            .map(|m| m.children().map(String::from).collect())
            .unwrap_or_default();
        let key = self.st.lock().key;
        for child in &children {
            // a child created while the stream was down never said `session.created`: its later
            // events belong to this chat, and it gets the rules of the mode
            self.server.own(key, child);
            self.child_rules(gen, &client, child).await;
            if let Ok(v) = client.get(&api::MESSAGES, &[("sessionID", child)]).await {
                let m = self
                    .st
                    .lock()
                    .map
                    .as_mut()
                    .map(|m| m.resync_child(child, &v));
                if let Some(m) = m {
                    self.push_mapped(gen, m);
                }
            }
        }
        self.released().await;
        self.pending(&client, &session).await;
        for child in &children {
            self.pending(&client, child).await;
        }
    }

    /// What a sub-agent's session said before its launch was known, from its first permission
    /// request on (`MapState::take_released`): read as if it came now, so the mode answers a
    /// request that was held like any other.
    async fn released(&self) {
        let held = self
            .st
            .lock()
            .map
            .as_mut()
            .map(MapState::take_released)
            .unwrap_or_default();
        for ev in held {
            // `event` ends here again for a sub-agent of the sub-agent: boxed, the recursion is finite
            Box::pin(self.event(ev)).await;
        }
    }

    /// The permission requests and questions still open in `session`, read as the events that would
    /// have shown them (a request the mode answers is answered, not shown). The lists do not say where
    /// the session stands, which such an event does and the policy reads paths from: it is asked.
    async fn pending(&self, client: &Client, session: &str) {
        let mut open = Vec::new();
        for (route, kind, wrap) in [
            (&api::PERMISSIONS, "permission.asked", false),
            (&api::FORMS, "form.created", true),
        ] {
            let Ok(v) = client.get(route, &[("sessionID", session)]).await else {
                continue;
            };
            for item in v["data"].as_array().into_iter().flatten() {
                let id = item["id"].as_str().unwrap_or_default();
                let known = {
                    let st = self.st.lock();
                    st.map.as_ref().is_some_and(|m| {
                        m.permission_session(id).is_some() || m.form_session(id).is_some()
                    })
                };
                if known {
                    continue;
                }
                let data = if wrap {
                    json!({"form": item})
                } else {
                    item.clone()
                };
                open.push((kind, data));
            }
        }
        if open.is_empty() {
            return;
        }
        let location = client
            .get(&api::SESSION_GET, &[("sessionID", session)])
            .await
            .ok()
            .and_then(|v| {
                v["data"]["location"]["directory"]
                    .as_str()
                    .map(String::from)
            })
            .map(|directory| Location { directory });
        for (kind, data) in open {
            self.event(WireEvent {
                id: String::new(),
                created: 0.0,
                kind: kind.to_string(),
                data,
                location: location.clone(),
            })
            .await;
        }
    }

    /// The first look at a permission request, under the lock: Writer answers a request of the
    /// chat's own session, or of a linked sub-agent of this chat, itself when the mode, the user's
    /// "for this chat" or a read-only command says so (never another chat's, never a request whose
    /// launch call is not linked yet). A shell request with a known command goes to the gate.
    fn permission_step(&self, ev: &WireEvent) -> Step {
        let d = &ev.data;
        let (Some(id), Some(action)) = (d["id"].as_str(), d["action"].as_str()) else {
            return Step::Card { about: None };
        };
        let resources = resources_of(d);
        let st = self.st.lock();
        let Some(session) = d["sessionID"].as_str() else {
            return Step::Card { about: None };
        };
        // the chat's own session, or one of its sub-agents; any other session is not this chat's
        let from = if Some(session) == st.session.as_deref() {
            Asker::Own
        } else {
            match st.map.as_ref().and_then(|m| m.child_agent(session)) {
                Some(agent) => Asker::SubAgent(agent),
                None => return Step::Card { about: None },
            }
        };
        // "allow for this chat" is the chat's own rule: it never reaches a sub-agent
        let kept = from == Asker::Own
            && st.kept.iter().any(|r| {
                r.action == action
                    && !resources.is_empty()
                    && resources.iter().all(|x| glob(&r.resource, x))
            });
        let mode = st.mode.unwrap_or(AgentPermissionMode::Manual);
        let call = d["source"]["id"].as_str();
        let ask = Ask {
            from,
            mode,
            action,
            resources: &resources,
            root: &self.root,
            cwd: self.asked_in(ev),
            memory: st.memory.as_deref(),
            via: call.and_then(|call| st.map.as_ref()?.call_name(call)),
            input: call.and_then(|call| st.map.as_ref()?.call_input(call)),
            args: d["metadata"].get("input"),
            unattended: st.gate.as_ref().is_some_and(ShellGate::is_gateway),
        };
        let about = self.policy.asks_every_time(&ask).map(String::from);
        let covered = (kept && about.is_none()) || self.policy.auto_allow(&ask);
        let shell_call = self.policy.shell_call(&ask);
        if let Some(gate) = &st.gate {
            // Outside auto a gateway policy asks or refuses every shell call itself: a request whose
            // command the app has not seen still goes through the gate (approvals off: refused with
            // no process or card; on: carded). In auto the gate alone decides, over what will run.
            let auto = mode == AgentPermissionMode::Auto;
            let gateway = ask.unattended && !auto;
            let typed = match shell_call {
                ShellCall::Typed(typed) => Some(typed),
                ShellCall::Unseen if gateway => Some(String::new()),
                ShellCall::Unseen if ask.unattended => Some(resources.join("\n")),
                _ => None,
            };
            if let Some(typed) = typed {
                return Step::Gate(Box::new(GateStep {
                    id: id.to_string(),
                    call: call.map(String::from),
                    gate: gate.clone().in_auto(auto),
                    typed,
                    resources,
                    covered,
                    gateway,
                }));
            }
        }
        if covered {
            Step::Reply(Reply::Once(id.to_string()))
        } else {
            Step::Card { about }
        }
    }

    /// The refusal of a request to open one of the server's own folders (`ShellGate::refuse_files`),
    /// whoever asks and whatever the mode: the config file denies them by name, this is what a link
    /// or a folder above one leads to. Looked at off the lock and off the event task.
    async fn refuse_protected(&self, ev: &WireEvent) -> Option<Reply> {
        let d = &ev.data;
        let id = d["id"].as_str()?.to_string();
        d["action"]
            .as_str()
            .filter(|a| self.policy.opens_files(a))?;
        let gate = self.st.lock().gate.clone()?;
        let resources = resources_of(d);
        let cwd = self.asked_in(ev).to_path_buf();
        let refused = tokio::task::spawn_blocking(move || gate.refuse_files(&cwd, &resources))
            .await
            // a check that died is a refusal, never a pass
            .unwrap_or(Some("Writer could not check this path"));
        refused.map(|message| Reply::Reject {
            id,
            message: message.into(),
        })
    }

    /// The folder a request's relative resources are read from.
    fn asked_in<'a>(&'a self, ev: &'a WireEvent) -> &'a Path {
        ev.location
            .as_ref()
            .map(|l| Path::new(&l.directory))
            .filter(|dir| dir.is_absolute())
            .unwrap_or(&self.cwd)
    }

    /// What Writer answers to a permission request itself, else the card. A shell request
    /// is answered from the gate's one decision (`ShellGate::answer_ask`), asked off the lock and
    /// off the event task (it reads the disk): a deny is a reject with its reason whatever a mode
    /// or rule says, a read-only command or a rewrite whose rest only reads runs, a command a saved
    /// rule covers runs; anything else is the card, which shows the rewritten line when the
    /// plugin rewrote the command.
    async fn permission_reply(&self, ev: &WireEvent) -> Answer {
        if let Some(refusal) = self.refuse_protected(ev).await {
            return Answer::Reply(refusal);
        }
        let answered = match self.permission_step(ev) {
            Step::Card { about } => return Answer::Card { about },
            Step::Reply(r) => Some(r),
            Step::Gate(g) => {
                let GateStep {
                    id,
                    call,
                    gate,
                    typed,
                    resources,
                    covered,
                    gateway,
                } = *g;
                let asked = tokio::task::spawn_blocking(move || {
                    gate.answer_ask_with_gateway(&typed, &resources, gateway)
                })
                .await
                // a gate that died is a refusal, never a pass
                .unwrap_or_else(|_| Asked::Reject("Writer could not check this command".into()));
                match asked {
                    Asked::Reject(message) => Some(Reply::Reject { id, message }),
                    Asked::Once => Some(Reply::Once(id)),
                    Asked::Card { command } => {
                        if let (Some(command), Some(call)) = (command, call) {
                            let mut st = self.st.lock();
                            if let Some(map) = st.map.as_mut() {
                                let shown =
                                    self.policy.with_command(map.call_input(&call), &command);
                                if let Some(shown) = shown {
                                    map.set_call_input(&call, shown);
                                }
                            }
                        }
                        // a gateway policy never lets a mode, the chat's rules or a read-only
                        // command answer its card itself: every shell call asks the user
                        if gateway {
                            None
                        } else {
                            covered.then_some(Reply::Once(id))
                        }
                    }
                }
            }
        };
        answered.map_or(Answer::Card { about: None }, Answer::Reply)
    }

    /// One thing the server said, for this chat.
    async fn event(&self, mut ev: WireEvent) {
        // the session says its turn started: the start watchdog's one signal
        if matches!(
            ev.kind.as_str(),
            "session.execution.started" | "session.inbox.delivered"
        ) {
            let mut st = self.st.lock();
            if st.session.as_deref() == ev.data["sessionID"].as_str() {
                st.watch = None;
            }
        }
        if ev.kind == "model.updated" {
            if let Some(client) = self.client() {
                let limits = self.limits(&client).await;
                if let Some(m) = self.st.lock().map.as_mut() {
                    m.set_limits(limits);
                }
            }
            return;
        }
        // a request the mode, the gate or the user's rules already answered: no card
        if ev.kind == "permission.asked" {
            match self.permission_reply(&ev).await {
                Answer::Reply(reply) => {
                    let (id, decision, message) = reply.parts();
                    if let Some(m) = self.st.lock().map.as_mut() {
                        m.answered(&ev);
                    }
                    let _ = self.cmd.send(Cmd::Permission {
                        id,
                        decision,
                        message,
                        session_rules: Vec::new(),
                        accept_edits: false,
                    });
                    return;
                }
                // the card names what is asked, not the permission OpenCode files it under, and
                // offers no rule
                Answer::Card { about: Some(tool) } => {
                    ev.data["action"] = json!(tool);
                    ev.data["save"] = json!([]);
                }
                Answer::Card { about: None } => {}
            }
        }
        // the answer of an `unqueue`, in stream order
        if let Some(inbox) = ev.data["inboxID"].as_str() {
            match ev.kind.as_str() {
                "session.inbox.cancelled" => {
                    let waiter = self.waiters.lock().remove(inbox);
                    if let Some(w) = waiter {
                        let gen = self.st.lock().gen;
                        self.push(
                            gen,
                            Message::Unqueued {
                                receipt: w.receipt.clone(),
                            },
                        );
                        let _ = w.tx.send(true);
                    }
                }
                "session.inbox.delivered" => {
                    self.st.lock().delivered.insert(inbox.to_string());
                    if let Some(w) = self.waiters.lock().remove(inbox) {
                        let _ = w.tx.send(false);
                    }
                }
                _ => {}
            }
        }
        let (gen, mapped) = {
            let mut st = self.st.lock();
            let gen = st.gen;
            (gen, st.map.as_mut().map(|m| m.map(&ev)))
        };
        if let Some(m) = mapped {
            // a sub-agent first named by its launch block (nobody saw it created) is the chat's
            let key = self.st.lock().key;
            for t in &m.tasks {
                if let TaskSignal::Started { task, .. } = t {
                    self.server.own(key, task);
                }
            }
            self.push_mapped(gen, m);
            self.released().await;
        }
        // a sub-agent's session inherits its parent's rules, which can allow more than its role
        // may: the strict ones are set as soon as it exists
        if ev.kind == "session.created" {
            if let (Some(child), Some(_), Some(client)) = (
                ev.data["sessionID"].as_str(),
                ev.data["parentID"].as_str(),
                self.client(),
            ) {
                self.child_rules(gen, &client, child).await;
            }
        }
    }
}

/// What a permission request names.
fn resources_of(request: &Value) -> Vec<String> {
    let all = request["resources"].as_array().into_iter().flatten();
    all.filter_map(|r| r.as_str().map(String::from)).collect()
}

/// `*` matches any run of characters; everything else is literal (the one matcher, shared).
pub(super) use crate::agent::bash_rules::glob;

async fn interrupt(client: &Client, session: &str, resume: bool) -> Result<Value, ApiError> {
    let query: &[(&str, &str)] = if resume { &[("resume", "true")] } else { &[] };
    client
        .request(
            &api::INTERRUPT,
            &[("sessionID", session)],
            query,
            None,
            SHORT,
        )
        .await
}

/// The effort as the CLI's own argument string.
fn effort_arg(effort: Option<Effort>) -> Option<String> {
    effort.map(|e| e.as_cli_arg().to_string())
}

/// The model a launch or live switch selects: `provider/model[#variant]`, with an explicit
/// effort taking precedence over the slug's variant (spec A22).
pub(super) fn model_from_config(slug: Option<&str>, effort: Option<Effort>) -> Option<ModelRef> {
    slug.and_then(ModelRef::parse).map(|m| ModelRef {
        variant: effort_arg(effort).or(m.variant),
        ..m
    })
}

/// Does the model the server reports already run what Writer wants? The server normalises a
/// model without an effort to its `default` variant, so that counts as no effort.
pub(super) fn same_model(actual: &ModelRef, wanted: &ModelRef) -> bool {
    actual.providerID == wanted.providerID
        && actual.id == wanted.id
        && match wanted.variant.as_deref() {
            Some(v) => actual.variant.as_deref() == Some(v),
            None => actual.variant.as_deref().is_none_or(|v| v == "default"),
        }
}

/// `provider/model` -> context window, out of `GET /api/model`.
fn context_limits(v: &Value) -> HashMap<String, u64> {
    serde_json::from_value::<Data<Vec<ModelInfo>>>(v.clone())
        .map(|d| {
            d.data
                .into_iter()
                .filter(|m| m.limit.context > 0)
                .map(|m| (format!("{}/{}", m.providerID, m.id), m.limit.context))
                .collect()
        })
        .unwrap_or_default()
}

/// Runs the chat's commands in order, to the `Stop` the drop of the transport queues.
async fn worker(inner: Arc<TInner>, mut rx: UnboundedReceiver<Cmd>) {
    while let Some(cmd) = rx.recv().await {
        if matches!(cmd, Cmd::Stop) {
            return;
        }
        inner.run(cmd).await;
    }
}

/// Maps what the server says of this chat's sessions, until the server forgets the chat's sink.
async fn events(inner: Arc<TInner>, mut rx: UnboundedReceiver<ChatInput>) {
    while let Some(input) = rx.recv().await {
        match input {
            ChatInput::Event(ev) => inner.event(ev).await,
            ChatInput::Resync => {
                let gen = inner.st.lock().gen;
                inner.resync(gen).await;
            }
            // the server read its config again: what lives in the session's instruction entries
            // is put back, whatever the reload did to it
            ChatInput::Reloaded => {
                let (gen, session, prompt) = {
                    let st = inner.st.lock();
                    (st.gen, st.session.clone(), st.system_prompt.clone())
                };
                if let (Some(session), Some(prompt), Some(client)) =
                    (session, prompt, inner.client())
                {
                    inner.put_instructions(gen, &client, &session, prompt).await;
                }
            }
            // what a start that is running is doing, for the chat whose start it is
            ChatInput::Start(status) => {
                let Some(gen) = inner.st.lock().starting else {
                    continue;
                };
                let (text, lasting) = match status {
                    StartStatus::LoadingConfig => ("Loading your OpenCode config…", false),
                    StartStatus::ConfigSkipped => (
                        "Started without your OpenCode config (it took too long)",
                        true,
                    ),
                };
                inner.events(
                    gen,
                    vec![AgentEvent::Notice {
                        text: text.into(),
                        lasting,
                    }],
                );
            }
            ChatInput::Down(exit) => {
                let gen = inner.st.lock().gen;
                inner.end(
                    gen,
                    Ended {
                        code: exit.code,
                        signal: exit.signal,
                        session_unknown: false,
                    },
                );
            }
        }
    }
}
