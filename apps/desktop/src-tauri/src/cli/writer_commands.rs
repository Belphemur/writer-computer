//! The table the agent pane reads to show a call of one of Writer's own commands as a readable row
//! (ADR 2026-12-16 "Show Writer's own tool calls as readable rows, described once in the command
//! registry"): `shared/agent-tools/writer-commands.json`, generated from the registry
//! ([`table_of`]) and checked in. `WRITER_UPDATE_TOOLS=1 cargo test writer_commands` rewrites it;
//! a test fails while it is stale. Tauri-free and pure.
//!
//! Every command is in it, a feature's too whatever its switch (a past call must still read), each
//! keyed by its name with its tool name when it is served as a tool (`mcp::tool_name`, the one
//! function that makes one), so the web never derives one from the other.

use super::mcp;
use super::registry::{CommandSpec, Kind, Show};
use serde_json::{json, Map, Value};

/// Where the generated table lives, from `src-tauri/`.
pub const PATH: &str = "../shared/agent-tools/writer-commands.json";

/// The note's tool-input budget: a call's input JSON longer than this is cut.
pub const TOOL_INPUT_CHARS: usize = 500;
/// The caps `capWriterArgs` tries in order on each text value of a Writer call's arguments.
pub const WRITER_FIELD_CAPS: [usize; 3] = [200, 60, 20];
/// The show kinds a Writer row turns into a link: a cut value would link to another file. Shared
/// with the Rust fold and the web note writer through the generated table (`linkShows`).
pub const LINK_SHOWS: [&str; 2] = ["path", "note"];

/// The accepted prefixes of Writer's MCP server across the backend tables: each table's
/// `mcp.serverPrefix` with `{server}` replaced by Writer's server name, sorted.
fn mcp_prefixes() -> Vec<String> {
    let tables = [
        include_str!("../../../shared/agent-tools/claude.json"),
        include_str!("../../../features/opencode/tools.json"),
    ];
    let mut out: Vec<String> = Vec::new();
    for raw in tables {
        let v: Value = serde_json::from_str(raw).expect("a backend tool table is valid JSON");
        if let Some(tpl) = v["mcp"]["serverPrefix"].as_str() {
            out.push(tpl.replace("{server}", mcp::SERVER_NAME));
        }
    }
    out.sort();
    out.dedup();
    out
}

/// The keys the generic permission card takes a Writer tool's argument from, by its card kind
/// ([`super::registry::RowFacts::card`]); a kind not listed uses the backend table's fallback keys.
pub const CARD_ARGS: &[(Kind, &[&str])] = &[
    (
        Kind::Search,
        &["query", "file", "path", "name", "tag", "format"],
    ),
    (Kind::Read, &["file", "path"]),
    (Kind::Execute, &["files", "dependencies"]),
];

/// The table of `commands`, as the web reads it.
pub fn table_of<'a>(commands: impl Iterator<Item = &'a CommandSpec>) -> Value {
    let mut out = Map::new();
    for c in commands {
        out.insert(c.name.to_string(), entry(c));
    }
    json!({
        "$comment": "Generated from the command registry (src-tauri/src/cli/registry.rs, CommandSpec::row and ParamSpec::show) by src-tauri/src/cli/writer_commands.rs: do not edit. WRITER_UPDATE_TOOLS=1 cargo test writer_commands rewrites it; a test fails while it is stale. Read by features/agent/web/lib/tool-kinds.ts: how a call of each Writer command reads in the agent pane, on every backend and route.",
        "server": mcp::SERVER_NAME,
        "toolInputChars": TOOL_INPUT_CHARS,
        "writerFieldCaps": WRITER_FIELD_CAPS,
        "linkShows": LINK_SHOWS,
        "mcpPrefixes": mcp_prefixes(),
        "cardArgs": card_args(),
        "commands": out,
    })
}

/// [`CARD_ARGS`] keyed by each kind's word, as the table spells a kind.
fn card_args() -> Map<String, Value> {
    CARD_ARGS
        .iter()
        .map(|(kind, keys)| {
            let word = json!(kind).as_str().expect("a kind is a word").to_string();
            (word, json!(keys))
        })
        .collect()
}

