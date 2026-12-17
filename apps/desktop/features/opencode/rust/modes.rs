//! What Writer's permission modes mean to OpenCode, built from the evidence of spec section 10.9
//! (decided in auto mode, review) and ADR 2026-11-30 (read-only shell, code mode in `auto`):
//!
//! - the session's rules are **empty** in every mode but Plan, so a role's own (agent-level) rules
//!   hold and nothing is loosened for a sub-agent; Writer never writes a session-level allow;
//! - **Plan** is an allow-list at session level: deny everything, then allow the read tools of the
//!   tool table. A sub-agent inherits it (and is given it again on creation, and on a mode change).
//!   Shell stays denied there: the server enforces the deny, and Writer answers nothing in Plan;
//! - accepting edits, the chat's own writes to its memory folder, a shell command that only reads
//!   and, in `auto`, the calls of a codemode script are Writer's own `once` reply, never a rule
//!   (A12): the memory folder is the chat's own only, and in Plan the server denies the edit before
//!   anyone is asked. Under accept-edits a **worker** sub-agent of the chat is answered too, for an
//!   edit confined to the vault (decided with the user, 2026-11-24);
//! - a **read-only shell command** (`shell_readonly`: every segment a listed program with no
//!   writing argument, nothing it cannot read) is answered in every mode but Plan, for the chat and
//!   its sub-agents; anything else asks, so only a command that changes something is a card and an
//!   "Always allow" (ADR 2026-11-30);
//! - a call of **Writer's own MCP tools** that reads or edits (direct, or inside a codemode script)
//!   is answered `once` in every mode but Plan; a destructive or open-world one (delete, move,
//!   restore, sync, archive: `CommandSpec::destructive`/`open_world`), a call that sets an argument
//!   of the tool's `asks_when` (`create overwrite`) and any other server's tool ask. `run_python`
//!   is answered whatever it sets: the app asks for an online call (`approves_in_app`, ADR
//!   2026-11-30 addendum 2026-12-03) (decided with the user, ADR 2026-11-30 amended 2026-12-01);
//! - `auto` approves everything itself (2026-12-07, decided with the user): accept-edits plus
//!   every other request of the chat (or a writing role) is answered `once` — direct shell and
//!   web included, and the inner calls of a codemode script whatever server they target —
//!   **except the real-risk cards**: a destructive or open-world Writer tool, a Writer tool call
//!   that sets its `asks_when` argument (or whose arguments are unseen), an edit that is not
//!   confined to the vault (`.git`, `.obsidian`, a link out, outside), and the question tool.
//!   A shell call is never carded here (2026-12-12, decided with the user: `auto` accepts every
//!   command, even one Writer has not seen or that reads a process's environment); the shell
//!   gate still refuses what it refuses (secrets, pip, offline curl) before this answer counts.
//!   Code Mode is a proper path again
//!   (2026-12-07), Writer's own tools included (`codemode: true` on its server entry; direct
//!   in a session that denies `execute`, like Plan): its tools arrive as inner calls of
//!   `execute` scripts and the risk cards above hold there too. `dontAsk` is manual (decided with
//!   the user, 2026-11-24; `auto` and codemode: 2026-11-30, widened 2026-12-07).

use super::adapter::OpencodeAdapter;
use super::config::{self, ConfigInput};
use super::opencode_api::ModelRef;
use super::transport::{Ask, Asker, Policy, ShellCall};
use crate::agent::events::AgentPermissionMode;
use crate::agent::mcp_wiring::ToolsAdapter;
use crate::agent::roles::{backend_name, registry};
use crate::agent::shell_readonly;
use crate::agent::tool_table::{is_plan_tool, Kind, Role, ToolTable};
use crate::agent::transport::LaunchConfig;
use crate::cli::mcp::{self, ToolSpec};
use crate::pysandbox::chat_tmp::is_plain_path;
use crate::vault_ops;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The slugs of the models the user switched off.
pub type Disabled = Arc<dyn Fn() -> Vec<String> + Send + Sync>;

