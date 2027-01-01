//! What Writer's permission modes mean to OpenCode, built from the evidence of spec section 10.9
//! (decided in auto mode, review), ADR 2026-11-30 (read-only shell, code mode in `auto`) and the
//! maintainer's ruling of 2026-12-30 (`auto` accepts whatever OpenCode asks, like OpenCode's own):
//!
//! - the session's rules are **empty** in every mode but Plan, so a role's own (agent-level) rules
//!   hold and nothing is loosened for a sub-agent; Writer never writes a session-level allow;
//! - **Plan** is an allow-list at session level: deny everything, then allow the read tools of the
//!   tool table and the codemode tool (a script can only do what these rules let it), and ask for a
//!   page. A sub-agent inherits it, without the codemode tool (and is given it again on creation, and
//!   on a mode change). Shell stays denied there: the server enforces the deny, and Writer answers
//!   nothing in Plan;
//! - accepting edits, the chat's own writes to its memory folder, a shell command that only reads
//!   and, in `auto`, everything are Writer's own `once` reply, never a rule
//!   (A12): the memory folder is the chat's own only, and in Plan the server denies the edit before
//!   anyone is asked. Under accept-edits a **worker** sub-agent of the chat is answered too, for an
//!   edit confined to the vault (decided with the user, 2026-11-24);
//! - a **read-only shell command** (`shell_readonly`: every segment a listed program with no
//!   writing argument, nothing it cannot read) is answered in every mode but Plan, for the chat and
//!   its sub-agents; anything else asks, so only a command that changes something is a card and an
//!   "Always allow" (ADR 2026-11-30);
//! - a call of **Writer's own MCP tools** that reads or edits (direct, or inside a codemode script)
//!   is answered `once` in every mode but Plan; outside `auto` a destructive or open-world one
//!   (delete, move, restore, sync, archive: `CommandSpec::destructive`/`open_world`), a call that sets
//!   an argument of the tool's `asks_when` (`create overwrite`) and any other server's tool ask. `run_python`
//!   is answered whatever it sets: the app asks for an online call (`approves_in_app`, ADR
//!   2026-11-30 addendum 2026-12-03) (decided with the user, ADR 2026-11-30 amended 2026-12-01);
//! - **`auto` answers every request `once`**, whoever asks and however it was routed (2026-12-30,
//!   decided with the user; it kept some cards before). What stands in `auto` is not a mode's: the
//!   shell gate's refusals (secrets, pip, offline curl), the denies of the config file, and the cards
//!   the app itself shows (a skill it is asked to write or that changed, a run with secrets). In a
//!   chat of the gateway one request is left to the gateway, which refuses it: an edit of the vault's
//!   configuration ([`ModePolicy::left_to_the_gateway`]);
//! - creating a **worktree** is a card outside `auto` whatever was saved: OpenCode files it under
//!   `edit`, and it runs the project's start command ([`creates_worktree`]).
//!
//! `dontAsk` is manual (decided with the user, 2026-11-24).

use super::adapter::OpencodeAdapter;
use super::config::{self, ConfigInput};
use super::opencode_api::ModelRef;
use super::opencode_events::{API_ACTION, WEB_FETCH, WORKTREE_CREATE, WORKTREE_ROUTE};
use super::transport::{Ask, Asker, Policy, ShellCall};
use crate::agent::events::AgentPermissionMode;
use crate::agent::mcp_wiring::ToolsAdapter;
use crate::agent::roles::{backend_name, registry};
use crate::agent::shell_gate::ShellGate;
use crate::agent::shell_readonly;
use crate::agent::tool_table::{is_plan_tool, Kind, Role, ToolTable};
use crate::agent::transport::LaunchConfig;
use crate::cli::mcp::{self, ToolSpec};
use crate::features::HostKind;
use crate::vault_ops;
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

/// The slugs of the models the user switched off.
pub type Disabled = Arc<dyn Fn() -> Vec<String> + Send + Sync>;

/// The session rules of Plan, like Claude's plan mode: nothing is written and nothing has a side
/// effect, but the agent can still look things up and ask. An allow-list behind `*: deny`, all of
/// it derived from the tables (a tool's name is its permission action):
///
/// - the table's `read` and `search` tools, and its web search;
/// - the table's question tool (`Role::Question`) and its launch tool (`Role::Launch`: a
///   sub-agent is held to Plan as well, it inherits these rules and is given them again);
/// - Writer's own MCP tools whose kind in the registry (`CommandSpec::row`) is `read` or `search`
///   and that the registry does not mark as writing (both must say read), and the reads the app approves itself
///   (`approves_in_app`: `run_python`, whose online calls are the app's card), spelled with the
///   table's MCP prefix (`is_plan_tool`);
/// - the codemode tool, whose script reaches nothing these rules deny (C13: the tools are not there
///   and OpenCode's own API is refused), and is the only way to a page.
///
/// A page is a card (`ask`): the address, and the method when it is not a `GET`.
///
/// Everything else stays denied: edit, write, patch, shell, todos, skills, OpenCode's own API, and
/// any Writer tool that writes or controls the app.
pub fn plan_rules(table: &ToolTable, mcp_tools: &[ToolSpec]) -> Vec<Value> {
    let mut names: Vec<String> = table
        .rows()
        .iter()
        .filter(|r| {
            matches!(r.kind, Kind::Read | Kind::Search | Kind::Fetch)
                || matches!(r.role, Some(Role::Question | Role::Launch | Role::Codemode))
        })
        .map(|r| r.name.clone())
        .collect();
    names.extend(
        mcp_tools
            .iter()
            .filter(|t| is_plan_tool(t))
            .map(|t| OpencodeAdapter.tool_name(t)),
    );
    let mut rules = vec![config::rule("*", "deny")];
    rules.extend(names.iter().map(|n| {
        let effect = if n == WEB_FETCH { "ask" } else { "allow" };
        config::rule(n, effect)
    }));
    rules
}

/// The Plan rules of a sub-agent: without the codemode tool, which a role's own rules deny and a
/// session's allow would bring back (spec 10.9): with it Writer's tools leave the role's own list.
fn plan_child_rules(plan: &[Value], codemode: Option<&str>) -> Vec<Value> {
    plan.iter()
        .cloned()
        .chain(codemode.map(|n| config::rule(n, "deny")))
        .collect()
}

/// Does `resource` name a folder that exists, not a file? A link to a folder is one too: a yes only
/// makes Writer ask, and what is no folder still has to pass `confine_with`, which follows no link.
fn is_folder(ask: &Ask<'_>, resource: &str) -> bool {
    matches!(
        Path::new(resource).components().next_back(),
        Some(Component::CurDir | Component::ParentDir)
    ) || ask.cwd.join(resource).is_dir()
}

/// Would this create a Git worktree, which runs the project's start command? The tool asks for `edit`
/// on the project's folder (C15; no file tool names a folder), and OpenCode's API has a route for it.
fn creates_worktree(edit: Option<&str>, ask: &Ask<'_>) -> bool {
    (edit == Some(ask.action) && ask.resources.iter().any(|r| is_folder(ask, r)))
        || (ask.action == API_ACTION && ask.resources.iter().any(|r| r == WORKTREE_ROUTE))
}

/// The chat's own writes to its memory folder (`ask.memory`), decided fail-closed: the permission
/// is `edit` (the `write` tool asks for it too) and every resource is a file inside the folder:
///
/// - a relative resource is relative to the session's directory, also below a git worktree
///   (captured: `fixtures/tools/s37`, a directory below a `.git` shows `.memory/note.md`, not a
///   path from the worktree root); an absolute one is taken as it is;
/// - confined to the vault by `vault_ops::confine_with` (no `..`, no `.git`, and no link on the
///   way, in a folder or as the file itself), then below the memory folder;
/// - no pattern.
pub fn writes_only_memory(edit_action: &str, ask: &Ask<'_>) -> bool {
    let Some(memory) = ask.memory else {
        return false;
    };
    ask.action == edit_action
        && !ask.resources.is_empty()
        && ask.resources.iter().all(|r| in_memory(ask, memory, r))
}

fn in_memory(ask: &Ask<'_>, memory: &Path, resource: &str) -> bool {
    vault_file(ask, resource).is_some_and(|abs| abs != memory && abs.starts_with(memory))
}

/// The file a resource names, when it is one file inside the vault that no link leads out of: no
/// folder, no pattern, `vault_ops::confine_with` for the rest (the one confinement, memory's and a worker's).
fn vault_file(ask: &Ask<'_>, resource: &str) -> Option<PathBuf> {
    if resource.is_empty()
        || resource.contains(['*', '?', '[', '{', '\0'])
        || is_folder(ask, resource)
    {
        return None;
    }
    let path = Path::new(resource);
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        ask.cwd.join(path)
    };
    let rel = abs
        .strip_prefix(ask.root)
        .ok()
        .and_then(Path::to_str)
        .filter(|r| !r.is_empty())?;
    // `.obsidian` and `.git` are never written unasked (the list is `vault_ops`'s own)
    if vault_ops::is_protected_rel(rel) {
        return None;
    }
    vault_ops::confine_with(ask.root, rel, &[])
        .ok()
        .map(|c| c.abs)
}