fn entry(c: &CommandSpec) -> Value {
    let row = c.row();
    let mut e = Map::new();
    if mcp::is_tool(c) {
        e.insert("tool".into(), json!(mcp::tool_name(c)));
    }
    e.insert("kind".into(), json!(row.kind));
    e.insert("past".into(), json!(row.past));
    e.insert("present".into(), json!(row.present));
    e.insert("noun".into(), json!([row.noun.0, row.noun.1]));
    e.insert("title".into(), json!(row.title));
    e.insert("card".into(), json!(row.card));
    if let Some(p) = row.preview {
        e.insert(
            "preview".into(),
            json!({ "flag": p.flag, "past": p.past, "present": p.present }),
        );
    }
    if row.report {
        e.insert("report".into(), json!(true));
    }
    if row.reads_file {
        e.insert("readsFile".into(), json!(true));
    }
    let params: Vec<Value> = c
        .params
        .iter()
        .map(|p| {
            let show = p.show();
            let mut v = Map::new();
            v.insert("name".into(), json!(p.name));
            v.insert("show".into(), json!(show.word()));
            if let Show::Code(Some(ext)) = show {
                v.insert("extension".into(), json!(ext));
            }
            if p.hidden {
                v.insert("hidden".into(), json!(true));
            }
            if !p.suffixes.is_empty() {
                v.insert("suffixes".into(), json!(p.suffixes));
            }
            Value::Object(v)
        })
        .collect();
    e.insert("params".into(), Value::Array(params));
    let flags: Vec<&str> = c.flags.iter().map(|(n, _)| *n).collect();
    e.insert("flags".into(), json!(flags));
    Value::Object(e)
}

/// The text of the file: pretty JSON with a final newline (the formatter leaves it alone,
/// `vite.config.ts`).
pub fn render(table: &Value) -> String {
    let mut s = serde_json::to_string_pretty(table).expect("the table is JSON");
    s.push('\n');
    s
}

#[cfg(test)]
mod tests {
    use super::super::registry::{self, cmd, p, req, row, NO_FLAGS, NO_FORMATS};
    use super::*;
    use crate::cli::{args::Args, CliError, Ctx};

