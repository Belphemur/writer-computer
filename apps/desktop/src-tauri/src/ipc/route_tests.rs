//! ADR 2026-12-02: how a chat-bound request tells the app which chat made it, and by which route.
//! `Call::chat` reads `chat` (Claude's MCP server and shell) or `session` (OpenCode's plugin tool,
//! the backend's own session id) and the chat's key (`chat_key`): a request with neither, a chat
//! with another chat's key, or no key at all is refused, and which route it came by is told from
//! the key (the shell's opens the chat only while the MCP server is not connected), never from a
//! flag the client sets.

use super::call_digest::digest_of_input;
use super::host::{BoxFuture, ChatHandle, Host, RunApproval, ToolRoute};
use super::peer::testkit::{self, launcher_file};
use super::protocol::Routing;
use super::protocol::{ErrorCode, IpcError};
use super::registry::Vault;
use super::registry::PLUGIN_CALL_UNMATCHED;
use super::registry::{
    boxed, identity, Adapted, Call, CommandDescriptor, IpcCommand, Rpc, ToolBinding, VaultRule,
};
use super::{CALL_ARG, CHAT_KEY_ARG, SESSION_ARG};
use crate::agent::tool_keys::ToolKeys;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

struct Chat {
    id: &'static str,
    keys: ToolKeys,
    root: PathBuf,
    /// The shell is the route of this chat's tools (its MCP server is not connected).
    shell_open: AtomicBool,
    /// Its MCP server is still connecting.
    starting: AtomicBool,
    /// The chat's backend process.
    backend: u32,
    /// The plugin tool calls its backend's stream showed running: `(session, call)` to the tool,
    /// the digest of its input and whether it was served (what `serve_plugin_call` spends).
    calls: std::sync::Mutex<std::collections::HashMap<(String, String), RunningCall>>,
    /// When set, `wait_card` is a real wait: the user's approval comes this long after the wait was
    /// made. Unset: the card is answered at once.
    approve_after: std::sync::Mutex<Option<Duration>>,
}

/// A running call: its tool, the digest of its input, and whether it was served.
type RunningCall = (String, String, bool);

/// The tool and the socket command of the running call the tests use, the model's input and the
/// digest of it (what the app recomputes from the stream's part).
const TOOL: &str = "test_run";
const RUN: ToolBinding = ToolBinding {
    tool: TOOL,
    selector: None,
    keys: &["code", "secrets"],
    normalize: identity,
    canonical: None,
};
const SKILL: ToolBinding = ToolBinding {
    tool: "test_skill",
    selector: None,
    keys: &["skill"],
    normalize: identity,
    canonical: None,
};
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

struct RunCmd;
impl Rpc for RunCmd {
    type Args = NoArgs;
    type Reply = ();
    fn name(&self) -> &'static str {
        "test:run"
    }
    fn call(&self, _: Call, _: NoArgs) -> BoxFuture<'static, Result<(), IpcError>> {
        boxed(std::future::pending())
    }
}
struct SkillCmd;
impl Rpc for SkillCmd {
    type Args = NoArgs;
    type Reply = ();
    fn name(&self) -> &'static str {
        "test:skill"
    }
    fn call(&self, _: Call, _: NoArgs) -> BoxFuture<'static, Result<(), IpcError>> {
        boxed(std::future::pending())
    }
}
struct OpenCmd;
impl Rpc for OpenCmd {
    type Args = NoArgs;
    type Reply = ();
    fn name(&self) -> &'static str {
        "test:open"
    }
    fn call(&self, _: Call, _: NoArgs) -> BoxFuture<'static, Result<(), IpcError>> {
        boxed(std::future::pending())
    }
}

const fn descriptor(tools: &'static [ToolBinding]) -> CommandDescriptor {
    CommandDescriptor {
        vault: VaultRule::Optional,
        timeout: Duration::from_secs(5),
        feature: None,
        tools,
    }
}

static RUN_EP: Adapted<RunCmd> = Adapted::new(RunCmd, descriptor(&[RUN]));
static SKILL_EP: Adapted<SkillCmd> = Adapted::new(SkillCmd, descriptor(&[SKILL]));
static OPEN_EP: Adapted<OpenCmd> = Adapted::new(OpenCmd, descriptor(&[]));

/// Two chat-bound commands (each declares its tool) and one that is no tool's, local to the test:
/// core names no feature's command.
static COMMANDS: &[IpcCommand] = &[
    IpcCommand { endpoint: &RUN_EP },
    IpcCommand {
        endpoint: &SKILL_EP,
    },
    IpcCommand { endpoint: &OPEN_EP },
];
const COMMAND: &IpcCommand = &COMMANDS[0];
fn input() -> Value {
    json!({"code": "print(1)", "secrets": "A_TOKEN"})
}
fn digest() -> String {
    digest_of_input(&RUN, &input())
}

impl Chat {
    /// The stream showed a Writer tool part `call` running in `session`.
    fn running(&self, session: &str, call: &str) {
        self.running_tool(session, call, &RUN, &input());
    }

    /// ... of the tool `tool` with the model's input `input`.
    fn running_tool(&self, session: &str, call: &str, tool: &ToolBinding, input: &Value) {
        self.calls.lock().unwrap().insert(
            (session.into(), call.into()),
            (tool.tool.into(), digest_of_input(tool, input), false),
        );
    }
}

