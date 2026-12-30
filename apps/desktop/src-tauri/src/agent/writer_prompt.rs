//! The "Writer system block" (spec `SPECs/native-agent-spec.md`, "Writer system block"): the
//! short, fixed guidance on how to work in a Writer vault that opens the text of
//! `--append-system-prompt` for EVERY chat, plain or project. Tauri-free, one function.
//!
//! It states only what nothing else sent says: the references footer (`context-text.ts`), the
//! project manifest and the shadowed-instructions audit (`project_context.rs`) keep their own
//! text. Lines naming the `writer` command are included only when the managed skills are
//! installed for the spawned CLI ([`crate::managed_skills::claude_skills_installed`]), so the
//! prompt never names a tool that is not there.

use super::mcp_wiring::ToolsAdapter;
use super::memory;
use super::roles::Rendered;
use super::tool_route::{self, Route};
use super::tool_table::{Role, ToolTable};
use crate::cli::mcp;

/// The block's size budget in characters (about 875 tokens at 4 characters per token; it was 2000
/// before the soul and the context line, which add about 900 and make the worst case 3026, and 3100
/// before the [`GUIDANCE_MAX_CHARS`] reserve of the features' guidance; the reserve went from 400 to
/// 250 (python's worst case is about 190) to make room for the one `writer` shell-fallback line,
/// then to 960 and the block to 4200 when the skills feature's paragraph (about 700 characters,
/// the longest, Python's about 250 beside it) was counted: the worst case rendered without
/// guidance is 3217. It went to 4400 when the memory line gained the index layout and the save
/// loop: OpenCode has no memory engine of its own to know them, and the worst case with a
/// 200-character memory path is 4355. It went to 4500 for the one sentence that says the two timestamp keys are Writer's (said only
/// in a vault that keeps them). A test fails above it: grow the block only by replacing text.
pub const MAX_CHARS_MCP: usize = 4500;

/// The shell route's budget: its note stands where the one "if a tool is missing" line stood and
/// names every command of the registry in the first message, and the features say their sentences
/// as `writer <tool>` (a little longer). A test pins each route's worst case.
pub const MAX_CHARS_SHELL: usize = 5300;

/// The budget where Writer's tools are called from a script (`ToolsAdapter::script_tool`): the search
/// line also says how a call is written and which tool is for which need. That backend's own test pins
/// its worst case.
pub const MAX_CHARS_SCRIPT: usize = 4900;

/// The block's budget for a route.
pub fn max_chars(route: Route) -> usize {
    if route.is_shell() {
        MAX_CHARS_SHELL
    } else {
        MAX_CHARS_MCP
    }
}

/// The share of the route note the features' late-route sentences (`Guidance::shell_route_text`,
/// said when a chat learns at `init` that the tools are commands) may take, and each feature's own
/// share of it; each feature's test holds its text to its share, and the shares add up to at most
/// the whole (a const assertion; a new feature adds its share).
pub const SHELL_HINT_MAX_CHARS: usize = 400;
pub const PYTHON_SHELL_HINT_CHARS: usize = 150;
pub const SKILLS_SHELL_HINT_CHARS: usize = 150;
const _: () = assert!(PYTHON_SHELL_HINT_CHARS + SKILLS_SHELL_HINT_CHARS <= SHELL_HINT_MAX_CHARS);

/// The share of the budget the features' joined guidance may take (`PromptInput::guidance`,
/// about 100 tokens); the budget tests render the worst case with a text of this length, and each
/// feature that contributes one holds its own text to it.
pub const GUIDANCE_MAX_CHARS: usize = 960;

/// Each contributing feature's share of the reserve; its own test holds its text to it, and the
/// shares add up to at most [`GUIDANCE_MAX_CHARS`] (a test says so; a new feature adds its share).
pub const PYTHON_GUIDANCE_CHARS: usize = 250;
pub const SKILLS_GUIDANCE_CHARS: usize = 710;

/// The same shares for the sentences as the shell route says them (`writer <tool>` where the tool
/// was named: a little longer), and the reserve they add up to: the shell worst case renders with
/// it. The budgets are separate (`max_chars`).
pub const SKILLS_SHELL_GUIDANCE_CHARS: usize = 760;
pub const GUIDANCE_SHELL_MAX_CHARS: usize = 1010;
const _: () =
    assert!(PYTHON_GUIDANCE_CHARS + SKILLS_SHELL_GUIDANCE_CHARS <= GUIDANCE_SHELL_MAX_CHARS);

const HEADER: &str = "## Writer environment";

/// The in-app agent's soul (reviewable prose in `soul.md`): who it is, how it treats notes, how it
/// grounds answers in the vault. Backend-neutral (a test greps for vendor and tool names).
const SOUL: &str = include_str!("soul.md");

/// Most characters of a vault or project name the context line carries (names are user data).
const NAME_MAX: usize = 60;

/// Lines that hold with or without the `writer` CLI.
const INTRO: &str = "The working directory is the vault (it may hold code and skill files too). The user reviews your edits as a changes card; do not paste diffs.";
const READ_EDIT: &str = "Read notes before editing. Make minimal, targeted {edit} changes; {write} only to create files.";
const FRONTMATTER: &str = "Preserve YAML frontmatter: keys, order, quoting, comments.";
/// Said after [`FRONTMATTER`] only in a vault that keeps the two keys (`PromptInput::stamps`).
const STAMPS: &str = "`created_at` and `updated_at` are Writer's: never set them.";
const LINKS: &str = "Wikilinks resolve by file name, not title. Attached `@` references are authoritative paths; read them first.";
const FORBIDDEN: &str = "Never touch .obsidian/, .git/, other .writer/ files or secrets. If a path is outside the vault, say so, never work around it.";

