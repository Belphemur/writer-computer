//! The `claude` CLI as a [`Transport`]: spawn (never a bypass flag, `build_args` is the only argv
//! builder), the stdin writer thread, the stdout line reader feeding `ClaudeStreamMapper`, the
//! control requests and their answers, and the kill. Everything that is the CLI's stream-json
//! protocol is here; the state machine that decides what to do with it is `Session` (`runner.rs`).
//! Spec: `SPECs/native-agent-spec.md` sections 2, 6, 8, 11, 13 and
//! `SPECs/opencode-backend-spec.md` section 5.
//!
//! Threading. `ProcManager` (shared with the plugin host, a separate instance) owns the process,
//! its process group and its pipes and calls our `Emit` closure from its reader/waiter threads.
//! The closure maps each line and pushes the result into the chat's inbound channel, so the
//! `Session` reads one ordered stream. Lines for the CLI go through one channel to one writer
//! thread so JSON lines never interleave and a slow pipe never blocks the reader.
//!
//! Writer's tools are served in-process on this channel (ADR 2026-12-15): `initialize` names the
//! server (`sdkMcpServers`), and each `mcp_message` for it runs `cli::mcp::handle_in_band` on a
//! thread of its own (never the reader's: a slow tool never delays the next line), with an `Env`
//! built for this chat and the app's direct dispatcher (`ports::AppLinkPort`). Several calls may be
//! in flight; each reply names its request and goes through the one writer, to the process that
//! asked only (a reply for a replaced process is dropped).
//!
//! Never logged: user text, assistant text, tool input/output, note paths, the system prompt,
//! environment values (spec section 8).

use super::binary::{can_run_hook, is_older_than_verified};
use super::claude_adapter::ClaudeAdapter;
use super::claude_stream::{
    build_args, encode_cancel_queued, encode_control_error, encode_hook_answer,
    encode_hook_answer_with, encode_initialize, encode_interrupt, encode_mcp_request,
    encode_mcp_response, encode_permission_allow, encode_permission_deny, encode_queued_message,
    encode_set_model, encode_set_permission_mode, encode_steer_message, encode_tool_hook_answer,
    encode_user_message, parse_cancel_queued_response, ClaudeSpawn, ClaudeStreamMapper, HookCall,
    McpMessage, McpRequest, SessionRef, EDIT_GATE_CALLBACK, KEPT_GATE_CALLBACK,
    SHELL_GATE_CALLBACK, TOOL_GATE_CALLBACK,
};
use super::env;
use super::events::*;
use super::kept_rules::{KeptRules, Request};
use super::mcp_wiring::ToolsAdapter;
use super::permission_update::updated_permissions;
use super::ports::{AppLinkPort, InAppCall};
use super::tool_keys::ToolKeys;
use super::tool_table::{Kind, Role};
use super::transport::{
    Close, Delivery, Ended, Inbound, LaunchConfig, LiveChange, Mapped, Message, ModelChange,
    Outbound, PermissionReply, Phrases, Receipt, SpawnError, StartRequest, Transport,
    TransportInit, Unanswered,
};
use crate::features::scope::CancelToken;
use crate::plugin_proc::{Emit, Prepared, ProcEvent, ProcManager, Sig};
use base64::Engine as _;
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Weak};
use std::time::Duration;

/// A stdout line over this size is dropped with a content-free protocol error.
const MAX_LINE_BYTES: usize = 32 * 1024 * 1024;
const STDERR_KEEP: usize = 2048;

/// What a managed policy did to an MCP server, from Claude's stderr.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PolicyBlock {
    /// Writer's own server (`cli::mcp::SERVER_NAME`): its tools are missing, the CLI is the route.
    WriterServer,
    /// Another server: Writer's tools are unaffected.
    OtherServer,
}

impl PolicyBlock {
    /// The class that is logged: never the server's name or the policy's text.
    fn class(self) -> &'static str {
        match self {
            PolicyBlock::WriterServer => "writer-server-blocked",
            PolicyBlock::OtherServer => "other-server-blocked",
        }
    }
}

/// Logs each class of the policy warning once per process: asked after each stderr chunk, it
/// looks only when bytes were appended. A policy that blocks other servers before Writer's logs
/// both classes. A respawn starts a new one.
#[derive(Debug, Default)]
struct PolicyWatch {
    logged: Vec<PolicyBlock>,
}

impl PolicyWatch {
    /// The classes seen in `stderr` that were not reported before.
    fn read(&mut self, stderr: &[u8], grew: bool) -> Vec<PolicyBlock> {
        if !grew {
            return Vec::new();
        }
        let mut fresh = server_blocked_by_policy(&String::from_utf8_lossy(stderr));
        fresh.retain(|b| !self.logged.contains(b));
        self.logged.extend(&fresh);
        fresh
    }
}

/// The classes of the "Warning: MCP server blocked by enterprise policy: <name>" lines of
/// `stderr` (the CLI's own text, printed at spawn), each once, by comparing `<name>` with
/// Writer's server name.
pub(super) fn server_blocked_by_policy(stderr: &str) -> Vec<PolicyBlock> {
    const MARK: &str = "mcp server blocked by enterprise policy:";
    let mut out = Vec::new();
    // complete lines only: a name cut by a chunk is read when the rest arrives
    for line in stderr.split_inclusive('\n').filter(|l| l.ends_with('\n')) {
        let lower = line.to_ascii_lowercase();
        let Some(at) = lower.find(MARK) else { continue };
        let block = if line[at + MARK.len()..].trim() == crate::cli::mcp::SERVER_NAME {
            PolicyBlock::WriterServer
        } else {
            PolicyBlock::OtherServer
        };
        if !out.contains(&block) {
            out.push(block);
        }
    }
    out
}

/// What the CLI's failures read like to the user.
static PHRASES: Phrases = Phrases {
    not_found: "The claude program was not found",
    exited_idle: "claude exited while idle; it restarts on the next message",
    connection_lost: "Connection to claude lost, resuming",
    ended_in_turn: "claude exited during the turn",
    keeps_exiting: "claude keeps exiting; send a message to try again",
    no_answer: "the CLI did not answer",
};

/// Writer's server as this process has it in-process: the chat its calls are for, and the app
/// data folder its tools read their settings from.
#[derive(Clone)]
struct InBand {
    chat: String,
    app_data: PathBuf,
}

/// A line for the CLI: to whichever process is current (`0`), or only to the process with that
/// `ProcManager` id (a tool's reply: never to a process that did not ask).
type Outgoing = (u64, String);

