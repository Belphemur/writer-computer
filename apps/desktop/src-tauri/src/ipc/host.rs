//! What the socket's commands need from the running app, as one narrow port. The Tauri glue
//! (`commands/ipc.rs`) implements it over the `AppHandle` and the windows; the tests implement it
//! with a fake. Nothing in `ipc/` names a Tauri type.

use super::card_wait::CardWaiter;
use super::protocol::IpcError;
use serde_json::Value;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait Host: Send + Sync + 'static {
    fn app_version(&self) -> String;
    /// The canonical roots of the vaults that have a window.
    fn open_vaults(&self) -> Vec<PathBuf>;
    /// Is the built-in feature `id` usable right now (on, not failed, not in safe mode)?
    fn feature_live(&self, id: &str) -> bool;
    /// What this launch turned off by itself (safe mode, a crash). Nothing where it does not apply.
    fn feature_recovery(&self) -> crate::features::runtime::Recovery {
        Default::default()
    }
    /// What the person should know about this host, one sentence each (`host.info`): it is looked at
    /// now, and what changed under the host is put right. Blocking.
    fn warnings(&self) -> Vec<String> {
        Vec::new()
    }
    /// A command's task panicked: mark the feature that contributed it (if any) as failed, like
    /// any other feature boundary (`features::guard`).
    fn command_panicked(&self, feature: Option<&'static str>);
    /// Open the vault's window when it has none, and bring it to the front when `focus`.
    fn open_vault_window<'a>(
        &'a self,
        root: &'a Path,
        focus: bool,
    ) -> BoxFuture<'a, Result<(), IpcError>>;
    /// Ask the vault's window to do `topic` with `payload` and wait for its answer. The window
    /// answers through the registered web handler for the topic
    /// (`src/lib/ipc-requests.ts`); a window that is not ready yet is waited for.
    fn ask_window<'a>(
        &'a self,
        root: &'a Path,
        topic: &'a str,
        payload: Value,
    ) -> BoxFuture<'a, Result<Value, IpcError>>;
    /// The secrets store (the one Keychain document), for the commands that hand a value to a
    /// consumer. `None` where the host has none (a test host). Reads the keyring: call from
    /// blocking code.
    fn secrets(&self) -> Option<&crate::plugin_secrets::PluginSecrets> {
        None
    }
    /// Secret names (`features.<id>.<key>`) that live built-in features declare for the control
    /// channel's `secrets.*` commands (`SPECs/server-mode-spec.md` §4.3, §5.4). Empty on the
    /// desktop and on a host with no declarations yet.
    fn declared_host_secrets(&self) -> Vec<String> {
        Vec::new()
    }
    /// The user's folder choices (writable beyond Writer's list, sockets), which a run's folders
    /// are resolved with; none where the host has no store or it cannot be read (the strictest
    /// answer). Reads the keyring the first time: call from blocking code.
    fn folder_choices(&self) -> crate::pysandbox::grants::Choices {
        self.secrets()
            .and_then(|s| s.folder_choices().ok())
            .unwrap_or_default()
    }
    /// Writer's app data folder, where the Python engine keeps its runs and environments. `None`
    /// where the host has none (a test host).
    fn data_dir(&self) -> Option<PathBuf> {
        None
    }
    /// The host's resolved spawn identity (`None` on the desktop and on a bare-machine
    /// `writer serve`: children run as the caller). The one value `ServeHost` resolved at start
    /// is answered by every control command, never recomputed per call.
    fn spawn_identity(&self) -> Option<crate::spawn_identity::SpawnIdentity> {
        None
    }
    /// An engine for online Python runs, when the host has one to give (a test's fake). `None`:
    /// the command builds this machine's from [`Host::data_dir`].
    fn python_engine(&self) -> Option<std::sync::Arc<crate::pysandbox::Engine>> {
        None
    }
    /// The Python feature's spawner (its owning scope), which owns an in-app run's processes so
    /// stopping the feature, closing the vault or quitting kills them. `None` while the feature is
    /// not started: such a run is refused, never run unowned.
    fn python_spawner(&self) -> Option<crate::features::scope::Spawner> {
        None
    }
    /// The app's points (`features::points`): what a command asks of the features that extend
    /// one, without naming them. `None` where the host has none (a test host).
    fn points(&self) -> Option<crate::features::points::Points> {
        None
    }
    /// The live chat `chat_id`, for a request that comes from the chat's own MCP server (a request
    /// for a secret). `None` when there is no such chat or it has no live session.
    fn chat(&self, _chat_id: &str) -> Option<std::sync::Arc<dyn ChatHandle>> {
        None
    }
    /// Waits for the plugin call `call` of `session` to show in its backend's stream (see
    /// [`ChatHandle::plugin_call_ready`]); nothing for a session of no live chat.
    fn wait_plugin_call<'a>(
        &'a self,
        session: &'a str,
        call: &'a str,
        presented: Option<(&'a str, &'a str)>,
    ) -> BoxFuture<'a, ()> {
        match self.chat_for_session(session) {
            Some(chat) => {
                Box::pin(async move { chat.plugin_call_ready(session, call, presented).await })
            }
            None => Box::pin(async {}),
        }
    }
    /// The live chat whose backend session is `session` (OpenCode's own id, which the plugin tool
    /// of that server sends: its context carries the session, not the chat). `None` when no live
    /// chat has it.
    fn chat_for_session(&self, _session: &str) -> Option<std::sync::Arc<dyn ChatHandle>> {
        None
    }
    /// Route a feature control command (`gateway.*`) through the feature registry
    /// (`features::control_call`). `None` on a host without a feature that handles it.
    fn control_call(
        &self,
        _command: &str,
        _args: &crate::control::protocol::ControlArgs,
    ) -> Option<Result<Value, IpcError>> {
        None
    }
    /// Secret names a host agent chat asked for and the host has not answered yet (names only):
    /// accepted by `secrets.put`/`secrets.list` beside the declared host secrets.
    fn pending_secret_names(&self) -> Vec<String> {
        Vec::new()
    }
    /// Every pending host agent secret request for `name`: `(chat_id, request_id, project)`
    /// sorted (the agent grant's scope for each waiting chat).
    fn pending_secret_targets(&self, _name: &str) -> Vec<(String, String, Option<String>)> {
        Vec::new()
    }
    /// Answer the pending host agent secret request `name` (the value was already stored).
    fn answer_agent_secret(&self, _name: &str) -> bool {
        false
    }
    /// The host's chat session store for control follow/ownership/actions (`None` when no host
    /// agent feature is live): the gateway's `AgentSessions`, ensured lazily on demand.
    fn control_chat_sessions(
        &self,
    ) -> Option<std::sync::Arc<crate::agent::session::AgentSessions>> {
        None
    }
    /// The host's chat session store when there is one; asking never builds it (`None`: no chat ran
    /// here yet). For a question about what runs now.
    fn existing_chat_sessions(
        &self,
    ) -> Option<std::sync::Arc<crate::agent::session::AgentSessions>> {
        None
    }
    /// The desktop keeps this server: its update is over and will not go back (`host.accept`).
    fn accepted(&self) {}
    /// The files the paired desktop of this call brings for a message (`chat.file.put`): its
    /// connection's own. `None` off the control channel.
    fn uploads(&self) -> Option<std::sync::Arc<crate::control::uploads::Uploads>> {
        None
    }
    /// The workspace state of window `label`, for the host control channel's own-write marks.
    fn host_workspace_state(
        &self,
        _label: &str,
    ) -> Option<std::sync::Arc<crate::state::WorkspaceState>> {
        None
    }
    /// The composition-root host port (the `features::host::Host` of the headless host), for
    /// control handoff summaries that ask the chat's backend for one-shot output. `None` on a
    /// test host and on the desktop.
    fn feature_host(&self) -> Option<std::sync::Arc<dyn crate::features::host::Host>> {
        None
    }
}