/// Without the CLI the generic rule stands alone.
const BASH_PLAIN: &str = "Use {shell} only when no dedicated tool fits.";
const MOVE_PLAIN: &str = "Never mv or rename notes via {shell} (links would break); ask the user to rename them in Writer.";

/// With the CLI.
/// Written once for every `writer` tool: when the backend or a managed policy withholds Writer's
/// server (Claude: "MCP server blocked by enterprise policy"), the same command works in the
/// shell. The prompt is fixed at spawn, before any such warning, so the line is always true
/// while the server is wired (ADR 2026-12-01 addendum "blocked MCP server").
const CLI_FALLBACK: &str = "If a `writer` tool is missing, run the same command in the shell: `writer <command> key=value`; pass a script on stdin with `code=-` (a heredoc).";
const BASH_CLI: &str = "Use {shell} only when no dedicated tool or `writer` command fits.";
const MOVE_CLI: &str =
    "Rename or move notes only with `writer move` (it rewrites links); never mv.";
const PROPERTIES_CLI: &str = "Change properties with `writer property:set`, not by editing YAML.";
/// The commands the search line names as `writer` MCP tools (`cli::mcp`), each with the need it is
/// for: each is in the command registry, is served as a tool and is documented by a managed skill (a
/// test says so). Names that survive the CLI's pruning; the line is built from them, so it cannot name
/// a tool by hand.
const SEARCH_COMMANDS: [(&str, &str); 7] = [
    ("text", "search"),
    ("file names", "files"),
    ("links to a note", "graph:backlinks"),
    ("links around it", "graph:neighbors"),
    ("tasks", "tasks"),
    ("properties and tables", "base:query"),
    ("Dataview queries", "dql"),
];
/// What a script's line names besides: changes that have a tool of their own.
const CHANGE_COMMANDS: [(&str, &str); 2] = [
    ("set a property", "property:set"),
    ("rename or move", "move"),
];
/// Read a note's structure without reading its text.
const OUTLINE_COMMAND: &str = "outline";

/// The names a backend gives the tools the rules speak of (`{shell}`, `{edit}`, `{write}` in the
/// lines above), from its tool table: the prompt names no tool of its own.
struct Names<'a> {
    shell: &'a str,
    edit: &'a str,
    write: &'a str,
}

impl<'a> Names<'a> {
    fn of(tools: &'a ToolTable) -> Self {
        Self {
            shell: tools.name_of(Role::Shell).unwrap_or("the shell"),
            edit: tools.name_of(Role::Replace).unwrap_or("edit"),
            write: tools.name_of(Role::Create).unwrap_or("write"),
        }
    }

    fn fill(&self, line: &str) -> String {
        line.replace("{shell}", self.shell)
            .replace("{edit}", self.edit)
            .replace("{write}", self.write)
    }
}

/// What Writer's tools stand in for: the backend's own search tools and the shell's.
fn instead_of(tools: &dyn ToolsAdapter) -> String {
    let own: String = tools
        .own_search()
        .iter()
        .map(|t| format!("`{t}`, "))
        .collect();
    let shell = Names::of(tools.tool_table()).shell;
    format!("{own}{shell} grep or find")
}

/// The search line of a main agent that calls Writer's tools from `script` (`tools.<server>.<tool>`,
/// the shape of a codemode script): how a call is written, and which tool is for which need.
fn script_line(tools: &dyn ToolsAdapter, script: &str) -> String {
    let server = mcp::SERVER_NAME;
    let needs: Vec<String> = SEARCH_COMMANDS
        .iter()
        .chain([&("headings", OUTLINE_COMMAND)])
        .chain(&CHANGE_COMMANDS)
        .map(|(need, c)| format!("{need} `{}`", mcp::tool_name_of(c)))
        .collect();
    format!(
        "Work in the vault with the `{server}` tools, not {}: they know links, properties, tags and headings. Call them in {script} scripts, never directly: `return await tools.{server}.{}({{ query: \"...\" }})`; put several calls in one script, and `search({{ namespace: \"{server}\" }})` lists their arguments. Which one: {}.",
        instead_of(tools),
        mcp::tool_name_of(SEARCH_COMMANDS[0].1),
        needs.join(", "),
    )
}

/// The one line that tells an agent how to search the vault with the `writer` tools, named the
/// way `tools`' backend names them. The main block adds [`BASH_AFTER_SEARCH`]; the read-only
/// sub-agents (`roles::role_prompt`, which have no Bash) take it as it is.
pub fn search_line(tools: &dyn ToolsAdapter, route: Route) -> String {
    let not = instead_of(tools);
    let [first, rest @ ..] = SEARCH_COMMANDS.map(|(_, command)| command);
    if route.is_shell() {
        // the shell route: the same commands as the registry names them, no tool named at all
        let rest: Vec<String> = rest
            .iter()
            .map(|c| format!("`{}`", tool_route::command_name(c)))
            .collect();
        return format!(
            "Search the vault with the `writer` command, not {not}: `{}` first, also {}, and `{}` for a note's headings.",
            tool_route::command_form(first),
            rest.join(", "),
            tool_route::command_name(OUTLINE_COMMAND),
        );
    }
    let name = |c: &str| tools.tool_name(&mcp::tool_of(c));
    let rest: Vec<String> = rest
        .iter()
        .map(|c| format!("`{}`", mcp::tool_name_of(c)))
        .collect();
    format!(
        "Search the vault with the `writer` tools, not {not}: `{}` first, also {}, and `{}` for a note's headings.",
        name(first),
        rest.join(", "),
        mcp::tool_name_of(OUTLINE_COMMAND),
    )
}

