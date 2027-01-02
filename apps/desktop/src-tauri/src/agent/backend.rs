//! What differs between the agents a chat can run on, in one value per backend (spec
//! `SPECs/opencode-backend-spec.md` section 5): its id, how it names its tools and renders the
//! roles (the adapter, which also hands out the tool table) and everything that touches its
//! program ([`BackendOps`]: how a chat connects, how the program is found, the one-shot title
//! call, what is done when a chat is deleted). `Session` and `AgentSessions` ask a `Backend` and
//! name none.
//!
//! Claude is the one backend of the core ([`claude`]). Every other one reaches the agent through
//! the `agent.backends` provider point ([`super::api::BACKENDS`]): a feature answers it with its
//! own [`Backend`], so the agent never imports or names it, and with that feature off the point
//! has no answer and a chat of that backend says so.

use super::api::BACKEND_CLAUDE;
use super::binary::{self, AgentBinaryInfo};
use super::claude_adapter::ClaudeAdapter;
use super::claude_stream::{build_control_args, encode_models_request, parse_models};
use super::config_sync::{McpProbe, ProbeTarget, MCP_LIST_TIMEOUT};
use super::env;
use super::events::McpServerStatus;
use super::mcp_auth::{Begun, Failure, GivenNow, NotBegun, SignInAsk};
use super::mcp_menu::{Applies, SwitchSpec};
use super::mcp_servers::ReadServer;
use super::mcp_wiring::ToolsAdapter;
use super::roles::RoleAdapter;
use super::skills_wiring::SkillsAdapter;
use super::title::{ClaudeAsker, TitleAsker};
use super::tool_table::ToolTable;
use super::transport::{Transport, TransportInit};
use crate::features::scope::Spawner;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// One model of a backend's own list, as the model chip and Settings need it. Only these fields
/// cross: whatever else the program's answer carried (the account, ids, paths) is dropped when it
/// is parsed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct AgentModel {
    /// What is stored as the chat's model and passed as `--model`.
    pub id: String,
    /// The model an alias stands for right now (`opus` is `claude-opus-5-5`), when the program says.
    pub resolves_to: Option<String>,
    pub label: String,
    pub description: Option<String>,
    /// Does the model take an effort level? Absent from the program's answer means no.
    pub supports_effort: bool,
    /// The levels it takes, in the program's order (empty when it does not say).
    pub effort_levels: Vec<String>,
    /// Does the model read images, and PDFs? `None`: the program does not say. What a "no" means is
    /// `files::refuse_unreadable`.
    pub images: Option<bool>,
    pub pdfs: Option<bool>,
}

/// The model of `models` that `name` asks for: the listed id itself, else the alias the program
/// says resolves to it (`claude-opus-5-5` is `opus`), a context-size mark (`[1m]`) aside. The
/// `default` row is no alias. Twin of `modelOfId` in `features/agent/web/lib/live-models.ts`,
/// pinned by `shared/agent-model-vectors.json`.
pub fn model_named<'a>(models: &'a [AgentModel], name: &str) -> Option<&'a AgentModel> {
    let bare = without_mark(name);
    models.iter().find(|m| m.id == name).or_else(|| {
        models
            .iter()
            .find(|m| m.id != "default" && m.resolves_to.as_deref() == Some(bare))
    })
}

/// The model of `models` a chat runs on: `running` can carry its effort level (`<id>#<level>`).
pub fn model_running<'a>(models: &'a [AgentModel], running: &str) -> Option<&'a AgentModel> {
    model_named(models, running)
        .or_else(|| model_named(models, running.split_once('#').map(|(id, _)| id)?))
}

/// `id` without a trailing `[…]` mark.
fn without_mark(id: &str) -> &str {
    let mark = id.strip_suffix(']').and_then(|inner| {
        let from = inner.rfind(']').map_or(0, |at| at + 1);
        inner[from..].find('[').map(|at| from + at)
    });
    mark.map_or(id, |at| &id[..at])
}

/// Why a backend gave no model list: the class only, never the program's text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelsFailure {
    /// The program has no such list (a version too old to say its models).
    NotListed,
    /// The program did not start, did not answer in time or answered unreadably.
    Failed,
}

impl ModelsFailure {
    /// The line the user reads (terse) and the log carries.
    pub fn describe(self) -> &'static str {
        match self {
            ModelsFailure::NotListed => "this version does not list its models",
            ModelsFailure::Failed => "the program did not answer",
        }
    }
}