impl ChatHandle for Chat {
    fn id(&self) -> String {
        self.id.into()
    }
    fn count_secret_prompt(&self) -> Result<(), String> {
        Ok(())
    }
    fn project(&self) -> PathBuf {
        self.root.clone()
    }
    fn root(&self) -> PathBuf {
        self.root.clone()
    }
    fn approve_run(&self, _: &RunApproval) -> Result<crate::ipc::Approval, String> {
        Ok(crate::ipc::Approval::Granted {
            read_only: vec![],
            sockets: vec![],
        })
    }
    fn ask_secrets(&self, _: &[crate::ipc::SecretRow]) -> Result<crate::ipc::CardWaiter, String> {
        Ok(crate::ipc::CardWaiter::answered(
            crate::ipc::CardAnswer::Approved,
        ))
    }
    fn wait_card(&self, _: &str, _: &str, _: Option<String>) -> crate::ipc::CardWaiter {
        let Some(after) = *self.approve_after.lock().unwrap() else {
            return crate::ipc::CardWaiter::answered(crate::ipc::CardAnswer::Approved);
        };
        let (tx, waiter) = crate::ipc::CardWaiter::new(Box::new(|| {}));
        std::thread::spawn(move || {
            std::thread::sleep(after);
            let _ = tx.send(crate::ipc::CardAnswer::Approved);
        });
        waiter
    }
    fn route_of_key(&self, key: &str) -> Option<ToolRoute> {
        self.keys.route_of(key)
    }
    fn shell_route_open(&self) -> bool {
        self.shell_open.load(Ordering::SeqCst)
    }
    fn backend_pid(&self) -> Option<u32> {
        Some(self.backend)
    }
    fn tools_starting(&self) -> bool {
        self.starting.load(Ordering::SeqCst)
    }
    fn serve_plugin_call(
        &self,
        session: &str,
        call: &str,
        tool: &str,
        digest: &str,
    ) -> Option<String> {
        match self
            .calls
            .lock()
            .unwrap()
            .get_mut(&(session.to_string(), call.to_string()))
        {
            Some((t, d, served)) if !*served && t == tool && d == digest => {
                *served = true;
                // the pane's row id, which is not always the id the request presented
                Some(format!("row:{call}"))
            }
            _ => None,
        }
    }
}

struct App {
    a: Arc<Chat>,
    b: Arc<Chat>,
    /// What a server holds its agents with.
    identity: Option<crate::spawn_identity::SpawnIdentity>,
}

impl Host for App {
    fn app_version(&self) -> String {
        "test".into()
    }
    fn open_vaults(&self) -> Vec<PathBuf> {
        vec![self.a.root.clone()]
    }
    fn feature_live(&self, _: &str) -> bool {
        true
    }
    fn command_panicked(&self, _: Option<&'static str>) {}
    fn spawn_identity(&self) -> Option<crate::spawn_identity::SpawnIdentity> {
        self.identity.clone()
    }
    fn open_vault_window<'a>(
        &'a self,
        _: &'a Path,
        _: bool,
    ) -> BoxFuture<'a, Result<(), IpcError>> {
        Box::pin(async { Ok(()) })
    }
    fn ask_window<'a>(
        &'a self,
        _: &'a Path,
        _: &'a str,
        _: Value,
    ) -> BoxFuture<'a, Result<Value, IpcError>> {
        Box::pin(async { Err(IpcError::new(ErrorCode::Internal, "no window")) })
    }
    fn chat(&self, id: &str) -> Option<Arc<dyn ChatHandle>> {
        match id {
            "chat-a" => Some(self.a.clone() as Arc<dyn ChatHandle>),
            "chat-b" => Some(self.b.clone() as Arc<dyn ChatHandle>),
            _ => None,
        }
    }
    fn chat_for_session(&self, session: &str) -> Option<Arc<dyn ChatHandle>> {
        match session {
            "ses_abc" => Some(self.a.clone() as Arc<dyn ChatHandle>),
            "ses_b" => Some(self.b.clone() as Arc<dyn ChatHandle>),
            _ => None,
        }
    }
}

fn chat(id: &'static str, root: &Path, shell_open: bool) -> Arc<Chat> {
    Arc::new(Chat {
        id,
        keys: ToolKeys::random(),
        root: root.to_path_buf(),
        shell_open: AtomicBool::new(shell_open),
        starting: AtomicBool::new(false),
        calls: Default::default(),
        approve_after: Default::default(),
        backend: if id == "chat-b" {
            testkit::OTHER_BACKEND
        } else {
            testkit::BACKEND_PID
        },
    })
}

/// Two chats of one vault, each with its own keys, and a request `args(a, b)` built from them.
fn call(shell_open: bool, args: impl Fn(&Chat, &Chat) -> Value) -> Call {
    call_from(testkit::AGENT_PEER, shell_open, args)
}

/// [`call`] made by the process `peer` of a fake process table (`peer::testkit`): chat A's tree is
/// rooted at `BACKEND_PID`, chat B's at `OTHER_BACKEND`.
fn call_from(peer: u32, shell_open: bool, args: impl Fn(&Chat, &Chat) -> Value) -> Call {
    let dir = launcher_file();
    let peer = testkit::peer(Some(peer), &dir);
    std::mem::forget(dir); // the launcher file outlives the test's call
    call_with(peer, shell_open, args)
}