/// What the mapper and the control requests keep between lines of one process.
struct State {
    /// The generation of the process this state belongs to.
    gen: u64,
    /// `start` is between "spawn requested" and "spawn returned": an exec failure is then the
    /// start's own error (`sync_failure`), not a message.
    starting: bool,
    sync_failure: Option<SpawnError>,
    /// A start of this generation failed to exec: its process id must not be kept.
    failed_gen: Option<u64>,
    mapper: ClaudeStreamMapper,
    stderr: Vec<u8>,
    /// The last mapped error result named a missing session (the CLI's result-shaped resume
    /// failure), surfaced with the next exit.
    session_missing: bool,
    /// Reads the process's stderr for the policy warning, once per process.
    policy: PolicyWatch,
    /// The keys of the process this state belongs to (ADR 2026-12-02): what the socket checks a
    /// shell call against. Replaced at every start, never logged.
    keys: Option<ToolKeys>,
    /// Writer's server, served in-process to this process (ADR 2026-12-15); `None` when it is not.
    in_band: Option<InBand>,
    /// Numbers the control requests (`req_<kind>_<n>`).
    counter: u64,
    /// `cancel_async_message` requests waiting for their answer, by request id.
    /// (the receipt asked about, the waiter)
    cancel_waits: HashMap<String, (String, Sender<bool>)>,
    /// (request id, the model asked for)
    model_request: Option<(String, Option<String>)>,
    mode_request: Option<String>,
    /// The shell gate this process was started with: set only when the CLI can run the hook.
    gate: Option<super::shell_gate::ShellGate>,
    /// The chat's gate, for the user's saved "Always allow" rules only: kept whether or not the
    /// CLI can run the hook (a rule answers the CLI's ask either way).
    saved: Option<super::shell_gate::ShellGate>,
    /// The chat's permission mode now.
    mode: AgentPermissionMode,
    /// The request id of this process's `initialize` (the hook registration and the in-process
    /// server), until it is answered.
    init_request: Option<String>,
    /// Who made each call, kept from the mapped events by a tracker of its own (the same one the
    /// runner keeps, fed in the same order) so the shell gate's hook, answered on this thread
    /// before the runner has read the call, knows a sub-agent of a read-only role made it.
    authors: super::sub_tracker::SubTracker,
    /// The process (its serial) whose MCP `initialize` Writer's in-process server answered: its
    /// `tools/list` answered next completes the handshake (`note_handshake`).
    server_initialized: Option<u64>,
    /// The tools Writer's server listed to the process (its serial), as the CLI names them: what
    /// the hook on Writer's tools allows, with the read rules (`allows_tool`).
    server_listed: Option<(u64, std::collections::HashSet<String>)>,
    /// Writer's server is the chat's but was not offered to this process: its hook cannot run
    /// (an older CLI, or the registration was refused), and without the hook nothing approves its
    /// tools but an argv rule that would hold for any server of that name. The route is the shell.
    withheld: bool,
    /// The CLI refused the hook registration: the next spawns do not ask for it, and keep the
    /// Python deny patterns as the guard (like an old CLI). Kept across spawns of this chat.
    hook_failed: bool,
    /// Writer's own in-process server did not start for a process of this chat (its `initialize`
    /// went unanswered while the CLI held its start answer): later processes are started with the
    /// hooks and without the server (review #1). Not a refusal of the hooks: the shell gate stays.
    server_failed: bool,
    /// Numbers the processes of this chat: the events of one that was replaced are ignored.
    serial: u64,
    /// What a respawn needs (the last start).
    restart: Option<Restart>,
    /// While the hook registration is unanswered, the user messages that wait for it: Writer owns
    /// stdin, and nothing is sent to a process that may not be gated.
    held: Option<Vec<String>>,
    /// Dropped when the registration is answered, which ends its 5 second wait.
    init_wait: Option<Sender<()>>,
    /// When the registration was sent (the log says how long the CLI took to answer).
    init_sent: Option<std::time::Instant>,
    /// The registration was answered with an error (set under the lock, acted on after it).
    refusal: Option<u64>,
}

/// The last start, to start again without the hook.
#[derive(Clone)]
pub(super) struct Restart {
    launch: LaunchConfig,
    gen: u64,
    session_id: String,
    resume: bool,
}

impl State {
    fn next_id(&mut self, kind: &str) -> String {
        self.counter += 1;
        format!("req_{kind}_{}", self.counter)
    }
}

pub struct StdioTransport {
    me: Weak<StdioTransport>,
    procs: Arc<ProcManager>,
    label: String,
    root: std::path::PathBuf,
    cwd: std::path::PathBuf,
    project_path: Option<String>,
    inbound: Sender<Inbound>,
    /// The feature's own threads (the hook answer's wait).
    spawner: crate::features::scope::Spawner,
    /// `ProcManager` id of the current process, 0 for none; read by the writer thread.
    proc_cell: Arc<AtomicU64>,
    write_tx: Sender<Outgoing>,
    /// How an in-process tool of this chat asks the app.
    app_link: Arc<dyn AppLinkPort>,
    /// The rules Writer keeps, for the hook on every tool (`kept_rule_answers`).
    approvals: Arc<dyn super::ports::ApprovalsPort>,
    state: Mutex<State>,
}

/// The `claude` backend's transport factory (`backend::claude`).
pub fn connect(init: TransportInit) -> Result<Arc<dyn Transport>, String> {
    connect_concrete(init).map(|t| t as Arc<dyn Transport>)
}

pub(super) fn connect_concrete(init: TransportInit) -> Result<Arc<StdioTransport>, String> {
    let (write_tx, rx) = channel();
    let cell = Arc::new(AtomicU64::new(0));
    {
        let (p, l, c) = (
            Arc::clone(&init.procs),
            init.label.clone(),
            Arc::clone(&cell),
        );
        init.spawner
            .spawn("agent-stdin", move |token| {
                writer_thread(rx, p, l, c, token)
            })
            .map_err(|e| e.to_string())?;
    }
    Ok(Arc::new_cyclic(|me| StdioTransport {
        me: me.clone(),
        procs: init.procs,
        label: init.label,
        root: init.root,
        cwd: init.cwd,
        project_path: init.project_path,
        inbound: init.inbound,
        spawner: init.spawner,
        proc_cell: cell,
        write_tx,
        app_link: init.app_link,
        approvals: init.approvals,
        state: Mutex::new(State {
            gen: 0,
            starting: false,
            sync_failure: None,
            failed_gen: None,
            mapper: ClaudeStreamMapper::new(),
            stderr: Vec::new(),
            session_missing: false,
            policy: PolicyWatch::default(),
            keys: None,
            in_band: None,
            counter: 0,
            cancel_waits: HashMap::new(),
            model_request: None,
            mode_request: None,
            gate: None,
            saved: None,
            mode: AgentPermissionMode::Manual,
            init_request: None,
            authors: super::sub_tracker::SubTracker::new(ClaudeAdapter.tool_table()),
            server_initialized: None,
            server_listed: None,
            withheld: false,
            hook_failed: false,
            server_failed: false,
            serial: 0,
            restart: None,
            held: None,
            init_wait: None,
            init_sent: None,
            refusal: None,
        }),
    }))
}

fn writer_thread(
    rx: Receiver<Outgoing>,
    procs: Arc<ProcManager>,
    label: String,
    cell: Arc<AtomicU64>,
    token: CancelToken,
) {
    loop {
        let (target, line) = match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(out) => out,
            Err(RecvTimeoutError::Timeout) if !token.is_cancelled() => continue,
            Err(_) => return,
        };
        let id = cell.load(Ordering::SeqCst);
        if id == 0 {
            log::warn!(target: "agent", "agent: dropped a stdin line (no process)");
            continue;
        }
        if target != 0 && target != id {
            // a tool's answer to a process that was replaced: its request ids mean nothing here
            log::info!(target: "agent", "agent: dropped a tool answer for a replaced process");
            continue;
        }
        let mut data = line.into_bytes();
        data.push(b'\n');
        if let Err(e) = procs.write(&label, id, &data) {
            // the error text names no content
            log::warn!(target: "agent", "agent: stdin write failed: {e}");
        }
    }
}

pub(super) enum LineItem {
    Line(String),
    TooLong,
}

#[derive(Default)]
pub(super) struct LineBuf {
    buf: Vec<u8>,
    discarding: bool,
}

impl LineBuf {
    pub(super) fn push(&mut self, data: &[u8]) -> Vec<LineItem> {
        let mut out = Vec::new();
        for chunk in data.split_inclusive(|b| *b == b'\n') {
            let ends = chunk.ends_with(b"\n");
            if self.discarding {
                if ends {
                    self.discarding = false;
                    out.push(LineItem::TooLong);
                }
                continue;
            }
            self.buf.extend_from_slice(chunk);
            if self.buf.len() > MAX_LINE_BYTES {
                self.buf = Vec::new();
                if ends {
                    out.push(LineItem::TooLong);
                } else {
                    self.discarding = true;
                }
                continue;
            }
            if ends {
                let line = String::from_utf8_lossy(&self.buf).trim().to_string();
                self.buf.clear();
                if !line.is_empty() {
                    out.push(LineItem::Line(line));
                }
            }
        }
        out
    }

    fn rest(&mut self) -> Option<String> {
        let line = String::from_utf8_lossy(&self.buf).trim().to_string();
        self.buf.clear();
        (!line.is_empty()).then_some(line)
    }
}

pub(crate) fn redact_prompt(args: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    let mut redact = false;
    for a in args {
        if redact {
            out.push(format!("<{} bytes>", a.len()));
            redact = false;
        } else {
            // the prompt, the memory folder's path and the vault path of the MCP config stay out of
            // the log (spec section 8)
            redact = a == "--append-system-prompt" || a == "--settings" || a == "--mcp-config";
            out.push(a.clone());
        }
    }
    out
}

