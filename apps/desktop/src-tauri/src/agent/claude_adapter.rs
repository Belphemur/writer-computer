//! The adapter for the `claude` CLI: how Claude names Writer's MCP tools, takes the server, which
//! of its tools each capability grants and how the roles become the `--agents` JSON (ADR "Define
//! agent roles once and map them to each agent backend through adapters"; ADR 2026-11-19; spec
//! `SPECs/agent-roles-spec.md`, "Backend adapters"). With `claude_stream.rs` and the tool table
//! (`shared/agent-tools/claude.json`) the only code that spells Claude's tool names: the boundary
//! test (`boundary_tests.rs`) exempts exactly these three. Tauri-free, pure. The tier helpers
//! (`tier_model`) and the launch resolution stay in `subagents.rs`, which names no tool.

use super::mcp_servers::{GivenServer, Marks, McpTransport, ServersLaunch};
use super::mcp_wiring::{Launch, ToolsAdapter, WriterServer};
use super::roles::{
    backend_name, delegation_sentence, leak_read_tools, offered_roles, role_prompt_on,
    role_tools_on, CapabilitySupport, RenderInput, Rendered, RenderedRole, RoleAdapter,
};
use super::skills::{native_refusals, DiskSkill, Refusals};
use super::skills_wiring::{SkillsAdapter, SkillsLaunch};
use super::subagents::role_model;
use super::tool_route::Route;
use super::tool_table::{Kind, Role, ToolTable};
use crate::cli::mcp::ToolSpec;
use crate::managed_skills::{Bundle, UserSkills, PLUGIN_NAME, USER_PLUGIN_NAME};
use serde_json::{json, Map, Value};
use std::path::Path;
use std::sync::OnceLock;

/// The adapter for the `claude` CLI.
#[derive(Debug)]
pub struct ClaudeAdapter;

/// Claude's tool table, `shared/agent-tools/claude.json` (read by the web with the same file).
fn table() -> &'static ToolTable {
    static TABLE: OnceLock<ToolTable> = OnceLock::new();
    TABLE.get_or_init(|| {
        ToolTable::parse(include_str!("../../../shared/agent-tools/claude.json"))
            .expect("shared/agent-tools/claude.json is a tool table")
    })
}

impl ClaudeAdapter {
    /// The rule that would allow this call, as a suggestion in the CLI's shape, for a hook, which gets
    /// none: a page's host, a file by its whole path, else the tool. A rule of the user in another
    /// shape (a folder relative to the project, a skill's name) is not recognised by it.
    pub fn rule_for(&self, tool: &str, input: &Value, cwd: &Path) -> Value {
        let of = table().primary_arg(tool, input);
        let content = match table().kind(tool) {
            Kind::Fetch => of
                .and_then(|u| url::Url::parse(u).ok())
                .and_then(|u| Some(format!("domain:{}", u.host_str()?))),
            // `//` starts an absolute path in the CLI's rules
            Kind::Read | Kind::Edit => of.map(|p| format!("/{}", cwd.join(p).display())),
            _ => None,
        };
        let mut rule = json!({ "toolName": tool });
        if let Some(content) = content {
            rule["ruleContent"] = json!(content);
        }
        json!({"type": "addRules", "behavior": "allow", "rules": [rule]})
    }
}

/// The tool names behind the capabilities of a role, read off the table's roles (no name is
/// spelled here).
struct CapabilityTools {
    read: Vec<&'static str>,
    edit: Vec<&'static str>,
    write: Vec<&'static str>,
    shell: Vec<&'static str>,
}

fn tools() -> &'static CapabilityTools {
    static TOOLS: OnceLock<CapabilityTools> = OnceLock::new();
    TOOLS.get_or_init(|| {
        let t = table();
        CapabilityTools {
            read: t.names_of(Role::Read),
            edit: [t.names_of(Role::Replace), t.names_of(Role::MultiReplace)].concat(),
            write: t.names_of(Role::Create),
            shell: t.names_of(Role::Shell),
        }
    })
}

/// What the prompt calls a launch ("Agent/Task calls"): the launch tools of the table, built and
/// leaked once.
fn launch_label() -> &'static str {
    static LABEL: OnceLock<&'static str> = OnceLock::new();
    LABEL.get_or_init(|| {
        let names = table().names_of(Role::Launch).join("/");
        Box::leak(format!("{names} calls").into_boxed_str())
    })
}