fn call_with(
    origin: impl Into<super::registry::Origin>,
    shell_open: bool,
    args: impl Fn(&Chat, &Chat) -> Value,
) -> Call {
    call_held(origin, shell_open, None, args)
}

/// [`call_with`] on a server that holds its agents `by` a confinement.
fn call_held(
    origin: impl Into<super::registry::Origin>,
    shell_open: bool,
    by: Option<crate::agent_confinement::Confinement>,
    args: impl Fn(&Chat, &Chat) -> Value,
) -> Call {
    let root = tempfile::tempdir().unwrap().keep().canonicalize().unwrap();
    let (a, b) = (
        chat("chat-a", &root, shell_open),
        chat("chat-b", &root, shell_open),
    );
    let mut args = args(&a, &b);
    let routing = super::registry::take_routing(&mut args);
    let identity = by.map(|by| {
        let data = root.join("data");
        let mut identity = crate::spawn_identity::tests_support::host_identity(&data);
        identity.rule.by = by;
        identity
    });
    let host: Arc<dyn Host> = Arc::new(App { a, b, identity });
    Call {
        host,
        vault: Some(Vault { root, open: true }),
        args: super::protocol::to_wire(&args).unwrap(),
        command: COMMAND.endpoint,
        routing,
        origin: origin.into(),
        wanted: Default::default(),
    }
}

fn make_call(
    host: Arc<dyn Host>,
    root: PathBuf,
    command: &'static IpcCommand,
    origin: impl Into<super::registry::Origin>,
    mut value: Value,
) -> Call {
    let routing = super::registry::take_routing(&mut value);
    Call {
        host,
        vault: Some(Vault { root, open: true }),
        args: super::protocol::to_wire(&value).unwrap(),
        command: command.endpoint,
        routing,
        origin: origin.into(),
        wanted: Default::default(),
    }
}

fn refused(c: &Call) -> IpcError {
    c.chat().err().expect("refused")
}

#[test]
fn a_chats_id_with_its_own_key_is_served_and_with_another_chats_key_is_not() {
    let own = call(
        true,
        |a, _| json!({"chat": "chat-a", CHAT_KEY_ARG: a.keys.agent}),
    );
    assert_eq!(own.chat().unwrap().id(), "chat-a");
    // B's id with A's key: a chat id read from the vault's files opens nothing
    for key in [
        |a: &Chat| a.keys.agent.clone().unwrap(),
        |a: &Chat| a.keys.shell.clone(),
    ] {
        let c = call(true, |a, _| json!({"chat": "chat-b", CHAT_KEY_ARG: key(a)}));
        let e = refused(&c);
        assert_eq!(e.code, ErrorCode::NotFound);
        assert_eq!(e.message, "this chat has no running agent");
    }
    // the same words for an id that is no chat, so an id cannot be probed
    let unknown = call(
        true,
        |a, _| json!({"chat": "chat-zz", CHAT_KEY_ARG: a.keys.agent}),
    );
    assert_eq!(refused(&unknown).message, "this chat has no running agent");
}

#[test]
fn a_call_without_a_key_or_with_a_wrong_or_empty_one_is_refused() {
    let none = call(true, |_, _| json!({"chat": "chat-a"}));
    assert_eq!(refused(&none).code, ErrorCode::NotFound);
    for key in ["", "guess", "0"] {
        let c = call(true, |_, _| json!({"chat": "chat-a", CHAT_KEY_ARG: key}));
        assert_eq!(refused(&c).code, ErrorCode::NotFound, "{key:?}");
    }
    // A wrong type in the routing envelope is refused when the request decodes (typed `Routing`);
    // `ipc::tests::a_wrong_typed_routing_field_is_a_bad_request` pins the over-socket
    // `bad_request`.
    let full = json!({
        "v": crate::ipc::protocol::VERSION,
        "id": "1",
        "token": "t",
        "cmd": "status",
        "routing": { CHAT_KEY_ARG: 7 },
        "args": {},
    });
    let decoded = super::protocol::from_wire::<super::protocol::Request>(
        super::protocol::to_wire(&full).unwrap(),
    );
    assert!(decoded.is_err(), "an integer routing key does not decode");
}

#[test]
fn the_route_is_told_from_the_key_the_shells_is_served_only_while_the_mcp_server_is_not_connected()
{
    // MCP not connected: the shell is the route
    let open = call(
        true,
        |a, _| json!({"chat": "chat-a", CHAT_KEY_ARG: a.keys.shell}),
    );
    assert_eq!(open.chat().unwrap().id(), "chat-a");
    // MCP connected: one route at a time, and the words tell the agent which
    let closed = call(
        false,
        |a, _| json!({"chat": "chat-a", CHAT_KEY_ARG: a.keys.shell}),
    );
    let e = refused(&closed);
    assert_eq!(e.code, ErrorCode::Unavailable);
    assert!(
        e.message.contains("call the tool, not the writer command"),
        "{}",
        e.message
    );
    // the MCP server's own key is served whatever the state, and no flag of the client changes it
    for open in [true, false] {
        let c = call(
            open,
            |a, _| json!({"chat": "chat-a", CHAT_KEY_ARG: a.keys.agent, "route": "shell"}),
        );
        assert_eq!(c.chat().unwrap().id(), "chat-a", "shell route open: {open}");
        let c = call(
            open,
            |a, _| json!({"chat": "chat-a", CHAT_KEY_ARG: a.keys.shell, "route": "mcp"}),
        );
        assert_eq!(c.chat().is_ok(), open, "a client cannot claim a route");
    }
}