/// Why a process's start request went unanswered (`StdioTransport::begin_refusal`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StartLost {
    /// The CLI refused the hooks, or did not take them: the chat goes on without them.
    Hooks,
    /// Writer's own server did not start: the chat goes on with its hooks, without the server.
    Server,
}

impl StdioTransport {
    fn write(&self, line: String) {
        let _ = self.write_tx.send((0, line));
    }

    /// Is the process `target` (its `ProcManager` id), started as `serial`, still this chat's?
    fn is_current(&self, serial: u64, target: u64) -> bool {
        target != 0
            && self.state.lock().serial == serial
            && self.proc_cell.load(Ordering::SeqCst) == target
    }

    /// An `mcp_message` of the CLI (ADR 2026-12-15). A message for Writer's in-process server runs
    /// the one handler (`cli::mcp::handle_in_band`) on a thread of its own, with an `Env` for this
    /// chat and the app's link bound to it and to the call's tool-use id; its reply goes to the
    /// process that asked, if it is still the chat's. Any other server's is refused, as before.
    fn on_mcp_message(&self, message: McpMessage, gen: u64, serial: u64, target: u64) {
        let in_band = {
            let st = self.state.lock();
            if st.serial != serial || self.proc_cell.load(Ordering::SeqCst) != target {
                log::info!(target: "agent", "agent: dropped an MCP message of a replaced process");
                return;
            }
            st.in_band.clone()
        };
        let Some(in_band) = in_band.filter(|_| message.server == crate::cli::mcp::SERVER_NAME)
        else {
            log::info!(target: "agent", "agent: answered an MCP message for a server Writer does not serve with an error");
            self.answer_to(
                serial,
                target,
                encode_control_error(&message.request_id, "unsupported"),
            );
            return;
        };
        // a notification runs nothing: its empty answer goes from here, with no thread
        if crate::cli::mcp::is_notification(&message.message) {
            self.answer_mcp(serial, target, &message.request_id, None);
            return;
        }
        let alive: Arc<dyn Fn() -> bool + Send + Sync> = {
            let weak = self.me.clone();
            Arc::new(move || weak.upgrade().is_some_and(|t| t.is_current(serial, target)))
        };
        let link = self.app_link.link(InAppCall {
            chat: in_band.chat.clone(),
            tool_call: message.tool_use_id(),
            alive,
        });
        let (weak, root, cwd) = (self.me.clone(), self.root.clone(), self.cwd.clone());
        // the tool starts what it runs on the chat's scope
        let scope = self.spawner.clone();
        let request_id = message.request_id.clone();
        let request = message.message.clone();
        let spawned = self.spawner.spawn("agent-tool", move |_| {
            let env = crate::cli::Env::for_chat(in_band.app_data, &in_band.chat, scope, link);
            let vault = root.canonicalize().unwrap_or(root);
            let reply = crate::cli::mcp::handle_in_band(
                &message.message,
                &cwd,
                &env,
                &vault.to_string_lossy(),
            );
            if let Some(t) = weak.upgrade() {
                t.note_handshake(gen, serial, &message.message, reply.as_ref());
                t.send_in_band(
                    serial,
                    target,
                    &message.request_id,
                    &message.message,
                    Ok(reply),
                );
            }
        });
        if spawned.is_err() {
            log::warn!(target: "agent", "agent: no thread for a message of Writer's server");
            self.send_in_band(serial, target, &request_id, &request, Err(()));
        }
    }

    /// What the backend gets for one message of Writer's server (`cli::mcp::in_band_answer`): the
    /// reply, a refusal, or, for Writer's own `initialize` that did not succeed, nothing.
    pub(super) fn send_in_band(
        &self,
        serial: u64,
        target: u64,
        request_id: &str,
        request: &Value,
        reply: Result<Option<Value>, ()>,
    ) {
        use crate::cli::mcp::InBandAnswer;
        match crate::cli::mcp::in_band_answer(request, reply) {
            InBandAnswer::Reply(reply) => self.answer_mcp(serial, target, request_id, reply),
            InBandAnswer::Refuse => self.answer_to(
                serial,
                target,
                encode_control_error(request_id, "unavailable"),
            ),
            InBandAnswer::Silent => {
                log::warn!(target: "agent", "agent: Writer's server could not start for this process; its start was left unanswered");
            }
        }
    }

    /// Writer's half of its server's handshake with the process `serial` (ADR 2026-12-15, "Decided
    /// with the maintainer"): its `initialize` answered, then its `tools/list`. The runner is told
    /// with the names listed, BEFORE the list goes out, so the fact is in its queue ahead of any
    /// `init` the CLI prints once it has the list.
    fn note_handshake(&self, gen: u64, serial: u64, request: &Value, reply: Option<&Value>) {
        use crate::cli::mcp::HandshakeStep;
        let Some(step) = crate::cli::mcp::handshake_step(request, reply) else {
            return;
        };
        let mut st = self.state.lock();
        if st.serial != serial {
            return;
        }
        match step {
            HandshakeStep::Initialized => st.server_initialized = Some(serial),
            // pushed under the lock that a replacement takes to change the serial, so the list
            // of a process replaced meanwhile never follows the new one's start
            HandshakeStep::Listed(tools) if st.server_initialized == Some(serial) => {
                let prefix = ClaudeAdapter.server_prefix(crate::cli::mcp::SERVER_NAME);
                let named: std::collections::HashSet<String> =
                    tools.iter().map(|t| format!("{prefix}{t}")).collect();
                st.server_listed = Some((serial, named.clone()));
                self.push(gen, Message::ServerListed { tools: named });
            }
            HandshakeStep::Listed(_) => {}
        }
    }

    /// A tool's reply, to the process that asked only: checked here and again by the writer
    /// (`Outgoing`), so a process started meanwhile never reads it.
    fn answer_mcp(&self, serial: u64, target: u64, request_id: &str, reply: Option<Value>) {
        self.answer_to(serial, target, encode_mcp_response(request_id, reply));
    }

    /// An answer to a request of the process `target` (started as `serial`): to that process only,
    /// checked here and again by the writer, or dropped (PR #70: a request id of a replaced process
    /// means nothing to the new one, which would otherwise read it). Every answer to a request the
    /// CLI made goes this way: a tool's reply, a refusal, a hook's decision.
    fn answer_to(&self, serial: u64, target: u64, line: String) {
        if !self.is_current(serial, target) {
            log::info!(target: "agent", "agent: an answer came after its process was gone; dropped");
            return;
        }
        let _ = self.write_tx.send((target, line));
    }

    /// `false` once the chat's `Session` is gone.
    fn push(&self, gen: u64, message: Message) -> bool {
        self.inbound.send(Inbound { gen, message }).is_ok()
    }

