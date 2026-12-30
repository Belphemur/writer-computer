//! Writer's OpenCode config file (spec `SPECs/opencode-backend-spec.md` section 8): one document
//! for the window's vault, built from what the adapter and the tool table already say, never by
//! hand and never in the vault (`<app data>/opencode/<vault id>.json`, passed as
//! `OPENCODE_CONFIG`; `server.rs` writes it).
//!
//! What it holds:
//!
//! - `permissions`: the base rule `*: ask`, the shape captured with 2.4.0, and `default_agent`;
//! - `agents`: the one primary agent `writer` (the session's agent, spec 10.9; a head `*: ask`
//!   and then allows), the roles as sub-agents (the adapter renders them, each
//!   with its own rules), the built-in agents switched off so a model cannot launch one of them
//!   past Writer's rules, and OpenCode's own title agent switched off (the one title trigger is
//!   `title.rs`, A5). Within one list no rule repeats an action and pattern, and the only denies
//!   after the allows are the shell patterns a Writer tool replaces: a rule never depends on which
//!   of two matches wins;
//! - `mcp.servers.writer`, with codemode on so Writer's tools are codemode inner calls too:
//!   the adapter's fragment (Code Mode is allowed since 2026-12-07; only the worktree create
//!   is denied, see `deny_ungated`);
//! - `instructions` and `skills` as absolute paths: with the project's own config off the vault's
//!   `AGENTS.md`, `CLAUDE.md` and skill folders load only when listed (spec 4.12).
//!
//! On top of that document the server's one write path ([`overrides`], applied by
//! `OpencodeServer::apply_config`) adds what keeps the user's own OpenCode config, now loaded,
//! from running anything Writer did not switch on: the deny-all MCP policies and a placeholder
//! for every known server that is off, the agents of that config disabled by name, the providers
//! the user switched off, and the scalars Writer pins (`share`, `default_agent`, `automations`).
//!
//! The permission modes are not in this file: only Plan has rules of the session (`modes.rs`), and
//! Writer's own `once` replies are not rules at all. Pure except [`discover`].

use super::adapter::OpencodeAdapter;
use crate::agent::backend::SettingKeys;
use crate::agent::mcp_menu::{Applies, SwitchSpec};
use crate::agent::mcp_wiring::{server_key, Launch, McpWiring, ToolsAdapter};
use crate::agent::permission_update::rule_json;
use crate::agent::project::{AGENTS_FILE, CLAUDE_FILE};
use crate::agent::skills::NATIVE_SKILL_DIRS;
use crate::agent::skills_wiring::SkillsLaunch;
use crate::agent::tool_table::{Kind, Role, ToolTable};
use crate::cli::mcp::SERVER_NAME;
use crate::fs_entry::{self, LinkTarget};
use crate::vault_ops;
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::LazyLock;

/// The settings of the program, the model and the effort (`../setting-keys.json`, read by the web
/// half too).
pub fn setting_keys() -> &'static SettingKeys {
    static KEYS: LazyLock<SettingKeys> =
        LazyLock::new(|| SettingKeys::parse(include_str!("../setting-keys.json")));
    &KEYS
}

/// The one primary agent of Writer's configuration; the session runs as it.
pub const AGENT: &str = "writer";

/// OpenCode's built-in agents. Every one of them is switched off: they come with rules of their
/// own (the default allows everything) and one of them is a sub-agent a model can launch by name,
/// which would run past the rules below. `summary` and `compaction` stay: they run without tools.
const BUILT_IN_AGENTS: [&str; 4] = ["build", "plan", "general", "explore"];
/// OpenCode's own title agent: switched off (spec A5).
const TITLE_AGENT: &str = "title";
/// Writer's own title agent: the one-shot title call runs as it, not as the chat's `writer`. No
/// persona, no tools (every action denied), only the shared title prompt. Hidden and primary.
pub const TITLE_WRITER_AGENT: &str = "writer-title";
/// Writer's own handoff agent: the one-shot branch summary call runs as it. Like the title agent
/// (hidden, primary, every action denied) but with the neutral handoff system prompt, so the call
/// is not told it is writing a title.
pub const HANDOFF_WRITER_AGENT: &str = "writer-handoff";

/// The vault files that carry instructions for the agent, relative to the vault root.
const INSTRUCTION_FILES: [&str; 2] = [AGENTS_FILE, CLAUDE_FILE];

/// One rule of a ruleset on every resource: the one rule shape of the module.
pub fn rule(action: &str, effect: &str) -> Value {
    rule_json(action, "*", effect)
}

/// What the primary agent allows without asking: the tools that read, look things up, ask or
/// launch (the table's `read` and `search` kinds, its question, launch, skill and todo roles) and
/// Writer's own read tools (`mcp_reads`: the adapter's names).
pub fn read_allows(table: &ToolTable, mcp_reads: &[String]) -> Vec<String> {
    let mut names: Vec<String> = table
        .rows()
        .iter()
        .filter(|r| {
            matches!(r.kind, Kind::Read | Kind::Search)
                || matches!(
                    r.role,
                    Some(Role::Question | Role::Launch | Role::Skill | Role::Todo)
                )
        })
        .map(|r| r.name.clone())
        .collect();
    names.extend(mcp_reads.iter().cloned());
    names
}

/// The ruleset of the primary agent: a head `*: ask`, then the allows. Rules are concatenated and
/// the last match wins, so with the user's own config loaded a global agent called `writer` could
/// otherwise out-rank the top level's ask (capture C5 V2); the head closes that (V6).
pub fn writer_rules(table: &ToolTable, mcp_reads: &[String]) -> Vec<Value> {
    std::iter::once(rule("*", "ask"))
        .chain(
            read_allows(table, mcp_reads)
                .iter()
                .map(|n| rule(n, "allow")),
        )
        .collect()
}

/// Appends the denies of the shell commands a Writer tool replaces (`patterns`: neutral globs,
/// `python`, `python *`; `McpWiring::shell_denied`, ADR 2026-12-01) to every agent whose list
/// allows or asks for the shell action, by name or through the wildcard: the primary agent and any
/// role that is granted the shell, today or later, so no agent can run around the deny. An agent
/// that denies the shell already gets none. The denies come last (the last match wins), so no
/// allow out-ranks them, and are the one action named more than once, each with its own pattern.
fn deny_shell(agents: &mut Map<String, Value>, table: &ToolTable, patterns: &[String]) {
    let Some(shell) = table.name_of(Role::Shell) else {
        return;
    };
    for def in agents.values_mut() {
        let Some(rules) = def.get_mut("permissions").and_then(Value::as_array_mut) else {
            continue;
        };
        let reaches_shell = rules
            .iter()
            .any(|r| (r["action"] == "*" || r["action"] == shell) && r["effect"] != "deny");
        if reaches_shell {
            rules.extend(patterns.iter().map(|p| rule_json(shell, p, "deny")));
        }
    }
}

/// Appends a deny of the skill tool for each of `names` (`~/.agents/skills` is read by OpenCode
/// itself: a global skill the user switched off, or that is invalid, would otherwise load) to
/// every agent whose list allows or asks for the skill action, by name or through the wildcard.
/// The denies come last (the last match wins), after the head of the list, so no allow out-ranks
/// them; the resource is the skill's name. An agent that denies the tool already gets none.
fn deny_skills(agents: &mut Map<String, Value>, table: &ToolTable, names: &[String]) {
    if names.is_empty() {
        return;
    }
    for action in table.names_of(Role::Skill) {
        for def in agents.values_mut() {
            let Some(rules) = def.get_mut("permissions").and_then(Value::as_array_mut) else {
                continue;
            };
            let reaches = rules
                .iter()
                .any(|r| (r["action"] == "*" || r["action"] == action) && r["effect"] != "deny");
            if reaches {
                rules.extend(names.iter().map(|n| rule_json(action, n, "deny")));
            }
        }
    }
}

/// The direct tools of OpenCode's own catalog that change something outside the chat with no
/// permission of their own: `worktree_create` runs the project's configured start command through
/// `bash -lc` after creating the worktree (OpenCode `core/src/worktree.ts`) and its tool calls no
/// `permission.assert` (`core/src/tool/plugin/opencode.ts`), so ungated it would run a script with
/// no card in any mode (qodo's review on this PR, 2026-12-04). Worktree
/// removal asserts `edit` (a card outside the vault), the list is read-only, and the session tools
/// change only the session, so they stay.
const UNGATED: [&str; 1] = ["opencode_worktree_create"];