/// On a server bubblewrap stands between the backend and what it starts, so its server's process is two
/// levels deeper there, and no deeper anywhere else. Who is in no tree of the chat's stays outside.
#[test]
fn a_call_may_come_from_as_much_deeper_as_the_confinement_is() {
    use crate::agent_confinement::Confinement;
    let held = |by: Option<Confinement>, peer: u32| {
        let dir = launcher_file();
        let peer = testkit::peer(Some(peer), &dir);
        let args = |a: &Chat, _: &Chat| json!({"chat": "chat-a", CHAT_KEY_ARG: a.keys.agent});
        call_held(peer, true, by, args).chat().is_ok()
    };
    let bubblewrap = || {
        Some(Confinement::Bubblewrap {
            tool: "/usr/bin/bwrap".into(),
        })
    };
    // the peer two levels below the backend, with the key of the agent's own route
    let deeper = testkit::SHELL_PEER;
    for by in [
        None,
        Some(Confinement::None),
        Some(Confinement::Landlock { scoped: true }),
    ] {
        assert!(held(by.clone(), testkit::AGENT_PEER), "{by:?}");
        assert!(!held(by.clone(), deeper), "{by:?}");
    }
    assert!(held(bubblewrap(), testkit::AGENT_PEER));
    assert!(held(bubblewrap(), deeper));
    for outside in [testkit::OUTSIDER, testkit::OTHER_AGENT_PEER] {
        assert!(!held(bubblewrap(), outside), "{outside}");
    }
}

/// ADR 2026-12-02, addendum D8: the `writer` client's wait for these commands (their socket
/// timeout, the one the CLI reads) is longer than the wait on a card, so the client never gives up
/// on a call the app is still holding for the user.
#[test]
fn the_clients_wait_for_a_command_that_waits_on_a_card_is_longer_than_the_card_wait() {
    for name in [
        "python:run_online",
        "python:ask_user_for_secret",
        "skills:write",
        "skills:run",
    ] {
        assert!(
            crate::ipc::registry::client_timeout(name) > crate::ipc::CARD_WAIT,
            "{name}"
        );
    }
}

/// Only the plugin route names the tool call (session and call together), by the id the app
/// bound it to and never the one the request presented; the other routes have none, so a card
/// raised for their call is shown by what the pane can tell.
#[test]
fn only_the_plugin_route_carries_a_tool_call_id() {
    let tool_call = |c: Call| c.chat_routed().map(|routed| routed.tool_call).unwrap();
    let plugin = call(false, |a, _| {
        a.running("ses_abc", "call-1");
        json!({SESSION_ARG: "ses_abc", CALL_ARG: "call-1", "code": "print(1)", "secrets": "A_TOKEN", CHAT_KEY_ARG: a.keys.agent})
    });
    assert_eq!(tool_call(plugin).as_deref(), Some("row:call-1"));
    let mcp = call(
        true,
        |a, _| json!({"chat": "chat-a", CHAT_KEY_ARG: a.keys.agent}),
    );
    assert_eq!(tool_call(mcp), None);
    // a call id with no session is nobody's
    let stray = call(
        true,
        |a, _| json!({"chat": "chat-a", CALL_ARG: "call-1", CHAT_KEY_ARG: a.keys.agent}),
    );
    assert_eq!(tool_call(stray), None);
}

#[test]
fn a_plugin_call_names_the_backends_session_and_the_app_finds_the_chat() {
    let c = call(false, |a, _| {
        a.running("ses_abc", "call-1");
        json!({SESSION_ARG: "ses_abc", CALL_ARG: "call-1", "code": "print(1)", "secrets": "A_TOKEN", CHAT_KEY_ARG: a.keys.agent})
    });
    assert_eq!(c.chat().unwrap().id(), "chat-a");
    // another chat's key does not open a session that is not its chat's
    let c = call(false, |a, b| {
        a.running("ses_abc", "call-1");
        json!({SESSION_ARG: "ses_abc", CALL_ARG: "call-1", "code": "print(1)", "secrets": "A_TOKEN", CHAT_KEY_ARG: b.keys.agent})
    });
    assert_eq!(refused(&c).code, ErrorCode::NotFound);
    let c = call(
        false,
        |a, _| json!({SESSION_ARG: "ses_unknown", CALL_ARG: "call-1", "code": "print(1)", "secrets": "A_TOKEN", CHAT_KEY_ARG: a.keys.agent}),
    );
    assert_eq!(refused(&c).code, ErrorCode::NotFound);
}