/// An online run that wants secrets, as the app observed it: what the approval card shows and what
/// a one-shot ticket is tied to.
pub struct RunApproval<'a> {
    pub names: &'a [String],
    /// The folders of the home folder the run reads (ADR 2026-12-04), resolved by the run: the real
    /// folder and its mode, sorted. Shown on the card (with the declared name when it was a link),
    /// and part of what "Allow for this chat" is keyed on. A run with any is never allowed
    /// project-wide.
    pub folders: &'a [crate::pysandbox::grants::Folder],
    /// The run has the network (false: a run of folders alone).
    pub online: bool,
    /// The hash of the script, requirements, names and staged file contents (`call_digest`),
    /// computed by the app.
    pub digest: &'a str,
    /// The call as the card shows it, in the tool's own argument shape (`code`, `dependencies`,
    /// `files`, `timeout`, `secrets`).
    pub input: Value,
    /// How the call reached the socket (the card says when it came by the shell). No standing
    /// approval covers a run that names a secret, on any route; the route is a second guard.
    pub route: ToolRoute,
    /// The backend's id of the tool call, when the route knows it (OpenCode's plugin call): a run
    /// that an allowance covers is shown under that call. `None` on the routes that do not carry it.
    pub tool_call: Option<String>,
    /// The call owns the approval it waited for (its second pass, or its continuation after the
    /// wait): only an owner may spend a ticket that a waiting call took.
    pub owner: bool,
    /// What the run is also given (decided 2026-12-17): one fixed row each on the card (the chat's
    /// saved tool results, its temp folder), never part of the key, the digest, a ticket or an
    /// allowance.
    pub info: crate::pysandbox::grants::InfoRows,
}