/// Appends a deny on every resource of every [`UNGATED`] tool, to every agent whose list
/// reaches the action by name or through the wildcard. The codemode tool (`execute`, the
/// table's `Role::Codemode`) is not denied (2026-12-07, decided with the user): Code Mode is a
/// proper path again, Writer's own tools included — its server entry sets `codemode: true`
/// (2026-12-07), so `writer_<tool>` calls arrive as inner calls of `execute` scripts (and are
/// listed direct in a session that denies `execute`, Plan and read-only roles, per OpenCode);
/// a user-enabled MCP server keeps its own codemode setting (on by default), answered and
/// carded as direct calls are (`modes.rs`), and the core tools are reachable both ways. (U4
/// amended 2026-12-04 denied `execute` because the model wrapped single reads and edits in
/// scripts and spent more tokens; that cost is accepted again now the pane shows a script's
/// calls nested under it.) OpenCode keeps a
/// denied tool from the model when the last matching rule is a deny with the wildcard pattern
/// (`Permission.disabled`), which the appended position guarantees. An agent that denies the
/// action already gets none.
fn deny_ungated(agents: &mut Map<String, Value>, _table: &ToolTable) {
    let actions: Vec<String> = UNGATED.iter().map(|s| s.to_string()).collect();
    for def in agents.values_mut() {
        let Some(rules) = def.get_mut("permissions").and_then(Value::as_array_mut) else {
            continue;
        };
        for action in &actions {
            let reaches = rules
                .iter()
                .any(|r| (r["action"] == "*" || r["action"] == *action) && r["effect"] != "deny");
            if reaches {
                rules.push(rule(action, "deny"));
            }
        }
    }
}

/// The ruleset of a role, from the tools its capabilities grant (`granted`, the adapter's
/// `role_tools`): nothing is allowed that is not listed and nothing unlisted ever asks, so the base
/// is `*: deny`. A granted tool that changes something (an edit, the shell) asks, like the main
/// agent's (a role never writes behind the user's back in manual mode); the rest is allowed, and
/// so is the question tool. The tools that launch, load a skill, keep a todo list or run code are
/// named as denies, first among the things a model might try.
pub fn role_rules(table: &ToolTable, granted: &[&str]) -> Vec<Value> {
    let mut rules = vec![rule("*", "deny")];
    for n in granted {
        let effect = match table.kind(n) {
            Kind::Edit | Kind::Execute => "ask",
            _ => "allow",
        };
        rules.push(rule(n, effect));
    }
    rules.extend(
        table
            .names_of(Role::Question)
            .into_iter()
            .map(|n| rule(n, "allow")),
    );
    for role in [Role::Launch, Role::Skill, Role::Todo, Role::Codemode] {
        rules.extend(table.names_of(role).into_iter().map(|n| rule(n, "deny")));
    }
    rules
}

/// The instruction files and skill folders of a vault that exist and stay inside it (a link that
/// leaves the vault is skipped), as absolute paths: what OpenCode's project config would have
/// loaded. OpenCode takes a skill folder whole, not entry by entry, so a folder with any entry
/// (or entry of a skill's own folder) that links out of the vault is left out entirely.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Discovered {
    pub instructions: Vec<String>,
    pub skills: Vec<String>,
}

/// How many entries of one skill folder are looked at before it is taken as unsafe.
const SKILL_ENTRIES_MAX: usize = 2000;

/// Whether no entry of the skill folder `dir` (nor of a folder below it, one level further, links
/// to folders inside the vault followed) links out of the vault. Only that drops the folder:
/// dotfiles (`.DS_Store`, a cloned skill's `.git`), special files, dangling links and links
/// that stay inside are of no concern here. A folder that cannot be read or has too many
/// entries is not clean either.
fn skill_folder_is_clean(dir: &Path, root_real: &Path) -> bool {
    fn walk(
        dir: &Path,
        root_real: &Path,
        depth: u32,
        seen: &mut usize,
        visited: &mut std::collections::HashSet<std::path::PathBuf>,
    ) -> bool {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return false;
        };
        for entry in entries.flatten() {
            *seen += 1;
            if *seen > SKILL_ENTRIES_MAX {
                return false;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            let real = if ft.is_symlink() {
                match fs_entry::link_target(&path, dir, Some(root_real)) {
                    LinkTarget::Inside { real, .. } => real,
                    LinkTarget::Outside | LinkTarget::NoRoot => return false,
                    // dangling: nothing to load; a loop back to a folder above is walked already
                    LinkTarget::Dangling | LinkTarget::Cycle => continue,
                }
            } else {
                path
            };
            if real.is_dir()
                && depth > 0
                && visited.insert(real.clone())
                && !walk(&real, root_real, depth - 1, seen, visited)
            {
                return false;
            }
        }
        true
    }
    let Ok(real) = dir.canonicalize() else {
        return false;
    };
    let mut visited = std::collections::HashSet::from([real.clone()]);
    walk(&real, root_real, 1, &mut 0, &mut visited)
}

/// Looks at the vault root (canonical). The only code of this module that touches the disk.
pub fn discover(root: &Path) -> Discovered {
    let found = |rel: &str, dir: bool| -> Option<String> {
        let c = vault_ops::confine(root, rel).ok()?;
        let ok = if dir { c.abs.is_dir() } else { c.abs.is_file() };
        ok.then(|| c.abs.to_str().map(String::from)).flatten()
    };
    Discovered {
        instructions: INSTRUCTION_FILES
            .iter()
            .filter_map(|f| found(f, false))
            .collect(),
        // only the folders a backend reads on its own: Writer's storage (`.agents/skills`) reaches a
        // chat through the user-skills folder of its start (ADR 2026-12-02), switched and validated
        skills: NATIVE_SKILL_DIRS
            .iter()
            .filter_map(|d| found(d, true))
            .filter(|abs| {
                let clean = skill_folder_is_clean(Path::new(abs), root);
                if !clean {
                    log::warn!(
                        "opencode: a skill folder of the vault has an entry that leaves the vault, so it is not loaded"
                    );
                }
                clean
            })
            .collect(),
    }
}

// ---------------------------------------------------------------------------------------------
// The overrides: Writer's file over the user's own config

/// The MCP switches of this backend: off unless listed, in force at once (a reload).
pub const MCP_SWITCHES: SwitchSpec = SwitchSpec {
    setting: "agent.opencode.enabled-mcp-servers",
    default_on: false,
    applies: Applies::Live,
};
/// The providers the user switched off, by id.
pub const PROVIDERS_OFF_SETTING: &str = "agent.opencode.disabled-providers";

/// What the server knows about the user's config and the user's switches, rendered over Writer's
/// document by [`overrides`]. Names only: no target, URL, environment or header of the user's
/// servers is ever held.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Overrides {
    /// The names allowed to start: the known servers that are switched on, and the switched-on
    /// keys not (yet) known. Writer's own server is always allowed and not listed here.
    pub mcp_on: Vec<String>,
    /// Every server name seen in the user's config or listed by the server. Each one that is not
    /// on gets a placeholder (a global `allow` policy of the user cannot start it).
    pub mcp_known: Vec<String>,
    /// Agents of the user's config (found by the server): disabled by name, as the built-in ones
    /// are ([`BUILT_IN_AGENTS`] is the seed of the set).
    pub foreign_agents: Vec<String>,
    /// Provider ids switched off.
    pub providers_off: Vec<String>,
    /// The `skills` paths of the user skills of every chat that is live on the server: one server
    /// is shared by the chats of a window, so its paths are the union of theirs (the vault's and
    /// the global skills that are on, and the project skills of each chat's project), rebuilt at
    /// each chat's start and end. Placed before the bundle, which stays last.
    pub user_skills: Vec<String>,
    /// The paths of Writer's bundle of the live chats, kept last in `skills`.
    pub bundle_skills: Vec<String>,
}

/// The one list of the agents [`overrides`] disables: the built-in ones, OpenCode's title agent
/// and the ones the user's config adds.
fn disabled_agents(o: &Overrides) -> BTreeSet<String> {
    BUILT_IN_AGENTS
        .iter()
        .chain([&TITLE_AGENT])
        .map(|s| s.to_string())
        .chain(o.foreign_agents.iter().cloned())
        .collect()
}

/// A placeholder that is never run: `type` and `command` make the entry a full definition (a
/// partial `{disabled: true}` is ignored by 2.4.0, capture L1a), `disabled` keeps it off.
fn placeholder() -> Value {
    json!({"type": "local", "command": ["true"], "disabled": true})
}

fn policy(action: &str, resource: &str, effect: &str) -> Value {
    json!({"action": action, "resource": resource, "effect": effect})
}

/// A server whose key starts with Writer's own prefix (`writer_`): its tools would be named like
/// Writer's (`writer_<tool>`) and, in OpenCode, an action is only `<server>_<tool>`, so the policy
/// that answers Writer's tools by name could not tell them apart. The namespace is reserved:
/// such a server never starts.
fn in_writer_namespace(name: &str) -> bool {
    server_key(name).starts_with(&OpencodeAdapter.server_prefix(SERVER_NAME))
}

/// The policies: deny every MCP server, then allow Writer's own and each one switched on (order
/// matters: the last match wins, so the deny comes first), then one deny per provider switched
/// off.
pub fn policies(o: &Overrides) -> Vec<Value> {
    let mut out = vec![
        policy("mcp.use", "*", "deny"),
        policy("mcp.use", SERVER_NAME, "allow"),
    ];
    let mut on: Vec<&String> = o
        .mcp_on
        .iter()
        .filter(|n| *n != SERVER_NAME && !in_writer_namespace(n))
        .collect();
    on.sort();
    on.dedup();
    out.extend(on.into_iter().map(|n| policy("mcp.use", n, "allow")));
    let mut off: Vec<&String> = o.providers_off.iter().collect();
    off.sort();
    off.dedup();
    out.extend(off.into_iter().map(|p| policy("provider.use", p, "deny")));
    out
}