/// Writer's MCP server for the CLI (ADR 2026-11-19 "Hand Writer's MCP server to every agent
/// backend through its adapter"): the CLI names a server's tool `mcp__<server>__<tool>`, is handed
/// the server in-process on the chat's own stream-json channel (ADR 2026-12-15: `sdkMcpServers` in
/// `initialize`, its messages as `mcp_message`, `claude_stream`; added to the servers of the user's
/// own settings, never `--strict-mcp-config`, no config file of the user is touched) and lets a
/// tool run without a prompt through Writer's `PreToolUse` hook on its tools, never an
/// `--allowedTools` rule (it would hold for any server of that name). The one place of the app
/// that knows these formats.
impl ToolsAdapter for ClaudeAdapter {
    fn tool_table(&self) -> &'static ToolTable {
        table()
    }

    fn server_per_chat(&self) -> bool {
        true
    }

    /// Served on the chat's own channel: no process, no config, no key (ADR 2026-12-15).
    fn launch(&self, _: &WriterServer) -> Launch {
        Launch::InBand
    }

    fn sign_in_has_values(&self) -> bool {
        true
    }

    /// `--mcp-config <file>`: the servers are added to those the CLI has (probed with 2.1.358,
    /// `fixtures/k-k08-mcp-config-env.json`, as is where it fills `${NAME}` in).
    fn launch_servers(&self, servers: &[GivenServer], file: &Path) -> Option<ServersLaunch> {
        let entries: Map<String, Value> = servers
            .iter()
            .map(|s| (s.def.name.clone(), server_entry(s)))
            .collect();
        Some(ServersLaunch {
            text: serde_json::to_string_pretty(&json!({ "mcpServers": entries })).ok()? + "\n",
            args: vec!["--mcp-config".into(), file.to_str()?.into()],
        })
    }

    /// `${NAME}` and `${NAME:-default}`.
    fn reference_marks(&self) -> Marks {
        &["${"]
    }

    fn read_rules(&self, tools: &[ToolSpec]) -> Vec<String> {
        tools
            .iter()
            .filter(|t| !t.writes)
            .map(|t| self.tool_name(t))
            .collect()
    }
}

/// A server as `--mcp-config` takes it, its values as `${NAME}`.
fn server_entry(server: &GivenServer) -> Value {
    let reference = |var: &str| format!("${{{var}}}");
    let def = &server.def;
    let kind = match def.transport {
        McpTransport::Stdio => {
            return json!({
                "type": "stdio",
                "command": def.command,
                "args": server.args(reference),
                "env": server.env(reference),
            })
        }
        McpTransport::Http => "http",
        McpTransport::Sse => "sse",
    };
    let mut entry = json!({
        "type": kind,
        "url": server.url(reference),
        "headers": server.headers(reference),
    });
    let options = def.oauth.as_ref();
    let oauth: Map<String, Value> = [
        (
            "clientId",
            options.and_then(|o| o.client_id.clone().map(Value::from)),
        ),
        (
            "callbackPort",
            options.and_then(|o| o.callback_port.map(Value::from)),
        ),
        (
            "scopes",
            options.and_then(|o| o.scope.clone().map(Value::from)),
        ),
        (
            "authServerMetadataUrl",
            options.and_then(|o| o.metadata_url.clone().map(Value::from)),
        ),
    ]
    .into_iter()
    .filter_map(|(key, value)| Some((key.to_string(), value?)))
    .collect();
    if !oauth.is_empty() {
        entry["oauth"] = Value::Object(oauth);
    }
    entry
}

/// The `mcp__writer__*` names of every command the registry marks as a read (the same rules that
/// let the main agent call them without a prompt, [`ToolsAdapter::read_rules`]). Made once.
fn writer_read_tools() -> &'static [&'static str] {
    static TOOLS: OnceLock<&'static [&'static str]> = OnceLock::new();
    TOOLS.get_or_init(|| leak_read_tools(&ClaudeAdapter))
}

/// Claude Code's way to be handed Writer's skills (ADR 2026-12-01): `--plugin-dir <bundle>` loads
/// the bundle as a plugin for this session only, beside the user's own plugins and skills, and a
/// plugin's skill is named `<plugin>:<skill>` (verified with 2.1.333: `system/init` lists
/// `writer:writer-probe` from `writer@inline`).
impl SkillsAdapter for ClaudeAdapter {
    fn launch_bundle(&self, bundle: &Bundle) -> SkillsLaunch {
        Launch::Argv(vec![
            "--plugin-dir".into(),
            bundle.path().to_string_lossy().into_owned(),
        ])
    }

    fn skill_name(&self, name: &str) -> String {
        format!("{PLUGIN_NAME}:{name}")
    }

    /// The user skills are a second plugin of the session (ADR 2026-12-02), named `skills`.
    fn launch_user_skills(&self, skills: &UserSkills) -> SkillsLaunch {
        Launch::Argv(vec![
            "--plugin-dir".into(),
            skills.path().to_string_lossy().into_owned(),
        ])
    }