/// How long the one-shot model list may take (the program answers in about a second).
const MODELS_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(if cfg!(test) { 2 } else { 20 });
/// The answer is a few KiB (the models and the rest of `initialize`).
const MODELS_MAX_BYTES: u64 = 1 << 20;

/// What a backend's own version rule says about a version it found (`None`: no version was read).
/// Filled by the backend that owns the rule; the desktop status and the host `host.info` rows copy
/// these fields from the one answer.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VersionPolicy {
    /// Whether the version is supported (`None`: the backend has no such rule or no version).
    pub supported: Option<bool>,
    /// The oldest version Writer supports, when the backend has a minimum.
    pub min_version: Option<String>,
    /// The refusal text the user reads for an unsupported version (`None`: no issue).
    pub version_issue: Option<String>,
}

/// Where a one-shot helper call of a chat runs (the title).
pub struct HelperCtx<'a> {
    pub spawner: &'a Spawner,
    /// The program, as found for this chat.
    pub program: &'a Path,
    /// The chat's own directory.
    pub cwd: &'a Path,
    /// The window and its vault root (canonical): a backend that keeps a server per window and
    /// vault finds it by these.
    pub label: &'a str,
    pub root: &'a Path,
    /// Credential variables injected by the host's `CredentialsPort` (empty on the desktop).
    pub injected_env: &'a [(String, String)],
}

/// Runs `work` where `backend`'s program runs for the window `label` and its vault `root`; `None` when
/// the program is not found. Blocking.
pub fn with_ctx<T>(
    host: &dyn crate::features::Host,
    sessions: &super::session::AgentSessions,
    backend: &Backend,
    label: &str,
    root: &Path,
    work: impl FnOnce(&HelperCtx<'_>) -> T,
) -> Option<T> {
    let own = crate::features::host_text(host, label, backend.ops().binary_setting());
    let spawner = sessions.spawner();
    let program = backend.ops().find(&spawner, own.as_deref())?;
    let injected = sessions.ports().credentials().injected_env_for(backend.id);
    Some(work(&HelperCtx {
        spawner: &spawner,
        program: &program,
        cwd: root,
        label,
        root,
        injected_env: &injected,
    }))
}

/// A deleted chat: what its backend may still hold of it.
pub struct ForgetCtx<'a> {
    pub label: &'a str,
    pub root: &'a Path,
    /// The backend's own id of the chat's session, as the chat note kept it.
    pub session_id: &'a str,
}

/// The settings a backend reads for its program and the model and effort of a new chat. Data the
/// web reads too: Claude's in `shared/agent-backends.json`, a feature's in its own folder.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingKeys {
    /// The user's own path to the program.
    pub binary_path: String,
    pub model: String,
    pub effort: String,
}

impl SettingKeys {
    /// A backend's own data file (compiled in).
    pub fn parse(json: &str) -> Self {
        serde_json::from_str(json).expect("a backend's setting keys are valid")
    }

    /// The keys of a backend a test brings.
    #[cfg(test)]
    pub fn of_a_test() -> &'static SettingKeys {
        static KEYS: std::sync::LazyLock<SettingKeys> = std::sync::LazyLock::new(|| SettingKeys {
            binary_path: "agent.fake.binary-path".into(),
            model: "agent.fake.model".into(),
            effort: "agent.fake.effort".into(),
        });
        &KEYS
    }
}

/// Where the model list of a backend is asked.
pub struct ModelsCtx<'a> {
    pub spawner: &'a Spawner,
    pub program: &'a Path,
    /// The window and its vault root (canonical), for a backend that keeps a server per window and
    /// vault; `None` with no vault open.
    pub vault: Option<(&'a str, &'a Path)>,
    /// Credential variables injected by the host's `CredentialsPort` (empty on the desktop).
    pub injected_env: &'a [(String, String)],
}

/// Everything about a backend that touches its program.
pub trait BackendOps: Send + Sync {
    /// What a person calls the program, in a question of the desktop.
    fn label(&self) -> &'static str;

    /// The settings this backend is started with.
    fn setting_keys(&self) -> &'static SettingKeys;