    fn make_emit(&self, gen: u64, serial: u64) -> Emit {
        let weak = self.me.clone();
        let lines = Mutex::new(LineBuf::default());
        Arc::new(move |ev| {
            let Some(t) = weak.upgrade() else {
                return false;
            };
            // a process that was replaced (the hook was refused) says nothing any more
            if t.state.lock().serial != serial {
                return true;
            }
            match ev {
                ProcEvent::Spawn { pid } => {
                    return t.push(gen, Message::Started { pid: Some(pid) });
                }
                ProcEvent::Stdout { data_base64 } => {
                    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data_base64)
                    else {
                        return true;
                    };
                    let items = lines.lock().push(&bytes);
                    for item in items {
                        t.on_item(gen, serial, item);
                    }
                }
                ProcEvent::Stderr { data_base64 } => {
                    if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data_base64)
                    {
                        t.on_stderr(gen, &bytes);
                    }
                }
                ProcEvent::Exit { code, signal } => {
                    if let Some(rest) = lines.lock().rest() {
                        t.on_item(gen, serial, LineItem::Line(rest));
                    }
                    t.on_exit(gen, code, signal);
                }
                ProcEvent::Error { code, message } => t.on_spawn_error(gen, &code, &message),
            }
            true
        })
    }

    fn on_stderr(&self, gen: u64, bytes: &[u8]) {
        let mut st = self.state.lock();
        let before = st.stderr.len();
        if st.gen == gen && st.stderr.len() < STDERR_KEEP {
            let room = STDERR_KEEP - st.stderr.len();
            st.stderr.extend_from_slice(&bytes[..bytes.len().min(room)]);
        }
        let grew = st.gen == gen && st.stderr.len() > before;
        let st = &mut *st;
        for block in st.policy.read(&st.stderr, grew) {
            // the class only: the server's name and the policy's text stay out of the log
            log::warn!(
                target: "agent",
                "agent: an MCP server is blocked by the organization's policy (class: {})",
                block.class()
            );
        }
    }

    fn on_spawn_error(&self, gen: u64, code: &str, message: &str) {
        let (kind, retryable) = match code {
            "ENOENT" => (AgentErrorKind::BinaryNotFound, false),
            _ => (AgentErrorKind::SpawnFailed, true),
        };
        {
            let mut st = self.state.lock();
            if st.gen != gen {
                return;
            }
            st.failed_gen = Some(gen);
            self.proc_cell.store(0, Ordering::SeqCst);
            if st.starting {
                // `start` is still running: it fails with this
                st.sync_failure = Some(match kind {
                    AgentErrorKind::BinaryNotFound => SpawnError::NotFound,
                    _ => SpawnError::Failed {
                        kind,
                        message: message.to_string(),
                        retryable,
                    },
                });
                return;
            }
        }
        self.push(
            gen,
            Message::StartFailed {
                kind,
                message: message.to_string(),
                retryable,
            },
        );
    }

    fn on_item(&self, gen: u64, serial: u64, item: LineItem) {
        match item {
            LineItem::Line(l) => self.on_line(gen, serial, &l),
            LineItem::TooLong => {
                if self.state.lock().gen == gen {
                    self.push(
                        gen,
                        Message::Mapped(Mapped {
                            events: vec![AgentEvent::Error {
                                kind: AgentErrorKind::Protocol,
                                message: "claude sent a line over the size limit".into(),
                                retryable: false,
                            }],
                            ..Mapped::default()
                        }),
                    );
                }
            }
        }
    }

    /// One stdout line of the process `serial` of generation `gen`. A line of a process that was
    /// replaced meanwhile (a refused hook restarts with the same generation) is ignored, under the
    /// same lock that reads which process is the chat's: a tool it asks for never runs.
    fn on_line(&self, gen: u64, serial: u64, line: &str) {
        let mut events = Vec::new();
        let (out, target) = {
            let mut st = self.state.lock();
            if st.gen != gen || st.serial != serial {
                return;
            }
            // the process the line came from (set before Writer's first line to it, so before any
            // MCP message it can send)
            let target = self.proc_cell.load(Ordering::SeqCst);
            if line.contains("\"control_response\"") {
                self.on_control_response(&mut st, gen, line, &mut events);
            }
            let out = st.mapper.map_line(line);
            if out.events.iter().any(|ev| match ev {
                AgentEvent::Error { message, .. } => {
                    crate::agent::chat_store::is_session_missing(message)
                }
                _ => false,
            }) {
                st.session_missing = true;
            }
            // who made each call: before a hook for it can be asked (the lines come in order)
            for s in &out.tasks {
                st.authors.on_task(s);
            }
            for ev in &out.events {
                st.authors.observe(ev);
            }
            (out, target)
        };
        let refused = self.state.lock().refusal.take();
        if let Some(serial) = refused {
            self.hook_refused(serial);
            return;
        }
        if let Some(call) = out.hook_callback {
            self.answer_hook(gen, serial, target, call);
        }
        if let Some(message) = out.mcp_message {
            self.on_mcp_message(message, gen, serial, target);
        }
        if let Some(id) = out.unsupported_control_request {
            // never leave the CLI waiting
            log::info!(target: "agent", "agent: answered an unsupported control request with an error");
            self.answer_to(serial, target, encode_control_error(&id, "unsupported"));
        }
        // a shell command a saved rule covers is answered here, with no card
        let (kept, covered) = self.split_saved_rule_asks(gen, out.events);
        events.extend(kept);
        self.push(
            gen,
            Message::Mapped(Mapped {
                events,
                tasks: out.tasks,
                taken: out.user_echo,
                accepted: out.command_queued,
            }),
        );
        for (request_id, input) in covered {
            log::info!(target: "agent", "agent: a saved rule allowed a shell command");
            self.answer_permission(
                &request_id,
                PermissionReply::Allow {
                    input: &input,
                    persist: None,
                    rules: None,
                    suggestions: &[],
                },
            );
        }
    }

    /// Takes the shell permission requests that one of the user's saved rules covers out of
    /// `events` (request id and the CLI's own input, for the answer). The gate ran first (the
    /// hook), so a command it denies never gets here and one it rewrote is judged as rewritten.
    fn split_saved_rule_asks(
        &self,
        gen: u64,
        events: Vec<AgentEvent>,
    ) -> (Vec<AgentEvent>, Vec<(String, Value)>) {
        let gate = {
            let st = self.state.lock();
            let saved = (st.gen == gen).then(|| st.saved.clone()).flatten();
            saved.map(|g| g.in_auto(st.mode == AgentPermissionMode::Auto))
        };
        let Some(gate) = gate else {
            return (events, Vec::new());
        };
        let table = ClaudeAdapter.tool_table();
        let mut kept = Vec::new();
        let mut covered = Vec::new();
        for ev in events {
            match &ev {
                // the same step the OpenCode transport takes: the gate's decision first (a deny or
                // a rewrite that has not been applied stays a card, even with no hook), the saved
                // rules only for what then asks
                AgentEvent::PermissionRequest {
                    request_id,
                    tool,
                    input,
                    ..
                } if table.is_shell(tool)
                    && table.primary_arg(tool, input).is_some_and(|c| {
                        gate.answer_ask(c, &[]) == crate::agent::shell_gate::Asked::Once
                    }) =>
                {
                    covered.push((request_id.clone(), input.clone()));
                }
                _ => kept.push(ev),
            }
        }
        (kept, covered)
    }

    /// The `PreToolUse` hook of the shell gate: the decision of `shell_gate::decide`, at once (the
    /// CLI waits). Nothing is logged but the rule (`shell_gate::decide` does that).
    fn answer_hook(&self, gen: u64, serial: u64, target: u64, call: HookCall) {
        if call.callback_id == TOOL_GATE_CALLBACK {
            let read_only = Self::read_only_caller(&self.state.lock(), &call);
            let allow = self.allows_tool(serial, &call.tool_name, read_only);
            self.answer_to(
                serial,
                target,
                encode_tool_hook_answer(&call.request_id, allow),
            );
            return;
        }
        if call.callback_id == KEPT_GATE_CALLBACK {
            let allow = self.kept_rule_answers(&call);
            self.answer_to(
                serial,
                target,
                encode_tool_hook_answer(&call.request_id, allow),
            );
            return;
        }
        let (gate, read_only) = {
            let st = self.state.lock();
            (
                (st.gen == gen)
                    .then(|| st.gate.clone())
                    .flatten()
                    .map(|g| g.in_auto(st.mode == AgentPermissionMode::Auto)),
                Self::read_only_caller(&st, &call),
            )
        };
        let command = call.tool_input.get("command").and_then(Value::as_str);
        let answer = match gate {
            Some(gate) if call.callback_id == EDIT_GATE_CALLBACK => {
                let keys = ClaudeAdapter.tool_table().path_keys(&call.tool_name);
                let paths: Vec<&str> = keys
                    .iter()
                    .filter_map(|key| call.tool_input.get(key.as_str())?.as_str())
                    .collect();
                encode_hook_answer(
                    &call.request_id,
                    &gate.decide_edit(&paths),
                    &call.tool_input,
                )
            }
            Some(gate) if call.callback_id == SHELL_GATE_CALLBACK => {
                // a shell tool can be called with no command (`Monitor` on a WebSocket): there is
                // no line to judge, and the chat's own policy still decides (a gateway chat
                // refuses it or asks; on the desktop nothing is decided)
                let decided = gate.decide_policy(command.unwrap_or_default());
                let mut decision = decided.decision;
                if let (true, Some(command)) = (read_only, command) {
                    decision = super::read_only_role::confine(decision, command, &self.root);
                }
                encode_hook_answer_with(
                    &call.request_id,
                    &decision,
                    &call.tool_input,
                    decided.force_ask,
                )
            }
            // our hook, asked of a process that has no gate now (a stale one, or the registration
            // was refused): the call does not run, the agent is told to ask again
            None if [SHELL_GATE_CALLBACK, EDIT_GATE_CALLBACK]
                .contains(&call.callback_id.as_str()) =>
            {
                encode_hook_answer(
                    &call.request_id,
                    &super::shell_gate::Decision::Deny {
                        reason: "Writer's check is not running for this process; run it again"
                            .into(),
                        redirect: None,
                    },
                    &call.tool_input,
                )
            }
            _ => encode_control_error(&call.request_id, "unsupported"),
        };
        self.answer_to(serial, target, answer);
    }

    /// The hook on Writer's own tools (ADR 2026-12-15, the lead's decision on review F2): `allow` only
    /// when Writer answered this process's handshake, listed `tool` to it, and `tool` is one of the
    /// read rules of the chat's wiring (`McpWiring::allowed`, the one set that was the argv's);
    /// anything else decides nothing, so the CLI asks as for any third-party tool.
    /// May the call be a read-only sub-agent's? Then it is confined to reading (`read_only_role`,
    /// failing closed): by the CLI's own word when the hook says whose it is, else by what the
    /// events showed.
    fn read_only_caller(st: &State, call: &HookCall) -> bool {
        let is_read_only = |label: &str| super::roles::is_read_only_label(label);
        match call.agent_type.as_deref() {
            Some(t) => is_read_only(&super::roles::role_label(t)),
            None => st
                .authors
                .must_confine(call.tool_use_id.as_deref(), &is_read_only),
        }
    }

    /// Does a rule Writer keeps allow the call, before the CLI's mode is asked? The hook carries no
    /// suggestion, so the adapter says what rule would allow the call (`ClaudeAdapter::rule_for`); what
    /// it cannot say is left to the CLI, and its question to the chat. A read-only sub-agent gets
    /// nothing from a rule given for the chat.
    fn kept_rule_answers(&self, call: &HookCall) -> bool {
        let (mode, read_only) = {
            let st = self.state.lock();
            (st.mode, Self::read_only_caller(&st, call))
        };
        if read_only || call.plan {
            return false;
        }
        let tools = ClaudeAdapter.tool_table();
        let suggestions = [ClaudeAdapter.rule_for(&call.tool_name, &call.tool_input, &self.cwd)];
        let allow = KeptRules::of(&*self.approvals, tools, &self.root, &self.cwd, mode)
            .is_some_and(|kept| {
                kept.answers(&Request {
                    tool: &call.tool_name,
                    input: &call.tool_input,
                    suggestions: &suggestions,
                })
            });
        if allow {
            log::info!(target: "agent", "agent: a saved rule allowed a tool call");
        }
        allow
    }

    /// The hook's `allow` on Writer's own tool `tool` (see `answer_hook`). A read-only caller gets
    /// none for a write behind Writer's card (review #8): the CLI decides, as for the shell.
    fn allows_tool(&self, serial: u64, tool: &str, read_only: bool) -> bool {
        if read_only
            && ClaudeAdapter
                .read_rules(&crate::cli::mcp::app_approved_tools())
                .iter()
                .any(|w| w == tool)
        {
            return false;
        }
        let st = self.state.lock();
        st.serial == serial
            && st
                .server_listed
                .as_ref()
                .is_some_and(|(s, listed)| *s == serial && listed.contains(tool))
            && st
                .restart
                .as_ref()
                .and_then(|r| r.launch.mcp.as_ref())
                .is_some_and(|w| w.allowed.iter().any(|a| a == tool))
    }

    /// The CLI's answers to our own control requests: the cancel of a waiting line, a model and a
    /// permission-mode change.
    fn on_control_response(
        &self,
        st: &mut State,
        gen: u64,
        line: &str,
        events: &mut Vec<AgentEvent>,
    ) {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return;
        };
        if let Some((request, cancelled)) = parse_cancel_queued_response(line) {
            if let Some((receipt, wait)) = st.cancel_waits.remove(&request) {
                if cancelled {
                    // before the waiter wakes and before the lines that follow are read
                    self.push(gen, Message::Unqueued { receipt });
                }
                let _ = wait.send(cancelled);
                return;
            }
        }
        let resp = v.get("response");
        let id = resp
            .and_then(|r| r.get("request_id"))
            .and_then(Value::as_str);
        let ok = resp.and_then(|r| r.get("subtype")).and_then(Value::as_str) == Some("success");
        if id.is_some() && st.init_request.as_deref() == id {
            let took = st.init_sent.take().map_or(0, |t| t.elapsed().as_millis());
            if ok {
                st.init_request = None;
                st.init_wait = None;
                // registered: what waited goes now, in order
                let held = st.held.take().unwrap_or_default();
                log::info!(target: "agent", "agent: handshake answered in {took}ms, hooks registered, {} held line(s) released", held.len());
                for line in held {
                    self.write(line);
                }
            } else {
                log::warn!(target: "agent", "agent: handshake refused after {took}ms");
                // the request stays open until `hook_refused` has acted on it
                st.refusal = Some(st.serial);
            }
            return;
        }
        if id.is_some() && st.model_request.as_ref().map(|(r, _)| r.as_str()) == id {
            let (_, requested) = st.model_request.take().unwrap();
            if ok {
                log::info!(target: "agent", "agent: model changed in the running process");
            } else if resp
                .and_then(|r| r.get("error_code"))
                .and_then(Value::as_str)
                == Some("restricted_by_org")
            {
                // The CLI kept (or fell back to) another model: the `Session` never passes the
                // refused one again.
                let using = resp
                    .and_then(|r| r.get("model"))
                    .and_then(Value::as_str)
                    .map(String::from);
                log::info!(target: "agent", "agent: model refused by the organization policy");
                events.push(AgentEvent::ModelRefused { requested, using });
            } else {
                // The model change keeps the new setting for the next spawn (spec 6.1).
                log::info!(target: "agent", "agent: set_model refused, restarting with --resume");
                self.push(gen, Message::Refused);
            }
            return;
        }
        let Some(want) = st.mode_request.clone() else {
            return;
        };
        if id != Some(want.as_str()) {
            return;
        }
        st.mode_request = None;
        if ok {
            log::info!(target: "agent", "agent: permission mode changed in the running process");
            return;
        }
        // The CLI refused: restart with --resume and the new --permission-mode (spec 6.1).
        log::info!(target: "agent", "agent: set_permission_mode refused, restarting with --resume");
        self.push(gen, Message::Refused);
    }

    fn on_exit(&self, gen: u64, code: Option<i32>, signal: Option<String>) {
        let session_unknown = {
            let mut st = self.state.lock();
            if st.gen != gen {
                return;
            }
            let stderr = String::from_utf8_lossy(&st.stderr).to_ascii_lowercase();
            st.mapper = ClaudeStreamMapper::new();
            st.authors = super::sub_tracker::SubTracker::new(ClaudeAdapter.tool_table());
            // a waiter learns there is no answer; a registration nobody will answer is not waited for
            st.init_wait = None;
            st.init_request = None;
            st.held = None;
            st.cancel_waits.clear();
            st.model_request = None;
            st.mode_request = None;
            let missing = stderr.contains("no conversation found") || st.session_missing;
            st.session_missing = false;
            missing
        };
        self.proc_cell.store(0, Ordering::SeqCst);
        self.push(
            gen,
            Message::Ended(Ended {
                code,
                signal,
                session_unknown,
            }),
        );
    }
}