    fn user_skill_name(&self, name: &str) -> String {
        format!("{USER_PLUGIN_NAME}:{name}")
    }

    /// Claude loads the vault's and the project's `.claude/skills` itself, and `Skill(<name>)`
    /// stops every skill of that name (probed), so an off or invalid native skill is refused and
    /// nothing of its name is handed.
    fn refusals(&self, all: &[DiskSkill], bundled: &[String]) -> Refusals {
        native_refusals(all, bundled)
    }
}

impl ClaudeAdapter {
    /// The `--disallowedTools` rule that refuses the skill `name`.
    pub fn deny_skill(name: &str) -> String {
        format!("Skill({name})")
    }

    /// The `--disallowedTools` rules that keep Claude's file tools out of `protected` (absolute): a
    /// `Read` rule holds for every tool that reads, lists or searches, an `Edit` rule for every one
    /// that changes a file (the CLI's own families, so a tool added to one is covered), and both are
    /// checked against a link's target too. `//` starts an absolute path.
    pub fn deny_files(protected: &[std::path::PathBuf]) -> Vec<String> {
        let table = ClaudeAdapter.tool_table();
        let families = [Role::Read, Role::Replace].map(|r| table.name_of(r).unwrap_or_default());
        protected
            .iter()
            .filter_map(|p| p.to_str())
            .flat_map(|p| {
                let p = p.trim_end_matches('/');
                families.map(|tool| [format!("{tool}(/{p})"), format!("{tool}(/{p}/**)")])
            })
            .flatten()
            .collect()
    }
}

impl RoleAdapter for ClaudeAdapter {
    /// The CLI reads all of them once, at start.
    fn restart_on_config_change(&self) -> bool {
        true
    }

    fn capability(&self, capability: &str) -> CapabilitySupport {
        match capability {
            "read" => CapabilitySupport::Tools(&tools().read),
            // The installed CLI has no Glob or Grep: searching is Writer's own MCP server
            // (`cli::mcp`, ADR 2026-11-19), every tool of the registry that reads.
            "writer-cli-read" => CapabilitySupport::Tools(writer_read_tools()),
            "edit" => CapabilitySupport::Tools(&tools().edit),
            "write" => CapabilitySupport::Tools(&tools().write),
            "bash-limited" => CapabilitySupport::Tools(&tools().shell),
            // not a tool: the spawn's `--settings` JSON (`claude_stream::memory_settings_json`)
            "memory-directory" => CapabilitySupport::Setting("autoMemoryDirectory"),
            _ => CapabilitySupport::Unsupported {
                fallback: "not granted: the role prompt and the permission rules apply",
            },
        }
    }

    fn render(&self, input: &RenderInput<'_>) -> Rendered {
        self.render_for(input, Route::Mcp)
    }