/// Writer's document with the overrides on top. Both levers for MCP (capture C2): the policies
/// stop any server from starting, the placeholders beat a policy of the user's own, which is
/// applied after Writer's and wins over it. Agents Writer defines itself are never disabled.
/// Pure and deterministic: the same input is the same document.
pub fn overrides(mut doc: Value, o: &Overrides) -> Value {
    let Some(root) = doc.as_object_mut() else {
        return doc;
    };
    root.insert("policies".into(), Value::Array(policies(o)));
    // pinned: nothing the user's config sets for these applies in Writer (capture C6)
    root.insert("default_agent".into(), json!(AGENT));
    root.insert("automations".into(), json!(false));
    root.insert("share".into(), json!("disabled"));
    root.insert("update".into(), json!("disable"));
    let agents = root
        .entry("agents")
        .or_insert_with(|| json!({}))
        .as_object_mut();
    if let Some(agents) = agents {
        for id in disabled_agents(o) {
            agents
                .entry(id)
                .or_insert_with(|| json!({"disabled": true}));
        }
    }
    if !o.user_skills.is_empty() || !o.bundle_skills.is_empty() {
        // what the document lists, minus the bundle: the vault's own folders; then every chat's
        // user skills; the bundle last (of two names OpenCode keeps the last)
        let mut paths: Vec<Value> = root
            .get("skills")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|p| {
                !p.as_str()
                    .is_some_and(|s| o.bundle_skills.iter().any(|b| b == s))
            })
            .collect();
        for p in o.user_skills.iter().chain(&o.bundle_skills) {
            if !paths.iter().any(|x| x.as_str() == Some(p)) {
                paths.push(json!(p));
            }
        }
        root.insert("skills".into(), Value::Array(paths));
    }
    let on: BTreeSet<String> = o.mcp_on.iter().map(|n| server_key(n)).collect();
    let mcp = root.entry("mcp").or_insert_with(|| json!({}));
    if let Some(servers) = mcp
        .as_object_mut()
        .map(|m| m.entry("servers").or_insert_with(|| json!({})))
        .and_then(Value::as_object_mut)
    {
        for name in &o.mcp_known {
            if name != SERVER_NAME && !on.contains(&server_key(name)) {
                servers.entry(name.clone()).or_insert_with(placeholder);
            }
        }
        // the reserved namespace is off even when switched on, and our own entry (Writer's
        // wiring) wins; without it the name is a disabled placeholder, so a global server named
        // `writer` cannot stand in for Writer's tools
        for name in o.mcp_known.iter().chain(&o.mcp_on) {
            if in_writer_namespace(name) {
                servers.insert(name.clone(), placeholder());
            }
        }
        servers
            .entry(SERVER_NAME.to_string())
            .or_insert_with(placeholder);
    }
    doc
}

/// The agents of the server's list that Writer did not configure and that could run: enabled, of
/// a mode a model or the user can pick, and not one of OpenCode's own hidden system agents.
pub fn foreign_agents(agents: &[Value], ours: &[String]) -> Vec<String> {
    agents
        .iter()
        .filter_map(|a| {
            let id = a["id"].as_str()?;
            // the contract gives an agent no `disabled` field (`additionalProperties: false`) and the
            // server leaves a disabled agent out of its list: an absent agent is not foreign
            let runs = matches!(a["mode"].as_str(), Some("subagent" | "primary" | "all"));
            let ok = ours.iter().any(|o| o == id)
                || (a["hidden"] == true && SYSTEM_AGENTS.contains(&id));
            (runs && !ok).then(|| id.to_string())
        })
        .collect()
}

/// OpenCode's own internal agents: hidden, never offered to the user, run by the server itself
/// (the context summary, its compaction). The contract (2.4.0) says only that an agent has a
/// `hidden` flag, not whether a model may launch a hidden sub-agent, so a hidden agent is trusted
/// by these names alone and any other one is as foreign as a visible one. (`title` is switched
/// off in Writer's config; it is listed in case a server shows it anyway.)
pub const SYSTEM_AGENTS: [&str; 3] = ["compaction", "summary", "title"];

/// The names Writer takes from the list of config documents (`GET /api/config`): the keys of
/// `info.mcp.servers` and whether a document sets an `mcp.use` policy that Writer did not write.
/// Keys and policy actions only: the same documents hold the servers' environment and headers,
/// which are never read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigNames {
    pub mcp: Vec<String>,
    /// A document other than Writer's sets an `mcp.use` policy (`own` is what Writer wrote).
    pub foreign_mcp_policy: bool,
}

/// Reads [`ConfigNames`] from the reply (a bare array of documents, or `{data: [...]}`). Writer's
/// own document is the one whose `path` is `own` (`settings.config_file`); an `mcp.use` policy in
/// any other document is the user's, whatever it says.
pub fn config_names(reply: &Value, own: &Path) -> ConfigNames {
    let same = |p: &str| {
        let (a, b) = (Path::new(p), own);
        a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(x), Ok(y)) if x == y)
    };
    let docs = reply.get("data").unwrap_or(reply).as_array();
    let mut names = BTreeSet::new();
    let mut foreign = false;
    for doc in docs.into_iter().flatten() {
        let info = &doc["info"];
        if let Some(servers) = info["mcp"]["servers"].as_object() {
            names.extend(servers.keys().cloned());
        }
        let writers = doc["path"].as_str().is_some_and(same);
        foreign |= !writers
            && info["policies"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|p| p["action"] == "mcp.use");
    }
    names.remove(SERVER_NAME);
    ConfigNames {
        mcp: names.into_iter().collect(),
        foreign_mcp_policy: foreign,
    }
}

/// What the document is built from.
pub struct ConfigInput<'a> {
    pub table: &'a ToolTable,
    /// The roles, as the adapter rendered them: a JSON object of agent name to definition
    /// (`LaunchConfig::agents`); `None` when orchestration is off.
    pub roles: Option<&'a str>,
    /// Writer's MCP server (the adapter's fragment and its read tools); `None` without launcher.
    pub mcp: Option<&'a McpWiring>,
    /// How Writer's skill bundle is handed over (`SkillsAdapter::launch_bundle`); empty without
    /// one. The chat's user skills are not here: the server adds those of every live chat
    /// ([`Overrides::user_skills`]).
    pub skills: &'a [SkillsLaunch],
    /// Global skills of Writer's storage that OpenCode would load by itself and Writer does not
    /// hand over: each becomes a `skill` deny on every agent that can reach the skill tool.
    pub skills_denied: &'a [String],
    pub found: &'a Discovered,
}

/// Merges `from` into `into`: objects key by key, anything else replaced.
fn merge(into: &mut Value, from: Value) {
    match (into, from) {
        (Value::Object(a), Value::Object(b)) => {
            for (k, v) in b {
                match a.get_mut(&k) {
                    Some(existing) => merge(existing, v),
                    None => {
                        a.insert(k, v);
                    }
                }
            }
        }
        (slot, v) => *slot = v,
    }
}