    /// The setting that holds the user's own path to the program (`agent.binary-path`).
    fn binary_setting(&self) -> &'static str {
        &self.setting_keys().binary_path
    }

    /// The program alone, without any probe. Blocking (login shell). `spawner` supplies the host
    /// program directories (`/data/agents/bin`) when it carries a spawn identity.
    fn find(&self, spawner: &Spawner, override_path: Option<&str>) -> Option<PathBuf>;

    /// Where the program is and what it says about itself (`injected` feeds the probes' child
    /// environment, as at spawn). Blocking.
    fn detect(
        &self,
        spawner: &Spawner,
        override_path: Option<&str>,
        injected: &[(String, String)],
    ) -> AgentBinaryInfo;

    /// The managed `writer` skills are installed where this backend reads them, so a prompt may
    /// name the `writer` command.
    fn skills_installed(&self, root: &Path) -> bool;

    /// The MCP servers menu's switches for this backend: the list setting that holds them (in
    /// the backend's own fragment, `agent.<id>.*-mcp-servers`), whether servers are on unless
    /// listed, and when a switch takes effect. A contract test holds each answer to its fragment.
    /// `None`: the backend has no switches yet, and neither the menu nor the commands exist for it.
    fn mcp_switches(&self) -> Option<SwitchSpec>;

    /// The MCP servers this backend knows, with their states (names and states only). Blocking,
    /// and may start servers: the menu asks it on a click, never on a timer.
    /// `probe` is the port a backend that runs its program's own list command uses (the one the
    /// tests replace); a backend that asks its server ignores it. The one list source of the menu
    /// and of the config watch's re-check: no backend runs a CLI list unless this does.
    fn mcp_list(
        &self,
        ctx: &HelperCtx<'_>,
        probe: &dyn McpProbe,
    ) -> Result<Vec<McpServerStatus>, String>;

    /// The MCP servers the user set up in this backend, each with its whole definition and the values
    /// the backend says ([`ReadServer`]), as its own command or API answers: never its files. For
    /// giving them to a Writer server (ADR 2026-12-31). `enabled` is the backend's own switch; the
    /// caller adds Writer's. Blocking, and slow where each server is asked about. What is read here
    /// can hold secrets in clear: nothing of it is logged (a source scan holds both readers to that).
    fn mcp_definitions(
        &self,
        _ctx: &HelperCtx<'_>,
        _probe: &dyn McpProbe,
    ) -> Result<Vec<ReadServer>, String> {
        Err("it does not say what its MCP servers are".into())
    }

    /// Can the program say how the servers a desktop gave this server do ([`BackendOps::mcp_check`])?
    fn mcp_can_check(&self) -> bool {
        false
    }

    /// How those do, asked now: where they are an argument of each chat, with the same one (`given`).
    /// Blocking, and starts them.
    fn mcp_check(
        &self,
        ctx: &HelperCtx<'_>,
        _given: GivenNow<'_>,
        probe: &dyn McpProbe,
    ) -> Result<Vec<McpServerStatus>, String> {
        self.mcp_list(ctx, probe)
    }

    /// Starts signing in to one of those servers; the answer is given to what comes back
    /// (`mcp_auth::SignIn`). The program keeps the sign-in, where every chat of it finds it. Blocking.
    fn mcp_auth_start(
        &self,
        _ctx: &HelperCtx<'_>,
        _ask: &SignInAsk<'_>,
    ) -> Result<Begun, NotBegun> {
        Err(Failure::Unsupported.into())
    }

    /// The servers a desktop gave this server were replaced, and their values with them. For a
    /// backend whose process outlives a chat's: the next use must start one with the new values. A
    /// chat's own process is restarted by the caller. Blocking.
    fn mcp_replaced(&self, _label: &str) {}

    /// Put the switches in force beyond the next start of a chat (a backend whose lever is a
    /// config it owns rewrites it here). Blocking. Nothing to do by default: Claude's switch is an
    /// argument of each spawn, read from the settings then.
    fn mcp_apply(&self, _ctx: &HelperCtx<'_>) -> Result<(), String> {
        Ok(())
    }

    /// The backend's own version rule for the version `found` (`None` when no version was read):
    /// whether Writer supports it, the oldest supported version and the refusal text the user
    /// reads. Default: no rule (Claude's minimum is a warning only). Called without IO.
    fn version_policy(&self, _found: Option<&str>) -> VersionPolicy {
        VersionPolicy::default()
    }

    /// Whether `id` can be this backend's session id (a resumed chat passes the one it stored).
    fn session_id_ok(&self, id: &str) -> bool;

    /// The folder where the program saves a large tool result of the session `session_id` (an id
    /// [`BackendOps::session_id_ok`] accepts) run in `cwd`: the chat's own results, which a
    /// script of the chat may read though they sit in the program's denied folder
    /// (`pysandbox::grants::Reading`). `None` by default: a backend that saves none there.
    fn saved_results(&self, _home: &Path, _cwd: &Path, _session_id: &str) -> Option<PathBuf> {
        None
    }

    /// The transport of one chat.
    fn connect(&self, init: TransportInit) -> Result<Arc<dyn Transport>, String>;

    /// The models the program says it can run, asked once with no chat and no turn. Blocking.
    /// The whole list, whatever is switched off: it is kept (`model_cache`), and what is offered
    /// from it is asked at each use ([`BackendOps::refuse_model`]).
    fn models(&self, _ctx: &ModelsCtx<'_>) -> Result<Vec<AgentModel>, ModelsFailure> {
        Err(ModelsFailure::NotListed)
    }

    /// Whether [`BackendOps::models`] says what each model reads, and the program itself does not say
    /// so of a file its model does not take (it goes on without it): a list that does not have it yet
    /// is then asked for again before a chat sends a file. Default: no, the provider's error shows.
    fn models_say_what_they_read(&self) -> bool {
        false
    }

    /// Why a chat of the window `label` may not run on the model `id` (the user switched it off);
    /// `None` when it may. Reads the settings now.
    fn refuse_model(&self, _label: &str, _id: &str) -> Option<String> {
        None
    }

    /// The one-shot call behind the automatic title; `None` when this backend cannot make one.
    fn titler<'a>(&self, ctx: &HelperCtx<'a>) -> Option<Box<dyn TitleAsker + 'a>>;

    /// The chat was deleted (not archived): drop what the backend keeps of it. Best effort, quiet,
    /// blocking.
    fn forget(&self, _ctx: &ForgetCtx<'_>) {}
}