/// Why a host chat cannot start: its shell check cannot run. Shown in the chat (on a phone, in the
/// room), so each cause says what to do.
fn ungated_host_chat(version: Option<&str>, hook_failed: bool) -> String {
    match version {
        _ if hook_failed => {
            "Claude Code did not accept Writer's shell check. Start a new chat.".into()
        }
        Some(v) if !can_run_hook(version) => {
            format!("Claude Code {v} on the server is too old. Update it.")
        }
        None => {
            "Claude Code on the server did not report its version. Send the message again in a \
                 minute."
                .into()
        }
        // the CLI is fine and the chat came with no gate: a fault of Writer's own
        Some(_) => "Writer's shell check is missing for this chat. Start a new chat.".into(),
    }
}

impl StdioTransport {
    /// Spawn the process of `req`: the CLI, its hook registration when it can be gated, and the
    /// timer that treats a registration nobody answers as refused.
    fn start_inner(&self, req: &StartRequest<'_>) -> Result<(), SpawnError> {
        let launch: &LaunchConfig = req.launch;
        let program = launch.program.clone().ok_or(SpawnError::NotFound)?;
        let session = if req.resume {
            SessionRef::Resume(req.session_id.to_string())
        } else {
            SessionRef::New(req.session_id.to_string())
        };
        // `--thinking-display` is newer than the verified CLI: an older one would refuse the
        // unknown option and the chat could not start, so it only gets the default.
        let mut settings = launch.settings.clone();
        settings.show_thinking &= !is_older_than_verified(launch.cli_version.as_deref());
        // the user skills first, Writer's bundle last, each a plugin directory; then a server's MCP
        // servers, arguments too
        let skills: Vec<_> = launch
            .user_skills
            .iter()
            .chain(&launch.skills)
            .chain(&launch.mcp_servers)
            .cloned()
            .collect();
        // Writer's server, served in-process to this chat (ADR 2026-12-15): its tools read the app's
        // settings from the app data folder
        let in_band = launch
            .mcp
            .as_ref()
            .filter(|w| w.in_band())
            .and_then(|w| w.chat.as_ref())
            .zip(launch.cli_dir.as_ref())
            .map(|(chat, launcher)| InBand {
                chat: chat.id.clone(),
                app_data: launcher.app_data.clone(),
            });
        // the hook is how the gate reaches a call in every permission mode: a CLI older than the
        // verified one is not asked for it, and the deny patterns stay as the only guard
        let serial;
        let (hook_failed, server_failed) = {
            let st = self.state.lock();
            (st.hook_failed, st.server_failed)
        };
        let hooks = can_run_hook(launch.cli_version.as_deref()) && !hook_failed;
        let gate = launch.shell_gate.clone().filter(|_| hooks);
        let non_desktop = launch.origin != crate::agent::session::SessionOrigin::Desktop;
        if non_desktop && gate.is_none() {
            // a host chat never runs a shell-capable CLI without the gate (issue #121 S3):
            // refuse to start (never an ungated shell, never an approvable card with no gate)
            return Err(SpawnError::Invalid(ungated_host_chat(
                launch.cli_version.as_deref(),
                hook_failed,
            )));
        }
        // Writer's server goes only with the hook that approves its tools: where it cannot run, or
        // where it did not start for an earlier process of the chat, the server is withheld and
        // the route is the shell (no argv rule stands in for it)
        let withheld = in_band.is_some() && !(hooks && !server_failed);
        let in_band = in_band.filter(|_| hooks && !server_failed);
        let protected = launch
            .shell_gate
            .as_ref()
            .map(super::shell_gate::ShellGate::protected)
            .unwrap_or_default();
        let args = build_args(&ClaudeSpawn {
            session,
            settings: &settings,
            append_system_prompt: launch.system_prompt.as_deref(),
            add_dirs: &launch.add_dirs,
            agents: launch.agents.as_deref(),
            memory_dir: launch.memory_dir.as_deref(),
            mcp: launch.mcp.as_ref(),
            skills: &skills,
            denied_skills: &launch.denied_skills,
            protected: &protected,
            gated: gate.is_some(),
        })
        .map_err(SpawnError::Invalid)?;
        // may run the login shell: no lock is held
        let mut env = env::with_memory_mode(
            // `writer` is on the PATH: it reaches this chat's vault from any folder
            env::for_chat(
                &self.spawner,
                &launch.injected_env,
                launch.cli_dir.as_ref().map(|l| l.dir.as_path()),
                &self.root,
            ),
            launch.settings.memory,
        );
        if launch.cli_dir.is_some() {
            // and `writer` reaches this chat: the shell route of Writer's tools (ADR 2026-12-02) when its MCP server
            // is not connected
            if let Some(chat) = launch.mcp.as_ref().and_then(|m| m.chat.as_ref()) {
                env = env::with_chat_vars(env, &chat.id, &chat.keys.shell);
            }
        }
        let display = redact_prompt(&args);
        {
            let mut st = self.state.lock();
            st.gen = req.gen;
            st.failed_gen = None;
            st.starting = true;
            st.sync_failure = None;
            st.mapper = ClaudeStreamMapper::new();
            st.authors = super::sub_tracker::SubTracker::new(ClaudeAdapter.tool_table());
            st.stderr.clear();
            st.session_missing = false;
            st.policy = PolicyWatch::default();
            st.in_band = in_band.clone();
            st.withheld = withheld;
            st.keys = launch
                .mcp
                .as_ref()
                .and_then(|m| m.chat.as_ref())
                .map(|c| c.keys.clone());
            st.cancel_waits.clear();
            st.model_request = None;
            st.mode_request = None;
            st.gate = gate.clone();
            st.saved = launch.shell_gate.clone();
            st.mode = settings.permission_mode;
            st.init_request = None;
            st.init_wait = None;
            if !(hook_failed || server_failed) {
                // after a refusal the queue stays open across the respawn (`hook_refused`)
                st.held = None;
            }
            st.refusal = None;
            st.serial += 1;
            serial = st.serial;
            st.restart = Some(Restart {
                launch: launch.clone(),
                gen: req.gen,
                session_id: req.session_id.to_string(),
                resume: req.resume,
            });
        }
        let prepared = Prepared {
            program: program.clone(),
            args,
            cwd: self.cwd.clone(),
            env,
            stdin_pipe: true,
            inherit_env: false,
        };
        log::info!(
            target: "agent",
            "agent: spawn {} {} (cwd: {}, resume: {})",
            program.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            display.join(" "),
            self.project_path.as_deref().unwrap_or("."),
            req.resume,
        );
        let emit = self.make_emit(req.gen, serial);
        let spawned = self
            .procs
            .spawn(&self.label, &self.root, "agent", &prepared, emit);
        // the id is kept in the same critical section that ends `starting`, so an exec failure
        // is either seen here or clears the id after it
        let mut st = self.state.lock();
        st.starting = false;
        if let Some(failure) = st.sync_failure.take() {
            return Err(failure);
        }
        match spawned {
            Ok(id) => {
                if st.failed_gen != Some(req.gen) {
                    self.proc_cell.store(id, Ordering::SeqCst);
                }
                // register the shell gate's hook and name Writer's in-process server before the
                // first message (the CLI asks the server's `initialize` before it answers)
                let table = ClaudeAdapter.tool_table();
                let mut gates = Vec::new();
                if gate.is_some() {
                    gates.push((table.names_of(Role::Shell).join("|"), SHELL_GATE_CALLBACK));
                    if non_desktop {
                        let edits = table.names_of_kind(Kind::Edit).join("|");
                        gates.push((edits, EDIT_GATE_CALLBACK));
                    }
                    if self.approvals.tool_rules(&self.cwd).is_some() {
                        gates.push((".*".into(), KEPT_GATE_CALLBACK));
                    }
                }
                let gates: Vec<(&str, &str)> = gates
                    .iter()
                    .map(|(tools, callback)| (tools.as_str(), *callback))
                    .filter(|(tools, _)| !tools.is_empty())
                    .collect();
                let servers = match (&in_band, launch.mcp.as_ref()) {
                    (Some(_), Some(w)) => w.in_band_servers(),
                    _ => &[],
                };
                if !gates.is_empty() || !servers.is_empty() {
                    let id = st.next_id("init");
                    st.init_request = Some(id.clone());
                    // nothing is sent until the CLI has answered; no answer in time counts as
                    // a refusal. After a refusal the queue held across the respawn stays as it is
                    st.held.get_or_insert_with(Vec::new);
                    let (tx, rx) = channel::<()>();
                    st.init_wait = Some(tx);
                    st.init_sent = Some(std::time::Instant::now());
                    log::info!(target: "agent", "agent: handshake sent ({} hook(s), {} server(s), {} held line(s))", gates.len(), servers.len(), st.held.as_ref().map_or(0, Vec::len));
                    self.write(encode_initialize(&id, &gates, servers));
                    let weak = self.me.clone();
                    let hook_wait = req.launch.hook_answer_wait;
                    let waiting = self.spawner.spawn("agent-hook-wait", move |_| {
                        if let Err(RecvTimeoutError::Timeout) = rx.recv_timeout(hook_wait) {
                            if let Some(t) = weak.upgrade() {
                                t.start_unanswered(serial);
                            }
                        }
                    });
                    if waiting.is_err() {
                        // only the timeout is lost: the answer still releases the messages
                        log::warn!(target: "agent", "agent: no thread to time the hook registration");
                    }
                }
                Ok(())
            }
            // the agent's process manager is full across every window (`plugin_proc::MAX_PROCS`)
            Err(e) if e.starts_with("EBUSY") => Err(SpawnError::Full),
            Err(e) => Err(SpawnError::Invalid(e)),
        }
    }