/// The session rules of Plan, like Claude's plan mode: nothing is written and nothing has a side
/// effect, but the agent can still look things up and ask. An allow-list behind `*: deny`, all of
/// it derived from the tables (a tool's name is its permission action):
///
/// - the table's `read` and `search` tools, and its `fetch` tools (web fetch and search);
/// - the table's question tool (`Role::Question`) and its launch tool (`Role::Launch`: a
///   sub-agent is held to Plan as well, it inherits these rules and is given them again);
/// - Writer's own MCP tools whose kind in the registry (`CommandSpec::row`) is `read` or `search`
///   and that the registry does not mark as writing (both must say read), and the reads the app approves itself
///   (`approves_in_app`: `run_python`, whose online calls are the app's card), spelled with the
///   table's MCP prefix (`is_plan_tool`).
///
/// Everything else stays denied: edit, write, patch, shell, the codemode `execute` tool (its inner
/// calls were never captured against session rules, so it is not allowed), todos, skills, and any
/// Writer tool that writes or controls the app.
pub fn plan_rules(table: &ToolTable, mcp_tools: &[ToolSpec]) -> Vec<Value> {
    let mut names: Vec<String> = table
        .rows()
        .iter()
        .filter(|r| {
            matches!(r.kind, Kind::Read | Kind::Search | Kind::Fetch)
                || matches!(r.role, Some(Role::Question | Role::Launch))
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
    rules.extend(names.into_iter().map(|n| config::rule(&n, "allow")));
    rules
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

/// The chat's own writes to its temp folder (`ask.temp`, ADR 2026-12-17): the permission is `edit`
/// and every resource is a file inside the folder, by the folder's one rule (`TempRoot::holds`:
/// still the folder that was made, no link on its way there); a relative resource is the session
/// directory's, so it is in the vault, not here. No pattern.
pub fn writes_only_temp(edit_action: &str, ask: &Ask<'_>) -> bool {
    let Some(temp) = ask.temp else {
        return false;
    };
    ask.action == edit_action
        && !ask.resources.is_empty()
        && ask
            .resources
            .iter()
            .all(|r| is_plain_path(r) && Path::new(r) != temp.path() && temp.holds(Path::new(r)))
}

/// The permission OpenCode asks before a file tool works on a folder outside the session's
/// directory, its resource that folder followed by `/*` (recorded with 2.5.1,
/// `fixtures/global-c11-outside-session-folder.json`: before the `edit` of a `write` or an `edit`,
/// and alone for a `read`; never for a shell command). The path is the call's own, links not
/// resolved: a call through a link in the folder asks for `<link>/*`. NOT recorded with the
/// contract's own 2.4.0: an ask of another action or shape there falls to the normal path (a card).
pub const EXTERNAL_DIRECTORY: &str = "external_directory";

impl ModePolicy {
    /// An [`EXTERNAL_DIRECTORY`] ask for the chat's temp folder only (ADR 2026-12-17): every
    /// resource is the folder or a folder in it, then `/*` and no other pattern, and what the call
    /// reaches there holds no link: the ask names the folder, not the file, so a link to a file
    /// placed directly in it (`<temp>/k` to somewhere else) asks for the same `<temp>/*` as a
    /// plain file does, and the server follows it. So it is answered only when the call's own
    /// path is known (its tool's primary argument, in the folder the ask names) and passes the
    /// one rule (`TempRoot::holds_deep`), or when the whole folder it names holds no link. The tool's
    /// own ask that follows (an edit) is decided by its own rule.
    pub fn reaches_only_temp(&self, ask: &Ask<'_>) -> bool {
        let Some(temp) = ask.temp else {
            return false;
        };
        // the path the call is given, from the argument the tool table declares as its path
        // (never its `primary` one: a search's is its pattern); a tool with none declared, or
        // one that was not given it, is not known to stay where the ask says
        let called = ask.via.zip(ask.input).and_then(|(tool, input)| {
            self.table
                .path_keys(tool)
                .iter()
                .find_map(|k| input.get(k.as_str()).and_then(Value::as_str))
        });
        ask.action == EXTERNAL_DIRECTORY
            && !ask.resources.is_empty()
            && ask.resources.iter().all(|r| {
                r.strip_suffix("/*").is_some_and(|dir| {
                    let folder = Path::new(dir);
                    is_plain_path(dir)
                        && temp.holds(folder)
                        && called.is_some_and(|c| {
                            is_plain_path(c)
                                && Path::new(c).starts_with(folder)
                                && temp.holds_deep(Path::new(c))
                        })
                })
            })
    }
}

fn in_memory(ask: &Ask<'_>, memory: &Path, resource: &str) -> bool {
    vault_file(ask, resource).is_some_and(|abs| abs != memory && abs.starts_with(memory))
}

/// The file a resource names, when it is one file inside the vault that no link leads out of: no
/// pattern, `vault_ops::confine_with` for the rest (the one confinement, memory's and a worker's).
fn vault_file(ask: &Ask<'_>, resource: &str) -> Option<PathBuf> {
    if resource.is_empty() || resource.contains(['*', '?', '[', '{', '\0']) {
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

/// The permission actions of Writer's own MCP tools, partitioned by `ToolSpec::needs_card`
/// (`destructive` or `open_world`): the ones Writer answers itself (see
/// `ModePolicy::writer_tools`), each with the arguments that make one call ask
/// (`ToolSpec::asks_when`), and the risky ones that keep their card in every mode
/// (`writer_risky`). The registry's tools as the adapter names them.
fn writer_tool_actions(mcp_tools: &[ToolSpec]) -> (HashMap<String, ToolSpec>, HashSet<String>) {
    let mut answered = HashMap::new();
    let mut risky = HashSet::new();
    for tool in mcp_tools {
        let name = OpencodeAdapter.tool_name(tool);
        if tool.needs_card {
            risky.insert(name);
        } else {
            answered.insert(name, tool.clone());
        }
    }
    (answered, risky)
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

/// The mode OpenCode runs a Writer mode as, for what edits: Claude's `auto` is accept-edits and
/// `dontAsk` is manual (decided with the user, 2026-11-24). What else `auto` adds is not here:
/// the codemode answer (`ModePolicy::codemode_call`) and, since 2026-12-07, everything else
/// (`ModePolicy::auto_mode`), each gated as its doc says.
fn effective(mode: AgentPermissionMode) -> AgentPermissionMode {
    match mode {
        AgentPermissionMode::Auto => AgentPermissionMode::AcceptEdits,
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
    /// The permission actions of Writer's own destructive or open-world MCP tools
    /// (`ToolSpec::needs_card`), the other half of [`writer_tool_actions`]' partition: a card
    /// in every mode, `auto` and a codemode script included (2026-12-07).
    writer_risky: HashSet<String>,
    /// The vault root (canonical): without it the policy does not own the config file.
    root: Option<PathBuf>,
}

impl ModePolicy {
    pub fn new(table: &'static ToolTable) -> Self {
        let (writer_tools, writer_risky) = writer_tool_actions(&mcp::tools());
        Self {
            plan: plan_rules(table, &mcp::tools()),
            disabled: Arc::new(Vec::new),
            providers_off: Arc::new(Vec::new),
            table,
            edit_action: table.name_of(Role::Replace).map(String::from),
            shell_action: table.name_of(Role::Shell).map(String::from),
            codemode: table.name_of(Role::Codemode).map(String::from),
            writer_tools,
            writer_risky,
            root: None,
        }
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
        let reads = |c: &str| shell_readonly::is_read_only_within(c, Some(ask.root), ask.temp);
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

    /// In `auto`, any call a codemode script makes, whatever server it targets (the permission's
    /// source is the `execute` call; its action is the inner tool). Same askers as above. A
    /// Writer tool that keeps its card never reaches this answer: `auto_allow` refuses those first.
    fn codemode_call(&self, ask: &Ask<'_>) -> bool {
        ask.mode == AgentPermissionMode::Auto
            && ask.via.is_some()
            && ask.via == self.codemode.as_deref()
            && match ask.from {
                Asker::Own => true,
                Asker::SubAgent(agent) => may_write(agent),
            }
            // a script takes the same risk cards as a direct call (2026-12-07 review): an
            // unconfined edit and the question tool. A shell request is never one (2026-12-12):
            // `auto` accepts every command, however it was routed.
            && !self.auto_card_risk(ask)
    }

    /// Whether `auto` cards this request however it was routed (direct or inside a codemode
    /// script): the exceptions `auto_mode` names, shared with `codemode_call` so a script
    /// cannot answer a request a direct call would card.
    ///
    /// A shell request is never a card here (2026-12-12, decided with the user: `auto` accepts
    /// every command, even one whose text Writer has not seen or that reads a process's
    /// environment). The shell gate still refuses what it refuses (secrets, pip, offline curl)
    /// before this answer counts, for a command Writer can read.
    fn auto_card_risk(&self, ask: &Ask<'_>) -> bool {
        let row = self.table.row(ask.action);
        if row.is_some_and(|r| r.role == Some(Role::Question)) {
            return true;
        }
        if row.is_some_and(|r| r.kind == Kind::Edit) {
            return !confined_edit(ask.action, ask);
        }
        false
    }

    fn edit_allowed(&self, ask: &Ask<'_>) -> bool {
        let Some(edit) = self.edit_action.as_deref() else {
            return false;
        };
        // the chat's temp folder is its own in every mode but Plan, like its memory folder (ADR
        // 2026-12-17, 3): the chat's, or a role that may write
        let own_temp = ask.mode != AgentPermissionMode::Plan
            && match ask.from {
                Asker::Own => true,
                Asker::SubAgent(agent) => may_write(agent),
            }
            && writes_only_temp(edit, ask);
        own_temp
            || match (effective(ask.mode), ask.from) {
                (AgentPermissionMode::AcceptEdits, Asker::Own) => confined_edit(edit, ask),
                (AgentPermissionMode::AcceptEdits, Asker::SubAgent(agent)) => {
                    may_write(agent) && confined_edit(edit, ask)
                }
                (AgentPermissionMode::Manual, Asker::Own) => writes_only_memory(edit, ask),
                _ => false,
            }
    }

    /// In `auto`, everything else the chat (or a writing role) asks is answered `once`
    /// (2026-12-07, decided with the user: everything is approved unless there is a real risk):
    /// direct shell and web calls, another server's tool, skills, todos, launching a sub-agent.
    /// A **shell call is always answered**, seen or not (2026-12-12, decided with the user:
    /// `auto` accepts every command); a command Writer can read still passes the shell gate
    /// first, and what the gate refuses is refused. The exceptions, each a card:
    ///
    /// - an **edit that is not confined** to the vault (`confined_edit`: outside, `.git`,
    ///   `.obsidian`, a link out, a pattern) — `edit_allowed` already answered the confined ones
    ///   under accept-edits/`auto`, so what reaches here is refused;
    /// - the **question** tool: it exists to ask the user;
    /// - a **Writer tool** of either set (`writer_tools`, `writer_risky`): the safe ones were
    ///   answered above, a destructive one or a call setting its `asks_when` never is.
    ///
    /// A read-only role is never answered here (its own rules deny it, and `may_write` says no);
    /// Plan is not `auto`.
    fn auto_mode(&self, ask: &Ask<'_>) -> bool {
        if ask.mode != AgentPermissionMode::Auto {
            return false;
        }
        if matches!(ask.from, Asker::SubAgent(agent) if !may_write(agent)) {
            return false;
        }
        if self.writer_tools.contains_key(ask.action) || self.writer_risky.contains(ask.action) {
            return false;
        }
        !self.auto_card_risk(ask)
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
        (mode == AgentPermissionMode::Plan).then(|| self.plan.clone())
    }

    fn agent(&self, _: AgentPermissionMode) -> Option<String> {
        Some(config::AGENT.into())
    }

    fn refuse_provider(&self, model: &ModelRef) -> Option<String> {
        (self.providers_off)().contains(&model.providerID).then(|| {
            format!(
                "The provider of {} is switched off in Settings > Agent > OpenCode",
                model.slug()
            )
        })
    }

    fn refuse_model(&self, model: &ModelRef) -> Option<String> {
        let slug = model.slug();
        if let Some(why) = self.refuse_provider(model) {
            return Some(why);
        }
        (self.disabled)()
            .contains(&slug)
            .then(|| format!("The model {slug} is switched off in Settings > Agent > OpenCode"))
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

    /// The one place the rule lives. Before anything is answered, a call of Writer's own
    /// destructive or open-world tool, or one that sets the tool's `asks_when` argument (or
    /// whose arguments Writer cannot see), is a card in every mode — `auto` and a codemode
    /// script included (2026-12-07). Then Writer answers, in this order:
    ///
    /// 1. a **read-only shell command** (every mode but Plan, the chat and its sub-agents);
    /// 2. a call of **Writer's own reading or editing MCP tools**, direct or inside a codemode
    ///    script, in every mode but Plan (the chat's, or a writing role's), unless it sets the
    ///    tool's destructive flag; a call of any other server is a card;
    /// 3. in `auto`, any **inner call of a codemode script**, whatever server (same askers);
    ///    Code Mode is allowed again (2026-12-07), Writer's tools included: they arrive this
    ///    way too, and the risk cards above hold in a script;
    /// 4. over `effective(mode)`. Accept-edits (and `auto`): the chat's own edit and a writing
    ///    sub-agent's edit are answered when `confined_edit` (so `.obsidian`, `.git` and anything
    ///    outside the vault always get a card); direct shell and web never **here**. Manual: only
    ///    the chat's own memory folder. Plan: nothing is written, so nothing is answered. A
    ///    sub-agent is only answered under accept-edits, and never writes the chat's memory unasked;
    /// 5. in `auto`, **everything else** (`auto_mode`, 2026-12-07): the chat's (or a writing
    ///    role's) direct shell call, seen or not (2026-12-12), web, another server's tool and
    ///    the rest are answered, with the named exceptions there. A shell request with a known
    ///    command still passes the shell gate first (the transport): what it refuses is refused,
    ///    whatever this answer says.
    fn auto_allow(&self, ask: &Ask<'_>) -> bool {
        if self.writer_risky.contains(ask.action) {
            return false;
        }
        if self
            .writer_tools
            .get(ask.action)
            .is_some_and(|tool| tool.backend_asks(self.arguments(ask)))
        {
            return false;
        }
        self.reads_only(ask)
            || self.reaches_only_temp(ask)
            || self.writer_tool_call(ask)
            || self.codemode_call(ask)
            || self.edit_allowed(ask)
            || self.auto_mode(ask)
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
            .map(|r| {
                assert_eq!(r["effect"], "allow");
                assert_eq!(r["resource"], "*");
                r["action"].as_str().unwrap().to_string()
            })
            .collect()
    }

    #[test]
    fn plan_allows_what_looks_things_up_asks_and_launches_and_nothing_that_writes() {
        let t = table();
        let names = allowed(&plan_rules(t, &mcp::tools()));
        // the table's own rows, by kind and role
        for n in [
            "read",
            "glob",
            "grep",
            "webfetch",
            "websearch",
            "question",
            "subagent",
        ] {
            assert!(names.contains(&n.to_string()), "{n}: {names:?}");
        }
        // every allowed tool of the table is a read, search, fetch, question or launch row
        for n in names.iter().filter(|n| !n.starts_with("writer_")) {
            let row = t.row(n).unwrap();
            assert!(
                matches!(row.kind, Kind::Read | Kind::Search | Kind::Fetch)
                    || matches!(row.role, Some(Role::Question | Role::Launch)),
                "{n}"
            );
        }
        // and none that changes anything or runs code
        for n in [
            "edit",
            "write",
            "apply_patch",
            "shell",
            "execute",
            "todowrite",
            "skill",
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
                assert_eq!(child.as_deref(), Some(rules.as_slice()));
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
            temp: None,
            via: None,
            input: None,
            args: None,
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
    /// one prompt): under Plan's shape of rules (`*: deny` and one allowed `writer_` read) the model
    /// did not call `execute`; it called the allowed read directly, and nobody was asked. Whether
    /// `execute` was offered to it is not shown, nor whether an `execute`'s inner calls are gated
    /// per tool, so Plan keeps it denied.
    #[test]
    fn captured_plan_run_did_not_call_execute_and_the_allowed_read_ran_directly() {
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
        let names = allowed(&plan_rules(t, &mcp::tools()));
        assert!(!names.contains(&execute.to_string()));
        assert!(names.contains(&format!("{prefix}search")));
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
                        "execute",
                        "skill",
                        "todowrite",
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

    /// `auto` answers edits as accept-edits does (the confined ones), and shell commands and
    /// web besides (2026-12-07); `dontAsk` is manual: asked every time.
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
        // an edit out of the vault is a card in `auto` too
        assert!(!allows(&p, auto, "edit", ".writer/memory/../../notes.md"));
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

    /// The chat's own edit gets the worker's confinement under accept-edits and `auto`: a note in
    /// the vault is answered; `.obsidian`, `.git`, a path outside and a link out are cards.
    #[cfg(unix)]
    #[test]
    fn the_chats_own_edit_is_confined_to_the_vault_under_accept_edits_and_auto() {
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
        for mode in [AgentPermissionMode::AcceptEdits, AgentPermissionMode::Auto] {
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
            ] {
                assert!(!check(mode, bad), "{mode:?} {bad}");
            }
        }
        // `dontAsk` and manual answer none of them
        for mode in [AgentPermissionMode::DontAsk, AgentPermissionMode::Manual] {
            assert!(!check(mode, "notes/a.md"), "{mode:?}");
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
        // `auto` is accept-edits: the worker rule holds there too, and `dontAsk` is manual
        let auto = AgentPermissionMode::Auto;
        assert!(check(auto, worker, "edit", &["notes/a.md"]));
        assert!(!check(auto, worker, "edit", &["dir-out/f.md"]));
        assert!(!check(
            auto,
            Asker::SubAgent(Some("writer-explorer")),
            "edit",
            &["notes/a.md"]
        ));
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
        for mode in MODES.into_iter().filter(|m| effective(*m) != accept) {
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
    /// 2026-12-12 for every one), where a shell command is answered for the chat and a writing
    /// role whether its text was seen or not (the shell gate still refuses what it refuses, in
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
                let auto_answered = mode == AgentPermissionMode::Auto && from != explorer;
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
                    assert!(!via(&p, mode, from, WRITE, call), "{mode:?} {from:?}");
                }
            }
        }
    }

    /// The user's split (2026-12-01, widened 2026-12-07): outside `auto`, Writer's reads and
    /// edits are answered; a destructive tool (delete, move, restore, sync, archive) and an
    /// open-world one keep a card in every mode, `auto` included, direct or in a script.
    /// Read from the registry's own fields, so a new destructive command needs no change here.
    #[test]
    fn destructive_and_open_world_writer_tools_keep_their_card_in_every_mode() {
        let p = ModePolicy::new(table());
        let execute = table().name_of(Role::Codemode).unwrap();
        for mode in [
            AgentPermissionMode::Manual,
            AgentPermissionMode::AcceptEdits,
            AgentPermissionMode::Auto,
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
        // `auto` included, and in a script as direct (2026-12-07): the loop above has both
        assert!(!via(
            &p,
            AgentPermissionMode::Auto,
            Asker::Own,
            "writer_delete",
            Some(execute)
        ));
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
        assert_eq!(seen, 6, "the chat-bound tools");
    }

    /// `create overwrite` replaces a note, so that call is a card in every mode, `auto`
    /// included, direct or in a script; unknown arguments are a card too (fail closed). A plain
    /// `create` is answered.
    #[test]
    fn a_create_that_overwrites_or_cannot_be_seen_is_a_card_even_in_auto() {
        let p = ModePolicy::new(table());
        let execute = table().name_of(Role::Codemode).unwrap();
        for mode in [
            AgentPermissionMode::Manual,
            AgentPermissionMode::AcceptEdits,
            AgentPermissionMode::Auto,
            AgentPermissionMode::DontAsk,
        ] {
            for action in ["writer_create", "writer_excalidraw_create"] {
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
        // `auto` included, direct and in a script (2026-12-07): the loop above has both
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

    /// ADR 2026-11-30 (S3), amended 2026-12-01 and 2026-12-07: in `auto` any action of another
    /// server, direct or an inner call of a script, is answered; outside `auto` it is a card.
    #[test]
    fn auto_answers_other_servers_calls_direct_and_through_execute_and_other_modes_ask() {
        let p = ModePolicy::new(table());
        let execute = table().name_of(Role::Codemode).unwrap();
        for action in ["slack_send_message", "opencode_list_mcp_resources"] {
            for mode in MODES {
                let auto = mode == AgentPermissionMode::Auto;
                assert_eq!(
                    via(&p, mode, Asker::Own, action, Some(execute)),
                    auto,
                    "{action} {mode:?}"
                );
                // a writing role, as the chat; a read-only one never
                assert_eq!(
                    via(
                        &p,
                        mode,
                        Asker::SubAgent(Some("writer-worker")),
                        action,
                        Some(execute)
                    ),
                    auto
                );
                assert!(!via(
                    &p,
                    mode,
                    Asker::SubAgent(Some("writer-explorer")),
                    action,
                    Some(execute)
                ));
                // direct, or routed through any other call: in `auto` (2026-12-07) the chat's
                // own (or a writing role's) call is answered however it was routed
                assert_eq!(
                    via(&p, mode, Asker::Own, action, None),
                    auto,
                    "{action} {mode:?}"
                );
                assert_eq!(
                    via(
                        &p,
                        mode,
                        Asker::SubAgent(Some("writer-worker")),
                        action,
                        None
                    ),
                    auto,
                    "{action} {mode:?}"
                );
                assert_eq!(
                    via(&p, mode, Asker::Own, action, Some("webfetch")),
                    auto,
                    "{action} {mode:?}"
                );
            }
        }
    }

    /// 2026-12-07: in `auto` the chat's remaining calls are answered — another action, every
    /// shell command (2026-12-12, seen or not) — and the real-risk exceptions still card: an
    /// unconfined edit, the question tool. A writing role as the chat; a read-only one never;
    /// every other mode asks for the rest.
    #[test]
    fn auto_answers_the_rest_for_the_chat_and_a_writing_role_and_cards_the_risky_rest() {
        let p = ModePolicy::new(table());
        let auto = AgentPermissionMode::Auto;
        for action in [
            "webfetch",
            "websearch",
            "skill",
            "todowrite",
            "subagent",
            "slack_send_message",
        ] {
            assert!(via(&p, auto, Asker::Own, action, None), "{action}");
            assert!(
                via(
                    &p,
                    auto,
                    Asker::SubAgent(Some("writer-worker")),
                    action,
                    None
                ),
                "{action}"
            );
            assert!(
                !via(
                    &p,
                    auto,
                    Asker::SubAgent(Some("writer-explorer")),
                    action,
                    None
                ),
                "{action}"
            );
        }
        // the question tool asks the user: never answered for them
        assert!(!via(&p, auto, Asker::Own, "question", None));
        // an edit outside the vault (or in a protected folder) is a card
        for bad in ["/etc/hosts", ".obsidian/app.json", ".git/config", "../x.md"] {
            assert!(!allows(&p, auto, "edit", bad), "{bad}");
        }
        // a shell call is answered in `auto` whether its command was seen or not (2026-12-12)
        assert!(shell_ask_of(&p, auto, Asker::Own, &["rm x"], None));
        assert!(shell_ask_of(
            &p,
            auto,
            Asker::Own,
            &["rm x"],
            Some(json!({"command": "rm x"}))
        ));
        for other in MODES.into_iter().filter(|m| *m != auto) {
            assert!(!via(&p, other, Asker::Own, "webfetch", None), "{other:?}");
            assert!(
                !via(&p, other, Asker::Own, "slack_send_message", None),
                "{other:?}"
            );
        }
        // a codemode script's inner calls take the same guards (2026-12-07 review): an
        // unconfined edit and the question tool are cards inside a script too; a shell call
        // (seen or not, 2026-12-12) and a confined edit are answered
        let execute = table().name_of(Role::Codemode).unwrap();
        let edit_via = |r: &str| {
            let res = [r.to_string()];
            let mut a = ask(
                Path::new("/vault"),
                Asker::Own,
                auto,
                "edit",
                &res,
                Path::new("/vault"),
                None,
            );
            a.via = Some(execute);
            p.auto_allow(&a)
        };
        assert!(edit_via("notes.md"));
        assert!(!edit_via(".git/config"));
        assert!(!edit_via("/etc/hosts"));
        assert!(!via(&p, auto, Asker::Own, "question", Some(execute)));
        // inside a script the server's own `resources` are the command it asks about (2.4.5
        // sends no `metadata.input` for a core tool); every shell call is answered in `auto`,
        // with or without `resources`, and whatever the command reads (2026-12-12)
        let shell_via = |resources: &[&str], args: Option<&Value>| {
            let res: Vec<String> = resources.iter().map(|r| r.to_string()).collect();
            let mut a = ask(
                Path::new("/vault"),
                Asker::Own,
                auto,
                "shell",
                &res,
                Path::new("/vault"),
                None,
            );
            a.via = Some(execute);
            a.args = args;
            p.auto_allow(&a)
        };
        assert!(shell_via(&["cargo test"], None));
        assert!(shell_via(
            &["cargo test"],
            Some(&json!({"command": "cargo test"}))
        ));
        assert!(shell_via(&[], None));
        // more than one resource, or a command that reads a process's environment, is answered
        // too (2026-12-12: `auto` accepts every command)
        assert!(shell_via(&["ls", "rm x"], None));
        assert!(shell_via(&["ps -E -o command= -p 1"], None));
        for command in [
            "ps auxe",
            "env ps -E",
            r#"echo "$(ps -E)""#,
            "ps -E",
            "cat /proc/123/environ",
            "ps aux",
            "ps -ef",
        ] {
            assert!(allows(&p, auto, "shell", command), "{command}");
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

    /// The chat's temp folder (ADR 2026-12-17) is the chat's own: an edit of a file in it is
    /// answered in every mode but Plan, for the chat and a writing role, a read-only shell command
    /// in it is answered, and a file beside it, a link planted in it or a read-only role asks.
    #[test]
    fn an_edit_or_a_read_in_the_chats_temp_folder_is_answered_and_nothing_beside_it() {
        let p = ModePolicy::new(table());
        let d = tempfile::tempdir().unwrap();
        let temp = d.path().canonicalize().unwrap().join("chat-tmp/t");
        std::fs::create_dir_all(&temp).unwrap();
        let held = crate::pysandbox::chat_tmp::TempRoot::adopt(&temp).unwrap();
        let file = temp.join("pack.json").to_string_lossy().into_owned();
        let edit = |mode, from, resource: &str| {
            let r = [resource.to_string()];
            let mut a = ask(
                Path::new("/vault"),
                from,
                mode,
                "edit",
                &r,
                Path::new("/vault"),
                None,
            );
            a.temp = Some(&held);
            p.auto_allow(&a)
        };
        for mode in MODES {
            assert_eq!(
                edit(mode, Asker::Own, &file),
                mode != AgentPermissionMode::Plan,
                "{mode:?}"
            );
        }
        let manual = AgentPermissionMode::Manual;
        // beside it, the folder itself, a pattern, `..`: a card
        let beside = d.path().join("chat-tmp/u/x").to_string_lossy().into_owned();
        assert!(!edit(manual, Asker::Own, &beside));
        assert!(!edit(manual, Asker::Own, &temp.to_string_lossy()));
        assert!(!edit(
            manual,
            Asker::Own,
            &format!("{}/*.json", temp.display())
        ));
        assert!(!edit(
            manual,
            Asker::Own,
            &format!("{}/../u/x", temp.display())
        ));
        // a link planted in it
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc", temp.join("k")).unwrap();
            assert!(!edit(
                manual,
                Asker::Own,
                &format!("{}/k/hosts", temp.display())
            ));
        }
        // a run of the chat in flight: an edit asks, as before the folder was the chat's; none in
        // flight, it is answered again
        {
            let run = held.begin_run();
            assert!(!edit(AgentPermissionMode::AcceptEdits, Asker::Own, &file));
            drop(run);
            assert!(edit(AgentPermissionMode::AcceptEdits, Asker::Own, &file));
        }
        // a role that may not write is never answered
        assert!(!edit(
            manual,
            Asker::SubAgent(Some("writer-explorer")),
            &file
        ));
        // with no folder, the same edit is a card
        let r = [file.clone()];
        let a = ask(
            Path::new("/vault"),
            Asker::Own,
            manual,
            "edit",
            &r,
            Path::new("/vault"),
            None,
        );
        assert!(!p.auto_allow(&a));
        // the folder as a whole (the ask a read or an edit raises first), with none handed to the
        // asker: a card too, which is how a chat's agent meets it (the split of ADR 2026-12-17)
        let r = [format!("{}/*", temp.display())];
        let a = ask(
            Path::new("/vault"),
            Asker::Own,
            manual,
            EXTERNAL_DIRECTORY,
            &r,
            Path::new("/vault"),
            None,
        );
        assert!(!p.auto_allow(&a));
        // a shell command that only reads in it is answered
        let shell = p.shell_action.clone().unwrap();
        let command = format!("cat '{file}'");
        let r = [command.clone()];
        let input = json!({ "command": command });
        let mut a = ask(
            Path::new("/vault"),
            Asker::Own,
            manual,
            &shell,
            &r,
            Path::new("/vault"),
            None,
        );
        a.input = Some(&input);
        assert!(!p.auto_allow(&a), "no folder: asks");
        a.temp = Some(&held);
        assert!(p.auto_allow(&a));
    }

    /// What a real server asks for the chat's temp folder (C11, `fixtures/global-c11-...`, 2.5.1):
    /// each recorded ask, on the same layout, is answered `once` with no card, except the ones made
    /// through a link the folder holds, to a folder outside or to a file outside (the same
    /// `<folder>/*` ask as a plain file's: only the call's own path tells), which stay cards.
    #[cfg(unix)]
    #[test]
    fn the_asks_a_real_server_sends_for_the_chats_temp_folder_are_answered_and_a_link_out_is_not() {
        let p = ModePolicy::new(table());
        let d = tempfile::tempdir().unwrap();
        let work = d.path().canonicalize().unwrap();
        let temp = work.join("App Data/chat-tmp/t");
        std::fs::create_dir_all(&temp).unwrap();
        let held = crate::pysandbox::chat_tmp::TempRoot::adopt(&temp).unwrap();
        std::fs::create_dir_all(work.join("App Data/chat-tmp/outside")).unwrap();
        std::os::unix::fs::symlink(work.join("App Data/chat-tmp/outside"), temp.join("dir"))
            .unwrap();
        // a link to a file, placed directly in the folder (the capture's `k`)
        std::fs::write(work.join("App Data/chat-tmp/outside/secret.txt"), "outside").unwrap();
        std::os::unix::fs::symlink(
            work.join("App Data/chat-tmp/outside/secret.txt"),
            temp.join("k"),
        )
        .unwrap();
        let fixture: Value = serde_json::from_str(include_str!(
            "../fixtures/global-c11-outside-session-folder.json"
        ))
        .unwrap();
        let mut seen = 0;
        for v in fixture["variants"].as_array().unwrap() {
            for a in v["asks"].as_array().unwrap() {
                let action = a["action"].as_str().unwrap();
                let resources: Vec<String> = a["resources"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|r| {
                        r.as_str()
                            .unwrap()
                            .replace("<work>", &work.to_string_lossy())
                    })
                    .collect();
                // the file link asks for the same `<temp>/*` as a plain file does: only the call's
                // own path tells them apart
                let file_link = v["variant"]
                    .as_str()
                    .unwrap()
                    .contains("link there to a file");
                let through_link = file_link || resources.iter().any(|r| r.contains("/t/dir/"));
                // what the server's call carried: the file tool's own path (the fixture's `a.txt`
                // in the folder the ask names, the file made or edited for an `edit` ask), or the
                // shell command
                let input = if action == EXTERNAL_DIRECTORY {
                    let name = if file_link { "k" } else { "a.txt" };
                    json!({ "path": format!("{}{name}", resources[0].trim_end_matches('*')) })
                } else {
                    json!({ "command": resources[0] })
                };
                let mut ask = ask(
                    Path::new("/vault"),
                    Asker::Own,
                    AgentPermissionMode::Manual,
                    action,
                    &resources,
                    Path::new("/vault"),
                    None,
                );
                ask.temp = Some(&held);
                ask.input = Some(&input);
                ask.via = (action == EXTERNAL_DIRECTORY).then(|| v["tool"].as_str().unwrap());
                assert_eq!(
                    p.auto_allow(&ask),
                    !through_link,
                    "{}: {action} {resources:?}",
                    v["variant"]
                );
                // with no temp folder, every one of them is a card
                ask.temp = None;
                assert!(!p.auto_allow(&ask), "{action} {resources:?}");
                seen += 1;
            }
        }
        assert_eq!(seen, 10, "the capture's asks");
        // an ask of an action this policy does not know (2.4.0 is not recorded for this ask: what
        // it sends instead falls to the normal path), for the folder itself, is a card
        for action in ["external_directory_v2", "directory", "read"] {
            let r = [format!("{}/*", temp.display())];
            let mut a = ask(
                Path::new("/vault"),
                Asker::Own,
                AgentPermissionMode::Manual,
                action,
                &r,
                Path::new("/vault"),
                None,
            );
            a.temp = Some(&held);
            assert!(!p.auto_allow(&a), "{action}");
        }
        // the folder ask is for that folder only: beside it, or a pattern inside it, is a card
        let beside = [format!("{}/*", work.join("App Data/chat-tmp/u").display())];
        let pattern = [format!("{}/*.txt", temp.display())];
        let parent = [format!("{}/*", temp.parent().unwrap().display())];
        for r in [&beside, &pattern, &parent] {
            let mut a = ask(
                Path::new("/vault"),
                Asker::Own,
                AgentPermissionMode::Manual,
                EXTERNAL_DIRECTORY,
                r,
                Path::new("/vault"),
                None,
            );
            a.temp = Some(&held);
            assert!(!p.auto_allow(&a), "{r:?}");
        }
    }
    /// A link planted in the chat's temp folder by a script (a no-card run): what the server asks
    /// for the folder as a whole (`<temp>/*`) is the same for a plain file and for a link placed
    /// in the folder, and the server follows it. So it is answered only when the call's own path
    /// is known and clean, or the whole folder holds no link; a read-only shell command that
    /// follows links on the folder asks too; and a folder replaced by a link is nothing's.
    #[cfg(unix)]
    #[test]
    fn a_link_planted_in_the_chats_temp_folder_is_not_followed_without_a_card() {
        let p = ModePolicy::new(table());
        let d = tempfile::tempdir().unwrap();
        let base = d.path().canonicalize().unwrap();
        let temp = base.join("chat-tmp/t");
        let outside = base.join("home");
        std::fs::create_dir_all(&temp).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), "SECRET").unwrap();
        std::fs::write(temp.join("a.txt"), "a").unwrap();
        let held = crate::pysandbox::chat_tmp::TempRoot::adopt(&temp).unwrap();
        let manual = AgentPermissionMode::Manual;
        let folder = [format!("{}/*", temp.display())];
        let reach_by = |tool: &'static str, input: Option<Value>| {
            let mut a = ask(
                Path::new("/vault"),
                Asker::Own,
                manual,
                EXTERNAL_DIRECTORY,
                &folder,
                Path::new("/vault"),
                None,
            );
            a.temp = Some(&held);
            a.via = input.as_ref().map(|_| tool);
            a.input = input.as_ref();
            p.auto_allow(&a)
        };
        let reach = |path: Option<String>| reach_by("read", path.map(|p| json!({ "path": p })));
        let file = |n: &str| Some(temp.join(n).display().to_string());
        // a clean folder: answered when the call's own path is known, a card when it is not
        assert!(
            !reach(None),
            "no path the call is given: not known to stay there"
        );
        assert!(reach(file("a.txt")));
        {
            let run = held.begin_run();
            assert!(!reach(file("a.txt")), "a run is in flight: a card");
            drop(run);
            assert!(reach(file("a.txt")));
        }
        // a link to a file directly in the folder, and to a folder
        std::os::unix::fs::symlink(outside.join("secret.txt"), temp.join("k")).unwrap();
        std::os::unix::fs::symlink(&outside, temp.join("d")).unwrap();
        assert!(!reach(file("k")), "the call reads the link");
        assert!(!reach(file("d/secret.txt")));
        // the call's own path is clean: that file only, however the folder is
        assert!(reach(file("a.txt")));
        // a search's pattern is no path: a grep or glob is judged by its `path` argument, never by
        // its pattern (a pattern that names a clean file in the folder vouches for nothing), and
        // one with no path argument is a card
        std::fs::create_dir_all(temp.join("D")).unwrap();
        std::os::unix::fs::symlink(&outside, temp.join("D/k")).unwrap();
        let dir = [format!("{}/D/*", temp.display())];
        for tool in ["grep", "glob"] {
            let ask_with = |input: Value| {
                let mut a = ask(
                    Path::new("/vault"),
                    Asker::Own,
                    manual,
                    EXTERNAL_DIRECTORY,
                    &dir,
                    Path::new("/vault"),
                    None,
                );
                a.temp = Some(&held);
                a.via = Some(tool);
                a.input = Some(&input);
                p.auto_allow(&a)
            };
            let t = temp.display();
            assert!(
                !ask_with(
                    json!({ "pattern": format!("{t}/D/nope|."), "path": format!("{t}/D/k") })
                ),
                "{tool}: a path that is a link"
            );
            assert!(
                !ask_with(json!({ "pattern": format!("{t}/a.txt") })),
                "{tool}: no path"
            );
            assert!(
                !ask_with(json!({ "pattern": "x", "path": format!("{t}/a.txt") })),
                "{tool}: a path outside the folder the ask names"
            );
        }
        // a tool with no declared path argument is a card whatever it carries
        assert!(!reach_by("shell", Some(json!({ "path": file("a.txt") }))));
        // a path outside the folder the ask names does not vouch for it
        assert!(!reach(Some(
            outside.join("secret.txt").display().to_string()
        )));
        // a read-only shell command that follows links on the folder
        let shell = p.shell_action.clone().unwrap();
        let shell_asks = |command: String| {
            let r = [command.clone()];
            let input = json!({ "command": command });
            let mut a = ask(
                Path::new("/vault"),
                Asker::Own,
                manual,
                &shell,
                &r,
                Path::new("/vault"),
                None,
            );
            a.input = Some(&input);
            a.temp = Some(&held);
            p.auto_allow(&a)
        };
        let t = temp.display();
        for c in [
            format!("grep -R SECRET '{t}'"),
            format!("rg -L SECRET '{t}'"),
            format!("ls -L '{t}'"),
        ] {
            assert!(!shell_asks(c.clone()), "{c}");
        }
        assert!(shell_asks(format!("cat '{t}/a.txt'")));
        // a glob or a brace word reaches the planted file link as well
        for c in [
            format!("cat '{t}'/*"),
            format!("cat {t}/*"),
            format!("cat {t}/{{k,a.txt}}"),
        ] {
            assert!(!shell_asks(c.clone()), "{c}");
        }
        std::fs::remove_file(temp.join("k")).unwrap();
        std::fs::remove_file(temp.join("d")).unwrap();
        for c in [
            format!("grep -R a '{t}'"),
            format!("rg -L a '{t}'"),
            format!("ls -L '{t}'"),
        ] {
            assert!(shell_asks(c.clone()), "{c} reads a folder with no link");
        }
        // the folder removed and a link put at its path: nothing is in it, for any ask
        std::fs::remove_dir_all(&temp).unwrap();
        std::os::unix::fs::symlink(&outside, &temp).unwrap();
        assert!(!reach(None));
        assert!(!reach(file("secret.txt")));
        assert!(!shell_asks(format!("cat '{t}/secret.txt'")));
        let edit = [format!("{t}/secret.txt")];
        let mut a = ask(
            Path::new("/vault"),
            Asker::Own,
            manual,
            "edit",
            &edit,
            Path::new("/vault"),
            None,
        );
        a.temp = Some(&held);
        assert!(!p.auto_allow(&a), "an edit through the replaced folder");
    }
}