/// The permission actions of Writer's own MCP tools that Writer answers itself outside `auto` (see
/// `ModePolicy::writer_tools`): not `ToolSpec::needs_card` (`destructive` or `open_world`), each with the arguments that make one call ask
/// (`ToolSpec::asks_when`). The registry's tools as the adapter names them.
fn writer_tool_actions(mcp_tools: &[ToolSpec]) -> HashMap<String, ToolSpec> {
    mcp_tools
        .iter()
        .filter(|tool| !tool.needs_card)
        .map(|tool| (OpencodeAdapter.tool_name(tool), tool.clone()))
        .collect()
}

/// Whether `agent` is a role of Writer's that may write (the worker): a role of the registry, not
/// read-only. A name nobody knows, or none, is not.
fn may_write(agent: Option<&str>) -> bool {
    agent.is_some_and(|a| {
        registry()
            .roles
            .iter()
            .any(|r| !r.read_only && backend_name(&r.id) == a)
    })
}

/// The mode OpenCode runs a Writer mode as, for what edits: `dontAsk` is manual (decided with the
/// user, 2026-11-24).
fn effective(mode: AgentPermissionMode) -> AgentPermissionMode {
    match mode {
        AgentPermissionMode::DontAsk => AgentPermissionMode::Manual,
        m => m,
    }
}

/// An edit whose every resource is one file inside the vault (`vault_file`: never a link, never
/// `.git` or `.obsidian`, never outside). The one confinement of both askers, decided in the
/// lead's auto mode, 2026-11-24.
fn confined_edit(edit: &str, ask: &Ask<'_>) -> bool {
    ask.action == edit
        && !ask.resources.is_empty()
        && ask.resources.iter().all(|r| vault_file(ask, r).is_some())
}

pub struct ModePolicy {
    plan: Vec<Value>,
    /// The models the user switched off (read when a chat starts, so a change applies to the next
    /// start of a running chat too).
    disabled: Disabled,
    /// Who the user is told can switch one on: a server has no Settings page.
    host: HostKind,
    /// The providers the user switched off (`agent.opencode.disabled-providers`), asked at each
    /// start: a turn on one fails in the server with a code, so the chat is refused earlier with
    /// the reason.
    providers_off: Disabled,
    table: &'static ToolTable,
    /// The permission action of an edit (the table's replace tool: `write` asks for it as well).
    edit_action: Option<String>,
    /// The permission action of the shell tool (the table's `Role::Shell` row).
    shell_action: Option<String>,
    /// The name of the codemode tool (the table's `Role::Codemode` row): the calls it makes ask
    /// with that call as their source.
    codemode: Option<String>,
    /// The permission actions of Writer's own MCP tools, read and edit but not destructive or
    /// open-world ones (`writer_tool_actions`). OpenCode names an action only `<server>_<tool>`,
    /// so the server name is the one signal there is; `writer` is Writer's own config entry (the
    /// config reserves the name and the `writer_` namespace), and a name no tool of the registry
    /// has is not Writer's.
    writer_tools: HashMap<String, ToolSpec>,
    /// The vault root (canonical): without it the policy does not own the config file.
    root: Option<PathBuf>,
}

impl ModePolicy {
    pub fn new(table: &'static ToolTable) -> Self {
        Self {
            plan: plan_rules(table, &mcp::tools()),
            disabled: Arc::new(Vec::new),
            host: HostKind::Desktop,
            providers_off: Arc::new(Vec::new),
            table,
            edit_action: table.name_of(Role::Replace).map(String::from),
            shell_action: table.name_of(Role::Shell).map(String::from),
            codemode: table.name_of(Role::Codemode).map(String::from),
            writer_tools: writer_tool_actions(&mcp::tools()),
            root: None,
        }
    }

    /// The host the chats run on, for what a refusal says.
    pub fn on_host(mut self, host: HostKind) -> Self {
        self.host = host;
        self
    }

    /// The models switched off in Settings (`agent.opencode.disabled-models`), asked at each start.
    pub fn with_disabled(mut self, disabled: Disabled) -> Self {
        self.disabled = disabled;
        self
    }

    /// The providers switched off in Settings (`agent.opencode.disabled-providers`), asked at each
    /// start.
    pub fn with_providers_off(mut self, off: Disabled) -> Self {
        self.providers_off = off;
        self
    }

    /// The policy of one vault: it builds the config file for it ([`Policy::config`]).
    pub fn for_vault(mut self, root: PathBuf) -> Self {
        self.root = Some(root);
        self
    }
}

impl ModePolicy {
    /// Why a chat may not run on `what`, which the user switched off.
    fn switched_off(&self, what: &str) -> String {
        let on = self.host.turn_on("it", "Agent > OpenCode");
        format!("{what} is switched off: {on}")
    }

    /// A shell command that only reads (`shell_readonly`, over the vault root), whoever asks: it
    /// has no side effect, so it needs no mode. Plan never gets here (the server denies shell
    /// there), and is refused anyway. Both must read: every resource of the request **and** the
    /// whole command of the call that raised it (a resource can leave out a part of it); a call
    /// whose input is not known is a card.
    fn reads_only(&self, ask: &Ask<'_>) -> bool {
        let Some(shell) = self.shell_action.as_deref().filter(|s| *s == ask.action) else {
            return false;
        };
        let command = ask
            .input
            .and_then(|input| self.table.primary_arg(shell, input));
        let reads = |c: &str| shell_readonly::is_read_only(c, Some(ask.root));
        ask.mode != AgentPermissionMode::Plan
            && !ask.resources.is_empty()
            && ask.resources.iter().all(|c| reads(c))
            && command.is_some_and(reads)
    }

    /// A call of one of Writer's own reading or editing MCP tools, direct or from a codemode
    /// script (whose action is the same `writer_<tool>`): answered `once` in every mode but Plan,
    /// never a session rule, so a read-only role below stays denied. The chat's own, or a role
    /// that may write. A call that sets the tool's destructive flag (`create overwrite`) is a
    /// card, and so is one whose arguments Writer cannot see.
    fn writer_tool_call(&self, ask: &Ask<'_>) -> bool {
        let Some(tool) = self.writer_tools.get(ask.action) else {
            return false;
        };
        ask.mode != AgentPermissionMode::Plan
            && !tool.backend_asks(self.arguments(ask))
            && match ask.from {
                Asker::Own => true,
                Asker::SubAgent(agent) => may_write(agent),
            }
    }

    /// The arguments of the call, when they are known: an inner call's are the permission's own; a
    /// direct call's are the call's input; the input of a codemode call is its script (unknown).
    /// What `ToolSpec::backend_asks` reads, which fails closed on `None`.
    fn arguments<'a>(&self, ask: &Ask<'a>) -> Option<&'a Value> {
        let direct = ask.input.filter(|_| ask.via != self.codemode.as_deref());
        ask.args.or(direct)
    }

    fn edit_allowed(&self, ask: &Ask<'_>) -> bool {
        let Some(edit) = self.edit_action.as_deref() else {
            return false;
        };
        match (effective(ask.mode), ask.from) {
            (AgentPermissionMode::AcceptEdits, Asker::Own) => confined_edit(edit, ask),
            (AgentPermissionMode::AcceptEdits, Asker::SubAgent(agent)) => {
                may_write(agent) && confined_edit(edit, ask)
            }
            (AgentPermissionMode::Manual, Asker::Own) => writes_only_memory(edit, ask),
            _ => false,
        }
    }

    /// In a chat of the gateway nobody is at the app, and one request is asked whatever the mode: an
    /// edit of the vault's own configuration (`vault_ops::writes_protected`), which Claude's gate
    /// refuses (`ShellGate::decide_edit`). Everything else is answered in auto as it is on the desktop.
    fn left_to_the_gateway(&self, ask: &Ask<'_>) -> bool {
        ask.unattended
            && self.edit_action.as_deref() == Some(ask.action)
            && ask
                .resources
                .iter()
                .any(|r| vault_ops::writes_protected(ask.root, ask.cwd, r))
    }
}

impl Policy for ModePolicy {
    fn session_rules(&self, mode: AgentPermissionMode) -> Vec<Value> {
        match mode {
            AgentPermissionMode::Plan => self.plan.clone(),
            _ => Vec::new(),
        }
    }

    fn child_rules(&self, mode: AgentPermissionMode) -> Option<Vec<Value>> {
        (mode == AgentPermissionMode::Plan)
            .then(|| plan_child_rules(&self.plan, self.codemode.as_deref()))
    }

    fn agent(&self, _: AgentPermissionMode) -> Option<String> {
        Some(config::AGENT.into())
    }

    fn refuse_provider(&self, model: &ModelRef) -> Option<String> {
        (self.providers_off)().contains(&model.providerID).then(|| {
            let what = format!("The provider of {}", model.slug());
            self.switched_off(&what)
        })
    }

    fn refuse_model(&self, model: &ModelRef) -> Option<String> {
        let slug = model.slug();
        if let Some(why) = self.refuse_provider(model) {
            return Some(why);
        }
        (self.disabled)()
            .contains(&slug)
            .then(|| self.switched_off(&format!("The model {slug}")))
    }

    fn known_agents(&self) -> Vec<String> {
        [
            config::AGENT,
            config::TITLE_WRITER_AGENT,
            config::HANDOFF_WRITER_AGENT,
        ]
        .map(String::from)
        .into_iter()
        .chain(registry().roles.iter().map(|r| backend_name(&r.id)))
        .collect()
    }