/// One agent program Writer can drive.
pub struct Backend {
    /// The id the `agent.turn-finished` point, the chat note and the settings know the backend by.
    pub id: &'static str,
    roles: &'static (dyn RoleAdapter + Sync),
    ops: Arc<dyn BackendOps>,
}

impl Backend {
    pub fn new(
        id: &'static str,
        roles: &'static (dyn RoleAdapter + Sync),
        ops: Arc<dyn BackendOps>,
    ) -> Self {
        Self { id, roles, ops }
    }

    /// How the backend renders the roles, names Writer's tools and takes its MCP server.
    pub fn roles(&self) -> &'static dyn RoleAdapter {
        self.roles
    }

    pub fn mcp(&self) -> &'static dyn ToolsAdapter {
        self.roles
    }

    /// How the backend is handed Writer's skill bundle and names its skills. Required: it is a
    /// supertrait of the role adapter every backend is built from (`skills_wiring.rs`).
    pub fn skills(&self) -> &'static dyn SkillsAdapter {
        self.roles
    }

    /// Its own tools (shell, edits, launch): the shared table of `shared/agent-tools/`.
    pub fn tools(&self) -> &'static ToolTable {
        self.roles.tool_table()
    }

    /// Whether a chat with no model named runs on a default of the program's own; any other backend
    /// takes the first model switched on (shared with the web, `shared/agent-backends.json`).
    pub fn blank_is_own_default(&self) -> bool {
        let shared = super::chat_fold::agent_backends();
        shared.own_default_model_ids.iter().any(|id| id == self.id)
    }

    pub fn ops(&self) -> &dyn BackendOps {
        &*self.ops
    }

    pub fn writer_skills_installed(&self, root: &Path) -> bool {
        self.ops.skills_installed(root)
    }

    pub fn connect(&self, init: TransportInit) -> Result<Arc<dyn Transport>, String> {
        self.ops.connect(init)
    }

    /// The backend's own version rule for a found version (one answer copied by callers).
    pub fn version_policy(&self, found: Option<&str>) -> VersionPolicy {
        self.ops.version_policy(found)
    }
}

/// The switches of a backend a test brings (no setting of the schema: tests that read the list
/// through `SettingsPort` give it).
#[cfg(test)]
pub(crate) const FAKE_SWITCHES: SwitchSpec = SwitchSpec {
    setting: "agent.fake.mcp",
    default_on: true,
    applies: Applies::NextStart,
};

struct ClaudeOps;

/// Where the CLI is asked about its MCP servers.
fn mcp_target(ctx: &HelperCtx<'_>) -> ProbeTarget {
    ProbeTarget {
        program: ctx.program.to_path_buf(),
        cwd: ctx.cwd.to_path_buf(),
        env: env::current_with(ctx.spawner.identity().as_deref(), ctx.injected_env, None),
    }
}