/// What the app decided about an online run.
pub enum Approval {
    /// Approved. `read_only` is the real folders (`~/a/b`) the user made read-only on the card,
    /// stricter than the run asked: the run applies them before it starts. `sockets` is the real
    /// folders that had unix sockets allowed when the user approved (the snapshot): a folder
    /// allowed sockets since is refused by the run.
    Granted {
        read_only: Vec<String>,
        sockets: Vec<String>,
    },
    /// A card is open; the call waits on it.
    Waiting(CardWaiter),
    /// The user approved this request and a call that waited on the card holds the approval (its
    /// continuation runs it): this call spends nothing and is told so.
    Held,
}

/// How a chat-bound call reached the socket, told by which of the chat's keys it carried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolRoute {
    /// The agent's own tool: Writer's MCP server, or the backend's plugin.
    Agent,
    /// A `writer` command typed in the shell the agent runs.
    Shell,
}

impl ToolRoute {
    /// The longest a call on this route may take before the backend gives up on it, when Writer has
    /// to answer inside it: a shell command's limit. The agent's own tools have none to respect.
    pub fn tool_limit(self) -> Option<std::time::Duration> {
        match self {
            ToolRoute::Agent => None,
            ToolRoute::Shell => Some(super::card_wait::SHELL_TOOL_LIMIT),
        }
    }
}

/// One of a chat's places for a run in flight, held from the run's start to its end. Its token is
/// what Stop, the chat's end, its window and its vault fire; dropping the lease gives the place
/// back, however the run ended (it answered, failed, was stopped or its caller went away).
pub struct RunLease {
    pub token: crate::features::scope::CancelToken,
    release: Option<Box<dyn FnOnce() + Send>>,
}

impl RunLease {
    /// A lease on `token`; `release` runs once when it is dropped.
    pub fn new(
        token: crate::features::scope::CancelToken,
        release: impl FnOnce() + Send + 'static,
    ) -> RunLease {
        RunLease {
            token,
            release: Some(Box::new(release)),
        }
    }
}

impl Drop for RunLease {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            release();
        }
    }
}