    /// The one place the rule lives. The gateway's own ([`Self::left_to_the_gateway`]) is answered in
    /// no mode. In `auto` every other request is. In the other modes, in this order:
    ///
    /// 1. a **read-only shell command** (every mode but Plan, the chat and its sub-agents);
    /// 2. a call of **Writer's own reading or editing MCP tools**, direct or inside a codemode
    ///    script, in every mode but Plan (the chat's, or a writing role's), unless it is destructive,
    ///    sets the tool's `asks_when` argument or hides its arguments; a call of any other server is a
    ///    card;
    /// 3. over `effective(mode)`. Accept-edits: the chat's own edit and a writing sub-agent's edit
    ///    are answered when `confined_edit` (so `.obsidian`, `.git`, a folder and anything outside the
    ///    vault always get a card). Manual: only the chat's own memory folder. Plan: nothing is
    ///    written, so nothing is answered.
    ///
    /// A shell request still passes the shell gate first (the transport): what it refuses is
    /// refused, whatever this answer says.
    fn auto_allow(&self, ask: &Ask<'_>) -> bool {
        !self.left_to_the_gateway(ask)
            && (ask.mode == AgentPermissionMode::Auto
                || self.reads_only(ask)
                || self.writer_tool_call(ask)
                || self.edit_allowed(ask))
    }