    fn render_for(&self, input: &RenderInput<'_>, route: Route) -> Rendered {
        let mut agents = Map::new();
        let mut roles = Vec::new();
        for role in offered_roles(input.flags) {
            let mut def = Map::new();
            def.insert("description".into(), json!(role.purpose));
            def.insert(
                "prompt".into(),
                json!(role_prompt_on(self, role, input.writer_cli, route)),
            );
            def.insert(
                "tools".into(),
                json!(role_tools_on(self, role, input.writer_cli, route)),
            );
            if let Some(model) = role_model(role, input.tier_models) {
                def.insert("model".into(), json!(model));
            }
            agents.insert(backend_name(&role.id), Value::Object(def));
            roles.push(RenderedRole {
                id: role.id.clone(),
                name: backend_name(&role.id),
                delegation: delegation_sentence(role, input.writer_cli),
            });
        }
        if roles.is_empty() {
            return Rendered::none();
        }
        Rendered {
            config: Some(Value::Object(agents).to_string()),
            launch: launch_label(),
            roles,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rule_of_a_call_is_the_one_the_cli_would_save() {
        let rule = |tool: &str, input: Value| {
            ClaudeAdapter.rule_for(tool, &input, Path::new("/v"))["rules"][0].clone()
        };
        let web = |url: &str| rule("WebFetch", json!({"url": url}))["ruleContent"].clone();
        assert_eq!(web("https://Docs.A.test:8443/x?y"), "domain:docs.a.test");
        assert_eq!(web("https://a.test@b.test/"), "domain:b.test");
        assert_eq!(web("not a url"), Value::Null);
        let read = |path: &str| rule("Read", json!({"file_path": path}))["ruleContent"].clone();
        assert_eq!(read("/data/a.md"), "//data/a.md");
        assert_eq!(read("notes/a.md"), "//v/notes/a.md");
        let other = rule("mcp__notes__find", json!({"path": "a.md"}));
        assert_eq!(other, json!({"toolName": "mcp__notes__find"}));
    }
    use crate::cli::mcp;

    #[test]
    fn claude_keeps_the_cli_skills_for_its_shell_fallback() {
        assert!(!ClaudeAdapter.leaves_out_cli_skills_with_mcp());
    }

    /// A real `claude` 2.1.333 run in a fresh HOME (no login, synthetic plugins, the file is scrubbed
    /// of paths) loaded a skill whose folder is a symlink inside a plugin named `skills`, beside a
    /// second `--plugin-dir` named `writer`, with no clash: the delivery of the user skills
    /// (`launch_user_skills`, links in a plugin of that name) and the names the CLI gives them.
    #[test]
    fn the_user_skills_plugin_and_the_bundle_load_together_as_a_real_run_showed() {
        let probe: serde_json::Value =
            serde_json::from_str(include_str!("fixtures/claude-init-user-skills.json")).unwrap();
        let plugins: Vec<&str> = probe["plugins"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["name"].as_str().unwrap())
            .collect();
        assert_eq!(plugins, [USER_PLUGIN_NAME, PLUGIN_NAME]);
        let skills: Vec<&str> = probe["skills"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap())
            .collect();
        assert_eq!(
            skills,
            [
                ClaudeAdapter.user_skill_name("alpha-skill"),
                ClaudeAdapter.skill_name("beta-skill")
            ]
        );
    }

    /// The probe of ADR 2026-12-02 Addendum (3) point 1, a real `claude` 2.1.333 in a fresh HOME
    /// against a fake Messages API (the fixture is scrubbed): a bare `Skill(<name>)` deny stops
    /// the native skill and also the plugin skill `skills:<name>` of the same base name. That is
    /// why Writer refuses a native skill that is off or invalid by name and hands nothing of that
    /// name (the refusal would stop it), and does not hand a skill a native folder already loads
    /// (it would load twice). This pins the fixture's facts and that the adapter acts on them.
    #[test]
    fn the_probe_shows_a_skill_deny_stops_every_skill_of_the_name_so_none_of_a_refused_name_is_handed(
    ) {
        let probe: serde_json::Value =
            serde_json::from_str(include_str!("fixtures/claude-skill-deny-probe.json")).unwrap();
        let calls = probe["calls"].as_object().unwrap();
        let outcome = |k: &str| calls[k]["deny"].as_str().unwrap();
        assert_eq!(outcome("proj-skill (project native)"), "blocked");
        assert_eq!(
            outcome("skills:proj-skill (plugin skill, same base name as a denied native)"),
            "blocked",
            "the probe no longer shows what the decision rests on"
        );
        assert_eq!(ClaudeAdapter::deny_skill("proj-skill"), "Skill(proj-skill)");
        // the adapter never hands a name it refuses, and refuses only natives that are off
        let mut off = crate::agent::skills::test_native("proj-skill");
        off.enabled = false;
        let on = crate::agent::skills::test_native("kept");
        let r = ClaudeAdapter.refusals(&[off, on], &[]);
        assert_eq!(r.denied, ["proj-skill"]);
        assert!(
            r.unhanded.contains(&"proj-skill".to_string())
                && r.unhanded.contains(&"kept".to_string())
        );
    }

    /// The table's prefix is what the CLI makes of the server's name; the config key and the rule
    /// names must not drift apart.
    #[test]
    fn the_tables_mcp_prefix_is_the_servers_name_in_the_clis_form() {
        assert_eq!(
            ClaudeAdapter.server_prefix(mcp::SERVER_NAME),
            format!("mcp__{}__", mcp::SERVER_NAME)
        );
        assert_eq!(
            ClaudeAdapter.deny_server("claude.ai Atlassian"),
            "mcp__claude_ai_Atlassian__*"
        );
    }

    /// The role capabilities, read off the table's roles, are the lists the adapter used to spell.
    #[test]
    fn the_launch_label_is_the_launch_tools_of_the_table() {
        assert_eq!(launch_label(), "Agent/Task calls");
    }

    #[test]
    fn capabilities_are_the_tools_of_their_roles() {
        let tools = |c: &str| match ClaudeAdapter.capability(c) {
            CapabilitySupport::Tools(t) => t.to_vec(),
            other => panic!("{c}: {other:?}"),
        };
        assert_eq!(tools("read"), ["Read"]);
        assert_eq!(tools("edit"), ["Edit", "MultiEdit"]);
        assert_eq!(tools("write"), ["Write"]);
        assert_eq!(tools("bash-limited"), ["Bash", "Monitor"]);
    }
}