    /// The serial of the current process (tests).
    #[cfg(test)]
    pub(super) fn serial(&self) -> u64 {
        self.state.lock().serial
    }

    /// The `ProcManager` id of the current process (tests).
    #[cfg(test)]
    pub(super) fn process_id(&self) -> u64 {
        self.proc_cell.load(Ordering::SeqCst)
    }

    /// The hook registration was refused (an error answer): no message has been sent yet, so the
    /// process is killed and the chat is started again without the hooks (the Python deny patterns
    /// are the guard, as for an old CLI), and the held messages go to the new process.
    pub(super) fn hook_refused(&self, serial: u64) {
        if let Some(restart) = self.begin_refusal(serial, StartLost::Hooks) {
            self.finish_refusal(restart);
        }
    }

    /// The start request was not answered in time. When it named Writer's server and Writer never
    /// listed its tools to this process, the CLI is waiting on that server (Writer's `initialize`
    /// went silent, or never came): the chat starts again with its hooks and without the server
    /// (review #1). Otherwise the CLI did not take the hooks: a refusal.
    fn start_unanswered(&self, serial: u64) {
        let why = {
            let st = self.state.lock();
            let listed = st.server_listed.as_ref().is_some_and(|(s, _)| *s == serial);
            if st.in_band.is_some() && !listed {
                StartLost::Server
            } else {
                StartLost::Hooks
            }
        };
        if let Some(restart) = self.begin_refusal(serial, why) {
            self.finish_refusal(restart);
        }
    }