    fn asks_every_time<'a>(&self, ask: &Ask<'a>) -> Option<&'a str> {
        if creates_worktree(self.edit_action.as_deref(), ask) {
            return Some(WORKTREE_CREATE);
        }
        // no rule kept for edits is asked about one the gateway refuses
        self.left_to_the_gateway(ask).then_some(ask.action)
    }

    fn shell_call(&self, ask: &Ask<'_>) -> ShellCall {
        let Some(shell) = self.shell_action.as_deref().filter(|s| *s == ask.action) else {
            return ShellCall::NotShell;
        };
        // the server denies the shell in Plan: nothing is asked there
        if ask.mode == AgentPermissionMode::Plan {
            return ShellCall::NotShell;
        }
        // an inner call of a codemode script carries its own arguments; a direct call's are its
        // input (the permission's own `metadata.input` is not always there)
        let direct = ask.input.filter(|_| ask.via != self.codemode.as_deref());
        if let Some(command) = [ask.args, direct]
            .into_iter()
            .flatten()
            .find_map(|input| self.table.primary_arg(shell, input))
        {
            return ShellCall::Typed(command.to_string());
        }
        // a core tool called inside a codemode script: the server may send no `metadata.input`
        // (2.4.5 does not for `shell`), and then `resources` is the command(s) it asks about and
        // will run. Reading it here is what lets `auto` answer the script's own calls instead of
        // carding every one of them as unseen.
        if ask.via == self.codemode.as_deref() && ask.resources.len() == 1 {
            return ShellCall::Typed(ask.resources[0].clone());
        }
        ShellCall::Unseen
    }

    fn with_command(&self, input: Option<&Value>, command: &str) -> Option<Value> {
        let shell = self.shell_action.as_deref()?;
        let keys = self.table.primary_keys(shell);
        let mut shown = input.cloned().unwrap_or_else(|| serde_json::json!({}));
        let key = keys
            .iter()
            .find(|k| shown.get(k.as_str()).is_some_and(Value::is_string))
            .or(keys.first())?;
        shown
            .as_object_mut()?
            .insert(key.clone(), Value::String(command.to_string()));
        Some(shown)
    }

    fn is_shell(&self, action: &str) -> bool {
        self.shell_action.as_deref() == Some(action)
    }

    fn opens_files(&self, action: &str) -> bool {
        action == config::EXTERNAL_FOLDER || self.table.opens_files(action)
    }

    fn config(&self, launch: &LaunchConfig) -> Result<Option<String>, String> {
        // without the config the server runs OpenCode's own agents: no chat may start on that
        let root = self
            .root
            .as_deref()
            .ok_or("the OpenCode policy has no vault, so it cannot write Writer's configuration")?;
        Ok(Some(config::render(&ConfigInput {
            table: self.table,
            roles: launch.agents.as_deref(),
            mcp: launch.mcp.as_ref(),
            skills: &launch.skills,
            skills_denied: &launch.denied_skills,
            protected: &launch
                .shell_gate
                .as_ref()
                .map(ShellGate::protected)
                .unwrap_or_default(),
            found: &config::discover(root),
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn table() -> &'static ToolTable {
        super::super::events_tests::table()
    }

    fn allowed(rules: &[Value]) -> Vec<String> {
        assert_eq!(rules[0]["effect"], "deny");
        assert_eq!(rules[0]["action"], "*");
        rules[1..]
            .iter()
            .inspect(|r| assert_eq!(r["resource"], "*"))
            .filter(|r| r["effect"] == "allow")
            .map(|r| r["action"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn plan_allows_what_looks_things_up_asks_and_launches_and_nothing_that_writes() {
        let t = table();
        let rules = plan_rules(t, &mcp::tools());
        // a page is a card, and the one thing that is
        let asked: Vec<&Value> = rules.iter().filter(|r| r["effect"] == "ask").collect();
        assert_eq!(asked, [&config::rule("webfetch", "ask")]);
        let names = allowed(&rules);
        // the table's own rows, by kind and role
        for n in [
            "read",
            "glob",
            "grep",
            "websearch",
            "question",
            "subagent",
            "execute",
        ] {
            assert!(names.contains(&n.to_string()), "{n}: {names:?}");
        }
        // every allowed tool of the table is a read, search, fetch, question, launch or codemode row
        for n in names.iter().filter(|n| !n.starts_with("writer_")) {
            let row = t.row(n).unwrap();
            assert!(
                matches!(row.kind, Kind::Read | Kind::Search | Kind::Fetch)
                    || matches!(
                        row.role,
                        Some(Role::Question | Role::Launch | Role::Codemode)
                    ),
                "{n}"
            );
        }
        // and none that changes anything, whether called by name or from a script
        for n in [
            "edit",
            "write",
            "apply_patch",
            "shell",
            "todowrite",
            "skill",
            API_ACTION,
            WORKTREE_CREATE,
            "opencode_session_move",
        ] {
            assert!(!names.contains(&n.to_string()), "{n} is allowed");
        }
    }

    #[test]
    fn plan_allows_the_writer_tools_that_read_by_class_and_by_the_registry_and_no_other() {
        let tools = mcp::tools();
        let names = allowed(&plan_rules(table(), &tools));
        let mcp_names: Vec<&String> = names.iter().filter(|n| n.starts_with("writer_")).collect();
        assert!(!mcp_names.is_empty());
        for t in &tools {
            let is_read = is_plan_tool(t);
            assert_eq!(
                names.contains(&format!("writer_{}", t.name)),
                is_read,
                "{} (writes: {})",
                t.name,
                t.writes
            );
        }
        // `run_python` too, by the registry's `approves_in_app` and no name: an offline run goes
        // through in Plan as it does on Claude, and the app asks for an online or secret call
        assert!(names.contains(&"writer_run_python".to_string()));
        // the search and read tools the agent uses are among them; a writing tool never is
        for n in ["writer_search", "writer_read"] {
            assert!(names.contains(&n.to_string()), "{n}");
        }
        assert!(
            tools.iter().any(|t| t.writes),
            "the registry has write tools to hold back"
        );
    }

    #[test]
    fn only_plan_has_session_rules_and_children_get_them_only_there() {
        let p = ModePolicy::new(table());
        for mode in [
            AgentPermissionMode::Manual,
            AgentPermissionMode::AcceptEdits,
            AgentPermissionMode::Plan,
            AgentPermissionMode::Auto,
            AgentPermissionMode::DontAsk,
        ] {
            let rules = p.session_rules(mode);
            let child = p.child_rules(mode);
            if mode == AgentPermissionMode::Plan {
                // the allows are the reads, behind the deny that comes first
                assert_eq!(rules[0]["effect"], "deny");
                // a sub-agent's are the same but for the codemode tool, which its role denies
                let mut want = rules.clone();
                want.push(config::rule("execute", "deny"));
                assert_eq!(child, Some(want));
            } else {
                assert!(rules.is_empty() && child.is_none(), "{mode:?}");
            }
        }
    }

    // ---- memory, the config file and the per-mode golden ----------------------------------------

    const MODES: [AgentPermissionMode; 5] = [
        AgentPermissionMode::Manual,
        AgentPermissionMode::AcceptEdits,
        AgentPermissionMode::Plan,
        AgentPermissionMode::Auto,
        AgentPermissionMode::DontAsk,
    ];

    /// A request as the policy sees it: `root` is the vault, `from` whose it is.
    fn ask<'a>(
        root: &'a Path,
        from: Asker<'a>,
        mode: AgentPermissionMode,
        action: &'a str,
        resources: &'a [String],
        cwd: &'a Path,
        memory: Option<&'a Path>,
    ) -> Ask<'a> {
        Ask {
            from,
            mode,
            action,
            resources,
            root,
            cwd,
            memory,
            via: None,
            input: None,
            args: None,
            unattended: false,
        }
    }

    fn allows(p: &ModePolicy, mode: AgentPermissionMode, action: &str, resource: &str) -> bool {
        let r = [resource.to_string()];
        // a shell call's input is its command, as the resource says it
        let input = json!({"command": resource});
        let mut a = ask(
            Path::new("/vault"),
            Asker::Own,
            mode,
            action,
            &r,
            Path::new("/vault"),
            Some(Path::new("/vault/.writer/memory")),
        );
        a.input = Some(&input);
        p.auto_allow(&a)
    }

    fn capture(name: &str) -> Value {
        let t = std::fs::read_to_string(
            super::super::events_tests::fixtures_dir().join(format!("{name}.json")),
        )
        .unwrap();
        serde_json::from_str::<Value>(&t).unwrap()["results"].clone()
    }

    /// s37 (`fixtures/memory-base-*`): the write's permission is `edit` on `.memory/note.md` in all
    /// three layouts, so the resource is relative to the session's directory, and the policy
    /// reads it that way.
    #[test]
    fn the_captured_memory_writes_ask_for_the_same_relative_resource_and_are_read_from_the_cwd() {
        let r = capture("memory-base-no-git");
        let memory = Path::new("/vault/.memory");
        for (label, cwd) in [
            ("1-no-git-dir-is-root", "/vault"),
            ("2-git-dir-below", "/vault/sub/dir"),
            ("3-git-dir-is-root", "/vault"),
        ] {
            assert_eq!(
                r[label],
                json!([["edit", [".memory/note.md"], ".memory/note.md"]]),
                "{label}"
            );
            let res = [r[label][0][1][0].as_str().unwrap().to_string()];
            let a = ask(
                Path::new("/vault"),
                Asker::Own,
                AgentPermissionMode::AcceptEdits,
                "edit",
                &res,
                Path::new(cwd),
                Some(memory),
            );
            // from a directory below the root the same words name another file: not memory
            assert_eq!(writes_only_memory("edit", &a), cwd == "/vault", "{label}");
        }
    }

    /// s34 part b (`fixtures/plan-codemode`, `opencode-go/glm-5.3-flash`, run as the `build` agent,
    /// one prompt): where `execute` is not allowed (`*: deny` and one allowed `writer_` read, what a
    /// sub-agent has in Plan) an allowed read of Writer's is offered by name and nobody is asked.
    #[test]
    fn captured_plan_run_without_the_codemode_tool_reads_directly() {
        let r = capture("plan-codemode")["plan_codemode"].clone();
        let t = table();
        let execute = t.name_of(Role::Codemode).expect("a codemode row");
        let prefix = &t.mcp.as_ref().unwrap().prefix_for(mcp::SERVER_NAME);
        assert_eq!(r["end"], "session.execution.succeeded");
        assert_eq!(r["asked"], json!([]));
        assert_eq!(r["tools_started"], json!(["writer_note_count"]));
        assert_eq!(r["results"], json!([["writer_note_count", "ok"]]));
        assert!(r["tools_started"][0].as_str().unwrap().starts_with(prefix));
        // the rules Writer sends: the same shape, `execute` never allowed, the reads by that spelling
        let child = ModePolicy::new(t)
            .child_rules(AgentPermissionMode::Plan)
            .unwrap();
        assert_eq!(child.last(), Some(&config::rule(execute, "deny")));
        assert!(allowed(&child).contains(&format!("{prefix}search")));
    }

    /// s36 (`fixtures/config-rule-order-*`): a read-allowing primary agent under the top-level ask
    /// reads quietly and its edit asks; a `[*: deny, read: allow]` list reads and asks nothing.
    /// (The `[*: ask, edit: deny]` capture proved nothing about order: the model never tried an
    /// edit, so no claim rests on it.)
    #[test]
    fn the_captured_rule_shapes_read_quietly_and_ask_for_the_edit() {
        let r = capture("config-rule-order-reads-allowed");
        assert_eq!(r["w"]["asked"].as_array().unwrap().len(), 1);
        assert_eq!(r["w"]["asked"][0][1], "edit");
        assert_eq!(r["w"]["tools"][0][1], "read");
        assert_eq!(r["w"]["tools"][0][2], "ok");
        assert_eq!(r["w"]["a.txt"], "alpha", "nothing was written");
        assert_eq!(r["w-role"]["asked"], json!([]));
        assert_eq!(r["w-role"]["tools"][0][1], "read");
        assert_eq!(r["w-role"]["tools"][0][2], "ok");
    }

    /// What a mode does, pinned: the agent, the rules of the session and of a child, and which
    /// requests of the chat's own session Writer answers itself.
    #[test]
    fn golden_every_mode_as_the_session_gets_it() {
        let p = ModePolicy::new(table());
        let probes = [
            ("edit", "notes.md"),
            ("edit", ".writer/memory/MEMORY.md"),
            ("edit", ".writer/memory/../../notes.md"),
            ("shell", "ls"),
            ("shell", "git log --oneline | head -5"),
            ("shell", "ls; rm x"),
            ("shell", "rm x"),
            ("webfetch", "https://example.com"),
            ("read", "notes.md"),
        ];
        let mut out = serde_json::Map::new();
        for mode in MODES {
            let answered: Vec<Value> = probes
                .iter()
                .map(|(a, r)| json!({"action": a, "resource": r, "writerAnswersOnce": allows(&p, mode, a, r)}))
                .collect();
            out.insert(
                serde_json::to_value(mode)
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_string(),
                json!({
                    "agent": p.agent(mode),
                    "sessionRules": p.session_rules(mode),
                    "childRules": p.child_rules(mode),
                    "requests": answered,
                }),
            );
        }
        let actual = serde_json::to_string_pretty(&Value::Object(out)).unwrap() + "\n";
        crate::agent::golden_tests::check_file(
            &super::super::events_tests::feature_dir().join("goldens/config"),
            "modes.json",
            &actual,
        );
    }

    #[test]
    fn no_mode_but_plan_has_rules_of_the_session_and_none_ever_allows() {
        let p = ModePolicy::new(table());
        for mode in MODES {
            let all = p
                .session_rules(mode)
                .into_iter()
                .chain(p.child_rules(mode).into_iter().flatten());
            for r in all {
                // the one deny of Plan, then allows of reads only: a session-level allow beats a
                // role's own deny (spec 10.9), so there is never one for the write side
                if r["effect"] == "allow" {
                    assert_eq!(mode, AgentPermissionMode::Plan);
                    for w in [
                        "edit",
                        "write",
                        "apply_patch",
                        "shell",
                        "skill",
                        "todowrite",
                        API_ACTION,
                    ] {
                        assert_ne!(r["action"], w);
                    }
                }
            }
        }
        // `auto` and `dontAsk` add no session rules: `auto` is accept-edits by Writer's own answers
        for mode in [AgentPermissionMode::Auto, AgentPermissionMode::DontAsk] {
            assert!(p.session_rules(mode).is_empty() && p.child_rules(mode).is_none());
        }
    }

    #[test]
    fn the_chats_own_memory_folder_is_written_without_a_card_and_nothing_near_it_is() {
        let p = ModePolicy::new(table());
        // `dontAsk` is manual: the same folder is written there
        for mode in [AgentPermissionMode::Manual, AgentPermissionMode::DontAsk] {
            assert!(
                allows(&p, mode, "edit", ".writer/memory/MEMORY.md"),
                "{mode:?}"
            );
            assert!(allows(&p, mode, "edit", ".writer/memory/sub/fact.md"));
            assert!(allows(&p, mode, "edit", "/vault/.writer/memory/fact.md"));
            // out of the folder by `..`, beside it, the folder itself, a pattern, a note
            for bad in [
                ".writer/memory/../../notes.md",
                ".writer/memory/../notes.md",
                ".writer/memory",
                ".writer/memory2/x.md",
                ".writer/memory/*.md",
                ".writer/memory/{a,b}",
                "../.writer/memory/x.md",
                "../../../etc/hosts",
                "/etc/hosts",
                "notes.md",
                "",
            ] {
                assert!(!allows(&p, mode, "edit", bad), "{mode:?} {bad}");
            }
            // only the edit action: a shell command that names the folder is a card
            assert!(!allows(&p, mode, "shell", ".writer/memory/x.md"));
            assert!(!allows(&p, mode, "read", ".writer/memory/x.md"));
        }
        // the policy never loosens Plan or a chat with no memory
        assert!(!allows(
            &p,
            AgentPermissionMode::Plan,
            "edit",
            ".writer/memory/MEMORY.md"
        ));
        let r = [".writer/memory/x.md".to_string()];
        assert!(!p.auto_allow(&ask(
            Path::new("/vault"),
            Asker::Own,
            AgentPermissionMode::Manual,
            "edit",
            &r,
            Path::new("/vault"),
            None
        )));
        // one resource out of two is a card
        let two = [".writer/memory/a.md".to_string(), "notes.md".to_string()];
        assert!(!p.auto_allow(&ask(
            Path::new("/vault"),
            Asker::Own,
            AgentPermissionMode::Manual,
            "edit",
            &two,
            Path::new("/vault"),
            Some(Path::new("/vault/.writer/memory")),
        )));
        assert!(!p.auto_allow(&ask(
            Path::new("/vault"),
            Asker::Own,
            AgentPermissionMode::Manual,
            "edit",
            &[],
            Path::new("/vault"),
            Some(Path::new("/vault/.writer/memory")),
        )));
    }

    #[test]
    fn a_relative_resource_is_relative_to_the_sessions_directory_and_only_the_chats_folder_counts()
    {
        let p = ModePolicy::new(table());
        let (cwd, memory) = (Path::new("/vault/p/q"), Path::new("/vault/p/q/.memory"));
        let check = |r: &str| {
            let r = [r.to_string()];
            p.auto_allow(&ask(
                Path::new("/vault"),
                Asker::Own,
                AgentPermissionMode::Manual,
                "edit",
                &r,
                cwd,
                Some(memory),
            ))
        };
        assert!(check(".memory/a.md"));
        assert!(check("/vault/p/q/.memory/a.md"));
        assert!(
            !check("../../.writer/memory/a.md"),
            "the vault's memory is not this chat's"
        );
        assert!(!check("/vault/.writer/memory/a.md"));
        assert!(!check("a.md"));
        assert!(!check("../.memory/a.md"));
    }

    /// A real folder: a plain file in memory is answered; a link out of it, as a folder or as the
    /// file, never.
    #[cfg(unix)]
    #[test]
    fn memory_confinement_follows_no_link_and_reads_a_relative_resource_from_the_sessions_directory(
    ) {
        let dir = tempfile::tempdir().unwrap();
        let outer = dir.path().canonicalize().unwrap();
        let root = outer.join("vault");
        let memory = root.join(".writer/memory");
        std::fs::create_dir_all(&memory).unwrap();
        let elsewhere = outer.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("f.md"), "x").unwrap();
        std::os::unix::fs::symlink(&elsewhere, memory.join("dir-out")).unwrap();
        std::os::unix::fs::symlink(elsewhere.join("f.md"), memory.join("file-out.md")).unwrap();
        std::fs::write(memory.join("plain.md"), "x").unwrap();
        let p = ModePolicy::new(table());
        let check = |cwd: &Path, r: &str| {
            let r = [r.to_string()];
            p.auto_allow(&ask(
                &root,
                Asker::Own,
                AgentPermissionMode::Manual,
                "edit",
                &r,
                cwd,
                Some(&memory),
            ))
        };
        let abs = |rel: &str| memory.join(rel).to_string_lossy().into_owned();
        assert!(check(&root, ".writer/memory/plain.md"));
        assert!(check(&root, ".writer/memory/new-fact.md"));
        assert!(check(&root, &abs("plain.md")));
        for bad in ["dir-out/x.md", "dir-out/f.md", "file-out.md"] {
            assert!(!check(&root, &format!(".writer/memory/{bad}")), "{bad}");
            assert!(!check(&root, &abs(bad)), "{bad}");
        }
        // below the root, a relative resource is the session's own: this chat's memory is its folder
        std::fs::create_dir_all(root.join("p/.memory")).unwrap();
        let below = |r: &str| {
            let r = [r.to_string()];
            p.auto_allow(&ask(
                &root,
                Asker::Own,
                AgentPermissionMode::Manual,
                "edit",
                &r,
                &root.join("p"),
                Some(&root.join("p/.memory")),
            ))
        };
        assert!(below(".memory/a.md"));
        assert!(!below(".writer/memory/plain.md"));
        // a `.git` above or at the root changes nothing: the base is the session's directory
        std::fs::create_dir_all(outer.join(".git")).unwrap();
        assert!(check(&root, ".writer/memory/plain.md"));
        assert!(below(".memory/a.md"));
    }

    #[test]
    fn accepting_edits_answers_any_edit_of_the_chat_and_nothing_else() {
        let p = ModePolicy::new(table());
        let m = AgentPermissionMode::AcceptEdits;
        assert!(allows(&p, m, "edit", "notes.md"));
        for other in ["shell", "webfetch", "read"] {
            assert!(!allows(&p, m, other, "x"), "{other}");
        }
    }

    /// `auto` answers edits, and shell commands and web besides (2026-12-07); `dontAsk` is manual: asked every time.
    #[test]
    fn auto_answers_edits_shell_and_web_and_dont_ask_does_not() {
        let p = ModePolicy::new(table());
        let (accept, auto, dont_ask) = (
            AgentPermissionMode::AcceptEdits,
            AgentPermissionMode::Auto,
            AgentPermissionMode::DontAsk,
        );
        for (action, resource) in [
            ("edit", "notes.md"),
            ("edit", ".writer/memory/MEMORY.md"),
            ("shell", "ls"),
        ] {
            assert_eq!(
                allows(&p, auto, action, resource),
                allows(&p, accept, action, resource),
                "{action} {resource}"
            );
        }
        assert!(allows(&p, auto, "edit", "notes.md"));
        // a shell command that writes is answered in `auto` (its command was seen: the shell
        // gate still refuses what it refuses, in the transport); accept-edits still asks
        assert!(allows(&p, auto, "shell", "rm x"));
        assert!(!allows(&p, accept, "shell", "rm x"));
        assert!(allows(&p, auto, "webfetch", "https://example.com"));
        assert!(!allows(&p, accept, "webfetch", "https://example.com"));
        assert!(allows(&p, auto, "read", "notes.md"));
        // `dontAsk` is manual: the same answers over the same requests, memory writes included
        for (action, resource) in [
            ("edit", "notes.md"),
            ("edit", ".writer/memory/MEMORY.md"),
            ("edit", ".writer/memory/../../notes.md"),
            ("shell", "ls"),
            ("webfetch", "https://example.com"),
            ("read", "notes.md"),
        ] {
            assert_eq!(
                allows(&p, dont_ask, action, resource),
                allows(&p, AgentPermissionMode::Manual, action, resource),
                "{action} {resource}"
            );
        }
        assert!(allows(&p, dont_ask, "edit", ".writer/memory/MEMORY.md"));
        assert!(!allows(&p, dont_ask, "edit", "notes.md"));
    }

    /// The chat's own edit gets the worker's confinement under accept-edits: a note in the vault is
    /// answered; `.obsidian`, `.git`, a folder, a path outside and a link out are cards.
    #[cfg(unix)]
    #[test]
    fn the_chats_own_edit_is_confined_to_the_vault_under_accept_edits() {
        let dir = tempfile::tempdir().unwrap();
        let outer = dir.path().canonicalize().unwrap();
        let root = outer.join("vault");
        std::fs::create_dir_all(root.join("notes")).unwrap();
        let elsewhere = outer.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, root.join("dir-out")).unwrap();
        let p = ModePolicy::new(table());
        let check = |mode, r: &str| {
            let r = [r.to_string()];
            p.auto_allow(&ask(&root, Asker::Own, mode, "edit", &r, &root, None))
        };
        {
            let mode = AgentPermissionMode::AcceptEdits;
            assert!(check(mode, "notes/a.md"), "{mode:?}");
            assert!(check(mode, "notes/new.md"), "{mode:?}");
            for bad in [
                ".obsidian/app.json",
                ".git/config",
                "notes/.git/config",
                "../elsewhere/f.md",
                "/etc/hosts",
                "dir-out/f.md",
                "notes/*.md",
                "notes",
                "notes/.",
            ] {
                assert!(!check(mode, bad), "{mode:?} {bad}");
            }
        }
        // `dontAsk` and manual answer none of them
        for mode in [AgentPermissionMode::DontAsk, AgentPermissionMode::Manual] {
            assert!(!check(mode, "notes/a.md"), "{mode:?}");
        }
    }

    /// The vault's configuration is written unasked in `auto` alone, and never in a chat of the
    /// gateway: there the request stays a card, which the gateway answers with a refusal.
    #[test]
    fn only_auto_answers_an_edit_of_the_vault_configuration_and_not_for_the_gateway() {
        let p = ModePolicy::new(table());
        for path in [
            ".obsidian/app.json",
            ".git/config",
            "/vault/.obsidian./x",
            "P/.claude/settings.local.json",
        ] {
            assert!(
                allows(&p, AgentPermissionMode::Auto, "edit", path),
                "{path}"
            );
            let r = [path.to_string()];
            let root = Path::new("/vault");
            for mode in MODES {
                let mut a = ask(root, Asker::Own, mode, "edit", &r, root, None);
                assert_eq!(p.asks_every_time(&a), None, "{mode:?} {path}");
                a.unattended = true;
                assert!(!p.auto_allow(&a), "{mode:?} {path}");
                // nor does a rule kept for edits, which would cover it
                assert_eq!(p.asks_every_time(&a), Some("edit"), "{mode:?} {path}");
            }
        }
        for mode in MODES
            .into_iter()
            .filter(|m| *m != AgentPermissionMode::Auto)
        {
            for path in [
                ".obsidian/app.json",
                ".git/config",
                "notes/.GIT/config",
                "/vault/.obsidian./x",
            ] {
                assert!(!allows(&p, mode, "edit", path), "{mode:?} {path}");
            }
        }
    }

    /// A real vault with a link out of it: what a worker may edit unasked, in every mode.
    #[cfg(unix)]
    #[test]
    fn a_workers_confined_edit_is_answered_under_accept_edits_and_nothing_else_is() {
        let dir = tempfile::tempdir().unwrap();
        let outer = dir.path().canonicalize().unwrap();
        let root = outer.join("vault");
        std::fs::create_dir_all(root.join("notes")).unwrap();
        std::fs::write(root.join("notes/a.md"), "x").unwrap();
        let elsewhere = outer.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("f.md"), "x").unwrap();
        std::os::unix::fs::symlink(&elsewhere, root.join("dir-out")).unwrap();
        std::os::unix::fs::symlink(elsewhere.join("f.md"), root.join("file-out.md")).unwrap();
        let p = ModePolicy::new(table());
        let check = |mode, from, action: &str, resources: &[&str]| {
            let r: Vec<String> = resources.iter().map(|s| s.to_string()).collect();
            p.auto_allow(&ask(&root, from, mode, action, &r, &root, None))
        };
        let worker = Asker::SubAgent(Some("writer-worker"));
        let accept = AgentPermissionMode::AcceptEdits;
        // `dontAsk` is manual
        assert!(!check(
            AgentPermissionMode::DontAsk,
            worker,
            "edit",
            &["notes/a.md"]
        ));
        // inside the vault: an existing note, a new one, an absolute path
        assert!(check(accept, worker, "edit", &["notes/a.md"]));
        assert!(check(accept, worker, "edit", &["notes/new.md"]));
        assert!(check(
            accept,
            worker,
            "edit",
            &[root.join("notes/a.md").to_str().unwrap()]
        ));
        // outside, through a link (folder or file), a pattern, one of two, none
        for bad in [
            "../elsewhere/f.md",
            "/etc/hosts",
            "dir-out/f.md",
            "dir-out/new.md",
            "file-out.md",
            "notes/*.md",
            ".git/config",
            "notes/.git/config",
            ".obsidian/app.json",
            ".Obsidian/plugins/p/data.json",
            "notes/.obsidian/x.md",
            ".obsidian\u{200C}/x.json",
            ".obsidian./x",
            "",
        ] {
            assert!(!check(accept, worker, "edit", &[bad]), "{bad}");
        }
        assert!(!check(accept, worker, "edit", &["notes/a.md", "../x.md"]));
        assert!(!check(accept, worker, "edit", &[]));
        // only the edit action
        for other in ["shell", "webfetch", "read"] {
            assert!(!check(accept, worker, other, &["notes/a.md"]), "{other}");
        }
        // a role that may not write, one nobody knows, one the server did not name
        for from in [
            Asker::SubAgent(Some("writer-explorer")),
            Asker::SubAgent(Some("general")),
            Asker::SubAgent(None),
        ] {
            assert!(!check(accept, from, "edit", &["notes/a.md"]), "{from:?}");
        }
        // never outside accept-edits, whatever the agent
        for mode in MODES
            .into_iter()
            .filter(|m| ![accept, AgentPermissionMode::Auto].contains(m))
        {
            for from in [worker, Asker::SubAgent(Some("writer-explorer"))] {
                assert!(!check(mode, from, "edit", &["notes/a.md"]), "{mode:?}");
            }
        }
        // a sub-agent never writes the chat's memory unasked either
        let r = [".writer/memory/MEMORY.md".to_string()];
        assert!(!p.auto_allow(&ask(
            &root,
            worker,
            AgentPermissionMode::Manual,
            "edit",
            &r,
            &root,
            Some(&root.join(".writer/memory")),
        )));
    }

    /// A request of a shell tool, as the policy sees it from `from` in `mode`: `cmds` are its
    /// resources, the call's own command is the first of them.
    fn shell_asks(
        p: &ModePolicy,
        mode: AgentPermissionMode,
        from: Asker<'_>,
        cmds: &[&str],
    ) -> bool {
        shell_ask_of(
            p,
            mode,
            from,
            cmds,
            cmds.first().map(|c| json!({"command": c})),
        )
    }

    fn shell_ask_of(
        p: &ModePolicy,
        mode: AgentPermissionMode,
        from: Asker<'_>,
        cmds: &[&str],
        input: Option<Value>,
    ) -> bool {
        let r: Vec<String> = cmds.iter().map(|c| c.to_string()).collect();
        let mut a = ask(
            Path::new("/vault"),
            from,
            mode,
            "shell",
            &r,
            Path::new("/vault"),
            None,
        );
        a.input = input.as_ref();
        p.auto_allow(&a)
    }

    /// The command of the call is read whole: resources that leave a part out, or a call whose
    /// input is not known, are a card.
    #[test]
    fn the_whole_command_of_the_call_must_read_not_only_the_resources() {
        let p = ModePolicy::new(table());
        let m = AgentPermissionMode::Manual;
        let call = |c: &str| Some(json!({"command": c}));
        assert!(shell_ask_of(&p, m, Asker::Own, &["ls"], call("ls")));
        for hidden in ["cd ~; cat .ssh/id_rsa", "ls; rm x", "ls > out"] {
            assert!(
                !shell_ask_of(&p, m, Asker::Own, &["ls"], call(hidden)),
                "{hidden}"
            );
        }
        assert!(!shell_ask_of(&p, m, Asker::Own, &["ls"], None));
        assert!(!shell_ask_of(&p, m, Asker::Own, &["ls"], Some(json!({}))));
        assert!(!shell_ask_of(
            &p,
            m,
            Asker::Own,
            &["ls"],
            Some(json!({"command": 5}))
        ));
    }

    /// ADR 2026-11-30: a command that only reads is answered in every mode but Plan, for the chat
    /// and its sub-agents; any other asks — except in `auto` (2026-12-07 for a seen command,
    /// 2026-12-12 for every one), where a shell command is answered whether its text was seen or not (the shell gate still refuses what it refuses, in
    /// the transport). Every resource must read to take the read-only answer in the other modes.
    #[test]
    fn a_read_only_shell_command_is_answered_in_every_mode_but_plan_and_a_writing_one_in_auto_only()
    {
        let p = ModePolicy::new(table());
        let worker = Asker::SubAgent(Some("writer-worker"));
        let explorer = Asker::SubAgent(Some("writer-explorer"));
        for mode in MODES {
            let plan = mode == AgentPermissionMode::Plan;
            for from in [Asker::Own, worker, explorer] {
                for c in [
                    "ls -la",
                    "git status",
                    "cat a.md | head -3",
                    "rg -n x . | wc -l",
                ] {
                    assert_eq!(
                        shell_asks(&p, mode, from, &[c]),
                        !plan,
                        "{mode:?} {from:?} {c}"
                    );
                }
                let auto_answered = mode == AgentPermissionMode::Auto;
                for c in [
                    "rm x",
                    "ls; rm x",
                    "ls\nrm x",
                    "cat a > b",
                    "echo $(rm x)",
                    "echo `rm x`",
                    "find . -delete",
                    "git branch -D x",
                    "git push",
                    "sed -i s/a/b/ a.md",
                    "cat a | tee b",
                    "ls | xargs rm",
                    "PATH=/tmp ls",
                    "cat /etc/passwd",
                    "cat ~/.ssh/id_rsa",
                    "",
                ] {
                    assert_eq!(
                        shell_asks(&p, mode, from, &[c]),
                        auto_answered,
                        "{mode:?} {from:?} {c:?}"
                    );
                }
                // outside `auto`, one resource that writes spoils the request; in `auto` every
                // shell command is answered, even with no command Writer can read
                assert_eq!(
                    shell_asks(&p, mode, from, &["ls", "rm x"]),
                    auto_answered,
                    "{mode:?} {from:?}"
                );
                assert_eq!(shell_asks(&p, mode, from, &[]), auto_answered, "{mode:?}");
            }
        }
        // only the shell action: a read of the same text under another action is not this rule
        let r = ["ls".to_string()];
        assert!(!p.auto_allow(&ask(
            Path::new("/vault"),
            Asker::Own,
            AgentPermissionMode::Manual,
            "webfetch",
            &r,
            Path::new("/vault"),
            None
        )));
    }

    /// A request for `action` raised by the tool call named `via`, with no argument set.
    fn via(
        p: &ModePolicy,
        mode: AgentPermissionMode,
        from: Asker<'_>,
        action: &str,
        via: Option<&str>,
    ) -> bool {
        via_args(p, mode, from, action, via, Some(&json!({})))
    }

    /// The same, with the arguments the permission carries (`None`: unknown).
    fn via_args(
        p: &ModePolicy,
        mode: AgentPermissionMode,
        from: Asker<'_>,
        action: &str,
        via: Option<&str>,
        args: Option<&Value>,
    ) -> bool {
        let r = ["*".to_string()];
        let mut a = ask(
            Path::new("/vault"),
            from,
            mode,
            action,
            &r,
            Path::new("/vault"),
            None,
        );
        a.via = via;
        a.args = args;
        p.auto_allow(&a)
    }

    const WRITE: &str = "writer_create";

    /// ADR 2026-11-30 (amended 2026-12-01): a Writer tool that reads or edits, inside a script or
    /// direct, is answered in every mode but Plan for the chat and a writing role; a read-only role, an unknown role is a card.
    #[test]
    fn writers_own_tools_are_answered_in_every_mode_but_plan() {
        let p = ModePolicy::new(table());
        let execute = table().name_of(Role::Codemode).unwrap();
        for mode in MODES {
            let answers = mode != AgentPermissionMode::Plan;
            for call in [Some(execute), None, Some(WRITE)] {
                assert_eq!(via(&p, mode, Asker::Own, WRITE, call), answers, "{mode:?}");
                assert_eq!(
                    via(
                        &p,
                        mode,
                        Asker::SubAgent(Some("writer-worker")),
                        WRITE,
                        call
                    ),
                    answers,
                    "{mode:?}"
                );
                for from in [
                    Asker::SubAgent(Some("writer-explorer")),
                    Asker::SubAgent(Some("general")),
                    Asker::SubAgent(None),
                ] {
                    let auto = mode == AgentPermissionMode::Auto;
                    assert_eq!(via(&p, mode, from, WRITE, call), auto, "{mode:?} {from:?}");
                }
            }
        }
    }

    /// The user's split (2026-12-01; `auto` answers all of it since 2026-12-30): outside `auto`,
    /// Writer's reads and edits are answered; a destructive tool (delete, move, restore, sync,
    /// archive) and an open-world one are a card, direct or in a script.
    /// Read from the registry's own fields, so a new destructive command needs no change here.
    #[test]
    fn destructive_and_open_world_writer_tools_are_a_card_outside_auto() {
        let p = ModePolicy::new(table());
        let execute = table().name_of(Role::Codemode).unwrap();
        for mode in [
            AgentPermissionMode::Manual,
            AgentPermissionMode::AcceptEdits,
            AgentPermissionMode::DontAsk,
        ] {
            for call in [Some(execute), None] {
                for edit in ["writer_create", "writer_property_set", "writer_append"] {
                    assert!(via(&p, mode, Asker::Own, edit, call), "{edit} {mode:?}");
                }
                for card in [
                    "writer_delete",
                    "writer_move",
                    "writer_git_restore",
                    "writer_git_sync",
                    "writer_project_archive",
                ] {
                    assert!(!via(&p, mode, Asker::Own, card, call), "{card} {mode:?}");
                }
            }
        }
    }

    /// ADR 2026-11-30 addendum 2026-12-03: one `run_python`, and the app decides. The backend never
    /// asks for it, whatever the call sets (the app's own card, ticket or "Always allow" does, in
    /// every mode): answered in every mode but Plan, which the server denies. A tool the backend
    /// asks about by an argument (`create overwrite`) still asks.
    #[test]
    fn run_python_is_the_apps_to_approve_and_the_backend_never_asks() {
        let p = ModePolicy::new(table());
        let action = "writer_run_python";
        for mode in [
            AgentPermissionMode::Manual,
            AgentPermissionMode::AcceptEdits,
            AgentPermissionMode::DontAsk,
        ] {
            for args in [
                Some(json!({"code": "print(1)"})),
                Some(json!({"code": "x", "online": true})),
                Some(json!({"code": "x", "secrets": "A_KEY"})),
                None,
            ] {
                assert!(
                    via_args(&p, mode, Asker::Own, action, None, args.as_ref()),
                    "{mode:?} {args:?}"
                );
            }
            assert!(!via_args(
                &p,
                mode,
                Asker::Own,
                "writer_create",
                None,
                Some(&json!({"overwrite": true}))
            ));
        }
        assert!(!via_args(
            &p,
            AgentPermissionMode::Plan,
            Asker::Own,
            action,
            None,
            Some(&json!({"code": "x"}))
        ));
    }

    /// ADR 2026-12-02 Addendum: the skill tools carry no backend card in any mode. The call goes to
    /// the app, whose own card is the approval (nothing is written without a ticket), so this
    /// policy answers it `once` direct or inside a codemode script, in `auto` as in the others;
    /// only Plan mode, which never writes, withholds it.
    #[test]
    fn the_skill_tools_reach_the_app_in_every_mode_but_plan() {
        let p = ModePolicy::new(table());
        let execute = table().name_of(Role::Codemode).unwrap();
        for tool in [
            "writer_skill_create",
            "writer_skill_update",
            "writer_skill_run",
        ] {
            for mode in [
                AgentPermissionMode::Manual,
                AgentPermissionMode::AcceptEdits,
                AgentPermissionMode::Auto,
                AgentPermissionMode::DontAsk,
            ] {
                for call in [Some(execute), None] {
                    assert!(
                        via(&p, mode, Asker::Own, tool, call),
                        "{tool} {mode:?} via {call:?}"
                    );
                }
            }
            assert!(
                !via(&p, AgentPermissionMode::Plan, Asker::Own, tool, None),
                "{tool} in plan"
            );
            // a read-only role never gets it
            assert!(!via(
                &p,
                AgentPermissionMode::Manual,
                Asker::SubAgent(Some("writer-explorer")),
                tool,
                None
            ));
        }
    }

    /// ADR 2026-12-02: the chat-bound tools reach OpenCode as the plugin's tools (`plugin_tools`),
    /// which ask the host by the name the MCP route gave them, so the answers above apply to them by
    /// that name and no tool falls into "another tool: ask". The app's own approval and the
    /// registry's cards are unchanged: the ones that keep a card (an online run) still ask.
    #[test]
    fn the_chat_bound_plugin_tools_are_answered_by_the_names_the_mcp_route_gave_them() {
        let p = ModePolicy::new(table());
        let mut seen = 0;
        for spec in crate::cli::registry::commands().filter(|c| mcp::is_tool(c) && c.chat_bound()) {
            let tool = mcp::ToolSpec::from(spec);
            let action = OpencodeAdapter.tool_name(&tool);
            seen += 1;
            assert_eq!(
                via(&p, AgentPermissionMode::Manual, Asker::Own, &action, None),
                !tool.needs_card,
                "{action}"
            );
            // Plan never writes, and a read-only role is not the main agent
            assert!(
                !via(&p, AgentPermissionMode::Plan, Asker::Own, &action, None),
                "{action} in plan"
            );
        }
        assert_eq!(seen, 9, "the chat-bound tools");
    }

    /// `create overwrite` replaces a note, so outside `auto` that call is a card, direct or in a
    /// script; unknown arguments are a card too (fail closed). A plain `create` is answered.
    #[test]
    fn a_create_that_overwrites_or_cannot_be_seen_is_a_card_outside_auto() {
        let p = ModePolicy::new(table());
        let execute = table().name_of(Role::Codemode).unwrap();
        for mode in [
            AgentPermissionMode::Manual,
            AgentPermissionMode::AcceptEdits,
            AgentPermissionMode::DontAsk,
        ] {
            for action in [
                "writer_create",
                "writer_excalidraw_create",
                "writer_chart_export",
            ] {
                for call in [Some(execute), None] {
                    let go = |args: Option<Value>| {
                        via_args(&p, mode, Asker::Own, action, call, args.as_ref())
                    };
                    assert!(go(Some(json!({"name": "A"}))), "{action} {mode:?}");
                    assert!(go(Some(json!({"overwrite": false}))), "{action}");
                    for bad in [json!(true), json!("true"), json!(1)] {
                        assert!(!go(Some(json!({"overwrite": bad}))), "{action} {bad}");
                    }
                    assert!(!go(None), "{action} unknown arguments");
                }
            }
        }
    }

    /// A direct call's arguments are the call's input when the permission carries none; a
    /// script's input is its code, never taken for them.
    #[test]
    fn a_direct_calls_input_is_read_and_a_scripts_code_is_not() {
        let p = ModePolicy::new(table());
        let execute = table().name_of(Role::Codemode).unwrap();
        let r = ["*".to_string()];
        let mut a = ask(
            Path::new("/vault"),
            Asker::Own,
            AgentPermissionMode::Manual,
            "writer_create",
            &r,
            Path::new("/vault"),
            None,
        );
        let plain = json!({"name": "A"});
        let over = json!({"overwrite": true});
        a.input = Some(&plain);
        assert!(p.auto_allow(&a));
        a.input = Some(&over);
        assert!(!p.auto_allow(&a));
        a.via = Some(execute);
        a.input = Some(&plain); // the script's code, whatever it holds: no arguments are known
        assert!(!p.auto_allow(&a));
    }

    /// The registry's destructive set is pinned: a new one is added here on purpose.
    #[test]
    fn the_destructive_and_flagged_tools_are_exactly_these() {
        let mut destructive: Vec<String> = Vec::new();
        let mut flagged: Vec<String> = Vec::new();
        for c in crate::cli::registry::commands() {
            if c.destructive || c.open_world {
                destructive.push(c.name.to_string());
            }
            for f in c.asks_when {
                flagged.push(format!("{}:{f}", c.name));
            }
        }
        destructive.sort();
        flagged.sort();
        assert_eq!(
            destructive,
            [
                "delete",
                "git:resolve",
                "git:restore",
                "git:sync",
                "move",
                "project:archive",
                "project:unarchive"
            ]
        );
        assert_eq!(
            flagged,
            [
                "chart:export:overwrite",
                "create:overwrite",
                "excalidraw:create:overwrite",
                "run_python:online",
                "run_python:secrets"
            ]
        );
    }

    /// Only the registry's tools of the `writer` server are Writer's: a name that merely starts
    /// with `writer_`, another server and a core action are not.
    #[test]
    fn a_name_that_only_starts_with_writer_is_not_writers_tool() {
        let p = ModePolicy::new(table());
        let execute = table().name_of(Role::Codemode).unwrap();
        for action in [
            "writer_not_a_tool",
            "writer_",
            "slack_send_message",
            "webfetch",
        ] {
            for mode in [
                AgentPermissionMode::Manual,
                AgentPermissionMode::AcceptEdits,
                AgentPermissionMode::DontAsk,
            ] {
                assert!(
                    !via(&p, mode, Asker::Own, action, Some(execute)),
                    "{action}"
                );
                assert!(!via(&p, mode, Asker::Own, action, None), "{action}");
            }
        }
        // every registry tool is Writer's, with the table's prefix, but the ones that keep a card
        for t in mcp::tools() {
            let action = format!("writer_{}", t.name);
            assert_eq!(
                p.writer_tools.contains_key(&action),
                !t.needs_card,
                "{action}"
            );
        }
    }

    /// 2026-12-30: `auto` accepts whatever OpenCode asks, like OpenCode's own. One row for each kind
    /// of request there is, and what a card depends on in the other modes: whoever asks, direct or
    /// from a script, with or without the arguments, `auto` shows none. What is left to say about
    /// `auto` is the gateway's rows, and the refusals that are no request (the shell gate's, the
    /// denies of the config file).
    #[test]
    fn auto_answers_every_request_there_is() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("notes")).unwrap();
        let p = ModePolicy::new(table());
        let auto = AgentPermissionMode::Auto;
        let execute = table().name_of(Role::Codemode).unwrap();
        // (action, resource, answered in a chat of the gateway too)
        let mut requests: Vec<(String, &str, bool)> = [
            ("edit", "notes/a.md", true),
            ("edit", ".writer/memory/MEMORY.md", true),
            ("edit", "notes/*.md", true),
            ("edit", "../elsewhere.md", true),
            ("edit", "/etc/hosts", true),
            ("edit", ".obsidian/app.json", false),
            ("edit", ".git/config", false),
            // a worktree, by its tool and by the API
            ("edit", ".", true),
            (API_ACTION, "POST /api/worktree", true),
            (API_ACTION, "GET /api/session", true),
            (API_ACTION, "POST /api/session", true),
            (config::EXTERNAL_FOLDER, "/elsewhere/*", true),
            ("webfetch", "https://example.com/a", true),
            ("opencode_session_move", "/vault/notes", true),
            ("opencode_session_rename", "*", true),
            ("opencode_list_mcp_resources", "*", true),
            ("slack_send_message", "*", true),
            ("doom_loop", "*", true),
            ("shell", "rm x", true),
            ("shell", "ps -E", true),
        ]
        .map(|(a, r, g)| (a.to_string(), r, g))
        .to_vec();
        // every tool of the table by its name, and every tool of Writer's: the destructive ones, the
        // ones an argument makes ask, the ones the app has a card of its own for
        let rows = table().rows().iter().map(|r| r.name.clone());
        let writers = mcp::tools()
            .into_iter()
            .map(|t| OpencodeAdapter.tool_name(&t));
        requests.extend(rows.chain(writers).map(|name| (name, "*", true)));
        let overwrite = json!({"overwrite": true, "online": true, "secrets": "A_KEY"});
        for (action, resource, gateway) in &requests {
            let r = [resource.to_string()];
            for from in [
                Asker::Own,
                Asker::SubAgent(Some("writer-worker")),
                Asker::SubAgent(Some("writer-explorer")),
                Asker::SubAgent(None),
            ] {
                for via in [None, Some(execute)] {
                    for args in [None, Some(&overwrite)] {
                        let mut a = ask(&root, from, auto, action, &r, &root, None);
                        a.via = via;
                        a.args = args;
                        assert!(p.auto_allow(&a), "{action} {resource} {from:?} {via:?}");
                        a.unattended = true;
                        assert_eq!(p.auto_allow(&a), *gateway, "gateway: {action} {resource}");
                    }
                }
            }
        }
        // the same requests are not all answered anywhere else
        for mode in MODES.into_iter().filter(|m| *m != auto) {
            let cards = requests.iter().filter(|(a, r, _)| {
                let r = [r.to_string()];
                !p.auto_allow(&ask(&root, Asker::Own, mode, a, &r, &root, None))
            });
            assert!(cards.count() > 20, "{mode:?}");
        }
    }

    /// C13, C15: a worktree runs the project's start command. OpenCode files the tool under `edit` on
    /// the project's folder, `.` from the folder itself and `..` from below it: outside `auto` it is a
    /// card of its own in every mode, and no rule kept for edits is asked about it.
    #[test]
    fn creating_a_worktree_is_its_own_card_outside_auto_wherever_the_chat_stands() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let project = root.join("P/p");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("a.md"), "x").unwrap();
        let p = ModePolicy::new(table());
        let absolute = project.to_string_lossy().into_owned();
        // a link does not make a file of the folder it leads to
        let link = root.join("link");
        std::os::unix::fs::symlink(&project, &link).unwrap();
        let link = link.to_string_lossy().into_owned();
        for mode in MODES {
            for cwd in [&project, &root] {
                for (action, resource) in [
                    ("edit", "."),
                    ("edit", ".."),
                    ("edit", absolute.as_str()),
                    ("edit", link.as_str()),
                    (API_ACTION, "POST /api/worktree"),
                ] {
                    let r = [resource.to_string()];
                    let a = ask(&root, Asker::Own, mode, action, &r, cwd, None);
                    assert_eq!(
                        p.auto_allow(&a),
                        mode == AgentPermissionMode::Auto,
                        "{mode:?} {resource}"
                    );
                    assert_eq!(p.asks_every_time(&a), Some(WORKTREE_CREATE), "{resource}");
                }
            }
            // a file is no worktree, there or not; nor is another route
            for (action, resource) in [
                ("edit", "a.md"),
                ("edit", "new.md"),
                (API_ACTION, "GET /api/worktree"),
                ("read", "."),
            ] {
                let r = [resource.to_string()];
                let a = ask(&root, Asker::Own, mode, action, &r, &project, None);
                assert_eq!(p.asks_every_time(&a), None, "{action} {resource}");
            }
        }
    }

    /// Another server's tool, a page and OpenCode's own API are a card outside `auto`, direct or from
    /// a script (ADR 2026-11-30).
    #[test]
    fn another_servers_tool_and_the_web_are_a_card_outside_auto() {
        let p = ModePolicy::new(table());
        let execute = table().name_of(Role::Codemode).unwrap();
        for mode in MODES
            .into_iter()
            .filter(|m| *m != AgentPermissionMode::Auto)
        {
            for action in [
                "slack_send_message",
                "opencode_list_mcp_resources",
                "webfetch",
                API_ACTION,
            ] {
                for call in [Some(execute), None] {
                    assert!(
                        !via(&p, mode, Asker::Own, action, call),
                        "{action} {mode:?}"
                    );
                }
            }
        }
    }

    /// The rules never change for this: `auto` still has no session rule, so a read-only role
    /// below it stays denied by its own rules.
    #[test]
    fn auto_gets_no_session_rule_for_the_codemode_answer() {
        let p = ModePolicy::new(table());
        assert!(p.session_rules(AgentPermissionMode::Auto).is_empty());
        assert!(p.child_rules(AgentPermissionMode::Auto).is_none());
    }

    #[test]
    fn a_policy_of_a_vault_builds_the_config_and_one_without_fails() {
        let launch = super::super::transport_tests::launch(AgentPermissionMode::Manual);
        assert!(ModePolicy::new(table()).config(&launch).is_err());
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("AGENTS.md"), "x").unwrap();
        let text = ModePolicy::new(table())
            .for_vault(root.clone())
            .config(&launch)
            .unwrap()
            .unwrap();
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["agents"]["writer"]["mode"], "primary");
        assert_eq!(
            v["instructions"],
            json!([root.join("AGENTS.md").to_string_lossy()])
        );
        // the same launch is the same text: no rewrite, no reload
        assert_eq!(
            text,
            ModePolicy::new(table())
                .for_vault(root)
                .config(&launch)
                .unwrap()
                .unwrap()
        );
    }

    /// A chat start renders the config from its own launch: a feature switch between two starts
    /// gives the next chat the bundle's new folder (ADR 2026-12-01), and the same launch the same text.
    #[test]
    fn each_start_puts_its_bundle_folder_in_the_config() {
        use crate::agent::skills_wiring::SkillsAdapter;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join(".claude/skills")).unwrap();
        let policy = ModePolicy::new(table()).for_vault(root.clone());
        let skills_of = |bundle: &str| {
            let mut launch = super::super::transport_tests::launch(AgentPermissionMode::Manual);
            let b = crate::managed_skills::Bundle::at(bundle, &["writer-cli"]);
            launch.skills = vec![super::super::adapter::OpencodeAdapter.launch_bundle(&b)];
            let text = policy.config(&launch).unwrap().unwrap();
            serde_json::from_str::<Value>(&text).unwrap()["skills"].clone()
        };
        let vault = root.join(".claude/skills").to_string_lossy().into_owned();
        assert_eq!(
            skills_of("/data/agent-skills/writer-aaaaaaaa"),
            json!([vault, "/data/agent-skills/writer-aaaaaaaa/skills"])
        );
        assert_eq!(
            skills_of("/data/agent-skills/writer-bbbbbbbb"),
            json!([vault, "/data/agent-skills/writer-bbbbbbbb/skills"])
        );
    }

    /// What a real server asks for a folder outside the session's directory (C11, 2.5.1, the chat's
    /// temp folder as it was captured): the folder as a whole as `external_directory`, then the
    /// file itself, or a shell command. Since the split the chat's temp folder is no one's but the
    /// runs': every one of these asks is a card, in every mode but Auto (which answers everything for any
    /// folder), for the chat and for a sub-agent.
    #[test]
    fn the_asks_a_real_server_sends_for_the_chats_temp_folder_are_cards() {
        let p = ModePolicy::new(table());
        let fixture: Value = serde_json::from_str(include_str!(
            "../fixtures/global-c11-outside-session-folder.json"
        ))
        .unwrap();
        let mut seen = 0;
        for variant in fixture["variants"].as_array().unwrap() {
            for a in variant["asks"].as_array().unwrap() {
                let action = a["action"].as_str().unwrap();
                let resources: Vec<String> = a["resources"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|r| r.as_str().unwrap().replace("<work>", "/work"))
                    .collect();
                // (Auto answers everything, for any folder)
                for mode in MODES
                    .into_iter()
                    .filter(|m| *m != AgentPermissionMode::Auto)
                {
                    for from in [Asker::Own, Asker::SubAgent(Some("writer-worker"))] {
                        let a = ask(
                            Path::new("/vault"),
                            from,
                            mode,
                            action,
                            &resources,
                            Path::new("/vault"),
                            None,
                        );
                        assert!(!p.auto_allow(&a), "{action} {resources:?} {mode:?}");
                        seen += 1;
                    }
                }
            }
        }
        assert!(seen > 20, "{seen}");
    }
}