impl BackendOps for ClaudeOps {
    fn label(&self) -> &'static str {
        &super::chat_fold::agent_backends().claude_name
    }

    fn setting_keys(&self) -> &'static SettingKeys {
        &super::chat_fold::agent_backends().claude_keys
    }

    fn find(&self, spawner: &Spawner, override_path: Option<&str>) -> Option<PathBuf> {
        binary::find_with(spawner, &binary::CLAUDE, override_path)
    }

    fn detect(
        &self,
        spawner: &Spawner,
        override_path: Option<&str>,
        injected: &[(String, String)],
    ) -> AgentBinaryInfo {
        binary::detect(spawner, override_path, injected)
    }

    fn skills_installed(&self, root: &Path) -> bool {
        crate::managed_skills::claude_skills_installed(root)
    }

    fn session_id_ok(&self, id: &str) -> bool {
        is_uuid(id)
    }

    fn saved_results(&self, home: &Path, cwd: &Path, session_id: &str) -> Option<PathBuf> {
        Some(super::memory::claude_tool_results(home, cwd, session_id))
    }

    /// Servers are on unless listed (the CLI starts them all); a listed one is denied through
    /// `--disallowedTools` at each spawn, so a switch applies when the chat's session restarts.
    fn mcp_switches(&self) -> Option<SwitchSpec> {
        Some(SwitchSpec {
            setting: "agent.claude.disabled-mcp-servers",
            default_on: true,
            applies: Applies::NextStart,
        })
    }

    /// The CLI's own `claude mcp list` in the vault (it reads its config, Writer reads none).
    fn mcp_list(
        &self,
        ctx: &HelperCtx<'_>,
        probe: &dyn McpProbe,
    ) -> Result<Vec<McpServerStatus>, String> {
        probe.probe(&mcp_target(ctx), MCP_LIST_TIMEOUT, ctx.spawner)
    }

    fn mcp_definitions(
        &self,
        ctx: &HelperCtx<'_>,
        probe: &dyn McpProbe,
    ) -> Result<Vec<ReadServer>, String> {
        let marks = ClaudeAdapter.reference_marks();
        super::claude_mcp::definitions(marks, &mcp_target(ctx), ctx.spawner, probe)
    }

    fn mcp_can_check(&self) -> bool {
        true
    }

    /// Its own `mcp list` knows its config files only: the servers of a desktop are arguments.
    fn mcp_check(
        &self,
        ctx: &HelperCtx<'_>,
        given: GivenNow<'_>,
        _probe: &dyn McpProbe,
    ) -> Result<Vec<McpServerStatus>, String> {
        super::claude_signin::check(ctx, given)
    }

    fn mcp_auth_start(&self, ctx: &HelperCtx<'_>, ask: &SignInAsk<'_>) -> Result<Begun, NotBegun> {
        super::claude_signin::start(ctx, ask)
    }

    fn connect(&self, init: TransportInit) -> Result<Arc<dyn Transport>, String> {
        super::stdio_transport::connect(init)
    }

    /// The `initialize` answer of a one-shot process in the temp folder (no chat, no turn, no
    /// project or user setting files): its `models`.
    fn models(&self, ctx: &ModelsCtx<'_>) -> Result<Vec<AgentModel>, ModelsFailure> {
        // the answer is the first line: a program that answers and then does not end still gave
        // the list (its exit status says nothing)
        let stdout = binary::run_capture_partial(
            ctx.spawner,
            ctx.program,
            &build_control_args(),
            &std::env::temp_dir(),
            Some(&encode_models_request()),
            MODELS_TIMEOUT,
            MODELS_MAX_BYTES,
            ctx.injected_env,
        )
        .ok_or(ModelsFailure::Failed)?;
        parse_models(&stdout)
    }

    fn titler<'a>(&self, ctx: &HelperCtx<'a>) -> Option<Box<dyn TitleAsker + 'a>> {
        Some(Box::new(ClaudeAsker {
            spawner: ctx.spawner,
            program: ctx.program,
            cwd: ctx.cwd,
            injected_env: ctx.injected_env,
        }))
    }
}

/// A uuid in its canonical text form (Claude's session id is the chat id).
pub fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.char_indices().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        })
}

fn claude_arc() -> &'static Arc<Backend> {
    static CLAUDE: OnceLock<Arc<Backend>> = OnceLock::new();
    CLAUDE.get_or_init(|| {
        Arc::new(Backend::new(
            BACKEND_CLAUDE,
            &ClaudeAdapter,
            Arc::new(ClaudeOps),
        ))
    })
}

pub fn claude() -> &'static Backend {
    claude_arc()
}