/// Follows [`search_line`] in the main block.
const BASH_AFTER_SEARCH: &str = "{shell} only for what the index does not hold.";

/// Orchestration (setting `agent.orchestrate`): the line is rendered from the roles the backend
/// adapter actually produced for the session (`roles.rs`, `subagents.rs`). The fixed sentences are
/// backend-neutral (no vendor or tool name); the backend supplies how it says "launch a sub-agent"
/// ([`Rendered::launch`]) and each role its own delegation sentence.
const ORCHESTRATE_OPEN: &str = "Orchestrate by default: split the work into independent parts, run sub-agents in parallel (several {launch} in one message).";
const ORCHESTRATE_CLOSE: &str = "Do it yourself only when very simple and fast: a single read, a one-line edit, a direct answer.";

/// Memory (setting `agent.memory` = `vault`, `memory.rs`): one neutral line naming the folder,
/// how its index works and the save loop, no vendor or tool name. It states the layout because
/// not every backend has a memory engine that knows it (`SPECs/opencode-backend-spec.md` U3: an
/// OpenCode chat only has this line and its own file tools). Only sent in `vault` mode, so
/// `default` and `off` chats never hear of a folder.
const MEMORY_SAVE: &str = "Save only stable facts or preferences the user asks you to remember or corrects, one short note per fact {where}, linked from the index and updating an existing note rather than duplicating it; never note contents or secrets.";

/// The save loop with the scope's folder named, so the layout is told once.
fn save_tail(place: &str) -> String {
    MEMORY_SAVE.replace("{where}", place)
}

/// Where this chat's memory is, for the block's memory line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryNote<'a> {
    /// A vault chat: the working directory is the vault root, so the folder is named relative to
    /// it ([`crate::agent::memory::VAULT_MEMORY_REL`]).
    Vault,
    /// A project chat: new facts go to the project's memory (the backend is pointed at it);
    /// `vault_index` is the vault memory's `MEMORY.md` as named from the chat's working directory
    /// ([`crate::agent::memory::vault_index_from`]: relative, so its length is bounded by the
    /// project's depth, not by where the vault lives), which the agent also reads.
    Project { vault_index: &'a str },
}

fn memory_line(note: MemoryNote<'_>) -> String {
    match note {
        MemoryNote::Vault => format!(
            "Memory: `{}/{}` is this vault's index (one line per fact, linking its note); read it at chat start. {}",
            memory::VAULT_MEMORY_REL,
            memory::INDEX_FILE,
            save_tail("in that folder"),
        ),
        MemoryNote::Project { vault_index } => format!(
            "Memory: `{}/{}` is this project's index (one line per fact, linking its note); read it at chat start, and the vault's index `{vault_index}`. {}",
            memory::PROJECT_MEMORY_DIR,
            memory::INDEX_FILE,
            save_tail("in `.memory/`"),
        ),
    }
}

/// The orchestration line for the roles an adapter produced; `None` when it produced none.
fn orchestration_line(rendered: &Rendered) -> Option<String> {
    if rendered.roles.is_empty() {
        return None;
    }
    let mut parts = vec![ORCHESTRATE_OPEN.replace("{launch}", rendered.launch)];
    parts.extend(rendered.roles.iter().map(|r| r.delegation.clone()));
    parts.push(ORCHESTRATE_CLOSE.to_string());
    Some(parts.join(" "))
}

/// Where the chat works, from data the runner already has: names and vault-relative paths only,
/// never the absolute path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place<'a> {
    /// The vault folder's name.
    pub vault: &'a str,
    /// `(name, vault-relative folder)` of the project; `None` for a plain chat at the vault root.
    pub project: Option<(&'a str, &'a str)>,
}

/// A user-chosen name on one line, clipped to [`NAME_MAX`] characters.
fn clean(name: &str) -> String {
    let one: String = name
        .chars()
        .map(|c| if c.is_control() || c == '`' { ' ' } else { c })
        .collect();
    one.trim().chars().take(NAME_MAX).collect()
}

fn place_line(place: Place<'_>) -> String {
    let vault = clean(place.vault);
    let vault = if vault.is_empty() {
        "vault".into()
    } else {
        vault
    };
    match place.project {
        Some((name, path)) => format!(
            "Vault: {vault}. Working in project {} (`{path}`).",
            clean(name)
        ),
        None => format!("Vault: {vault}. Working at the vault root."),
    }
}

/// Everything the block is rendered from.
#[derive(Debug, Clone, Copy)]
pub struct PromptInput<'a> {
    /// The managed `writer` skills are installed for the spawned CLI.
    pub writer_cli: bool,
    /// The roles the adapter produced (`None`: orchestration off).
    pub orchestration: Option<&'a Rendered>,
    /// Where the chat's memory is (`None`: no memory line).
    pub memory: Option<MemoryNote<'a>>,
    pub place: Place<'a>,
    /// The chat's backend: how it names Writer's tools in the search line.
    pub tools: &'a dyn ToolsAdapter,
    /// The route this block is rendered for. On the shell route no text names an MCP tool.
    pub route: Route,
    /// On the shell route, the route note (`tool_route::note`): it takes the place of the
    /// "if a tool is missing" line, so the first message already knows the tools are commands.
    pub route_note: Option<&'a str>,
    /// What the features on tell every agent about their tools, joined
    /// (`features::guidance::Guidance::text`): one line, last of the rules. `None`: no line.
    pub guidance: Option<&'a str>,
    /// The vault keeps `created_at` and `updated_at` (`note_stamp::keeps`): the frontmatter rule
    /// says they are Writer's. Said only then: where nothing keeps them the vault's own rules
    /// (an `AGENTS.md` that asks the agent to set `updated_at`) stand.
    pub stamps: bool,
}

