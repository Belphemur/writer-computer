//! A backend's tool table: tool name -> neutral kind, role, argument names and label words
//! (spec `SPECs/opencode-backend-spec.md`, A11). Shared data, one file per backend
//! (`shared/agent-tools/claude.json`), read here (`include_str!` by the backend that owns it) and
//! by `features/agent/web/lib/tool-kinds.ts`. Tauri-free and pure.
//!
//! Only what Rust reads is parsed here (kinds, roles, argument names, the MCP prefix); the label
//! words of the same file are the web's (`tool-kinds.ts`). Writer's own commands are described by
//! the CLI registry (`cli::registry::Row`), not here.
//!
//! Shared code asks this table what a tool is (`is_shell`, `is_edit`, `launch_args`, the edit's
//! argument names) and never spells a backend's tool name: a boundary test
//! (`boundary_tests.rs`) fails on a Claude tool name anywhere in `agent/` outside the table, the
//! Claude mapper and the Claude adapter.

use serde::Deserialize;
use serde_json::Value;

pub use crate::tool_kind::Kind;

/// What shared code needs of a tool beyond its kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    /// Reads one file's content (the `read` capability of a role).
    Read,
    /// The shell tool: its call's window blames file changes on it, prefix rules apply to it.
    Shell,
    /// An edit whose input is one `old` -> `new` replacement.
    Replace,
    /// An edit whose input is a list of replacements (`edits`).
    MultiReplace,
    /// An edit whose input is the whole new content.
    Create,
    /// Starts a sub-agent.
    Launch,
    /// A sub-agent delivers its report.
    Handback,
    /// Continues a sub-agent that ended, by its id (the CLI starts its task again): the run is this
    /// call's own, with its own card, though the call names no type. Only a call whose task starts
    /// is a run (a message to a sub-agent that is still working is not).
    Resume,
    /// Runs a script that calls other tools: the calls are rows of their own, under this one.
    Codemode,
    /// Asks the user a question and waits for the answer.
    Question,
    /// Loads a skill's instructions into the context (nothing is written or run by it).
    Skill,
    /// Keeps the agent's own task list (nothing outside the chat changes).
    Todo,
}

/// Input keys a tool's arguments go by.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Args {
    /// Tried in order for the one-line argument (the web's label; Rust reads it for a shell's
    /// command).
    #[serde(default)]
    pub primary: Vec<String>,
    /// For an edit: the input keys its file path is read from, tried in order.
    #[serde(default)]
    pub paths: Vec<String>,
    pub old: Option<String>,
    pub new: Option<String>,
    pub all: Option<String>,
    pub edits: Option<String>,
    pub content: Option<String>,
    /// A launch's sub-agent type.
    pub agent_type: Option<String>,
    /// A launch's "run in the background" flag.
    pub background: Option<String>,
    /// Input keys that change nothing about what a call runs (a shell call's `description`, its
    /// `timeout`): a shell call that sets any other key beside its command is not read as a bare
    /// `writer` call (`agent::shell_writer::tag`).
    #[serde(default)]
    pub inert: Vec<String>,
    /// A hand-back's report (the text the sub-agent delivers).
    pub report: Option<String>,
}

/// One tool, as far as Rust reads it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Row {
    #[serde(default)]
    pub name: String,
    pub kind: Kind,
    pub role: Option<Role>,
    #[serde(default)]
    pub args: Option<Args>,
}