    /// Closes the registration and kills the process; the queue of held messages stays open, so a
    /// send during the respawn joins it in order. `None`: the registration was already answered
    /// (a success that landed as the timer fired) or the process is not the current one: no-op.
    pub(super) fn begin_refusal(&self, serial: u64, why: StartLost) -> Option<Restart> {
        let restart = {
            let mut st = self.state.lock();
            if st.serial != serial || st.init_request.is_none() {
                return None;
            }
            match why {
                StartLost::Hooks => {
                    log::warn!(target: "agent", "agent: the chat runs without its hooks: Python is blocked and Writer's tools go through the shell");
                    st.hook_failed = true;
                    st.gate = None;
                }
                StartLost::Server => {
                    log::warn!(target: "agent", "agent: Writer's server did not start for this chat; its tools go through the shell");
                    st.server_failed = true;
                }
            }
            st.init_request = None;
            st.init_wait = None;
            log::warn!(target: "agent", "agent: the handshake was lost, restarting the process");
            // the events of the process being replaced are ignored from here
            st.serial += 1;
            st.held.get_or_insert_with(Vec::new);
            let restart = st.restart.clone();
            if restart.is_none() {
                st.held = None;
            }
            restart
        };
        let id = self.proc_cell.swap(0, Ordering::SeqCst);
        if id != 0 {
            let _ = self.procs.kill(&self.label, id, Sig::Kill, true);
        }
        restart
    }

    pub(super) fn finish_refusal(&self, mut r: Restart) {
        // a mode picked since `r` was taken is the new process's
        if let Some(now) = &self.state.lock().restart {
            r.launch.settings.permission_mode = now.launch.settings.permission_mode;
        }
        let req = StartRequest {
            gen: r.gen,
            session_id: &r.session_id,
            resume: r.resume,
            launch: &r.launch,
        };
        match self.start_inner(&req) {
            Ok(()) => {
                // the new process is up: what was held goes now, under the lock, so a send that
                // comes in meanwhile is behind it; unless the new process was asked to register
                // Writer's server too, whose answer releases them
                let mut st = self.state.lock();
                if st.init_request.is_none() {
                    let held = st.held.take().unwrap_or_default();
                    log::info!(target: "agent", "agent: restarted without a handshake, {} held line(s) released", held.len());
                    for line in held {
                        self.write(line);
                    }
                }
            }
            Err(e) => {
                self.state.lock().held = None;
                let (kind, message, retryable) = match e {
                    SpawnError::NotFound => (
                        AgentErrorKind::BinaryNotFound,
                        "claude not found".to_string(),
                        false,
                    ),
                    SpawnError::Failed {
                        kind,
                        message,
                        retryable,
                    } => (kind, message, retryable),
                    SpawnError::Invalid(message) => (AgentErrorKind::SpawnFailed, message, true),
                    other => (AgentErrorKind::SpawnFailed, format!("{other:?}"), true),
                };
                self.push(
                    r.gen,
                    Message::StartFailed {
                        kind,
                        message,
                        retryable,
                    },
                );
            }
        }
    }
}