/// ADR 2026-12-02, D6: one server runs every chat, so a plugin call is also bound to a tool part
/// the app's own event stream showed running for that session, and spent.
#[test]
fn a_plugin_call_with_no_running_tool_part_for_its_call_id_is_refused() {
    // B's session and key, with no running part at all (a shell command has none to present)
    let c = call_from(
        testkit::OTHER_AGENT_PEER,
        false,
        |_, b| json!({SESSION_ARG: "ses_b", CALL_ARG: "call-7", "code": "print(1)", "secrets": "A_TOKEN", CHAT_KEY_ARG: b.keys.agent}),
    );
    // F2: its own words, not a wrong key's, so the plugin's tool can say "try again"
    let e = refused(&c);
    assert_eq!(e.code, ErrorCode::Unavailable);
    assert_eq!(
        e.message,
        "Writer could not match this call to a running tool call; try again"
    );
    assert_eq!(e.message, PLUGIN_CALL_UNMATCHED);
    // a call id that was never given
    let c = call_from(testkit::OTHER_AGENT_PEER, false, |_, b| {
        b.running("ses_b", "call-7");
        json!({SESSION_ARG: "ses_b", CHAT_KEY_ARG: b.keys.agent})
    });
    assert_eq!(refused(&c).code, ErrorCode::NotFound);
    // another call id than the one that runs
    let c = call_from(testkit::OTHER_AGENT_PEER, false, |_, b| {
        b.running("ses_b", "call-7");
        json!({SESSION_ARG: "ses_b", CALL_ARG: "call-8", "code": "print(1)", "secrets": "A_TOKEN", CHAT_KEY_ARG: b.keys.agent})
    });
    assert_eq!(refused(&c).message, PLUGIN_CALL_UNMATCHED);
}

/// F1 and G1: the call is bound to the tool and the input the model asked for, recomputed by the
/// app from the request itself, whatever the client says.
#[test]
fn a_request_with_the_digest_of_bs_part_but_a_different_code_is_refused() {
    // B's part runs `print(1)` with A_TOKEN; the request asks for `print(2)` under the same call id
    let c = call_from(testkit::OTHER_AGENT_PEER, false, |_, b| {
        b.running("ses_b", "call-7");
        json!({SESSION_ARG: "ses_b", CALL_ARG: "call-7", "code": "print(2)", "secrets": "A_TOKEN",
               CHAT_KEY_ARG: b.keys.agent,
               // whatever digest the client claims (the old reserved fields) is not read
               "call_digest": digest(), "call_tool": TOOL})
    });
    assert_eq!(refused(&c).message, PLUGIN_CALL_UNMATCHED);
    // the same request with B's own code is served
    let c = call_from(testkit::OTHER_AGENT_PEER, false, |_, b| {
        b.running("ses_b", "call-7");
        json!({SESSION_ARG: "ses_b", CALL_ARG: "call-7", "code": "print(1)", "secrets": "A_TOKEN",
               CHAT_KEY_ARG: b.keys.agent})
    });
    assert_eq!(c.chat().unwrap().id(), "chat-b");
}

#[test]
fn a_running_call_with_input_x_serves_neither_another_tool_nor_the_same_tool_with_input_y() {
    let skill =
        |call: &Chat| call.running_tool("ses_b", "call-7", &SKILL, &json!({"skill": "demo"}));
    // another tool (the request's command is the run one), whatever its arguments
    let c = call_from(testkit::OTHER_AGENT_PEER, false, |_, b| {
        skill(b);
        json!({SESSION_ARG: "ses_b", CALL_ARG: "call-7", "code": "print(1)", "secrets": "A_TOKEN",
               "skill": "demo", CHAT_KEY_ARG: b.keys.agent})
    });
    assert_eq!(refused(&c).message, PLUGIN_CALL_UNMATCHED);
    // the same tool with input Y
    let mut c = call_from(testkit::OTHER_AGENT_PEER, false, |_, b| {
        skill(b);
        json!({SESSION_ARG: "ses_b", CALL_ARG: "call-7", "skill": "other", CHAT_KEY_ARG: b.keys.agent})
    });
    c.command = COMMANDS[1].endpoint;
    assert_eq!(refused(&c).message, PLUGIN_CALL_UNMATCHED);
    // the same tool with input X is the one that is served
    let mut c = call_from(testkit::OTHER_AGENT_PEER, false, |_, b| {
        skill(b);
        json!({SESSION_ARG: "ses_b", CALL_ARG: "call-7", "skill": "demo", CHAT_KEY_ARG: b.keys.agent})
    });
    c.command = COMMANDS[1].endpoint;
    assert_eq!(c.chat().unwrap().id(), "chat-b");
    // a command that is no chat-bound tool's has no digest and is not served
    let mut c = call_from(testkit::OTHER_AGENT_PEER, false, |_, b| {
        b.running("ses_b", "call-7");
        json!({SESSION_ARG: "ses_b", CALL_ARG: "call-7", CHAT_KEY_ARG: b.keys.agent})
    });
    c.command = COMMANDS[2].endpoint;
    assert_eq!(refused(&c).message, PLUGIN_CALL_UNMATCHED);
}

#[test]
fn a_running_plugin_call_is_served_once_and_the_second_is_refused() {
    let dir = launcher_file();
    let root = tempfile::tempdir().unwrap().keep().canonicalize().unwrap();
    let (a, b) = (chat("chat-a", &root, false), chat("chat-b", &root, false));
    b.running("ses_b", "call-7");
    let key = b.keys.agent.clone();
    let host: Arc<dyn Host> = Arc::new(App {
        a,
        b,
        identity: None,
    });
    let make = || {
        make_call(
            host.clone(),
            root.clone(),
            COMMAND,
            testkit::peer(Some(testkit::OTHER_AGENT_PEER), &dir),
            json!({SESSION_ARG: "ses_b", CALL_ARG: "call-7", "code": "print(1)", "secrets": "A_TOKEN", CHAT_KEY_ARG: key}),
        )
    };
    assert_eq!(make().chat().unwrap().id(), "chat-b");
    assert_eq!(
        refused(&make()).message,
        PLUGIN_CALL_UNMATCHED,
        "one use per call id"
    );
}