impl Row {
    fn takes_a_path(&self) -> bool {
        self.args.as_ref().is_some_and(|a| {
            !a.paths.is_empty()
                || a.primary
                    .iter()
                    .any(|k| k == "path" || k.ends_with("_path"))
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Raw {
    tools: Vec<Row>,
    /// What a permission request can be for that is no tool and is about files.
    #[serde(default)]
    file_actions: Vec<String>,
    #[serde(default)]
    mcp: Option<Mcp>,
}

/// How a backend names the tools of an MCP server: `serverPrefix` is a template with one
/// `{server}` (Claude `mcp__{server}__`, OpenCode `{server}_`), and a tool is the prefix of its
/// server plus the tool's name. Writer's own tools are the prefix of `writer`
/// ([`Mcp::prefix_for`] with the server's name); denying a whole server is the prefix and `*`.
#[derive(Debug, Clone, Deserialize)]
pub struct Mcp {
    #[serde(rename = "serverPrefix")]
    pub server_prefix: String,
}

/// The placeholder of [`Mcp::server_prefix`].
const SERVER_SLOT: &str = "{server}";

impl Mcp {
    /// The prefix of `server`'s tools; `server` is already in the backend's form (the key of
    /// `mcp_wiring::server_key`).
    pub fn prefix_for(&self, server: &str) -> String {
        self.server_prefix.replace(SERVER_SLOT, server)
    }
}

#[derive(Debug)]
pub struct ToolTable {
    rows: Vec<Row>,
    file_actions: Vec<String>,
    pub mcp: Option<Mcp>,
}

impl ToolTable {
    /// Parses one table. A malformed table is a bug of the shipped file, so callers of the
    /// embedded ones `expect`; a test parses every table.
    pub fn parse(json: &str) -> Result<ToolTable, String> {
        let raw: Raw = serde_json::from_str(json).map_err(|e| format!("tool table: {e}"))?;
        let mut seen = std::collections::HashSet::new();
        for r in &raw.tools {
            if r.name.is_empty() || !seen.insert(r.name.as_str()) {
                return Err(format!("tool table: bad or repeated name {:?}", r.name));
            }
        }
        if let Some(m) = &raw.mcp {
            if m.server_prefix.matches(SERVER_SLOT).count() != 1 {
                return Err("tool table: mcp.serverPrefix needs one {server}".into());
            }
        }
        // the denies of a server's protected folders go by kind: a tool that takes a path is of one
        if let Some(r) = raw
            .tools
            .iter()
            .find(|r| r.takes_a_path() && !Self::FILE_KINDS.contains(&r.kind))
        {
            return Err(format!(
                "tool table: {} takes a path, so its kind is read, search or edit",
                r.name
            ));
        }
        // every launch tool, and every hand-back tool, names its arguments alike:
        // `launch_args` and `handback_args` are the first one's
        for role in [Role::Launch, Role::Handback] {
            let mut rows = raw.tools.iter().filter(|r| r.role == Some(role));
            if let Some(first) = rows.next() {
                let keys = |r: &Row| {
                    r.args
                        .as_ref()
                        .map(|a| (a.agent_type.clone(), a.background.clone(), a.report.clone()))
                };
                if rows.any(|r| keys(r) != keys(first)) {
                    return Err(format!(
                        "tool table: {role:?} tools differ in their argument keys"
                    ));
                }
            }
        }
        Ok(ToolTable {
            rows: raw.tools,
            file_actions: raw.file_actions,
            mcp: raw.mcp,
        })
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub fn row(&self, tool: &str) -> Option<&Row> {
        self.rows.iter().find(|r| r.name == tool)
    }

    /// The kind of `tool`; `Other` for a tool the table does not list.
    pub fn kind(&self, tool: &str) -> Kind {
        self.row(tool).map_or(Kind::Other, |r| r.kind)
    }

    /// The role of `tool`, `None` for a tool with none (or one the table does not list).
    pub fn role(&self, tool: &str) -> Option<Role> {
        self.row(tool).and_then(|r| r.role)
    }

    /// The shell tool: its call's window is when watcher changes are blamed on it.
    pub fn is_shell(&self, tool: &str) -> bool {
        self.role(tool) == Some(Role::Shell)
    }

    /// A tool that edits a file (its end is when the session's counts change).
    pub fn is_edit(&self, tool: &str) -> bool {
        self.kind(tool) == Kind::Edit
    }

    /// The kinds of the tools that open, list, search or change files by their path: what the
    /// denies of a server's protected folders are about.
    pub const FILE_KINDS: [Kind; 3] = [Kind::Read, Kind::Search, Kind::Edit];

    /// Does a request for `tool` name files or folders: a tool that opens, lists, searches or changes
    /// files by their path, or one of [`Self::file_actions`]? The one answer for every backend.
    pub fn opens_files(&self, tool: &str) -> bool {
        Self::FILE_KINDS.contains(&self.kind(tool)) || self.file_actions.iter().any(|a| a == tool)
    }

    /// The permission actions of the backend that are about files and are no tool.
    pub fn file_actions(&self) -> &[String] {
        &self.file_actions
    }

    /// A tool that starts a sub-agent.
    pub fn is_launch(&self, tool: &str) -> bool {
        self.role(tool) == Some(Role::Launch)
    }

    /// A call that continues an ended sub-agent (see [`Role::Resume`]).
    pub fn is_resume(&self, tool: &str) -> bool {
        self.role(tool) == Some(Role::Resume)
    }

    /// A sub-agent's delivery of its report.
    pub fn is_handback(&self, tool: &str) -> bool {
        self.role(tool) == Some(Role::Handback)
    }

    /// The input keys of `tool` that change nothing about what it runs ([`Args::inert`]).
    pub fn inert_keys(&self, tool: &str) -> &[String] {
        self.row(tool)
            .and_then(|r| r.args.as_ref())
            .map_or(&[], |a| a.inert.as_slice())
    }

    /// The value of the tool's primary argument in `input`: the first of its `primary` keys that
    /// holds a string (the command of a shell, the path of a read).
    pub fn primary_arg<'a>(&self, tool: &str, input: &'a Value) -> Option<&'a str> {
        self.primary_keys(tool)
            .iter()
            .find_map(|k| input.get(k.as_str()).and_then(Value::as_str))
    }

    /// The argument names of `tool`.
    pub fn args(&self, tool: &str) -> Option<&Args> {
        self.row(tool).and_then(|r| r.args.as_ref())
    }

    /// The input keys of an edit's file path, tried in order.
    pub fn path_keys(&self, tool: &str) -> &[String] {
        self.args(tool).map_or(&[], |a| a.paths.as_slice())
    }

    /// The input keys tried, in order, for the tool's one argument that says what it works on
    /// (its one-line label): the command of a shell, the path of a read.
    pub fn primary_keys(&self, tool: &str) -> &[String] {
        self.args(tool).map_or(&[], |a| a.primary.as_slice())
    }

    /// The argument names every launch tool shares (the first launch row's).
    pub fn launch_args(&self) -> Option<&Args> {
        self.args_of(Role::Launch)
    }

    /// The argument names every hand-back tool shares (the first hand-back row's): `report` is
    /// the input key of the report it delivers.
    pub fn handback_args(&self) -> Option<&Args> {
        self.args_of(Role::Handback)
    }

    /// The arguments of the first row with `role` (`parse` holds every row of a launch or
    /// hand-back role to the same keys).
    fn args_of(&self, role: Role) -> Option<&Args> {
        self.rows
            .iter()
            .find(|r| r.role == Some(role))
            .and_then(|r| r.args.as_ref())
    }

    /// The names of the tools with `role`, in table order.
    pub fn names_of(&self, role: Role) -> Vec<&str> {
        self.rows
            .iter()
            .filter(|r| r.role == Some(role))
            .map(|r| r.name.as_str())
            .collect()
    }

    /// The names of the tools of `kind`, in table order.
    pub fn names_of_kind(&self, kind: Kind) -> Vec<&str> {
        self.rows
            .iter()
            .filter(|r| r.kind == kind)
            .map(|r| r.name.as_str())
            .collect()
    }

    /// The first tool with `role` (the one a prompt names), `None` when the backend has none.
    pub fn name_of(&self, role: Role) -> Option<&str> {
        self.rows
            .iter()
            .find(|r| r.role == Some(role))
            .map(|r| r.name.as_str())
    }
}

/// Whether a command of Writer's MCP server only reads: the registry does not mark it as writing
/// AND its kind there (`CommandSpec::row`) is read or search. The one predicate of every rule that
/// lets Writer's tools run without a prompt (an agent's allows, Plan's), so none of them can
/// drift from the others.
pub fn is_writer_read_tool(tool: &crate::cli::mcp::ToolSpec) -> bool {
    !tool.writes && matches!(tool.kind, Kind::Read | Kind::Search)
}

/// Whether Plan mode allows a tool of Writer's server: a read ([`is_writer_read_tool`]) or a read
/// the app approves itself (`approves_in_app` and not a write: `run_python`, whose online calls are
/// the app's card in every mode, Plan included). Pass the registry's tools (`mcp::tools`), whose
/// `writes` is true for the app-approved writes (`skill_create`), never `app_approved_tools`.
pub fn is_plan_tool(tool: &crate::cli::mcp::ToolSpec) -> bool {
    is_writer_read_tool(tool) || (!tool.writes && tool.approves_in_app)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::backend;

    const MINI: &str = r#"{
        "tools":[{"name":"sh","kind":"execute","role":"shell"},
                 {"name":"ed","kind":"edit","role":"replace","args":{"primary":["path"],"old":"o"}}]}"#;

    /// A new file tool cannot be forgotten: the denies of a server's protected folders go by kind.
    #[test]
    fn a_tool_that_takes_a_path_must_be_of_a_file_kind() {
        for (args, kind, ok) in [
            (r#"{"primary":["file_path"]}"#, "other", false),
            (r#"{"primary":["path"]}"#, "execute", false),
            (r#"{"paths":["target"]}"#, "fetch", false),
            (r#"{"primary":["path"]}"#, "read", true),
            (r#"{"primary":["path"]}"#, "search", true),
            (r#"{"paths":["target"]}"#, "edit", true),
            (r#"{"primary":["query"]}"#, "other", true),
        ] {
            let json = format!(r#"{{"tools":[{{"name":"new","kind":"{kind}","args":{args}}}]}}"#);
            assert_eq!(ToolTable::parse(&json).is_ok(), ok, "{json}");
        }
    }

    #[test]
    fn the_primary_argument_is_the_first_primary_key_holding_a_string() {
        let t = ToolTable::parse(
            r#"{"tools":[{"name":"rd","kind":"read","args":{"primary":["file","path"]}},
                         {"name":"bare","kind":"read"}]}"#,
        )
        .unwrap();
        let input = serde_json::json!({"file": 3, "path": "a.md", "other": "x"});
        assert_eq!(t.primary_arg("rd", &input), Some("a.md"));
        assert_eq!(
            t.primary_arg("rd", &serde_json::json!({"file": "f.md", "path": "a.md"})),
            Some("f.md")
        );
        assert_eq!(t.primary_arg("rd", &serde_json::json!({})), None);
        assert_eq!(t.primary_arg("bare", &input), None);
        assert_eq!(t.primary_arg("unknown", &input), None);
    }

    #[test]
    fn the_server_prefix_template_has_one_slot_and_names_a_server() {
        let ok = r#"{"tools": [], "mcp": {"serverPrefix": "mcp__{server}__"}}"#;
        let t = ToolTable::parse(ok).unwrap();
        let m = t.mcp.unwrap();
        assert_eq!(m.prefix_for("my_srv"), "mcp__my_srv__");
        for bad in ["mcp__", "{server}{server}"] {
            let json = format!(r#"{{"tools": [], "mcp": {{"serverPrefix": "{bad}"}}}}"#);
            assert!(ToolTable::parse(&json).is_err(), "{bad}");
        }
    }

    #[test]
    fn roles_and_kinds_are_read_from_the_rows() {
        let t = ToolTable::parse(MINI).unwrap();
        assert!(t.is_shell("sh") && !t.is_shell("ed") && !t.is_shell("nope"));
        assert!(t.is_edit("ed") && !t.is_edit("sh"));
        assert_eq!(t.kind("nope"), Kind::Other);
        assert_eq!(t.primary_keys("ed"), ["path"]);
        assert!(t.primary_keys("sh").is_empty());
        assert_eq!(t.name_of(Role::Shell), Some("sh"));
        assert_eq!(t.name_of(Role::Launch), None);
        assert!(t.launch_args().is_none());
    }

    #[test]
    fn a_repeated_or_missing_name_is_refused() {
        let dup = r#"{"tools":[
            {"name":"a","kind":"read"},{"name":"a","kind":"read"}]}"#;
        assert!(ToolTable::parse(dup).is_err());
        let anon = r#"{"tools":[{"kind":"read"}]}"#;
        assert!(ToolTable::parse(anon).is_err());
    }

    #[test]
    fn launch_tools_must_name_their_arguments_alike() {
        let alike = r#"{"tools":[
            {"name":"a","kind":"agent","role":"launch","args":{"agentType":"t"}},
            {"name":"b","kind":"agent","role":"launch","args":{"agentType":"t"}}]}"#;
        assert!(ToolTable::parse(alike).is_ok());
        let apart = r#"{"tools":[
            {"name":"a","kind":"agent","role":"launch","args":{"agentType":"t"}},
            {"name":"b","kind":"agent","role":"launch","args":{"agentType":"u"}}]}"#;
        assert!(ToolTable::parse(apart).is_err());
        let handbacks = r#"{"tools":[
            {"name":"a","kind":"other","role":"handback","args":{"report":"m"}},
            {"name":"b","kind":"other","role":"handback","args":{"report":"r"}}]}"#;
        assert!(ToolTable::parse(handbacks).is_err());
    }

    /// Claude's table is the old hand-kept lists, in their order (they were `EDIT_TOOLS` and
    /// `SHELL_TOOL` of `changes.rs`, `LAUNCH_TOOLS`, `SUBAGENT_TYPE_KEY` of `subagents.rs`,
    /// `HANDBACK_TOOL` of `sub_tracker.rs`, the `Bash` of `bash_rules.rs`).
    #[test]
    fn claudes_table_reproduces_the_old_lists() {
        let t = backend::claude().tools();
        let edits: Vec<&str> = t
            .rows()
            .iter()
            .filter(|r| r.kind == Kind::Edit)
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(edits, ["Edit", "MultiEdit", "Write", "NotebookEdit"]);
        assert_eq!(t.names_of(Role::Read), ["Read"]);
        assert_eq!(t.names_of(Role::Replace), ["Edit"]);
        assert_eq!(t.names_of(Role::MultiReplace), ["MultiEdit"]);
        assert_eq!(t.names_of(Role::Create), ["Write"]);
        assert_eq!(
            t.mcp.as_ref().unwrap().prefix_for("writer"),
            "mcp__writer__"
        );
        assert_eq!(t.names_of(Role::Shell), ["Bash", "Monitor"]);
        assert!(t.is_shell("Monitor"));
        assert_eq!(
            t.primary_arg("Monitor", &serde_json::json!({"command": "ls"})),
            Some("ls")
        );
        assert_eq!(t.names_of(Role::Launch), ["Agent", "Task"]);
        assert_eq!(t.names_of(Role::Handback), ["SubagentHandback"]);
        assert_eq!(t.names_of(Role::Resume), ["SendMessage"]);
        assert!(t.is_resume("SendMessage") && !t.is_launch("SendMessage"));
        let launch = t.launch_args().unwrap();
        assert_eq!(launch.agent_type.as_deref(), Some("subagent_type"));
        assert_eq!(launch.background.as_deref(), Some("run_in_background"));
        assert_eq!(
            t.handback_args().and_then(|a| a.report.as_deref()),
            Some("message")
        );
        assert_eq!(t.primary_keys("Edit"), ["file_path", "path"]);
        assert_eq!(t.primary_keys("NotebookEdit"), ["notebook_path"]);
        // every edit tool captures the same keys (the old `PATH_KEYS` of `changes.rs`)
        for edit in edits {
            assert_eq!(
                t.path_keys(edit),
                ["file_path", "notebook_path", "path"],
                "{edit}"
            );
        }
        let edit = t.args("Edit").unwrap();
        assert_eq!(
            (
                edit.old.as_deref(),
                edit.new.as_deref(),
                edit.all.as_deref()
            ),
            (Some("old_string"), Some("new_string"), Some("replace_all"))
        );
        assert_eq!(t.args("MultiEdit").unwrap().edits.as_deref(), Some("edits"));
        assert_eq!(t.args("Write").unwrap().content.as_deref(), Some("content"));
    }

    /// The one list of neutral kinds, `shared/agent-tools/kinds.json` (the web's `ToolKind` is held
    /// to it by `agent-tool-table.test.ts`): each entry is a `Kind`, and each `Kind` is an entry.
    #[test]
    fn the_shared_kinds_list_is_the_kind_enum() {
        // exhaustive: a new variant fails to compile here until it is named (and added below)
        fn name(k: Kind) -> &'static str {
            match k {
                Kind::Execute => "execute",
                Kind::Edit => "edit",
                Kind::Read => "read",
                Kind::Search => "search",
                Kind::Fetch => "fetch",
                Kind::Agent => "agent",
                Kind::Advise => "advise",
                Kind::Other => "other",
            }
        }
        let all = [
            Kind::Execute,
            Kind::Edit,
            Kind::Read,
            Kind::Search,
            Kind::Fetch,
            Kind::Agent,
            Kind::Advise,
            Kind::Other,
        ];
        let list: Vec<String> =
            serde_json::from_str(include_str!("../../../shared/agent-tools/kinds.json")).unwrap();
        assert_eq!(list, all.map(name));
    }

    /// Every row of the shipped table, as the vectors the web side pins too
    /// (`features/agent/tests/agent-tool-table.test.ts` reads the same file).
    #[test]
    fn every_row_of_claudes_table_has_its_kind() {
        let json: serde_json::Value =
            serde_json::from_str(include_str!("../../../shared/agent-tools/claude.json")).unwrap();
        let t = backend::claude().tools();
        let rows = json["tools"].as_array().unwrap();
        assert_eq!(rows.len(), t.rows().len());
        for r in rows {
            let name = r["name"].as_str().unwrap();
            let kind = r["kind"].as_str().unwrap();
            let got = format!("{:?}", t.kind(name)).to_lowercase();
            assert_eq!(got, kind, "{name}");
        }
    }
}