/// The block: the soul, where the chat works, then the rules (the `writer` lines when
/// `writer_cli`, the orchestration line when the adapter produced roles, the memory line when
/// `memory` says where the memory is).
pub fn render(input: &PromptInput<'_>) -> String {
    let PromptInput {
        writer_cli,
        orchestration,
        memory,
        place,
        tools,
        route,
        route_note,
        guidance,
        stamps,
    } = *input;
    let names = Names::of(tools.tool_table());
    let mut lines: Vec<String> = [INTRO, READ_EDIT, FRONTMATTER]
        .iter()
        .map(|l| names.fill(l))
        .collect();
    if stamps {
        // one sentence on the frontmatter line, not a line of its own
        let line = lines.last_mut().expect("the frontmatter rule");
        line.push(' ');
        line.push_str(STAMPS);
    }
    if writer_cli {
        lines.push(PROPERTIES_CLI.to_string());
    }
    lines.push(LINKS.to_string());
    lines.push(names.fill(if writer_cli { MOVE_CLI } else { MOVE_PLAIN }));
    lines.push(FORBIDDEN.to_string());
    if writer_cli {
        let search = match tools.script_tool() {
            Some(script) if !route.is_shell() => script_line(tools, script),
            _ => search_line(tools, route),
        };
        lines.push(format!("{search} {}", names.fill(BASH_AFTER_SEARCH)));
        lines.push(match (route, route_note) {
            (Route::Shell(_), Some(note)) => note.to_string(),
            _ => CLI_FALLBACK.to_string(),
        });
    }
    lines.push(names.fill(if writer_cli { BASH_CLI } else { BASH_PLAIN }));
    lines.extend(guidance.map(str::to_string));
    lines.extend(orchestration.and_then(orchestration_line));
    lines.extend(memory.map(memory_line));
    let mut out = String::from(HEADER);
    out.push('\n');
    out.push_str(SOUL.trim());
    out.push('\n');
    out.push_str(&place_line(place));
    out.push('\n');
    for l in &lines {
        out.push_str("- ");
        out.push_str(l);
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::claude_adapter::ClaudeAdapter;
    use crate::agent::mcp_wiring::FakeAdapter;
    use crate::agent::roles::{Flags, RenderInput, RoleAdapter};
    use crate::cli::registry;
    use crate::managed_skills::all_skills;

    /// What the Claude adapter puts in front of a tool name.
    const PREFIX: &str = "mcp__writer__";

    const PLACE: Place<'static> = Place {
        vault: "Notes",
        project: None,
    };

    fn render_at(
        place: Place<'_>,
        writer_cli: bool,
        orchestration: Option<&Rendered>,
        memory: Option<MemoryNote<'_>>,
    ) -> String {
        render(&PromptInput {
            writer_cli,
            orchestration,
            memory,
            place,
            tools: &ClaudeAdapter,
            guidance: None,
            route: Route::Mcp,
            route_note: None,
            stamps: false,
        })
    }

    /// The block for a plain chat in the vault `Notes`.
    fn r(
        writer_cli: bool,
        orchestration: Option<&Rendered>,
        memory: Option<MemoryNote<'_>>,
    ) -> String {
        render_at(PLACE, writer_cli, orchestration, memory)
    }

    /// What the Claude adapter produces for a session; `worker` too when its requirement is met.
    fn roles(writer_cli: bool, worker: bool) -> Rendered {
        ClaudeAdapter.render(&RenderInput {
            writer_cli,
            tier_models: &Default::default(),
            flags: &Flags::current().with("changes-coverage", worker),
        })
    }

    /// The pinned text of both variants (spec "Writer system block"): change it here and in the
    /// spec together.
    const GOLDEN_PLAIN: &str = concat!(
        "## Writer environment\n",
        include_str!("soul.md"),
        "\
Vault: Notes. Working at the vault root.
- The working directory is the vault (it may hold code and skill files too). The user reviews your edits as a changes card; do not paste diffs.
- Read notes before editing. Make minimal, targeted Edit changes; Write only to create files.
- Preserve YAML frontmatter: keys, order, quoting, comments.
- Wikilinks resolve by file name, not title. Attached `@` references are authoritative paths; read them first.
- Never mv or rename notes via Bash (links would break); ask the user to rename them in Writer.
- Never touch .obsidian/, .git/, other .writer/ files or secrets. If a path is outside the vault, say so, never work around it.
- Use Bash only when no dedicated tool fits.
"
    );

    const GOLDEN_CLI: &str = concat!(
        "## Writer environment\n",
        include_str!("soul.md"),
        "\
Vault: Notes. Working at the vault root.
- The working directory is the vault (it may hold code and skill files too). The user reviews your edits as a changes card; do not paste diffs.
- Read notes before editing. Make minimal, targeted Edit changes; Write only to create files.
- Preserve YAML frontmatter: keys, order, quoting, comments.
- Change properties with `writer property:set`, not by editing YAML.
- Wikilinks resolve by file name, not title. Attached `@` references are authoritative paths; read them first.
- Rename or move notes only with `writer move` (it rewrites links); never mv.
- Never touch .obsidian/, .git/, other .writer/ files or secrets. If a path is outside the vault, say so, never work around it.
- Search the vault with the `writer` tools, not Bash grep or find: `mcp__writer__search` first, also `files`, `graph_backlinks`, `graph_neighbors`, `tasks`, `base_query`, `dql`, and `outline` for a note's headings. Bash only for what the index does not hold.
- If a `writer` tool is missing, run the same command in the shell: `writer <command> key=value`; pass a script on stdin with `code=-` (a heredoc).
- Use Bash only when no dedicated tool or `writer` command fits.
"
    );

    const ORCHESTRATE_PLAIN: &str = "- Orchestrate by default: split the work into independent parts, run sub-agents in parallel (several Agent/Task calls in one message). Delegate mechanical work (exploring and searching the vault, reading many notes, summarising) to `writer-explorer`, a cheap read-only sub-agent that returns paths and short findings. Do it yourself only when very simple and fast: a single read, a one-line edit, a direct answer.\n";
    const ORCHESTRATE_CLI: &str = "- Orchestrate by default: split the work into independent parts, run sub-agents in parallel (several Agent/Task calls in one message). Delegate mechanical work (exploring and searching the vault, reading many notes, `writer` queries, summarising) to `writer-explorer`, a cheap read-only sub-agent that returns paths and short findings. Do it yourself only when very simple and fast: a single read, a one-line edit, a direct answer.\n";

    #[test]
    fn the_timestamp_sentence_is_said_only_in_a_vault_that_keeps_the_keys() {
        let with = |stamps| {
            render(&PromptInput {
                writer_cli: true,
                orchestration: None,
                memory: None,
                place: PLACE,
                tools: &ClaudeAdapter,
                guidance: None,
                route: Route::Mcp,
                route_note: None,
                stamps,
            })
        };
        // off: the block is byte for byte what it was, so a vault's own `AGENTS.md` rule stands
        assert_eq!(with(false), GOLDEN_CLI);
        let on = with(true);
        assert!(on.contains(&format!("{FRONTMATTER} {STAMPS}\n")), "{on}");
        assert_eq!(
            on.matches("created_at").count(),
            1,
            "one sentence, on the frontmatter line"
        );
    }

    #[test]
    fn golden_text_of_both_variants() {
        assert_eq!(r(false, None, None), GOLDEN_PLAIN);
        assert_eq!(r(true, None, None), GOLDEN_CLI);
        // the explorer-only rendering reproduces the line as it was before the roles registry
        assert_eq!(
            r(false, Some(&roles(false, false)), None),
            format!("{GOLDEN_PLAIN}{ORCHESTRATE_PLAIN}")
        );
        assert_eq!(
            r(true, Some(&roles(true, false)), None),
            format!("{GOLDEN_CLI}{ORCHESTRATE_CLI}")
        );
    }

    /// The orchestration line with both roles offered (the default), CLI lines present.
    const ORCHESTRATE_CLI_WORKER: &str = "- Orchestrate by default: split the work into independent parts, run sub-agents in parallel (several Agent/Task calls in one message). Delegate mechanical work (exploring and searching the vault, reading many notes, `writer` queries, summarising) to `writer-explorer`, a cheap read-only sub-agent that returns paths and short findings. Delegate bounded edits to named notes to `writer-worker`, a sub-agent that edits only the notes you name and reports one line per file (give parallel workers different files). Do it yourself only when very simple and fast: a single read, a one-line edit, a direct answer.\n";

    #[test]
    fn golden_orchestration_line_with_the_worker() {
        assert_eq!(
            r(true, Some(&roles(true, true)), None),
            format!("{GOLDEN_CLI}{ORCHESTRATE_CLI_WORKER}")
        );
    }

    /// With the worker offered the line gains exactly its delegation sentence.
    #[test]
    fn the_worker_sentence_is_present_only_when_the_worker_is_rendered() {
        let with = r(true, Some(&roles(true, true)), None);
        let without = r(true, Some(&roles(true, false)), None);
        assert!(with.contains("Delegate bounded edits to named notes to `writer-worker`"));
        assert!(!without.contains("writer-worker"));
        assert!(with.contains("`writer-explorer`"));
    }

    /// The features' guidance is one rule of the block, after the shell rule and before
    /// orchestration and memory; without any the block is the golden text.
    /// The shell route for a missing `writer` tool is one line, there while Writer's server is
    /// wired (`writer_cli`) and absent without it, whatever the guidance says.
    #[test]
    fn the_cli_fallback_is_one_line_present_only_when_wired() {
        let wired = r(true, None, None);
        assert_eq!(wired.matches(CLI_FALLBACK).count(), 1, "{wired}");
        assert!(!r(false, None, None).contains("If a `writer` tool is missing"));
        // not repeated by the features' guidance
        let with = render(&PromptInput {
            writer_cli: true,
            orchestration: None,
            memory: None,
            place: PLACE,
            tools: &ClaudeAdapter,
            guidance: Some("Use the `run_python` tool."),
            route: Route::Mcp,
            route_note: None,
            stamps: false,
        });
        assert_eq!(with.matches("code=-").count(), 1, "{with}");
    }

    /// Only a verbatim parameter reads standard input (`cli/mod.rs`): every `<name>=-` the line
    /// offers is one, so no command is told to take a lone `-` as its text.
    #[test]
    fn every_stdin_parameter_the_fallback_names_is_verbatim() {
        let named: Vec<&str> = CLI_FALLBACK
            .split('`')
            .filter_map(|code| code.strip_suffix("=-"))
            .collect();
        assert!(!named.is_empty());
        for name in named {
            assert!(
                registry::commands()
                    .flat_map(|c| c.params)
                    .any(|p| p.name == name && p.verbatim),
                "{name}=- is not a verbatim parameter"
            );
            assert!(
                registry::commands()
                    .flat_map(|c| c.params)
                    .filter(|p| p.name == name)
                    .all(|p| p.verbatim),
                "{name} is verbatim in one command and not in another"
            );
        }
    }

    #[test]
    fn the_guidance_is_one_line_after_the_shell_rule() {
        let text = "Use the tool.";
        let with = |cli: bool, o: Option<&Rendered>, m: Option<MemoryNote<'_>>| {
            render(&PromptInput {
                writer_cli: cli,
                orchestration: o,
                memory: m,
                place: PLACE,
                tools: &ClaudeAdapter,
                guidance: Some(text),
                route: Route::Mcp,
                route_note: None,
                stamps: false,
            })
        };
        for cli in [false, true] {
            let golden = if cli { GOLDEN_CLI } else { GOLDEN_PLAIN };
            assert_eq!(with(cli, None, None), format!("{golden}- {text}\n"));
        }
        let rr = roles(true, false);
        let full = with(true, Some(&rr), Some(VAULT));
        let at = |needle: &str| full.find(needle).unwrap();
        assert!(at("Use Bash only") < at(text) && at(text) < at("Orchestrate by default"));
        assert!(at("Orchestrate by default") < at("Memory: `.writer/memory/MEMORY.md`"));
        assert_eq!(full.matches(text).count(), 1);
    }

    #[test]
    fn no_roles_means_no_orchestration_line() {
        assert_eq!(r(false, Some(&Rendered::none()), None), GOLDEN_PLAIN);
        assert_eq!(r(true, None, None), GOLDEN_CLI);
    }

    /// The fixed sentences name no vendor and no tool; the backend and the roles supply those.
    #[test]
    fn the_orchestration_template_is_neutral() {
        let fake = Rendered {
            config: None,
            launch: "launches",
            roles: vec![crate::agent::roles::RenderedRole {
                id: "x".into(),
                name: "writer-x".into(),
                delegation: "Delegate x to `writer-x`.".into(),
            }],
        };
        let line = orchestration_line(&fake).unwrap();
        for word in [
            "Agent", "Task", "Read", "Glob", "Grep", "Bash", "Edit", "Write", "Claude", "haiku",
            "sonnet", "opus",
        ] {
            assert!(
                !line
                    .split(|c: char| !c.is_alphanumeric())
                    .any(|w| w == word),
                "the template names {word}"
            );
        }
    }

    #[test]
    fn the_soul_is_one_short_neutral_paragraph() {
        assert!(
            SOUL.ends_with('\n') && !SOUL.ends_with("\n\n"),
            "one trailing newline"
        );
        assert!(!SOUL.trim().contains('\n'), "one paragraph");
        let n = SOUL.trim().chars().count();
        assert!(
            n <= SOUL_MAX_CHARS,
            "soul is {n} chars, budget {SOUL_MAX_CHARS}"
        );
        for word in [
            "Claude",
            "Anthropic",
            "Agent",
            "Task",
            "Read",
            "Write",
            "Edit",
            "Bash",
            "Glob",
            "Grep",
            "writer",
            "CLAUDE",
        ] {
            assert!(
                !SOUL
                    .split(|c: char| !c.is_alphanumeric())
                    .any(|w| w == word),
                "the soul names {word}"
            );
        }
        // the grounding intent is there (the search line names the tools)
        assert!(SOUL.contains("look in the vault first") && SOUL.contains("[[file name]]"));
        assert!(SOUL.contains("never invent"));
    }

    /// The soul's share of the budget.
    const SOUL_MAX_CHARS: usize = 900;

    #[test]
    fn the_context_line_names_the_vault_and_the_project_never_a_path_outside_it() {
        let plain = render_at(PLACE, false, None, None);
        assert!(plain.contains("\nVault: Notes. Working at the vault root.\n"));
        let project = Place {
            vault: "Notes",
            project: Some(("Arc", "Projects/Arc")),
        };
        let text = render_at(project, false, None, None);
        assert!(text.contains("\nVault: Notes. Working in project Arc (`Projects/Arc`).\n"));
        // the soul comes first, then the context line, then the rules
        let (soul, place, rules) = (
            text.find("You are the assistant"),
            text.find("Vault: Notes"),
            text.find("- The working directory"),
        );
        assert!(soul < place && place < rules);
    }

    #[test]
    fn names_are_one_line_and_clipped() {
        let long = "n".repeat(500);
        let text = render_at(
            Place {
                vault: "My `vault`\nline",
                project: Some((&long, "P")),
            },
            false,
            None,
            None,
        );
        assert!(text.contains("Vault: My  vault  line."));
        assert!(text.contains(&format!("project {} (`P`)", "n".repeat(NAME_MAX))));
        assert!(!text.contains(&"n".repeat(NAME_MAX + 1)));
        assert!(render_at(
            Place {
                vault: "  ",
                project: None
            },
            false,
            None,
            None
        )
        .contains("Vault: vault."));
    }

    #[test]
    fn the_features_shares_fit_the_guidance_reserve() {
        const { assert!(PYTHON_GUIDANCE_CHARS + SKILLS_GUIDANCE_CHARS <= GUIDANCE_MAX_CHARS) };
    }

    #[test]
    fn stays_within_the_budget() {
        for cli in [false, true] {
            for worker in [false, true] {
                let rr = roles(cli, worker);
                for o in [None, Some(&rr)] {
                    for m in [None, Some(VAULT), Some(PROJECT)] {
                        let n = r(cli, o, m).chars().count();
                        assert!(
                            n <= MAX_CHARS_MCP,
                            "block (cli={cli}, worker={worker}, orchestrated={}, memory={m:?}) is {n} chars, budget {MAX_CHARS_MCP}",
                            o.is_some()
                        );
                    }
                }
            }
        }
    }

    const VAULT: MemoryNote<'static> = MemoryNote::Vault;
    const PROJECT: MemoryNote<'static> = MemoryNote::Project {
        vault_index: "../../.writer/memory/MEMORY.md",
    };

    /// The worst case (project chat with the longest names and a [`LONG_PATH`]-character project folder, CLI skills, both roles, orchestration, memory with a path of
    /// [`LONG_PATH`] characters still fits the budget.
    #[test]
    fn the_worst_case_fits_with_a_200_character_path() {
        let path = format!("{}/MEMORY.md", "d".repeat(LONG_PATH - "/MEMORY.md".len()));
        assert_eq!(path.chars().count(), LONG_PATH);
        let rendered = roles(true, true);
        let folder = "p".repeat(LONG_FOLDER);
        let name = "n".repeat(NAME_MAX);
        let place = Place {
            vault: &name,
            project: Some((&name, &folder)),
        };
        let guidance = "g".repeat(GUIDANCE_MAX_CHARS);
        let n = render(&PromptInput {
            writer_cli: true,
            orchestration: Some(&rendered),
            memory: Some(MemoryNote::Project { vault_index: &path }),
            place,
            tools: &ClaudeAdapter,
            guidance: Some(&guidance),
            route: Route::Mcp,
            route_note: None,
            stamps: true,
        })
        .chars()
        .count();
        assert!(
            n <= MAX_CHARS_MCP,
            "worst case is {n} chars, budget {MAX_CHARS_MCP}"
        );
    }

    /// The shell route's worst case: the same block with the route note in place of the fallback
    /// line (every form of the registry; the features' sentences are in the guidance) fits.
    #[test]
    fn the_shell_routes_worst_case_fits_the_budget() {
        let path = format!("{}/MEMORY.md", "d".repeat(LONG_PATH - "/MEMORY.md".len()));
        let rendered = ClaudeAdapter.render_for(
            &RenderInput {
                writer_cli: true,
                tier_models: &Default::default(),
                flags: &Flags::current().with("changes-coverage", true),
            },
            Route::Shell(tool_route::Reason::Policy),
        );
        let name = "n".repeat(NAME_MAX);
        let folder = "p".repeat(LONG_FOLDER);
        let guidance = "g".repeat(GUIDANCE_SHELL_MAX_CHARS);
        let note = tool_route::note(
            tool_route::Reason::Policy,
            &tool_route::shell_forms(&crate::cli::Env::system()),
            "",
        );
        let n = render(&PromptInput {
            writer_cli: true,
            orchestration: Some(&rendered),
            memory: Some(MemoryNote::Project { vault_index: &path }),
            place: Place {
                vault: &name,
                project: Some((&name, &folder)),
            },
            tools: &ClaudeAdapter,
            guidance: Some(&guidance),
            route: Route::Shell(tool_route::Reason::Policy),
            route_note: Some(&note),
            stamps: true,
        })
        .chars()
        .count();
        assert!(
            n <= MAX_CHARS_SHELL,
            "shell worst case is {n} chars, budget {MAX_CHARS_SHELL}"
        );
    }

    /// The longest memory path the budget is verified for.
    const LONG_PATH: usize = 200;

    /// The longest project folder the budget is verified for (the names are clipped at NAME_MAX).
    const LONG_FOLDER: usize = 100;

    const MEMORY_VAULT_LINE: &str = "- Memory: `.writer/memory/MEMORY.md` is this vault's index (one line per fact, linking its note); read it at chat start. Save only stable facts or preferences the user asks you to remember or corrects, one short note per fact in that folder, linked from the index and updating an existing note rather than duplicating it; never note contents or secrets.\n";
    const MEMORY_PROJECT_LINE: &str = "- Memory: `.memory/MEMORY.md` is this project's index (one line per fact, linking its note); read it at chat start, and the vault's index `../../.writer/memory/MEMORY.md`. Save only stable facts or preferences the user asks you to remember or corrects, one short note per fact in `.memory/`, linked from the index and updating an existing note rather than duplicating it; never note contents or secrets.\n";

    /// One line per scope, after everything else; no line at all without a memory note.
    #[test]
    fn golden_memory_line_per_scope() {
        let project = MemoryNote::Project {
            vault_index: "../../.writer/memory/MEMORY.md",
        };
        for cli in [false, true] {
            let base = r(cli, None, None);
            assert!(!base.contains("memory"), "no memory line without a note");
            assert_eq!(
                r(cli, None, Some(MemoryNote::Vault)),
                format!("{base}{MEMORY_VAULT_LINE}")
            );
            assert_eq!(
                r(cli, None, Some(project)),
                format!("{base}{MEMORY_PROJECT_LINE}")
            );
        }
        // after the orchestration line
        let rr = roles(true, true);
        let with_both = r(true, Some(&rr), Some(MemoryNote::Vault));
        assert!(with_both.ends_with(MEMORY_VAULT_LINE));
        assert!(with_both.contains("Orchestrate by default"));
    }

    /// The memory text names no vendor and no tool: how a backend stores it is its adapter's job.
    #[test]
    fn the_memory_lines_are_neutral() {
        for note in [VAULT, PROJECT] {
            let line = memory_line(note);
            for word in [
                "Claude",
                "Anthropic",
                "Agent",
                "Task",
                "Read",
                "Write",
                "Edit",
                "Bash",
                "Glob",
                "Grep",
                "autoMemoryDirectory",
                "settings",
                "CLAUDE",
            ] {
                assert!(
                    !line
                        .split(|c: char| !c.is_alphanumeric())
                        .any(|w| w == word),
                    "the memory line names {word}"
                );
            }
        }
    }

    #[test]
    fn the_block_no_longer_forbids_the_memory_folder() {
        for cli in [false, true] {
            let text = r(cli, None, Some(VAULT));
            assert!(!text.contains("Never touch .obsidian/, .git/, .writer/"));
            assert!(text.contains("other .writer/ files"));
        }
    }

    #[test]
    fn plain_variant_names_no_writer_command() {
        assert!(!r(false, None, None).contains("`writer"));
        // `writer-explorer` and `writer-worker` are sub-agents, not the CLI
        assert!(!r(false, Some(&roles(false, true)), None)
            .replace("`writer-explorer`", "")
            .replace("`writer-worker`", "")
            .contains("`writer"));
    }

    /// Every `writer <name>` in backticks is a registered command that a bundled skill documents,
    /// and every tool the search line names is a registry command served as a tool (so a rename or
    /// a prune cannot leave the prompt naming a tool that is gone).
    #[test]
    fn every_named_command_exists_and_is_documented() {
        let skills: String = all_skills()
            .flat_map(|s| s.files.iter().map(|f| f.content))
            .collect::<Vec<_>>()
            .join("\n");
        let documented = |name: &str| {
            skills.contains(&format!("writer {name}")) || skills.contains(&format!("`{name}`"))
        };
        // the fallback line shows the shape `writer <command>`, not a command
        let text = r(true, Some(&roles(true, true)), None).replace(CLI_FALLBACK, "");
        let mut seen = 0;
        for chunk in text.split("`writer ").skip(1) {
            let name = chunk.split('`').next().unwrap();
            let name = name.split_whitespace().next().unwrap();
            assert!(
                registry::find(name).is_some(),
                "`writer {name}` is not in the registry"
            );
            assert!(
                documented(name),
                "`writer {name}` is not documented by a managed skill"
            );
            seen += 1;
        }
        assert!(seen >= 2, "expected the named commands, found {seen}");
        for name in SEARCH_COMMANDS
            .iter()
            .map(|(_, command)| command)
            .chain([&OUTLINE_COMMAND])
        {
            let spec =
                registry::find(name).unwrap_or_else(|| panic!("`{name}` is not in the registry"));
            assert!(mcp::is_tool(spec), "`{name}` is not served as an MCP tool");
            assert!(
                !spec.writes,
                "`{name}` writes: the search line is for reads"
            );
            assert!(
                documented(name),
                "`{name}` is not documented by a managed skill"
            );
            let tool = mcp::tool_name_of(name);
            assert!(
                text.contains(&format!("`{tool}`"))
                    || text.contains(&format!(
                        "`{}`",
                        ClaudeAdapter.tool_name(&mcp::tool_of(name))
                    ))
            );
        }
        // the line carries the prefix once, in front of the first tool
        assert_eq!(text.matches(PREFIX).count(), 1);
    }

    /// The block takes the tool names of the chat's backend, never a fixed prefix.
    #[test]
    fn the_search_line_names_tools_the_way_the_backend_does() {
        let text = render(&PromptInput {
            writer_cli: true,
            orchestration: None,
            memory: None,
            place: PLACE,
            tools: &FakeAdapter::PER_CHAT,
            guidance: None,
            route: Route::Mcp,
            route_note: None,
            stamps: false,
        });
        assert!(text.contains("`writer.search` first, also `files`, `graph_backlinks`"));
        assert!(!text.contains("mcp__"));
        assert_eq!(text.matches("writer.search").count(), 1);
    }

    /// The agent's CLI has no Glob or Grep: the block never sends it to them, and the search line
    /// exists only with the `writer` tools.
    #[test]
    fn the_block_does_not_name_tools_the_cli_no_longer_has() {
        for cli in [false, true] {
            let text = r(cli, None, None);
            assert!(!text.contains("Glob and Grep"), "cli={cli}");
            assert!(!text.contains("Find files with"), "cli={cli}");
        }
        assert!(r(true, None, None).contains("Search the vault with the `writer` tools"));
        assert!(!r(false, None, None).contains(PREFIX));
    }

    /// The default `agent.allowed-tools` allow only `Bash(writer <read-only command> ...)`: each
    /// command is registered and none writes (a write command in the list fails here).
    #[test]
    fn default_allowed_tools_are_read_only_registered_commands() {
        let def = crate::config::settings_schema()
            .into_iter()
            .find(|d| d.key == "agent.allowed-tools")
            .unwrap();
        let crate::config::ConfigValue::List(rules) = def.default else {
            panic!("a list")
        };
        assert!(!rules.is_empty());
        for r in rules {
            let inner = r
                .strip_prefix("Bash(writer ")
                .and_then(|x| x.strip_suffix(')'))
                .unwrap_or_else(|| panic!("{r}: only Bash(writer ...) rules"));
            let name = inner.split_whitespace().next().unwrap();
            let spec = registry::find(name).unwrap_or_else(|| panic!("{r}: not in the registry"));
            assert!(!spec.writes, "{r}: writes");
            assert!(!inner.contains(['&', ';', '|', '>']), "{r}");
        }
    }
}