#[test]
fn a_running_part_of_another_session_does_not_authorise_b() {
    // A's session has `call-1` running; B presents that id with its own session and key
    let c = call_from(testkit::OTHER_AGENT_PEER, false, |a, b| {
        a.running("ses_abc", "call-1");
        json!({SESSION_ARG: "ses_b", CALL_ARG: "call-1", "code": "print(1)", "secrets": "A_TOKEN", CHAT_KEY_ARG: b.keys.agent})
    });
    assert_eq!(refused(&c).message, PLUGIN_CALL_UNMATCHED);
}

/// D6: a plugin `skill_create` whose `files` map rides as a map on the wire matches the running
/// tool part whose input carries the same files as the JSON string the tool schema declares.
#[test]
fn a_plugin_skill_write_with_files_is_served_once_from_its_json_string_part() {
    let dir = launcher_file();
    let root = tempfile::tempdir().unwrap().keep().canonicalize().unwrap();
    let (a, b) = (chat("chat-a", &root, false), chat("chat-b", &root, false));
    let endpoint = super::registry::Registry::new(crate::features::ipc_commands())
        .find("skills:write")
        .expect("skills:write is registered");
    let binding = endpoint
        .descriptor()
        .tools
        .iter()
        .find(|b| b.tool == "skill_create")
        .expect("skill_create binding");
    b.running_tool(
        "ses_b",
        "call-7",
        binding,
        &json!({
            "name": "demo",
            "description": "does a thing",
            "body": "# Demo",
            "files": "{\"scripts/run.py\":\"print(1)\"}",
        }),
    );
    let key = b.keys.agent.clone().unwrap();
    let host: Arc<dyn Host> = Arc::new(App {
        a,
        b,
        identity: None,
    });
    let make = || {
        let mut args = json!({
            SESSION_ARG: "ses_b", CALL_ARG: "call-7", CHAT_KEY_ARG: key,
            "tool": "skill_create",
            "name": "demo",
            "description": "does a thing",
            "body": "# Demo",
            "files": {"scripts/run.py": "print(1)"},
        });
        let routing = super::registry::take_routing(&mut args);
        Call {
            host: host.clone(),
            vault: Some(Vault {
                root: root.clone(),
                open: true,
            }),
            args: super::protocol::to_wire(&args).unwrap(),
            command: endpoint,
            routing,
            origin: testkit::peer(Some(testkit::OTHER_AGENT_PEER), &dir).into(),
            wanted: Default::default(),
        }
    };
    assert_eq!(make().chat().unwrap().id(), "chat-b");
    assert_eq!(
        refused(&make()).message,
        PLUGIN_CALL_UNMATCHED,
        "one use per call id"
    );
}

/// A refusal elsewhere (the vault, the route) never spends the call.
#[test]
fn a_call_refused_for_another_reason_is_not_spent() {
    let dir = launcher_file();
    let root = tempfile::tempdir().unwrap().keep().canonicalize().unwrap();
    let (a, b) = (chat("chat-a", &root, false), chat("chat-b", &root, false));
    b.running("ses_b", "call-7");
    let key = b.keys.agent.clone();
    let host: Arc<dyn Host> = Arc::new(App {
        a,
        b,
        identity: None,
    });
    let mk = |peer: u32| {
        make_call(
            host.clone(),
            root.clone(),
            COMMAND,
            testkit::peer(Some(peer), &dir),
            json!({SESSION_ARG: "ses_b", CALL_ARG: "call-7", "code": "print(1)", "secrets": "A_TOKEN", CHAT_KEY_ARG: key}),
        )
    };
    // a process outside B's tree is refused before the call is looked at
    assert!(mk(testkit::OUTSIDER).chat().is_err());
    assert_eq!(mk(testkit::OTHER_AGENT_PEER).chat().unwrap().id(), "chat-b");
}

/// There is no "the chat whose turn is running": nothing that names a chat, or two names, is
/// refused, whatever key it carries.
#[test]
fn a_call_that_names_no_chat_or_two_is_refused() {
    let none = call(true, |a, _| json!({CHAT_KEY_ARG: a.keys.agent}));
    assert_eq!(refused(&none).code, ErrorCode::NotFound);
    let empty = call(
        true,
        |a, _| json!({"chat": "", SESSION_ARG: "", CHAT_KEY_ARG: a.keys.agent}),
    );
    assert_eq!(refused(&empty).code, ErrorCode::NotFound);
    let both = call(
        true,
        |a, _| json!({"chat": "chat-a", SESSION_ARG: "ses_abc", CHAT_KEY_ARG: a.keys.agent}),
    );
    assert_eq!(refused(&both).code, ErrorCode::NotFound);
}