impl Transport for StdioTransport {
    fn phrases(&self) -> &'static Phrases {
        &PHRASES
    }

    fn start(&self, req: &StartRequest<'_>) -> Result<(), SpawnError> {
        self.start_inner(req)
    }

    fn send(&self, msg: &Outbound<'_>) -> Receipt {
        let (line, id) = match msg.delivery {
            Delivery::Start { .. } => (encode_user_message(msg.text, msg.files), String::new()),
            Delivery::Steer { receipt } => (
                encode_steer_message(msg.text, msg.files, receipt),
                receipt.to_string(),
            ),
            Delivery::Queued { receipt } => (
                encode_queued_message(msg.text, msg.files, receipt),
                receipt.to_string(),
            ),
        };
        {
            // the hook is not confirmed yet: the message waits for it
            let mut st = self.state.lock();
            if let Some(held) = st.held.as_mut() {
                held.push(line);
                log::info!(target: "agent", "agent: a message is held for the handshake ({} held)", held.len());
                return Receipt {
                    message_id: id.clone(),
                    backend_id: id,
                };
            }
        }
        self.write(line);
        Receipt {
            message_id: id.clone(),
            backend_id: id,
        }
    }

    fn unqueue(&self, receipt: &str, wait: Duration) -> Result<bool, Unanswered> {
        let (request, answer) = {
            let mut st = self.state.lock();
            let request = st.next_id("cq");
            let (tx, rx) = channel();
            st.cancel_waits
                .insert(request.clone(), (receipt.to_string(), tx));
            self.write(encode_cancel_queued(&request, receipt));
            (request, rx)
        };
        match answer.recv_timeout(wait) {
            Ok(cancelled) => Ok(cancelled),
            Err(_) => {
                self.state.lock().cancel_waits.remove(&request);
                log::warn!(target: "agent", "agent: no answer to a cancel of a queued line");
                Err(Unanswered)
            }
        }
    }

    fn discard(&self, receipt: &str) {
        let request = self.state.lock().next_id("cq");
        self.write(encode_cancel_queued(&request, receipt));
    }

    fn interrupt(&self) {
        let id = self.state.lock().next_id("int");
        self.write(encode_interrupt(&id));
    }

    /// An error answer changes nothing of the chat and is dropped (`on_control_response`).
    fn reconnect_mcp(&self, server: &str) {
        let id = self.state.lock().next_id("mcp");
        self.write(encode_mcp_request(&id, &McpRequest::Reconnect { server }));
    }

    fn answer_permission(&self, request_id: &str, reply: PermissionReply<'_>) {
        let line = match reply {
            PermissionReply::Allow {
                input,
                persist,
                rules,
                suggestions,
            } => {
                let updated = updated_permissions(suggestions, persist, rules);
                encode_permission_allow(request_id, input, &updated)
            }
            PermissionReply::Deny { message } => encode_permission_deny(request_id, message),
        };
        self.state.lock().mapper.permission_answered(request_id);
        self.write(line);
    }

    fn answer_question(&self, request_id: &str, answers: Option<&[QuestionAnswer]>) -> bool {
        let Some(line) = self
            .state
            .lock()
            .mapper
            .encode_question_answer(request_id, answers)
        else {
            return false;
        };
        self.write(line);
        true
    }

    /// A changed effort is a spawn flag, so it (or a refused request) restarts with `--resume`.
    fn set_model(&self, change: &ModelChange) -> LiveChange {
        if change.effort_changed {
            return LiveChange::Restart;
        }
        if change.model_changed {
            let mut st = self.state.lock();
            let id = st.next_id("model");
            st.model_request = Some((id.clone(), change.model.clone()));
            self.write(encode_set_model(&id, change.model.as_deref()));
        }
        LiveChange::Applied
    }

    fn set_permission_mode(&self, mode: AgentPermissionMode) {
        let mut st = self.state.lock();
        let id = st.next_id("mode");
        st.mode_request = Some(id.clone());
        st.mode = mode;
        // a process started again in this one's place starts in it
        if let Some(restart) = &mut st.restart {
            restart.launch.settings.permission_mode = mode;
        }
        self.write(encode_set_permission_mode(&id, mode));
    }

    fn tool_route(&self, key: &str) -> Option<crate::ipc::ToolRoute> {
        self.state.lock().keys.as_ref()?.route_of(key)
    }

    /// From the chat's wiring (`McpWiring::agent_levels`): in-process (Claude, ADR 2026-12-15), no
    /// process of its tree is an Agent peer on the socket, only its shell's commands reach it.
    fn agent_levels(&self) -> usize {
        let st = self.state.lock();
        super::mcp_wiring::McpWiring::agent_levels(
            st.restart.as_ref().and_then(|r| r.launch.mcp.as_ref()),
        )
    }

    fn server_withheld(&self) -> bool {
        self.state.lock().withheld
    }

    fn server_failed(&self) -> bool {
        self.state.lock().server_failed
    }

    fn writer_server_blocked(&self) -> bool {
        self.state
            .lock()
            .policy
            .logged
            .contains(&PolicyBlock::WriterServer)
    }

    fn close(&self, how: Close) {
        let id = self.proc_cell.load(Ordering::SeqCst);
        if id == 0 {
            return;
        }
        match how {
            Close::Graceful => {
                let _ = self.procs.close_stdin(&self.label, id);
            }
            Close::Terminate => {
                let _ = self.procs.kill(&self.label, id, Sig::Term, true);
            }
            Close::Kill => {
                let _ = self.procs.kill(&self.label, id, Sig::Kill, true);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_policy_warning_is_classed_by_the_server_it_names() {
        use PolicyBlock::*;
        let warn =
            |name: &str| format!("Warning: MCP server blocked by enterprise policy: {name}\n");
        assert_eq!(server_blocked_by_policy(&warn("writer")), [WriterServer]);
        assert_eq!(
            server_blocked_by_policy(&warn("claude.ai Atlassian")),
            [OtherServer]
        );
        assert_eq!(
            server_blocked_by_policy(&format!("{}{}", warn("x"), warn("writer"))),
            [OtherServer, WriterServer]
        );
        assert!(server_blocked_by_policy("Warning: MCP server failed: writer\n").is_empty());
        // an unfinished line is not read yet (the name may be cut)
        assert!(server_blocked_by_policy(warn("writer").trim_end()).is_empty());
        assert_ne!(WriterServer.class(), OtherServer.class());
    }

    #[test]
    fn a_warning_split_across_chunks_is_read_once_and_a_respawn_reads_again() {
        use PolicyBlock::*;
        let line = "Warning: MCP server blocked by enterprise policy: writer\n";
        let (a, b) = line.split_at(40);
        let feed = |watch: &mut PolicyWatch, chunks: &[&str]| {
            let (mut buf, mut seen) = (String::new(), Vec::new());
            for chunk in chunks {
                buf.push_str(chunk);
                seen.extend(watch.read(buf.as_bytes(), true));
            }
            seen
        };
        assert_eq!(
            feed(&mut PolicyWatch::default(), &[a, b, "later noise\n"]),
            [WriterServer]
        );
        // another server first, ours in the next chunk: both classes, once each
        let other = "Warning: MCP server blocked by enterprise policy: claude.ai X\n";
        assert_eq!(
            feed(&mut PolicyWatch::default(), &[other, line, other, line]),
            [OtherServer, WriterServer]
        );
        // no new bytes (the buffer was full): not looked at
        assert!(PolicyWatch::default()
            .read(line.as_bytes(), false)
            .is_empty());
        // a respawn is a new watch
        assert_eq!(feed(&mut PolicyWatch::default(), &[line]), [WriterServer]);
    }

    #[test]
    fn line_buffer_splits_across_chunks_and_caps() {
        let mut lb = LineBuf::default();
        let lines = |items: Vec<LineItem>| -> Vec<String> {
            items
                .into_iter()
                .filter_map(|i| match i {
                    LineItem::Line(l) => Some(l),
                    LineItem::TooLong => None,
                })
                .collect()
        };
        assert!(lines(lb.push(b"{\"a\":")).is_empty());
        assert_eq!(
            lines(lb.push(b"1}\n{\"b\":2}\n{\"c\"")),
            vec!["{\"a\":1}", "{\"b\":2}"]
        );
        assert_eq!(lb.rest().as_deref(), Some("{\"c\""));
        assert_eq!(lines(lb.push(b"\n\n  \n")), Vec::<String>::new());
        // multibyte split across chunks stays intact
        let s = "é\n".as_bytes();
        assert!(lines(lb.push(&s[..1])).is_empty());
        assert_eq!(lines(lb.push(&s[1..])), vec!["é"]);
    }

    #[test]
    fn system_prompt_is_redacted_in_logs_and_dialogs() {
        let args: Vec<String> = [
            "-p",
            "--append-system-prompt",
            "secret note text",
            "--model",
            "x",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let r = redact_prompt(&args);
        assert_eq!(r[2], "<16 bytes>");
        assert!(!r.join(" ").contains("secret"));
        assert_eq!(r[4], "x");
    }

    /// The memory folder is a vault path: it stays out of the spawn log like the prompt.
    #[test]
    fn the_settings_value_is_redacted_in_logs() {
        let json = r#"{"autoMemoryDirectory":"/Users/me/Vault/.writer/memory"}"#;
        let args: Vec<String> = ["-p", "--settings", json, "--model", "x"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let r = redact_prompt(&args);
        assert_eq!(r[2], format!("<{} bytes>", json.len()));
        assert!(!r.join(" ").contains("/Users"));
        assert_eq!(r[4], "x");
    }

    /// The MCP config names the launcher and the vault: a path, so it stays out of the log too.
    #[test]
    fn the_mcp_config_value_is_redacted_in_logs() {
        let json = r#"{"mcpServers":{"writer":{"command":"/Users/me/bin/writer","args":["vault=/Users/me/Vault","mcp"]}}}"#;
        let args: Vec<String> = ["-p", "--mcp-config", json, "--model", "x"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let r = redact_prompt(&args);
        assert_eq!(r[2], format!("<{} bytes>", json.len()));
        assert!(!r.join(" ").contains("/Users"));
        assert_eq!(r[4], "x");
    }
}