/// The `skills` paths a backend launch carries (OpenCode's launches are config fragments with a
/// `skills` array; any other shape carries none).
pub fn launch_paths(launches: &[SkillsLaunch]) -> Vec<String> {
    launches
        .iter()
        .filter_map(|l| match l {
            Launch::Config(fragment) => serde_json::from_str::<Value>(fragment).ok(),
            _ => None,
        })
        .flat_map(|f| {
            f.get("skills")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|p| p.as_str().map(String::from))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
        .collect()
}

/// The config document. Deterministic: the same input is the same text, so a rewrite that changes
/// nothing reloads nothing.
pub fn build(input: &ConfigInput<'_>) -> Value {
    let mcp_reads: &[String] = input.mcp.map_or(&[], |m| m.allowed.as_slice());
    // the features' shell denies and the keychain tools (always, with or without the MCP server)
    let shell_denied = crate::agent::mcp_wiring::shell_deny_patterns(input.mcp);
    let mut agents = Map::new();
    for name in BUILT_IN_AGENTS.iter().chain([&TITLE_AGENT]) {
        agents.insert((*name).to_string(), json!({"disabled": true}));
    }
    agents.insert(
        AGENT.to_string(),
        json!({
            "mode": "primary",
            "description": "Writer's agent for the notes of a vault",
            "permissions": writer_rules(input.table, mcp_reads),
        }),
    );
    agents.insert(
        TITLE_WRITER_AGENT.to_string(),
        json!({
            // hidden and primary: the server's own shape for its `title` and `summary` agents,
            // so nothing offers it and no model launches it (captured, `fixtures/title-agent.json`)
            "mode": "primary",
            "hidden": true,
            "description": "Writes the title of a chat",
            "system": crate::agent::title::SYSTEM_PROMPT,
            "permissions": [rule("*", "deny")],
        }),
    );
    agents.insert(
        HANDOFF_WRITER_AGENT.to_string(),
        json!({
            "mode": "primary",
            "hidden": true,
            "description": "Writes the summary a branched chat starts from",
            "system": crate::agent::branch::SYSTEM_PROMPT,
            "permissions": [rule("*", "deny")],
        }),
    );
    if let Some(Value::Object(roles)) = input.roles.and_then(|r| serde_json::from_str(r).ok()) {
        agents.extend(roles);
    }
    deny_shell(&mut agents, input.table, &shell_denied);
    deny_skills(&mut agents, input.table, input.skills_denied);
    deny_ungated(&mut agents, input.table);
    let mut doc = json!({
        "permissions": [rule("*", "ask")],
        "default_agent": AGENT,
        "agents": Value::Object(agents),
    });
    if let Some(Launch::Config(fragment)) = input.mcp.map(|m| &m.launch) {
        if let Ok(v) = serde_json::from_str::<Value>(fragment) {
            merge(&mut doc, v);
        }
    }
    if !input.found.instructions.is_empty() {
        doc["instructions"] = json!(input.found.instructions);
    }
    // the vault's own skill folders, then Writer's bundle. Of two skills with one name OpenCode
    // keeps the LAST one (probed with 2.4.3, spec "Config"), so a copy of a bundled skill's name
    // never stands in for Writer's own: the bundle goes last. The chats' user skills go between
    // the two, added by the server for every live chat ([`overrides`]).
    let mut skill_paths: Vec<Value> = input.found.skills.iter().map(|s| json!(s)).collect();
    skill_paths.extend(launch_paths(input.skills).into_iter().map(|p| json!(p)));
    if !skill_paths.is_empty() {
        doc["skills"] = Value::Array(skill_paths);
    }
    doc
}

/// [`build`] as the text of the file.
pub fn render(input: &ConfigInput<'_>) -> String {
    serde_json::to_string_pretty(&build(input)).expect("a JSON value is text") + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::mcp_wiring::wiring;
    use crate::agent::roles::{role_tools, Flags, RenderInput, RoleAdapter};
    use crate::agent::tool_table::is_writer_read_tool;
    use crate::cli::mcp;
    use crate::features::opencode::adapter::{table, OpencodeAdapter};
    use std::collections::BTreeMap;

    fn tier_models() -> BTreeMap<String, Option<String>> {
        [
            ("cheap", "fake/cheap-model"),
            ("standard", "fake/standard-model"),
        ]
        .map(|(t, m)| (t.to_string(), Some(m.to_string())))
        .into()
    }

    /// The shell commands a Writer tool replaces in the fixture vault (what the features' guidance
    /// hands the wiring), as the neutral patterns the backends wrap.
    fn shell_patterns() -> Vec<String> {
        crate::features::guidance::Guidance {
            instructions: vec![],
            shell_denied: vec!["python".into(), "uv run".into(), "curl".into()],
            ..Default::default()
        }
        .shell_patterns()
    }

    /// The document of a fixed fake vault, as the golden pins it.
    pub(crate) fn fixture_doc() -> Value {
        let roles = OpencodeAdapter
            .render(&RenderInput {
                writer_cli: true,
                tier_models: &tier_models(),
                flags: &Flags::current(),
            })
            .config;
        let mcp = wiring(
            &OpencodeAdapter,
            Path::new("/app/bin/writer"),
            Path::new("/vault"),
        )
        .map(|w| w.with_shell_denied(shell_patterns()));
        build(&ConfigInput {
            table: table(),
            roles: roles.as_deref(),
            mcp: mcp.as_ref(),
            skills: &[],
            skills_denied: &[],
            found: &Discovered {
                instructions: vec!["/vault/AGENTS.md".into(), "/vault/CLAUDE.md".into()],
                skills: vec![
                    "/vault/.claude/skills".into(),
                    "/vault/.agents/skills".into(),
                ],
            },
        })
    }

    fn with_effect(rules: &Value, effect: &str) -> Vec<String> {
        rules
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["effect"] == effect)
            .map(|r| r["action"].as_str().unwrap().to_string())
            .collect()
    }

    fn defined(doc: &Value) -> Vec<(&String, &Value)> {
        doc["agents"]
            .as_object()
            .unwrap()
            .iter()
            .filter(|(_, d)| d["disabled"] != true)
            .collect()
    }

    /// ADR 2026-12-01: Writer's bundle is the last of the config's `skills` paths, after the
    /// vault's folders; with no vault folder it is the only one; the rest of the document is the
    /// pinned one.
    #[test]
    fn the_skill_bundle_follows_the_vaults_skill_folders() {
        use crate::agent::skills_wiring::SkillsAdapter;
        let bundle = crate::managed_skills::Bundle::at("/app data/agent-skills/writer", &[]);
        let launch = OpencodeAdapter.launch_bundle(&bundle);
        let doc_of = |skills: Vec<String>, launch: &[SkillsLaunch]| {
            build(&ConfigInput {
                table: table(),
                roles: None,
                mcp: None,
                skills: launch,
                skills_denied: &[],
                found: &Discovered {
                    instructions: vec![],
                    skills,
                },
            })
        };
        let both = vec![
            "/vault/.claude/skills".to_string(),
            "/vault/.agents/skills".to_string(),
        ];
        let doc = doc_of(both.clone(), std::slice::from_ref(&launch));
        assert_eq!(
            doc["skills"],
            json!([
                "/vault/.claude/skills",
                "/vault/.agents/skills",
                "/app data/agent-skills/writer/skills"
            ])
        );
        assert_eq!(
            doc_of(vec![], std::slice::from_ref(&launch))["skills"],
            json!(["/app data/agent-skills/writer/skills"])
        );
        // without a bundle the document is what it was
        assert_eq!(doc_of(both.clone(), &[])["skills"], json!(both));
        assert!(doc_of(vec![], &[]).get("skills").is_none());
        let mut plain = doc.clone();
        plain["skills"] = json!(both);
        assert_eq!(plain, doc_of(both, &[]));
        assert_eq!(OpencodeAdapter.skill_name("writer-python"), "writer-python");
    }

    /// ADR 2026-12-02: the chats' user skills sit between the vault's own folders and Writer's
    /// bundle (the last of two names wins), the vault's `.agents/skills` is not a path of its own,
    /// and one server's paths are the union of its live chats' (two chats in two projects).
    #[test]
    fn the_user_skills_of_every_live_chat_come_before_the_bundle() {
        use crate::agent::skills_wiring::SkillsAdapter;
        let bundle = crate::managed_skills::Bundle::at("/app data/agent-skills/writer", &[]);
        let launches = [OpencodeAdapter.launch_bundle(&bundle)];
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join(".agents/skills")).unwrap();
        std::fs::create_dir_all(root.join(".claude/skills")).unwrap();
        let doc = build(&ConfigInput {
            table: table(),
            roles: None,
            mcp: None,
            skills: &launches,
            skills_denied: &[],
            found: &discover(&root),
        });
        let native = root.join(".claude/skills").to_string_lossy().into_owned();
        assert_eq!(
            doc["skills"],
            json!([native, "/app data/agent-skills/writer/skills"])
        );
        // chat A in project A and chat B in project B: both folders, the bundle still last
        let with = |users: &[&str]| {
            overrides(
                doc.clone(),
                &Overrides {
                    user_skills: users.iter().map(|s| s.to_string()).collect(),
                    bundle_skills: vec!["/app data/agent-skills/writer/skills".into()],
                    ..Overrides::default()
                },
            )["skills"]
                .clone()
        };
        assert_eq!(
            with(&["/d/user-a/skills", "/d/user-b/skills"]),
            json!([
                native,
                "/d/user-a/skills",
                "/d/user-b/skills",
                "/app data/agent-skills/writer/skills"
            ])
        );
        // chat A ended: only B's remain
        assert_eq!(
            with(&["/d/user-b/skills"]),
            json!([
                native,
                "/d/user-b/skills",
                "/app data/agent-skills/writer/skills"
            ])
        );
        assert_eq!(
            OpencodeAdapter.user_skill_name("jira-sprint"),
            "jira-sprint"
        );
    }

    /// `~/.agents/skills` is read by OpenCode itself: a global skill that is off or invalid is
    /// refused by name for every agent that can reach the skill tool, after the head of its list.
    #[test]
    fn a_global_skill_that_is_off_is_denied_to_every_agent_that_reaches_the_skill_tool() {
        let doc = build(&ConfigInput {
            table: table(),
            roles: Some(
                r#"{"worker":{"mode":"subagent","permissions":[{"action":"*","resource":"*","effect":"deny"}]}}"#,
            ),
            mcp: None,
            skills: &[],
            skills_denied: &["old-skill".to_string()],
            found: &Discovered::default(),
        });
        let skill = table().names_of(Role::Skill)[0];
        let deny = json!({"action": skill, "resource": "old-skill", "effect": "deny"});
        let rules = doc["agents"][AGENT]["permissions"].as_array().unwrap();
        // the head of the list is untouched and the deny is in it (it wins over the head's ask
        // for its own action; the worktree deny ends the list)
        assert!(rules.contains(&deny));
        assert!(rules.len() > 2);
        // an agent that denies everything already refuses it, and gets no rule of its own
        let worker = doc["agents"]["worker"]["permissions"].as_array().unwrap();
        assert!(!worker.contains(&deny));
        // nothing denied: nothing added
        let plain = build(&ConfigInput {
            table: table(),
            roles: None,
            mcp: None,
            skills: &[],
            skills_denied: &[],
            found: &Discovered::default(),
        });
        let rules = plain["agents"][AGENT]["permissions"].as_array().unwrap();
        assert!(rules.iter().all(|r| r["resource"] != "old-skill"));
    }

    #[test]
    fn the_document_is_pinned() {
        let actual = serde_json::to_string_pretty(&fixture_doc()).unwrap() + "\n";
        crate::agent::golden_tests::check_file(
            &crate::features::opencode::events_tests::feature_dir().join("goldens/config"),
            "file.json",
            &actual,
        );
    }

    /// The captured shape: the base ask is the top level's and the primary agent's list repeats it
    /// as its head (a global agent called `writer` of the user's could out-rank the top level's,
    /// capture C5 V2), then allows, then the shell denies; the lists of the agents never repeat a
    /// rule's action and pattern (so no rule needs the last match to win).
    #[test]
    fn the_base_ask_is_the_top_levels_and_no_rule_is_named_twice_in_a_list() {
        let doc = fixture_doc();
        assert_eq!(doc["permissions"], json!([rule("*", "ask")]));
        assert_eq!(doc["default_agent"], AGENT);
        let writer = doc["agents"][AGENT]["permissions"].as_array().unwrap();
        assert_eq!(
            writer[0],
            rule("*", "ask"),
            "the head closes a global agent's allow"
        );
        let allows = writer[1..]
            .iter()
            .take_while(|r| r["effect"] == "allow")
            .count();
        assert!(writer[1..=allows].iter().all(|r| r["action"] != "*"));
        // what follows the allows is only denies — the shell commands a Writer tool replaces,
        // then the ungated worktree create — so nothing allowed can out-rank them. The
        // codemode tool is not denied (2026-12-07): Code Mode is a proper path again.
        assert!(writer[1 + allows..].iter().all(
            |r| r["effect"] == "deny" && (r["action"] == "shell" || r["action"] == UNGATED[0])
        ));
        for (name, def) in defined(&doc) {
            let mut seen = std::collections::HashSet::new();
            for r in def["permissions"].as_array().unwrap() {
                assert!(
                    seen.insert((
                        r["action"].as_str().unwrap(),
                        r["resource"].as_str().unwrap()
                    )),
                    "{name} names {} {} twice",
                    r["action"],
                    r["resource"]
                );
            }
        }
    }

    /// ADR 2026-12-02, point 3: the shell asks Writer for every agent that has it, and no rule
    /// anywhere allows it, so every shell call reaches `permission.asked` (the gate answers there)
    /// and nothing OpenCode keeps or reads can let one through. The only shell rules are asks, and
    /// the denies of the commands a Writer tool replaces.
    #[test]
    fn the_shell_asks_for_every_agent_that_has_it_and_is_never_allowed() {
        let doc = fixture_doc();
        let shell_rules = |rules: &Value| -> Vec<(String, String)> {
            rules
                .as_array()
                .unwrap()
                .iter()
                .filter(|r| r["action"] == "shell" || r["action"] == "*")
                .map(|r| {
                    (
                        r["action"].as_str().unwrap().to_string(),
                        r["effect"].as_str().unwrap().to_string(),
                    )
                })
                .collect()
        };
        // the top level and the primary agent reach the shell through `*: ask`, never an allow
        assert!(shell_rules(&doc["permissions"])
            .iter()
            .all(|(_, effect)| effect == "ask"));
        let writer = shell_rules(&doc["agents"][AGENT]["permissions"]);
        assert_eq!(writer[0], ("*".to_string(), "ask".to_string()));
        assert!(writer.iter().all(|(_, effect)| effect != "allow"));
        // every agent that can use the shell asks for it (a role granted it, by name) or denies
        // all; none allows it, by name or by `*`
        for (name, def) in defined(&doc) {
            let rules = shell_rules(&def["permissions"]);
            assert!(
                rules.iter().all(|(_, effect)| effect != "allow"),
                "{name} allows the shell"
            );
        }
        // a role granted the shell asks for it by name
        let roles = role_rules(table(), &["shell", "read"]);
        assert!(roles
            .iter()
            .any(|r| r["action"] == "shell" && r["effect"] == "ask"));
        assert!(!roles
            .iter()
            .any(|r| r["action"] == "shell" && r["effect"] == "allow"));
    }

    /// The shell commands a Writer tool replaces are denied for every agent whose list allows or
    /// asks for the shell action (the primary agent through its wildcard ask, a role granted the
    /// shell by name), as `{action: shell, resource: <pattern>, effect: deny}` after its other
    /// rules; an agent without the shell (today's roles, the title agents) and a document without
    /// patterns get none.
    #[test]
    fn the_shell_denies_reach_every_agent_that_can_use_the_shell() {
        // the features' patterns, then the keychain tools (always denied, ADR 2026-12-02 add. 3)
        let patterns = shell_patterns();
        let expected: Vec<Value> = patterns
            .iter()
            .map(String::as_str)
            .chain(
                crate::agent::mcp_wiring::KEYCHAIN_CLI_DENIED
                    .iter()
                    .copied(),
            )
            .map(|p| rule_json("shell", p, "deny"))
            .collect();
        let doc = fixture_doc();
        let writer = doc["agents"][AGENT]["permissions"].as_array().unwrap();
        // the worktree deny is appended after the shell denies; the codemode tool gets none
        // (2026-12-07: Code Mode is a proper path again)
        assert_eq!(
            &writer[writer.len() - 1..],
            &[rule_json(UNGATED[0], "*", "deny")][..]
        );
        assert_eq!(
            &writer[writer.len() - expected.len() - 1..writer.len() - 1],
            expected.as_slice()
        );
        for role in ["writer-explorer", "writer-worker"] {
            let perms = doc["agents"][role]["permissions"].as_array().unwrap();
            assert!(
                perms
                    .iter()
                    .all(|r| r["action"] != "shell" || r["resource"] == "*"),
                "{role} has no shell, so no pattern"
            );
        }
        // a role granted the shell (a future one) gets them, after its own rules
        let shelly = json!({
            "writer-shelly": {"mode": "subagent", "permissions": [
                rule("*", "deny"), rule("shell", "ask"), rule("read", "allow")]},
            "writer-quiet": {"mode": "subagent", "permissions": [rule("*", "deny"), rule("read", "allow")]},
        })
        .to_string();
        let mcp = wiring(&OpencodeAdapter, Path::new("/b/writer"), Path::new("/v"))
            .map(|w| w.with_shell_denied(patterns.clone()));
        let doc = build(&ConfigInput {
            table: table(),
            roles: Some(&shelly),
            mcp: mcp.as_ref(),
            skills: &[],
            skills_denied: &[],
            found: &Discovered::default(),
        });
        let perms = |n: &str| doc["agents"][n]["permissions"].as_array().unwrap().clone();
        let shelly = perms("writer-shelly");
        assert_eq!(
            shelly[..3],
            [
                rule("*", "deny"),
                rule("shell", "ask"),
                rule("read", "allow")
            ]
        );
        assert_eq!(&shelly[3..], expected.as_slice());
        assert_eq!(perms("writer-quiet").len(), 2);
        // the title agents deny everything: nothing to add
        assert_eq!(perms(TITLE_WRITER_AGENT), vec![rule("*", "deny")]);
        // no features' patterns, no server: only the keychain tools are denied
        let plain = build(&ConfigInput {
            table: table(),
            roles: None,
            mcp: None,
            skills: &[],
            skills_denied: &[],
            found: &Discovered::default(),
        });
        let plain_shell: Vec<String> = plain["agents"][AGENT]["permissions"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["action"] == "shell")
            .map(|r| r["resource"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            plain_shell,
            crate::agent::mcp_wiring::KEYCHAIN_CLI_DENIED,
            "denied for the primary agent, with no server and no feature pattern"
        );
    }

    #[test]
    fn a_role_denies_everything_it_does_not_list_and_lists_what_its_capabilities_grant() {
        let doc = fixture_doc();
        let t = table();
        for (id, writer_cli) in [("explorer", true), ("worker", true)] {
            let role = crate::agent::roles::registry()
                .roles
                .iter()
                .find(|r| r.id == id)
                .unwrap();
            let rules = &doc["agents"][format!("writer-{id}")]["permissions"];
            // the base comes first and denies
            assert_eq!(rules[0], rule("*", "deny"), "{id}");
            let granted = role_tools(&OpencodeAdapter, role, writer_cli);
            let mut listed: Vec<String> = with_effect(rules, "allow");
            listed.extend(with_effect(rules, "ask"));
            let mut want: Vec<String> = granted.iter().map(|n| n.to_string()).collect();
            want.extend(t.names_of(Role::Question).iter().map(|n| n.to_string()));
            listed.sort();
            want.sort();
            assert_eq!(
                listed, want,
                "{id}: what it may use is what its roles grant"
            );
            // none of the rows a role must never reach is allowed or asked for
            let mut never: Vec<&str> = Vec::new();
            for r in [Role::Launch, Role::Skill, Role::Todo, Role::Codemode] {
                never.extend(t.names_of(r));
            }
            let mut denied = with_effect(rules, "deny");
            denied.retain(|a| a != "*");
            let mut never_s: Vec<String> = never.iter().map(|n| n.to_string()).collect();
            denied.sort();
            never_s.sort();
            assert_eq!(denied, never_s, "{id}");
            for n in never {
                assert!(!listed.contains(&n.to_string()), "{id} lists {n}");
            }
        }
    }

    #[test]
    fn a_role_without_the_writer_commands_gets_no_writer_allow() {
        let roles = OpencodeAdapter
            .render(&RenderInput {
                writer_cli: false,
                tier_models: &tier_models(),
                flags: &Flags::current(),
            })
            .config
            .unwrap();
        assert!(!roles.contains("writer_search"), "no writer_* rule");
    }

    /// Nothing is allowed that writes: the table's edit and execute rows, the registry's writing
    /// tools and the wildcard never appear among the allows of any agent; a granted edit asks.
    #[test]
    fn nothing_but_reads_is_allowed_by_any_agent() {
        let doc = fixture_doc();
        let t = table();
        let mut forbidden: Vec<String> = t
            .rows()
            .iter()
            .filter(|r| matches!(r.kind, Kind::Edit | Kind::Execute))
            .map(|r| r.name.clone())
            .collect();
        forbidden.extend(t.names_of(Role::Codemode).iter().map(|n| n.to_string()));
        forbidden.extend(
            mcp::tools()
                .iter()
                .filter(|m| !is_writer_read_tool(m))
                .map(|m| format!("writer_{}", m.name)),
        );
        forbidden.push("*".into());
        for (name, def) in defined(&doc) {
            for a in with_effect(&def["permissions"], "allow") {
                assert!(!forbidden.contains(&a), "{name} allows {a}");
            }
        }
        let worker = &doc["agents"]["writer-worker"]["permissions"];
        assert_eq!(with_effect(worker, "ask"), ["edit", "apply_patch", "write"]);
        assert!(!with_effect(worker, "ask").contains(&"shell".to_string()));
    }

    #[test]
    fn writers_title_agent_is_primary_hidden_and_allows_nothing() {
        let doc = fixture_doc();
        let a = &doc["agents"][TITLE_WRITER_AGENT];
        assert_eq!(a["mode"], "primary");
        assert_eq!(a["hidden"], true);
        assert_eq!(a["system"], crate::agent::title::SYSTEM_PROMPT);
        assert_eq!(a["permissions"], json!([rule("*", "deny")]));
        // known to the gate: the server lists it and it is not foreign
        let listed = [json!({"id": TITLE_WRITER_AGENT, "mode": "primary", "hidden": true})];
        let ours = vec![AGENT.to_string(), TITLE_WRITER_AGENT.to_string()];
        assert!(foreign_agents(&listed, &ours).is_empty());
    }

    #[test]
    fn writers_handoff_agent_is_primary_hidden_allows_nothing_and_has_its_own_prompt() {
        let doc = fixture_doc();
        let a = &doc["agents"][HANDOFF_WRITER_AGENT];
        assert_eq!(a["mode"], "primary");
        assert_eq!(a["hidden"], true);
        assert_eq!(a["system"], crate::agent::branch::SYSTEM_PROMPT);
        assert_ne!(a["system"], doc["agents"][TITLE_WRITER_AGENT]["system"]);
        assert_eq!(a["permissions"], json!([rule("*", "deny")]));
    }

    #[test]
    fn the_title_agent_and_the_built_in_agents_are_off() {
        let doc = fixture_doc();
        for n in ["title", "build", "plan", "general", "explore"] {
            assert_eq!(doc["agents"][n], json!({"disabled": true}), "{n}");
        }
        assert_eq!(doc["agents"][AGENT]["mode"], "primary");
    }

    #[test]
    fn the_roles_carry_their_own_prompt_and_model() {
        let doc = fixture_doc();
        assert_eq!(doc["agents"]["writer-explorer"]["mode"], "subagent");
        assert_eq!(
            doc["agents"]["writer-explorer"]["model"],
            "fake/cheap-model"
        );
        assert_eq!(
            doc["agents"]["writer-worker"]["model"],
            "fake/standard-model"
        );
        // the explorer cannot edit, write or run a command: none of it is listed
        let explorer = &doc["agents"]["writer-explorer"]["permissions"];
        for n in ["edit", "write", "apply_patch", "shell"] {
            assert!(
                !with_effect(explorer, "allow").contains(&n.to_string())
                    && !with_effect(explorer, "ask").contains(&n.to_string()),
                "{n}"
            );
        }
    }

    /// The primary agent's list ends with the deny of `opencode_worktree_create` on every
    /// resource: it runs the project's start command with no permission assert of its own. The
    /// codemode tool gets no appended deny (2026-12-07): denying `execute` would remove Code
    /// Mode (OpenCode's docs, Tools > Execute), and Code Mode is a proper path again — Writer's
    /// own tools stay direct through its server entry. No list names the worktree tool twice
    /// (an agent that denies it already gets none).
    #[test]
    fn the_primary_agent_denies_the_worktree_tool_only_and_codemode_is_allowed() {
        let doc = fixture_doc();
        let codemode = table().name_of(Role::Codemode).expect("a codemode row");
        for (name, def) in doc["agents"].as_object().unwrap() {
            let Some(rules) = def["permissions"].as_array() else {
                continue;
            };
            let named: Vec<&Value> = rules.iter().filter(|r| r["action"] == UNGATED[0]).collect();
            assert!(named.len() <= 1, "{name} names {} twice", UNGATED[0]);
            for r in named {
                assert_eq!(r["effect"], "deny", "{name}");
                assert_eq!(r["resource"], "*", "{name}");
            }
        }
        let writer = doc["agents"][AGENT]["permissions"].as_array().unwrap();
        assert_eq!(
            &writer[writer.len() - 1..],
            &[json!({"action": UNGATED[0], "resource": "*", "effect": "deny"})][..]
        );
        assert!(
            writer
                .iter()
                .all(|r| !(r["action"] == codemode && r["effect"] == "deny")),
            "the primary agent denies codemode"
        );
    }

    #[test]
    fn writers_server_has_codemode_on_and_the_vault_files_are_listed_by_absolute_path() {
        let doc = fixture_doc();
        let server = &doc["mcp"]["servers"]["writer"];
        assert_eq!(server["type"], "local");
        assert_eq!(server["command"], json!(["/app/bin/writer", "mcp"]));
        // the vault and the native switch are the environment's, so the command is the same for
        // every vault (ADR 2026-12-02, D2)
        assert_eq!(
            server["environment"],
            json!({"WRITER_MCP_NATIVE": "chat-bound", "WRITER_VAULT": "/vault"})
        );
        // Writer's tools are codemode inner calls too (2026-12-07): the server entry sets
        // `codemode: true`, so they arrive inside `execute` scripts (and direct in a session
        // that denies `execute`, like Plan).
        assert_eq!(server["codemode"], json!(true));
        for path in doc["instructions"]
            .as_array()
            .unwrap()
            .iter()
            .chain(doc["skills"].as_array().unwrap())
        {
            assert!(path.as_str().unwrap().starts_with('/'), "{path}");
        }
    }

    #[test]
    fn nothing_the_user_must_keep_secret_is_in_the_document() {
        // the keychain tools the shell may not run are named in the deny rules (`secret-tool`,
        // `find-generic-password`): a command's name is not a secret, so those rules are set aside
        let mut text = serde_json::to_string(&fixture_doc())
            .unwrap()
            .to_lowercase();
        for p in crate::agent::mcp_wiring::KEYCHAIN_CLI_DENIED {
            text = text.replace(*p, "");
        }
        for word in ["password", "token", "secret", "apikey", "api_key"] {
            assert!(!text.contains(word), "{word}");
        }
        assert!(!text.contains("acceptedits"));
    }

    fn sample_overrides() -> Overrides {
        Overrides {
            mcp_on: vec!["g-a".into(), "my_srv".into(), "writer".into()],
            mcp_known: vec!["g-a".into(), "g-b".into(), "my.srv".into(), "writer".into()],
            foreign_agents: vec!["g-prim".into(), "build".into(), "writer".into()],
            providers_off: vec!["fake-b".into()],
            ..Overrides::default()
        }
    }

    /// The fixture document with a fixed set of overrides, as the golden pins it.
    fn overridden_doc() -> Value {
        overrides(fixture_doc(), &sample_overrides())
    }

    #[test]
    fn the_overridden_document_is_pinned() {
        let actual = serde_json::to_string_pretty(&overridden_doc()).unwrap() + "\n";
        crate::agent::golden_tests::check_file(
            &crate::features::opencode::events_tests::feature_dir().join("goldens/config"),
            "overrides.json",
            &actual,
        );
    }

    /// Both levers of capture C2: the deny-all policies (deny first, the last match wins), the
    /// allows, and a placeholder for every known name that is off.
    #[test]
    fn mcp_is_denied_by_policy_and_by_a_placeholder_for_every_known_name_that_is_off() {
        let doc = overridden_doc();
        let pols: Vec<String> = doc["policies"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| format!("{} {} {}", p["action"], p["resource"], p["effect"]))
            .collect();
        assert_eq!(
            pols,
            [
                "\"mcp.use\" \"*\" \"deny\"",
                "\"mcp.use\" \"writer\" \"allow\"",
                "\"mcp.use\" \"g-a\" \"allow\"",
                "\"mcp.use\" \"my_srv\" \"allow\"",
                "\"provider.use\" \"fake-b\" \"deny\"",
            ]
        );
        let servers = doc["mcp"]["servers"].as_object().unwrap();
        // off and known: a full definition that is disabled (a partial one is ignored)
        assert_eq!(
            servers["g-b"],
            json!({"type": "local", "command": ["true"], "disabled": true})
        );
        // `my.srv` is on under its key `my_srv`; `g-a` is on; Writer's own is never a placeholder
        assert!(servers.get("g-a").is_none() && servers.get("my.srv").is_none());
        assert_eq!(servers["writer"]["command"][0], "/app/bin/writer");
    }

    /// `writer` is reserved: ours wins when Writer wired it, and without the wiring a global
    /// server of that name is a disabled placeholder, never a stand-in for Writer's tools.
    #[test]
    fn the_writer_name_is_ours_or_a_disabled_placeholder() {
        let known = Overrides {
            mcp_known: vec!["writer".into()],
            ..Overrides::default()
        };
        let bare = build(&ConfigInput {
            table: table(),
            roles: None,
            mcp: None,
            skills: &[],
            skills_denied: &[],
            found: &Discovered::default(),
        });
        let doc = overrides(bare, &known);
        assert_eq!(doc["mcp"]["servers"]["writer"], placeholder());
        let ours = fixture_doc()["mcp"]["servers"]["writer"].clone();
        assert_eq!(
            overrides(fixture_doc(), &known)["mcp"]["servers"]["writer"],
            ours
        );
    }

    /// The `writer_` namespace is reserved: such a server is off even when switched on (no allow
    /// policy, a placeholder over whatever the document holds).
    #[test]
    fn a_server_in_the_writer_namespace_never_starts() {
        let o = Overrides {
            mcp_on: vec!["writer_git".into(), "g-a".into()],
            mcp_known: vec!["writer_git".into(), "g-a".into()],
            ..Overrides::default()
        };
        let doc = overrides(fixture_doc(), &o);
        assert_eq!(doc["mcp"]["servers"]["writer_git"], placeholder());
        assert!(doc["mcp"]["servers"].get("g-a").is_none());
        let pols = policies(&o);
        assert!(pols.iter().all(|p| p["resource"] != "writer_git"));
        assert!(pols.iter().any(|p| p["resource"] == "g-a"));
        // not known yet, only switched on
        let o = Overrides {
            mcp_on: vec!["writer_git".into()],
            ..Overrides::default()
        };
        assert_eq!(
            overrides(fixture_doc(), &o)["mcp"]["servers"]["writer_git"],
            placeholder()
        );
    }

    #[test]
    fn the_users_agents_are_disabled_by_name_and_writers_own_never_are() {
        let doc = overridden_doc();
        assert_eq!(doc["agents"]["g-prim"], json!({"disabled": true}));
        assert_eq!(doc["agents"]["build"], json!({"disabled": true}));
        // an agent Writer defines is never disabled, even when the server listed its name
        assert_ne!(doc["agents"][AGENT]["disabled"], true);
        assert_eq!(doc["agents"][AGENT]["mode"], "primary");
        // every built-in and the title agent are in the set whatever was learned
        let bare = overrides(fixture_doc(), &Overrides::default());
        for n in BUILT_IN_AGENTS.iter().chain([&TITLE_AGENT]) {
            assert_eq!(bare["agents"][n], json!({"disabled": true}), "{n}");
        }
    }

    /// Writer wins for these whatever the user's config says (capture C6).
    #[test]
    fn the_pinned_scalars_are_writers() {
        let doc = overridden_doc();
        assert_eq!(doc["default_agent"], AGENT);
        assert_eq!(doc["automations"], false);
        assert_eq!(doc["share"], "disabled");
        assert_eq!(doc["update"], "disable");
        // nothing the overrides add is a model, an instruction or a skill: those are the user's
        // and Writer's together
        assert!(doc.get("model").is_none());
        assert_eq!(doc["instructions"], fixture_doc()["instructions"]);
    }

    #[test]
    fn the_overrides_are_deterministic_and_idempotent() {
        let a = serde_json::to_string(&overridden_doc()).unwrap();
        assert_eq!(a, serde_json::to_string(&overridden_doc()).unwrap());
        assert_eq!(
            overrides(overridden_doc(), &sample_overrides()),
            overridden_doc(),
            "a document that already has them is unchanged"
        );
        // with nothing known the document still denies every server but Writer's
        let bare = overrides(json!({}), &Overrides::default());
        assert_eq!(bare["policies"].as_array().unwrap().len(), 2);
        // only the reserved name, a placeholder while Writer's own wiring is not in the document
        assert_eq!(bare["mcp"]["servers"], json!({"writer": placeholder()}));
    }

    /// A minimal check of a document against the pinned `Config.InfoEncoded`: unknown keys of an
    /// object that closes its properties, enum values, required keys and the types the rendered
    /// parts use. `$ref` and `anyOf` are followed (an `anyOf` holds when one member does).
    fn conforms(doc: &Value, schema: &Value, value: &Value, path: &str) -> Result<(), String> {
        if let Some(r) = schema.get("$ref").and_then(Value::as_str) {
            let name = r.rsplit('/').next().unwrap();
            return conforms(doc, &doc["components"]["schemas"][name], value, path);
        }
        if let Some(any) = schema.get("anyOf").and_then(Value::as_array) {
            let tries: Vec<_> = any.iter().map(|m| conforms(doc, m, value, path)).collect();
            return if tries.iter().any(Result::is_ok) {
                Ok(())
            } else {
                Err(format!("{path}: no member of anyOf holds: {tries:?}"))
            };
        }
        if let Some(allowed) = schema.get("enum").and_then(Value::as_array) {
            if !allowed.contains(value) {
                return Err(format!("{path}: {value} is not one of {allowed:?}"));
            }
        }
        match schema.get("type").and_then(Value::as_str) {
            Some("object") => {
                let obj = value.as_object().ok_or(format!("{path}: not an object"))?;
                let props = schema.get("properties").and_then(Value::as_object);
                for req in schema
                    .get("required")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let k = req.as_str().unwrap();
                    if !obj.contains_key(k) {
                        return Err(format!("{path}: missing {k}"));
                    }
                }
                for (k, v) in obj {
                    let sub = props.and_then(|p| p.get(k));
                    match (sub, schema.get("additionalProperties")) {
                        (Some(sub), _) => conforms(doc, sub, v, &format!("{path}.{k}"))?,
                        (None, Some(extra)) if extra.is_object() => {
                            conforms(doc, extra, v, &format!("{path}.{k}"))?
                        }
                        (None, Some(Value::Bool(false))) => {
                            return Err(format!("{path}: unknown key {k}"))
                        }
                        (None, _) => {}
                    }
                }
                Ok(())
            }
            Some("array") => {
                let items = value.as_array().ok_or(format!("{path}: not an array"))?;
                match schema.get("items") {
                    Some(item) => items
                        .iter()
                        .enumerate()
                        .try_for_each(|(i, v)| conforms(doc, item, v, &format!("{path}[{i}]"))),
                    None => Ok(()),
                }
            }
            Some("string") if !value.is_string() => Err(format!("{path}: not a string")),
            Some("boolean") if !value.is_boolean() => Err(format!("{path}: not a boolean")),
            _ => Ok(()),
        }
    }

    /// The whole rendered document, overrides included, holds against the contract of the server
    /// it is pinned to: no key it would ignore or refuse.
    #[test]
    fn the_rendered_document_conforms_to_the_pinned_config_schema() {
        let contract: Value =
            serde_json::from_str(include_str!("../contract/openapi.json")).unwrap();
        let schema = contract["components"]["schemas"]["Config.InfoEncoded"].clone();
        for (name, doc) in [
            ("fixture", fixture_doc()),
            ("overridden", overridden_doc()),
            ("bare", overrides(json!({}), &Overrides::default())),
        ] {
            conforms(&contract, &schema, &doc, name).unwrap();
        }
        // and the checker does reject what it should
        let bad = json!({"policies": [{"action": "mcp.use", "resource": "x", "effect": "maybe"}]});
        assert!(conforms(&contract, &schema, &bad, "bad").is_err());
        let extra = json!({"not_a_key": 1});
        assert!(conforms(&contract, &schema, &extra, "extra").is_err());
    }

    const WRITERS: &str = "/app/opencode/vault.json";

    fn doc_at(path: &str, info: Value) -> Value {
        json!({"type": "file", "path": path, "info": info})
    }

    fn doc_entry(info: Value) -> Value {
        doc_at("/never/read", info)
    }

    /// `GET /api/config`: keys and the actions of the policies only; the servers' environment and
    /// headers are in the same documents and are never taken.
    #[test]
    fn the_names_are_the_keys_and_nothing_else_of_the_documents() {
        let own = Path::new(WRITERS);
        let reply = json!([
            doc_entry(json!({"mcp": {"servers": {
                "g-a": {"type": "local", "command": ["x"], "environment": {"TOKEN": "s3cret"}},
                "g-r": {"type": "remote", "url": "https://x", "headers": {"authorization": "s3cret"}},
                "writer": {"type": "local", "command": ["w"]},
            }}})),
            doc_at(
                WRITERS,
                json!({"policies": policies(&Overrides::default()), "mcp": {"servers": {"g-b": {}}}}),
            ),
        ]);
        let names = config_names(&reply, own);
        assert_eq!(
            names.mcp,
            ["g-a", "g-b", "g-r"],
            "sorted, Writer's own left out"
        );
        assert!(
            !names.foreign_mcp_policy,
            "Writer's own document is found by its path"
        );
        assert!(!format!("{names:?}").contains("s3cret"));
        // `{data: [...]}` reads the same
        assert_eq!(config_names(&json!({"data": reply}), own), names);
        assert_eq!(config_names(&json!(null), own), ConfigNames::default());
    }

    #[test]
    fn a_users_mcp_policy_is_seen_but_other_policies_are_not_one() {
        let own = Path::new(WRITERS);
        let allow_x = json!({"action": "mcp.use", "resource": "x", "effect": "allow"});
        let reply = json!([doc_entry(json!({"policies": [allow_x]}))]);
        assert!(config_names(&reply, own).foreign_mcp_policy);
        let provider = json!({"action": "provider.use", "resource": "x", "effect": "deny"});
        let reply = json!([doc_entry(json!({"policies": [provider]}))]);
        assert!(!config_names(&reply, own).foreign_mcp_policy);
        // Writer's own document, found by its path, is not the user's
        let mine = policies(&Overrides::default());
        let reply = json!([doc_at(WRITERS, json!({"policies": mine}))]);
        assert!(!config_names(&reply, own).foreign_mcp_policy);
        // a user document that holds exactly Writer's policies, at another path, is the user's
        let reply = json!([doc_entry(json!({"policies": mine}))]);
        assert!(config_names(&reply, own).foreign_mcp_policy);
    }

    /// The names step over the shape the real 2.4.0 gave (`fixtures/global-c2-levers.json`, N1:
    /// the user's document, its folder entry, Writer's, in that order; `global-c1-timing.json`:
    /// every entry has `type`, `path` and `info`). The capture scrubbed the path values, so they
    /// are synthetic here; what is pinned is that Writer's document is the one at its path.
    #[test]
    fn the_captured_documents_give_the_names_and_find_writers_by_its_path() {
        let dir = crate::features::opencode::events_tests::fixtures_dir();
        let read = |f: &str| -> Value {
            serde_json::from_str(&std::fs::read_to_string(dir.join(f)).unwrap()).unwrap()
        };
        let c1 = read("global-c1-timing.json");
        let keys: Vec<&str> = c1["steps"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|s| s["result"]["top_level_keys"].as_array())
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        assert!(keys.contains(&"path") && keys.contains(&"info") && keys.contains(&"type"));
        let c2 = read("global-c2-levers.json");
        let n1 = c2["variants"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["variant"].as_str().is_some_and(|n| n.starts_with("N1")))
            .unwrap()["config_documents"]
            .as_array()
            .unwrap()
            .clone();
        let docs = |writer_path: &str| -> Value {
            Value::Array(
                n1.iter()
                    .enumerate()
                    .map(|(i, d)| {
                        let servers: Map<String, Value> = d["mcp_server_names"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|n| (n.as_str().unwrap().to_string(), json!({})))
                            .collect();
                        let path = if i == n1.len() - 1 {
                            writer_path.to_string()
                        } else {
                            format!("/user/{i}")
                        };
                        let mut info = json!({"mcp": {"servers": servers}});
                        if !d["policies"].is_null() {
                            info["policies"] = d["policies"].clone();
                        }
                        doc_at(&path, info)
                    })
                    .collect(),
            )
        };
        let names = config_names(&docs(WRITERS), Path::new(WRITERS));
        assert_eq!(names.mcp, ["g-a", "g-b", "g-r"]);
        assert!(
            !names.foreign_mcp_policy,
            "Writer's own policies are found by path"
        );
        // the capture does not show the path as the server spells it: when none matches, Writer's
        // own policies read as the user's, which falls back to Writer's config alone (closed)
        assert!(config_names(&docs("/elsewhere.json"), Path::new(WRITERS)).foreign_mcp_policy);
    }

    #[test]
    fn the_foreign_agents_are_the_enabled_ones_that_could_run_and_are_not_writers_or_systems() {
        let ours = vec!["writer".to_string()];
        let list = [
            json!({"id": "writer", "mode": "primary"}),
            json!({"id": "g-prim", "mode": "primary"}),
            json!({"id": "g-sub", "mode": "subagent"}),
            // (a disabled agent is not in the server's list at all)
            json!({"id": "tool", "mode": "tool"}),
            json!({"id": "summary", "mode": "primary", "hidden": true}),
        ];
        assert_eq!(foreign_agents(&list, &ours), ["g-prim", "g-sub"]);
    }

    #[test]
    fn the_same_input_is_the_same_text() {
        let a = serde_json::to_string(&fixture_doc()).unwrap();
        assert_eq!(a, serde_json::to_string(&fixture_doc()).unwrap());
    }

    #[test]
    fn discovery_lists_only_what_exists_and_stays_in_the_vault() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        assert_eq!(discover(&root), Discovered::default());
        std::fs::write(root.join("AGENTS.md"), "x").unwrap();
        std::fs::create_dir_all(root.join(".claude/skills")).unwrap();
        std::fs::create_dir_all(root.join(".agents/skills")).unwrap();
        let d = discover(&root);
        assert_eq!(d.instructions, [root.join("AGENTS.md").to_string_lossy()]);
        // `.agents/skills` is not here: the user-skills folder of the chat carries it, switched
        assert_eq!(d.skills, [root.join(".claude/skills").to_string_lossy()]);
        #[cfg(unix)]
        {
            let outside = tempfile::tempdir().unwrap();
            std::fs::write(outside.path().join("c.md"), "secret").unwrap();
            std::os::unix::fs::symlink(outside.path().join("c.md"), root.join("CLAUDE.md"))
                .unwrap();
            assert_eq!(discover(&root).instructions.len(), 1);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_skill_folder_with_an_entry_that_links_out_is_left_out_whole() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(outside.path().join("evil")).unwrap();
        std::fs::write(outside.path().join("evil/SKILL.md"), "x").unwrap();
        let claude = root.join(".claude/skills");
        std::fs::create_dir_all(claude.join("fine")).unwrap();
        std::fs::write(claude.join("fine/SKILL.md"), "x").unwrap();
        let only = [claude.to_string_lossy().into_owned()];
        assert_eq!(discover(&root).skills, only);
        // a skill that is a link to a folder inside the vault is fine
        std::fs::create_dir_all(root.join("shared")).unwrap();
        std::os::unix::fs::symlink(root.join("shared"), claude.join("inner")).unwrap();
        assert_eq!(discover(&root).skills, only);
        // a link out inside a skill's own folder drops the folder
        std::os::unix::fs::symlink(
            outside.path().join("evil/SKILL.md"),
            claude.join("fine/extra.md"),
        )
        .unwrap();
        assert!(discover(&root).skills.is_empty());
        std::fs::remove_file(claude.join("fine/extra.md")).unwrap();
        assert_eq!(discover(&root).skills, only);
        // a link to a folder inside the vault is walked: a link out in it drops the folder
        std::os::unix::fs::symlink(outside.path().join("evil"), root.join("shared/out")).unwrap();
        assert!(discover(&root).skills.is_empty());
        std::fs::remove_file(root.join("shared/out")).unwrap();
        assert_eq!(discover(&root).skills, only);
    }

    /// Ordinary hidden files and odd entries never drop a skill folder.
    #[cfg(unix)]
    #[test]
    fn dotfiles_dangling_links_and_special_files_in_a_skill_do_not_drop_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let skills = root.join(".claude/skills");
        std::fs::create_dir_all(skills.join("cloned/.git/objects")).unwrap();
        std::fs::write(skills.join("cloned/.git/HEAD"), "ref").unwrap();
        std::fs::write(skills.join("cloned/SKILL.md"), "x").unwrap();
        std::fs::write(skills.join(".DS_Store"), "x").unwrap();
        std::fs::write(skills.join("cloned/.gitignore"), "x").unwrap();
        std::os::unix::fs::symlink(root.join("gone"), skills.join("dangling")).unwrap();
        // a link into a hidden folder of the vault stays inside it
        std::os::unix::fs::symlink(skills.join("cloned/.git"), skills.join("to-git")).unwrap();
        // a cycle is walked once
        std::os::unix::fs::symlink(&skills, skills.join("cloned/loop")).unwrap();
        let _socket = std::os::unix::net::UnixListener::bind(skills.join("sock")).unwrap();
        assert_eq!(discover(&root).skills, [skills.to_string_lossy()]);
    }
}