/// The core's own backend as a shared handle (a `Session` holds its backend by `Arc`).
pub fn claude_shared() -> Arc<Backend> {
    Arc::clone(claude_arc())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx_of<'a>(spawner: &'a Spawner, program: &'a Path) -> ModelsCtx<'a> {
        ModelsCtx {
            spawner,
            program,
            vault: None,
            injected_env: &[],
        }
    }

    #[test]
    fn a_name_finds_the_model_the_web_side_finds() {
        let vectors: serde_json::Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../shared/agent-model-vectors.json"
        )))
        .unwrap();
        let models: Vec<AgentModel> = vectors["models"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| AgentModel {
                id: m["id"].as_str().unwrap().into(),
                resolves_to: m["resolvesTo"].as_str().map(str::to_string),
                label: String::new(),
                description: None,
                supports_effort: false,
                effort_levels: Vec::new(),
                images: None,
                pdfs: None,
            })
            .collect();
        for case in vectors["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let found = model_named(&models, name).map(|m| m.id.as_str());
            assert_eq!(found, case["model"].as_str(), "{name}");
        }
    }
    use crate::agent::events::McpState;

    #[test]
    fn claude_keeps_its_mcp_switches_in_the_agent_fragment_and_servers_start_on() {
        let ops = ClaudeOps;
        crate::agent::mcp_menu::assert_switch_contract(
            BACKEND_CLAUDE,
            &ops.mcp_switches().unwrap(),
            include_str!("../../../features/agent/settings.schema.json"),
        );
        assert!(ops.mcp_switches().unwrap().default_on);
    }

    /// Claude saves a session's large tool results in its project folder for the chat's working
    /// folder: the one folder of it a chat's script may read.
    #[test]
    fn claude_saves_a_sessions_tool_results_in_its_project_folder() {
        let (home, cwd) = (Path::new("/h"), Path::new("/h/V/work"));
        let id = "0b5f4c1e-6e7b-4c1a-9d2e-3f4a5b6c7d8e";
        assert_eq!(
            ClaudeOps.saved_results(home, cwd, id),
            Some(super::super::memory::claude_tool_results(home, cwd, id))
        );
        assert_eq!(
            ClaudeOps.saved_results(home, cwd, id).unwrap(),
            Path::new(
                "/h/.claude/projects/-h-V-work/0b5f4c1e-6e7b-4c1a-9d2e-3f4a5b6c7d8e/tool-results"
            )
        );
    }

    /// Claude's list is the CLI's own `mcp list` in the vault: names with a space, a dot and a
    /// colon survive (capture K1), only names and states are kept, and the program is run in the
    /// given folder with no argument but `mcp list`.
    #[test]
    fn claude_lists_its_servers_through_mcp_list_in_the_vault() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("claude");
        crate::test_script::write_program(&program, "#!/bin/sh\n[ \"$1 $2\" = \"mcp list\" ] || exit 9\npwd > \"${0%/*}/cwd.txt\"\n\
             echo 'Checking MCP server health...'\n\
             echo 'claude.ai Atlassian: https://secret.example/mcp (HTTP) - ! Needs authentication'\n\
             echo 'my:srv: /bin/node /secret/server.js - \u{2714} Connected'\n\
             echo 'broken: /bin/x - \u{2717} Failed to connect'\n");
        let vault = tempfile::tempdir().unwrap();
        let spawner = Spawner::detached();
        let got = ClaudeOps
            .mcp_list(
                &HelperCtx {
                    spawner: &spawner,
                    program: &program,
                    cwd: vault.path(),
                    label: "w",
                    root: vault.path(),
                    injected_env: &[],
                },
                &crate::agent::config_sync::CliMcpProbe,
            )
            .unwrap();
        let pairs: Vec<_> = got.iter().map(|s| (s.name.as_str(), s.status)).collect();
        assert_eq!(
            pairs,
            [
                ("claude.ai Atlassian", McpState::NeedsAuth),
                ("my:srv", McpState::Connected),
                ("broken", McpState::Failed),
            ]
        );
        assert!(!format!("{got:?}").contains("secret"), "no target is kept");
        let cwd = std::fs::read_to_string(dir.path().join("cwd.txt")).unwrap();
        assert_eq!(
            std::fs::canonicalize(cwd.trim()).unwrap(),
            vault.path().canonicalize().unwrap()
        );
    }

    /// A fake `claude` that answers the one `initialize` line it reads with a canned answer, and
    /// logs its argv, its folder and what it read. The shell does all of it itself: each program it
    /// started would eat up to half a second of the call's fixed time limit.
    fn fake_models_program(dir: &Path, answer: &str, hang: bool) -> PathBuf {
        std::fs::write(dir.join("answer.json"), answer).unwrap();
        let program = dir.join("claude");
        let tail = if hang {
            format!("echo $$ > \"$d/pid\"\n{}\n", crate::test_script::HANG)
        } else {
            String::new()
        };
        crate::test_script::write_program(
            &program,
            &format!(
                "#!/bin/sh\nd=\"${{0%/*}}\"\nprintf '%s\\n' \"$*\" > \"$d/argv\"\n\
                 pwd > \"$d/cwd\"\nread line\nprintf '%s\\n' \"$line\" > \"$d/stdin\"\n\
                 read -r answer < \"$d/answer.json\"\nprintf '%s\\n' \"$answer\"\n{tail}"
            ),
        );
        program
    }

    fn answer_line(models: serde_json::Value) -> String {
        serde_json::json!({"type":"control_response","response":{
            "subtype":"success","request_id":"models","response":{
                "account":{"email":"secret@example.com"},"models":models}}})
        .to_string()
    }

    /// The list is the answer of one `initialize` read from a one-shot process: it is asked in
    /// the temp folder, with the hygiene flags, and nothing but the `initialize` is written.
    #[test]
    fn claude_lists_its_models_from_one_initialize_in_the_temp_folder() {
        let dir = tempfile::tempdir().unwrap();
        let rows = serde_json::json!([
            {"value":"default","displayName":"Default (recommended)","supportsEffort":true,
             "supportedEffortLevels":["low","high"]},
            {"value":"fable","resolvedModel":"claude-fable-5-2","displayName":"Fable 5.2"}
        ]);
        let program = fake_models_program(dir.path(), &answer_line(rows), false);
        let models = ClaudeOps
            .models(&ctx_of(&Spawner::detached(), &program))
            .unwrap();
        let ids: Vec<_> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["default", "fable"]);
        assert!(!format!("{models:?}").contains("secret"));
        let read = |name: &str| std::fs::read_to_string(dir.path().join(name)).unwrap();
        assert_eq!(read("stdin").trim(), encode_models_request());
        assert_eq!(read("argv").trim(), build_control_args().join(" "));
        assert_eq!(
            std::fs::canonicalize(read("cwd").trim()).unwrap(),
            std::fs::canonicalize(std::env::temp_dir()).unwrap()
        );
    }

    #[test]
    fn a_version_that_does_not_list_models_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let none = serde_json::json!({"type":"control_response","response":{
            "subtype":"success","request_id":"models","response":{"commands":[]}}})
        .to_string();
        let program = fake_models_program(dir.path(), &none, false);
        assert_eq!(
            ClaudeOps.models(&ctx_of(&Spawner::detached(), &program)),
            Err(ModelsFailure::NotListed)
        );
    }

    /// A program that never answers is killed at the timeout, with everything it started, and the
    /// call fails (the web keeps the last list).
    #[test]
    fn a_program_that_never_answers_is_killed_at_the_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let program = fake_models_program(dir.path(), "", true);
        let began = std::time::Instant::now();
        assert_eq!(
            ClaudeOps.models(&ctx_of(&Spawner::detached(), &program)),
            Err(ModelsFailure::Failed)
        );
        // (`Failed` is also what a program that could not start gives, at once)
        let took = began.elapsed();
        assert!(took >= MODELS_TIMEOUT, "it never started: {took:?}");
        assert!(took < crate::test_script::PATIENCE);
        let pid = std::fs::read_to_string(dir.path().join("pid")).unwrap();
        let alive = std::process::Command::new("kill")
            .args(["-0", pid.trim()])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(!alive, "the child outlived the call");
    }

    /// A program that answers and then does not end still gave its list: the timeout kills it and
    /// what it printed is read.
    #[test]
    fn a_program_that_answers_and_then_hangs_still_gives_its_list() {
        let dir = tempfile::tempdir().unwrap();
        let rows = serde_json::json!([{"value":"opus","displayName":"Opus 5.5"}]);
        let program = fake_models_program(dir.path(), &answer_line(rows), true);
        let began = std::time::Instant::now();
        let models = ClaudeOps
            .models(&ctx_of(&Spawner::detached(), &program))
            .unwrap();
        assert!(began.elapsed() < crate::test_script::PATIENCE);
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "opus");
        let pid = std::fs::read_to_string(dir.path().join("pid")).unwrap();
        let alive = std::process::Command::new("kill")
            .args(["-0", pid.trim()])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(!alive, "the child outlived the call");
    }

    /// A wrapper that answers, leaves a background process holding its output and exits still
    /// gives its list at once (not after the reader's wait), and the leftover is ended.
    #[test]
    fn a_wrapper_that_leaves_a_background_process_still_gives_its_list() {
        let dir = tempfile::tempdir().unwrap();
        let rows = serde_json::json!([{"value":"opus","displayName":"Opus 5.5"}]);
        std::fs::write(dir.path().join("answer.json"), answer_line(rows)).unwrap();
        let program = dir.path().join("claude");
        crate::test_script::write_program(
            &program,
            "#!/bin/sh\nd=\"${0%/*}\"\nread line\nread -r answer < \"$d/answer.json\"\nprintf '%s\\n' \"$answer\"\n\
             sleep 300 &\necho $! > \"$d/pid\"\n",
        );
        let models = ClaudeOps
            .models(&ctx_of(&Spawner::detached(), &program))
            .unwrap();
        assert_eq!(models.len(), 1);
        // from the program's last write on: its start is the machine's time, not the call's
        let pid_file = dir.path().join("pid");
        let ended = std::fs::metadata(&pid_file).unwrap().modified().unwrap();
        assert!(
            ended.elapsed().unwrap() < std::time::Duration::from_secs(4),
            "waited for the leftover"
        );
        let pid = std::fs::read_to_string(pid_file).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(200));
        let alive = std::process::Command::new("kill")
            .args(["-0", pid.trim()])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(!alive, "the background process outlived the call");
    }

    /// The answer of the program is kept for the next start of the app; a failure keeps nothing.
    #[test]
    fn an_answer_is_kept_and_a_failure_keeps_nothing() {
        let data = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let answer = serde_json::json!({"type":"control_response","response":{
            "subtype":"success","request_id":"models","response":{
                "account":{"email":"secret@example.com"},
                "models":[{"value":"opus","displayName":"Opus 5.5"}]}}})
        .to_string();
        std::fs::write(bin.path().join("answer.json"), answer).unwrap();
        let program = bin.path().join("claude");
        crate::test_script::write_program(
            &program,
            "#!/bin/sh\nread line\nIFS= read -r answer < \"${0%/*}/answer.json\"\nprintf '%s\\n' \"$answer\"\n",
        );
        let spawner = Spawner::detached();
        let got = super::super::model_cache::ask_and_keep(
            &ClaudeOps,
            &ctx_of(&spawner, &program),
            Some(data.path()),
            "claude",
        )
        .unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(
            super::super::model_cache::read(data.path(), "claude"),
            Some(got)
        );
        let raw = std::fs::read_to_string(data.path().join("agent-models/claude.json")).unwrap();
        assert!(!raw.contains("secret"), "{raw}");
        // a program that cannot answer later leaves the last list in place
        let failed = super::super::model_cache::ask_and_keep(
            &ClaudeOps,
            &ctx_of(&spawner, Path::new("/no/such/claude")),
            Some(data.path()),
            "claude",
        );
        assert_eq!(failed, Err(ModelsFailure::Failed));
        assert_eq!(
            super::super::model_cache::read(data.path(), "claude").unwrap()[0].id,
            "opus"
        );
    }

    #[test]
    fn a_program_that_cannot_start_fails_quietly() {
        let got = ClaudeOps.models(&ctx_of(&Spawner::detached(), Path::new("/no/such/claude")));
        assert_eq!(got, Err(ModelsFailure::Failed));
    }

    /// A backend that keeps its list elsewhere (a server) answers nothing here.
    #[test]
    fn the_default_is_no_list() {
        struct Bare;
        impl BackendOps for Bare {
            fn label(&self) -> &'static str {
                "A test"
            }

            fn setting_keys(&self) -> &'static SettingKeys {
                SettingKeys::of_a_test()
            }
            fn find(&self, _: &Spawner, _: Option<&str>) -> Option<PathBuf> {
                None
            }
            fn detect(
                &self,
                _: &Spawner,
                _: Option<&str>,
                _: &[(String, String)],
            ) -> AgentBinaryInfo {
                unreachable!()
            }
            fn skills_installed(&self, _: &Path) -> bool {
                false
            }
            fn mcp_switches(&self) -> Option<SwitchSpec> {
                None
            }
            fn mcp_list(
                &self,
                _: &HelperCtx<'_>,
                _: &dyn McpProbe,
            ) -> Result<Vec<McpServerStatus>, String> {
                unreachable!()
            }
            fn session_id_ok(&self, _: &str) -> bool {
                false
            }
            fn connect(&self, _: TransportInit) -> Result<Arc<dyn Transport>, String> {
                unreachable!()
            }
            fn titler<'a>(&self, _: &HelperCtx<'a>) -> Option<Box<dyn TitleAsker + 'a>> {
                None
            }
        }
        assert_eq!(
            Bare.models(&ctx_of(&Spawner::detached(), Path::new("/x"))),
            Err(ModelsFailure::NotListed)
        );
    }
}