/// What the socket's commands may do to one chat: nothing that carries a value.
pub trait ChatHandle: Send + Sync {
    /// The chat's id, as the card in its pane knows it: what a ticket for a skill write or run is
    /// bound to.
    fn id(&self) -> String;
    /// The chat's working folder (canonical): the project its approvals are kept for.
    fn project(&self) -> PathBuf;
    /// The vault the chat belongs to (canonical): a request for another vault is refused.
    fn root(&self) -> PathBuf;
    /// The folder where the chat's agent saved its large tool results for its current session,
    /// under `home` (`Session::saved_results`): a script of this chat may read it
    /// (`pysandbox::grants::Reading`). The default, for a chat whose agent saves none, is `None`.
    fn agent_results(&self, _home: &std::path::Path) -> Option<PathBuf> {
        None
    }
    /// The chat's temp folder (ADR 2026-12-17), made and owned by the chat's session for its life
    /// (`Session::temp_root`): a run of this chat gets it as its `TMPDIR`. The default, for a chat
    /// that has none, is `None` (the run's temp is its own).
    fn temp_root(&self) -> Option<crate::pysandbox::chat_tmp::TempRoot> {
        None
    }
    /// Writer's own approval of an online run that uses `run.names`: [`Approval::Granted`] when the
    /// values may be read now (an allowance covers them, or a one-shot ticket for this exact call
    /// was consumed); [`Approval::Waiting`] when a card is open (or was just opened) and the call
    /// waits on it, the waiter made in the same step the card was made. Decided in the app,
    /// whatever the backend's permission mode. A chat that is not live is an error, before any
    /// approval is looked at.
    fn approve_run(&self, run: &RunApproval) -> Result<Approval, String>;
    /// Opens one card in the chat asking the user for the secrets in `rows` (one row each, at most
    /// one open request: it replaces the chat's open one). Takes one slot of the chat's limits,
    /// whatever the rows. The call waits on the returned waiter for the card's close.
    fn ask_secrets(&self, rows: &[crate::ipc::SecretRow]) -> Result<CardWaiter, String>;
    /// A wait on a card a feature raised (a skill's review, by its id, for the call of `command`),
    /// registered now. Tells the pane which card the running call waits on (`card-waiting`, with
    /// the command and the tool call when the route knows it) so it is pinned while the call has no result yet. The card's answer reaches the
    /// waiter through the one path that answers cards (`AgentSessions::review_closed`).
    fn wait_card(&self, card: &str, command: &str, tool_call: Option<String>) -> CardWaiter;
    /// The chat tells its agent, as a note with its next message, that an approved run began after
    /// the call that asked for it had ended (its output was lost: [`super::LateRun`]). The default,
    /// for a chat with nobody to tell, does nothing.
    fn note_run_lost(&self) {}
    /// The agent hears `text` as the outcome of a call that answered "still waiting" (a skill
    /// written or a run finished after the user's late approval, a refusal): a message of its own
    /// on an idle chat, with the next message of a turn that runs. The default does nothing.
    fn note_late(&self, _text: String) {}
    /// Hears what one call of a tool of Writer's changes in the vault (`vault_writes::reported`), for
    /// the Changes card of the turn in which this handle was asked for: a call asks for its handle when
    /// it starts. The default, for a chat with no card of changes, hears nothing.
    fn ledger(&self) -> Option<Box<dyn crate::vault_writes::Ledger>> {
        None
    }
    /// Of the vault-relative paths `rels`, those Undo could not bring back once they are changed: a
    /// script's copy-back (ADR 2026-12-10) does not change them. The default refuses none.
    fn without_undo(&self, _rels: &[String]) -> Vec<String> {
        Vec::new()
    }
    /// A place for one run of this chat (a Python run, a skill's script), asked at its start and
    /// held to its end ([`RunLease`]): the token the chat's Stop, end, window and vault stop it by
    /// (a run whose chat already ended is refused), and one of the chat's few places at once
    /// ([`crate::agent::live_runs::MAX_RUNS_IN_FLIGHT`]; the refusal is a sentence the agent can
    /// act on). `None`: a chat with no such end (a test double); its runs end with their call or
    /// the Python feature.
    fn begin_run(&self) -> Result<Option<RunLease>, String> {
        Ok(None)
    }
    /// How long a call waits on a card of this chat: [`super::CARD_WAIT`]; a test host shortens it.
    fn card_wait(&self) -> std::time::Duration {
        super::CARD_WAIT
    }
    /// The time a call on `route` has before the backend gives up on it ([`ToolRoute::tool_limit`]);
    /// a test host sets its own.
    fn tool_limit(&self, route: ToolRoute) -> Option<std::time::Duration> {
        route.tool_limit()
    }
    /// One prompt for a secret's value that is not a request card: a skill's review card that
    /// names secrets not stored yet. Takes a slot of the same counters a request does (3 a turn,
    /// 10 a chat), and is refused with the words the agent reads once the chat is muted or over
    /// them. Counted when the card is created, not at each "Save…" the user presses.
    fn count_secret_prompt(&self) -> Result<(), String>;
    /// The record of a skill's approval that this chat holds in memory ("Allow for this chat" on the
    /// skill's card, ADR 2026-12-09), by the skill's key; `None` when the chat holds none. The
    /// default, for a chat that holds nothing, is `None`.
    fn skill_chat_allowance(&self, _key: &str) -> Option<crate::plugin_secrets::SkillRun> {
        None
    }
    /// Which route the key given to a process of this chat opens, or `None` for a key that is not
    /// the chat's (compared in constant time). The default, for a chat with no key, opens none.
    fn route_of_key(&self, _key: &str) -> Option<ToolRoute> {
        None
    }
    /// The pid of the chat's backend process (the `claude` process, or OpenCode's server): the root
    /// of the process tree a chat-bound call must come from (`peer`, ADR 2026-12-02 D5). `None`
    /// refuses every call: a chat that cannot say who its processes are is not reachable.
    fn backend_pid(&self) -> Option<u32> {
        None
    }
    /// May the plugin tool call `call` of the backend session `session` be served now? Only when
    /// the app's own event stream of that backend shows a running Writer tool part with exactly
    /// that call id in that session that was not served yet; it is spent by answering with the
    /// bound call's id as the pane's rows carry it (ADR 2026-12-02 D6), so a card the call
    /// raises names its own row. The default, for a chat whose backend has no plugin, serves none.
    fn serve_plugin_call(
        &self,
        _session: &str,
        _call: &str,
        _tool: &str,
        _digest: &str,
    ) -> Option<String> {
        None
    }
    /// Waits, without blocking a thread, for the backend's event stream to show the plugin call
    /// (its part, its input, its permission answered), for at most a moment. Decides nothing:
    /// [`ChatHandle::serve_plugin_call`] does. The default has nothing to wait for.
    fn plugin_call_ready<'a>(
        &'a self,
        _session: &'a str,
        _call: &'a str,
        _presented: Option<(&'a str, &'a str)>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
    /// How many levels below the backend process the agent's own tool process may sit: 1 (a direct
    /// child), unless the backend's plugin host adds levels (`ipc::peer::allowed`).
    fn agent_levels(&self) -> usize {
        1
    }
    /// Is the agent's MCP server still starting (undecided at `init`, inside its grace)? Then a
    /// shell call is told to try again, not told to call the tool.
    fn tools_starting(&self) -> bool {
        false
    }
    /// Is the shell the route of this chat's tools? Only while the agent has no MCP server of
    /// Writer's connected (ADR 2026-12-02): with it, a tool has one route, and a command typed in
    /// the shell is told to use the tool. The default, for a chat that has only the shell.
    fn shell_route_open(&self) -> bool {
        true
    }
}