#[test]
fn the_routing_is_the_envelope_and_reserved_keys_in_arguments_open_nothing() {
    let root = tempfile::tempdir().unwrap().keep().canonicalize().unwrap();
    let (a, b) = (chat("chat-a", &root, true), chat("chat-b", &root, true));
    let key = a.keys.agent.clone().unwrap();
    let host: Arc<dyn Host> = Arc::new(App {
        a,
        b,
        identity: None,
    });
    let dir = launcher_file();
    let peer = testkit::peer(Some(testkit::AGENT_PEER), &dir);
    let c = Call {
        host,
        vault: Some(Vault {
            root: root.clone(),
            open: true,
        }),
        routing: Routing::default(),
        args: super::protocol::to_wire(&json!({
            "chat": "chat-a", CHAT_KEY_ARG: key, SESSION_ARG: "ses_abc", CALL_ARG: "call-1", "x": 1
        }))
        .unwrap(),
        command: COMMAND.endpoint,
        origin: peer.into(),
        wanted: Default::default(),
    };
    assert_eq!(
        refused(&c).code,
        ErrorCode::NotFound,
        "args are not routing"
    );
}

/// ADR 2026-12-02, D5: the key is a second factor. The call must come from the process tree of the
/// chat's own backend, by the process its route belongs to.
#[test]
fn an_agent_peer_of_chat_b_is_served_for_b_and_a_shell_command_of_a_is_not() {
    // B's own MCP server (a child of B's backend, running the launcher) with B's key
    let own = call_from(
        testkit::OTHER_AGENT_PEER,
        true,
        |_, b| json!({"chat": "chat-b", CHAT_KEY_ARG: b.keys.agent}),
    );
    assert_eq!(own.chat().unwrap().id(), "chat-b");
    // A's shell command with B's id and B's keys (read from B's files or environment): refused
    for key in [
        |b: &Chat| b.keys.agent.clone().unwrap(),
        |b: &Chat| b.keys.shell.clone(),
    ] {
        for peer in [testkit::SHELL_PEER, testkit::AGENT_PEER] {
            let c = call_from(
                peer,
                true,
                |_, b| json!({"chat": "chat-b", CHAT_KEY_ARG: key(b)}),
            );
            let e = refused(&c);
            assert_eq!(e.code, ErrorCode::NotFound);
            assert_eq!(e.message, "this chat has no running agent");
        }
    }
    // B's own shell command with B's shell key is served, with the agent key it is not
    let shell = call_from(
        testkit::OTHER_SHELL_PEER,
        true,
        |_, b| json!({"chat": "chat-b", CHAT_KEY_ARG: b.keys.shell}),
    );
    assert_eq!(shell.chat().unwrap().id(), "chat-b");
    let wrong_route = call_from(
        testkit::OTHER_SHELL_PEER,
        true,
        |_, b| json!({"chat": "chat-b", CHAT_KEY_ARG: b.keys.agent}),
    );
    assert_eq!(refused(&wrong_route).code, ErrorCode::NotFound);
}

#[test]
fn a_process_outside_every_chats_tree_and_an_unreadable_one_are_refused_whatever_they_hold() {
    for peer in [testkit::OUTSIDER, 9999] {
        let c = call_from(
            peer,
            true,
            |a, _| json!({"chat": "chat-a", CHAT_KEY_ARG: a.keys.agent}),
        );
        assert_eq!(refused(&c).code, ErrorCode::NotFound, "{peer}");
    }
    // no pid from the socket, no launcher known, and a table that cannot answer: refused
    let dir = launcher_file();
    let args = |a: &Chat, _: &Chat| json!({"chat": "chat-a", CHAT_KEY_ARG: a.keys.agent});
    let no_pid = call_with(testkit::peer(None, &dir), true, args);
    assert_eq!(refused(&no_pid).code, ErrorCode::NotFound);
    let mut p = testkit::peer(Some(testkit::AGENT_PEER), &dir);
    p.launcher = None;
    assert_eq!(refused(&call_with(p, true, args)).code, ErrorCode::NotFound);
    let mut p = testkit::peer(Some(testkit::SHELL_PEER), &dir);
    p.procs = Arc::new(testkit::Table::default());
    assert_eq!(refused(&call_with(p, true, args)).code, ErrorCode::NotFound);
}

/// While the agent's MCP server is still connecting, a shell call is told to wait, and when it is
/// connected for good it is told to call the tool.
#[test]
fn a_shell_call_while_the_tools_are_starting_is_told_to_try_again() {
    let dir = launcher_file();
    let peer = testkit::peer(Some(testkit::SHELL_PEER), &dir);
    let args = |a: &Chat, _: &Chat| json!({"chat": "chat-a", CHAT_KEY_ARG: a.keys.shell});
    let c = call_with(peer.clone(), false, args);
    let e = refused(&c);
    assert!(e.message.contains("call the tool"), "{}", e.message);
    // the same chat, now starting
    let root = tempfile::tempdir().unwrap().keep().canonicalize().unwrap();
    let a = chat("chat-a", &root, false);
    a.starting.store(true, Ordering::SeqCst);
    let b = chat("chat-b", &root, false);
    let key = a.keys.shell.clone();
    let host: Arc<dyn Host> = Arc::new(App {
        a,
        b,
        identity: None,
    });
    let c = make_call(
        host,
        root,
        COMMAND,
        peer.clone(),
        json!({"chat": "chat-a", CHAT_KEY_ARG: key}),
    );
    let e = refused(&c);
    assert_eq!(e.code, ErrorCode::Unavailable);
    assert_eq!(e.message, super::registry::TOOLS_STARTING);
}