    fn file_path() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(PATH)
    }

    /// The checked-in table is the registry's: `WRITER_UPDATE_TOOLS=1` rewrites it.
    #[test]
    fn writer_commands_file_is_current() {
        let want = render(&table_of(registry::commands()));
        let path = file_path();
        if std::env::var_os("WRITER_UPDATE_TOOLS").is_some() {
            std::fs::write(&path, &want).expect("write the table");
            return;
        }
        let have = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            have == want,
            "shared/agent-tools/writer-commands.json is stale: run WRITER_UPDATE_TOOLS=1 cargo test writer_commands"
        );
    }

    /// Every command reads: a kind, its words, a noun, and title parameters it declares (none of
    /// them hidden).
    #[test]
    fn writer_commands_every_command_has_a_kind_words_and_a_title() {
        for c in registry::commands() {
            let r = c.row();
            assert!(!r.past.is_empty() && !r.present.is_empty(), "{}", c.name);
            assert!(!r.noun.0.is_empty() && !r.noun.1.is_empty(), "{}", c.name);
            for name in &r.title {
                let p = c.params.iter().find(|p| p.name == *name);
                assert!(
                    p.is_some_and(|p| !p.hidden),
                    "{}: title names {name}, not a shown parameter",
                    c.name
                );
            }
        }
    }

    /// A preview's flag is one the command takes (a typo would leave the done words on a call that
    /// wrote nothing), and the commands that only preview with a flag say so.
    #[test]
    fn writer_commands_a_preview_names_a_flag_of_its_command() {
        let mut previews: Vec<(&str, &str)> = Vec::new();
        for c in registry::commands() {
            if let Some(p) = c.row().preview {
                assert!(
                    c.flags.iter().any(|(f, _)| *f == p.flag),
                    "{}: {}",
                    c.name,
                    p.flag
                );
                previews.push((c.name, p.flag));
            }
        }
        previews.sort_unstable();
        assert_eq!(
            previews,
            [
                ("chart:create", "check"),
                ("chart:update", "check"),
                ("excalidraw:add", "check"),
                ("excalidraw:create", "check"),
                ("excalidraw:update", "check"),
                ("move", "dry-run"),
            ]
        );
    }

    /// The file a suffixed parameter names is the one the command opens: the one rule
    /// (`registry::with_suffix`) for `create`'s path and a base's `file=`.
    #[test]
    fn writer_commands_a_suffixed_value_names_the_file_the_command_opens() {
        use registry::{with_suffix, NOTE_SUFFIXES};
        assert_eq!(with_suffix("New", NOTE_SUFFIXES), "New.md");
        assert_eq!(with_suffix("New.md", NOTE_SUFFIXES), "New.md");
        assert_eq!(with_suffix("New.MARKDOWN", NOTE_SUFFIXES), "New.MARKDOWN");
        let suffixes = |cmd: &str, param: &str| {
            let c = registry::find(cmd).unwrap();
            c.params.iter().find(|p| p.name == param).unwrap().suffixes
        };
        assert_eq!(suffixes("create", "path"), NOTE_SUFFIXES);
        for c in ["base:views", "base:create", "base:query"] {
            assert_eq!(
                suffixes(c, "file"),
                crate::cli::cmd_bases::BASE_SUFFIXES,
                "{c}"
            );
        }
    }

    /// Words true for every outcome of the call: `git:sync` without a remote only saves a version,
    /// so its row never says it synced.
    #[test]
    fn writer_commands_a_sync_without_a_remote_never_reads_as_synced() {
        let r = registry::find("git:sync").unwrap().row();
        assert!(!r.past.starts_with("Synced"), "{}", r.past);
        assert_eq!(r.past, "Ran version history sync");
    }

    /// The commands whose words come by rule ("Ran <command>"): plumbing a person never sees run
    /// (the meta commands; the shell's own `writer help`). Any other command gives its words in its
    /// `CommandSpec::row` (`row`, or `words` for the words alone), so a new one cannot slip in here
    /// unseen.
    #[test]
    fn writer_commands_the_commands_that_rely_on_the_rule() {
        let mut rule: Vec<&str> = registry::commands()
            .filter(|c| c.row.past.is_none())
            .map(|c| c.name)
            .collect();
        rule.sort_unstable();
        assert_eq!(
            rule,
            [
                "codemode_gate",
                "help",
                "mcp",
                "shell_gate",
                "skills:bundle",
                "skills:sync",
                "tool",
                "version",
            ]
        );
    }

    /// The tools that run without a prompt (`is_writer_read_tool`) are the ones the hand-written
    /// classes of `writer-mcp.json` named before the registry said it (ADR 2026-12-16): moving the
    /// kind to the registry changed no permission. A change here is a permission change: decide it.
    #[test]
    fn writer_commands_the_read_tools_are_the_ones_they_were() {
        let mut reads: Vec<String> = mcp::tools()
            .into_iter()
            .filter(crate::agent::tool_table::is_writer_read_tool)
            .map(|t| t.name)
            .collect();
        reads.sort_unstable();
        assert_eq!(
            reads,
            [
                "active",
                "base_query",
                "base_views",
                "bases",
                "dql",
                "file",
                "files",
                "folder",
                "folders",
                "functions",
                "graph_backlinks",
                "graph_components",
                "graph_deadends",
                "graph_hubs",
                "graph_neighbors",
                "graph_orphans",
                "graph_path",
                "graph_related",
                "graph_relationships",
                "graph_unresolved",
                "outline",
                "properties",
                "property_read",
                "read",
                "search",
                "search_context",
                "status",
                "tag",
                "tags",
                "tasks",
                "temp_list",
                "temp_read",
                "vault",
                "vaults",
                "wordcount",
            ]
        );
    }

    fn noop(_: &Ctx, _: &Args, _: &CommandSpec) -> Result<String, CliError> {
        Ok(String::new())
    }

    static FIXTURE: &[CommandSpec] = &[
        CommandSpec {
            feature: Some("fixture"),
            row: row(Kind::Search, "Looked for", "Looking for").titled(&["thing"]),
            ..cmd!(
                "fixture:find",
                "Fixture",
                "Find a thing",
                &[
                    req("thing", "what to find"),
                    registry::hidden(p("session", "plumbing"))
                ],
                &[("all", "every match")],
                NO_FORMATS,
                None,
                reads,
                noop
            )
        },
        // no words: the rule reads it
        cmd!(
            "fixture:poke",
            "Fixture",
            "Poke a thing",
            &[req("thing", "what to poke")],
            NO_FLAGS,
            NO_FORMATS,
            None,
            writes,
            noop
        ),
    ];

    /// A command added to the registry (a feature's, here the fixture's) is in the table with a
    /// title and its parameters, without touching the web.
    #[test]
    fn writer_commands_a_new_command_appears_with_its_title() {
        let t = table_of(FIXTURE.iter());
        let find = &t["commands"]["fixture:find"];
        assert_eq!(find["tool"], "fixture_find");
        assert_eq!(find["kind"], "search");
        assert_eq!(find["past"], "Looked for");
        assert_eq!(find["title"], json!(["thing"]));
        assert_eq!(find["readsFile"], Value::Null);
        assert_eq!(
            find["params"],
            json!([{"name": "thing", "show": "text"}, {"name": "session", "show": "text", "hidden": true}])
        );
        assert_eq!(find["flags"], json!(["all"]));
        let poke = &t["commands"]["fixture:poke"];
        assert_eq!(poke["kind"], "edit");
        assert_eq!(poke["past"], "Ran fixture:poke");
        assert_eq!(poke["noun"], json!(["command", "commands"]));
        assert_eq!(poke["title"], json!(["thing"]));
        assert_eq!(t["server"], mcp::SERVER_NAME);
    }

    /// A command that is not a tool (`mcp`, `help`) is described with no tool name.
    #[test]
    fn writer_commands_a_command_that_is_no_tool_has_no_tool_name() {
        let t = table_of(registry::commands());
        assert_eq!(t["commands"]["help"].get("tool"), None);
        assert_eq!(t["commands"]["property:set"]["tool"], "property_set");
    }
}