/// The route a standing "Always allow" is judged by (`chat_routed`) is the route of a REAL peer:
/// the Agent route needs the agent's own process, so a shell command can never reach it with any
/// key, and what it does reach is the Shell route, which Always allow never covers.
#[test]
fn always_allow_is_judged_by_the_route_of_the_real_peer() {
    let routed = |peer: u32, key: fn(&Chat) -> String| {
        call_from(
            peer,
            true,
            move |a, _| json!({"chat": "chat-a", CHAT_KEY_ARG: key(a)}),
        )
        .chat_routed()
        .map(|routed| routed.route)
    };
    assert_eq!(
        routed(testkit::AGENT_PEER, |a| a.keys.agent.clone().unwrap()),
        Ok(ToolRoute::Agent)
    );
    assert_eq!(
        routed(testkit::SHELL_PEER, |a| a.keys.shell.clone()),
        Ok(ToolRoute::Shell)
    );
    // a shell command holding the agent's key (read from the server's config) is not the agent
    assert!(routed(testkit::SHELL_PEER, |a| a.keys.agent.clone().unwrap()).is_err());
}

/// ADR 2026-12-15: a tool Writer serves in-process is the chat whose channel carried it. No key,
/// no peer process: what the request's arguments say of a chat or a key changes nothing, a chat
/// that is gone or of another vault is refused, and the route is the agent's with the CLI's
/// tool-use id.
#[test]
fn an_in_app_call_is_its_own_chats_whatever_its_arguments_say() {
    use super::registry::{InAppCaller, Origin};
    let in_app = |chat: &str| {
        Origin::InApp(InAppCaller {
            chat: chat.into(),
            tool_call: Some("toolu_1".into()),
        })
    };
    // the shell route open or not, and with B's id and B's key in the arguments: A's call
    for shell_open in [false, true] {
        let c = call_with(
            in_app("chat-a"),
            shell_open,
            |_, b| json!({"chat": "chat-b", SESSION_ARG: "ses_b", CHAT_KEY_ARG: b.keys.shell}),
        );
        let routed = c.chat_routed().unwrap();
        assert_eq!(routed.chat.id(), "chat-a");
        assert_eq!(routed.route, ToolRoute::Agent);
        assert_eq!(routed.tool_call.as_deref(), Some("toolu_1"));
    }
    let gone = call_with(in_app("chat-zz"), false, |_, _| json!({}));
    assert_eq!(refused(&gone).code, ErrorCode::NotFound);
    let mut elsewhere = call_with(in_app("chat-a"), false, |_, _| json!({}));
    elsewhere.vault = Some(Vault {
        root: tempfile::tempdir().unwrap().keep().canonicalize().unwrap(),
        open: true,
    });
    assert_eq!(refused(&elsewhere).code, ErrorCode::NotFound);
}

/// What a command that opens a card does on any route (ADR 2026-12-02, addendum D8): resolve the
/// chat once, wait on the card on the async side, and take the answer in the same call. The tool
/// call it reports is the one the route carried.
async fn wait_on_a_card(call: Call) -> (Option<String>, crate::ipc::Waited, Duration) {
    let started = std::time::Instant::now();
    let crate::ipc::Routed {
        chat, tool_call, ..
    } = call.chat_routed().unwrap();
    let waiter = chat.wait_card("card-1", "test", tool_call.clone());
    let waited = waiter.wait(Duration::from_secs(5)).await;
    (tool_call, waited, started.elapsed())
}

fn waits_for_the_answer(c: Call, expect_call: Option<&str>) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (tool_call, waited, took) = rt.block_on(wait_on_a_card(c));
    assert_eq!(tool_call.as_deref(), expect_call);
    assert_eq!(
        waited,
        crate::ipc::Waited::Answered(crate::ipc::CardAnswer::Approved)
    );
    assert!(
        took >= Duration::from_millis(50),
        "the call waited: {took:?}"
    );
}

/// The agent's own tool (Writer's MCP server): the call waits for the user's answer and has no
/// tool call id.
#[test]
fn a_call_on_the_mcp_route_waits_for_the_answer() {
    let c = call(false, |a, _| {
        *a.approve_after.lock().unwrap() = Some(Duration::from_millis(60));
        json!({"chat": "chat-a", CHAT_KEY_ARG: a.keys.agent})
    });
    waits_for_the_answer(c, None);
}

/// OpenCode's plugin tool: the same wait, with the tool call the card is shown under.
#[test]
fn a_call_on_the_plugin_route_waits_for_the_answer_under_its_tool_call() {
    let c = call(false, |a, _| {
        *a.approve_after.lock().unwrap() = Some(Duration::from_millis(60));
        a.running("ses_abc", "call-1");
        json!({SESSION_ARG: "ses_abc", CALL_ARG: "call-1", "code": "print(1)", "secrets": "A_TOKEN", CHAT_KEY_ARG: a.keys.agent})
    });
    waits_for_the_answer(c, Some("row:call-1"));
}

/// The shell's `writer` command (the third route): the same wait.
#[test]
fn a_call_on_the_shell_route_waits_for_the_answer() {
    let c = call_from(testkit::AGENT_PEER, true, |a, _| {
        *a.approve_after.lock().unwrap() = Some(Duration::from_millis(60));
        json!({"chat": "chat-a", CHAT_KEY_ARG: a.keys.shell})
    });
    waits_for_the_answer(c, None);
}
