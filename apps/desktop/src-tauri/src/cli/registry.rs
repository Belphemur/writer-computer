//! The command registry: one entry per command, the single source for
//! validation, `help` and dispatch (consolidation: no per-command branches
//! elsewhere).

use super::args::Args;
use super::CliError;
use super::{cmd_app, cmd_files, cmd_graph, cmd_notes, cmd_query, cmd_skills, mcp, Ctx};

pub type Handler = fn(&Ctx, &Args, &CommandSpec) -> Result<String, CliError>;

pub struct ParamSpec {
    pub name: &'static str,
    pub required: bool,
    pub desc: &'static str,
    /// Taken as written (no `\n` unescaping, no quote stripping), and `@<vault file>` or `-`
    /// (stdin) stand for its text (`cli/mod.rs`, `resolve_verbatim_inputs`). Exclusive with
    /// `literal`. A JSON document is
    /// this plus a parser in the command; a script (`run_python`'s `code`) is this alone.
    pub verbatim: bool,
    /// A value given as text or JSON (`property:set`'s `value`), never `@<file>` or `-`: an `@` or
    /// a dash is an ordinary value. The MCP path takes it as written; the command line takes a
    /// JSON value as written and any other value with the grammar's `\n` / `\t` escapes and a
    /// quote pair dropped when it encloses the whole value (`args::literal_value`). Like a
    /// verbatim parameter, its text never reaches the failure log line.
    pub literal: bool,
    /// The one parameter of a command that carries program or long text: the shell route writes
    /// it on standard input (`key=- <<'EOF'`), every other parameter as `key=…`
    /// (`agent::tool_route::shell_form`). At most one per command (a test says so).
    pub stdin: bool,
    /// When the parameter is offered: `None` always; else it is in the tool list, the help and the
    /// tool schema only while this says so in the environment the list is served in
    /// ([`CommandSpec::params_in`]). A call that names it anyway still parses: the command itself
    /// refuses it, saying what to send instead (`skill_update`'s `code` and `edits`, ADR 2026-12-16).
    pub shown: Option<fn(&super::Env) -> bool>,
}

pub struct CommandSpec {
    pub name: &'static str,
    pub group: &'static str,
    pub summary: &'static str,
    pub params: &'static [ParamSpec],
    pub flags: &'static [(&'static str, &'static str)],
    pub formats: &'static [&'static str],
    pub default_format: Option<&'static str>,
    pub run: Handler,
    /// Does it change the vault (or the app's window)? Set deliberately on every command (the
    /// `cmd!` macro takes `reads` or `writes`): the MCP server marks write tools (`mcp.rs`) and the
    /// agent allows read tools without a prompt.
    pub writes: bool,
    /// The built-in feature that contributes this command (`features::Feature::cli_commands`):
    /// while its switch is off the command reports that instead of running. `None` for core.
    pub feature: Option<&'static str>,
    /// The command reaches outside the machine (the network): the MCP tool says so
    /// (`openWorldHint`), and a client may treat it more carefully than a local one.
    pub open_world: bool,
    /// A write that is hard to take back or reaches beyond the note being edited (delete, move,
    /// restore a version, sync, archive a project). It drives the card only: a backend that
    /// answers Writer's own tools itself still asks for it (like for `open_world`). The MCP
    /// `destructiveHint` stays `true` for every write. Set by `destroys` in the `cmd!` macro.
    pub destructive: bool,
    /// The arguments (flags or parameters) that make one call ask though the command does not:
    /// `overwrite` on `create`, `online` and `secrets` on `run_python`. The one source of an
    /// input-dependent permission, read through [`CommandSpec::asked_by`]. Who asks depends on
    /// `approves_in_app`: for a command that does not, the backend asks for such a call
    /// ([`crate::cli::mcp::ToolSpec::backend_asks`]: OpenCode's `ModePolicy`; the command is no
    /// allow rule's); for one that does, the app asks, in the command itself, whatever the
    /// backend's mode (`run_python`: its card, a ticket or the project's "Always allow").
    pub asks_when: &'static [&'static str],
    /// An extra condition on the command being available, checked where the feature switch is: a
    /// reason it is not (a setting is off, the OS cannot), `None` when it is. While it gives one the
    /// command reports it instead of running and is not served as a tool.
    pub gate: Option<fn(&super::Env) -> Option<String>>,
    /// What the tool's description says in this environment, appended to `summary` in the tool
    /// list (a setting the model should know: whether the network is available). `None`: the
    /// summary alone. Never part of `help`, which is the same everywhere.
    pub note: Option<fn(&super::Env) -> String>,
    /// Flags the MCP tool sets unless the caller gives `false` (the tool schema says `default:
    /// true`): a flag an agent should not have to remember (`score` on `search`). The command
    /// line is unchanged.
    pub mcp_default_flags: &'static [&'static str],
    /// The parameter that names stored secrets the call uses, one per line (`run_python`'s
    /// `secrets`). The agent's permission card reads it from the registry, so it names the secrets
    /// a call uses and remembers "Always allow" per secret without knowing any one tool.
    pub secret_param: Option<&'static str>,
    /// A tool of the agent, not a command for a person: it needs the Writer chat that runs the
    /// agent (a card opens in that chat). Served on any route that carries the chat (the MCP
    /// server, OpenCode's plugin tool, the `writer` command in a shell Writer started for a chat:
    /// `WRITER_CHAT`), refused from any other shell (ADR 2026-12-02 "Deliver Writer's tools as
    /// each backend's own plugin").
    pub agent_only: bool,
    /// The call goes to the running app, which shows the user a card and acts only when the user
    /// approves (`skill_create`, `skill_run`, and `run_python` for a call that sets one of its
    /// `asks_when`). The backend therefore never asks for it (plan mode's own question excepted):
    /// Claude's in-process server is allowed by Writer's tool hook (a server process by its argv
    /// rules), OpenCode answers it itself. A write stays a write for read-only
    /// roles and for Plan mode, which never get it.
    pub approves_in_app: bool,
    /// The forms the shell route shows for this command, as groups of parameter names, when the one
    /// made from the required parameters (`agent::tool_route::shell_form`) would leave one out:
    /// `ask_user_for_secret` takes one secret as `[name, reason]` or several as `[secrets]`. Each
    /// group is rendered from the parameters' own declarations (a heredoc for a `stdin` one), never
    /// written out; a name that is not a declared parameter fails a test. Empty: the made form.
    pub shell_forms: &'static [&'static [&'static str]],
}

thread_local! {
    /// The facts of the list being built on this thread ([`one_list`]); `None` outside one.
    static LIST_FACTS: std::cell::RefCell<Option<std::collections::BTreeMap<&'static str, bool>>> =
        const { std::cell::RefCell::new(None) };
}

/// Builds one list of tools (`tools/list`, OpenCode's plugin file, the shell forms, a help): a
/// fact its `shown` hooks and notes ask through [`list_fact`] is computed once for the whole list,
/// so they agree and the machine is probed once. The next list asks again (a switch changes it).
pub fn one_list<T>(build: impl FnOnce() -> T) -> T {
    struct Scope(bool);
    impl Drop for Scope {
        fn drop(&mut self) {
            if self.0 {
                LIST_FACTS.with(|f| *f.borrow_mut() = None);
            }
        }
    }
    // a list inside a list is the outer one
    let _scope = Scope(LIST_FACTS.with(|f| {
        let mut f = f.borrow_mut();
        let outer = f.is_none();
        if outer {
            *f = Some(std::collections::BTreeMap::new());
        }
        outer
    }));
    build()
}

/// The fact `key` of the list being built ([`one_list`]): `compute` runs once per list, and on
/// every ask outside one.
pub fn list_fact(key: &'static str, compute: impl FnOnce() -> bool) -> bool {
    if let Some(known) = LIST_FACTS.with(|f| f.borrow().as_ref().and_then(|m| m.get(key).copied()))
    {
        return known;
    }
    let fact = compute();
    LIST_FACTS.with(|f| {
        if let Some(m) = f.borrow_mut().as_mut() {
            m.insert(key, fact);
        }
    });
    fact
}

impl CommandSpec {
    /// The parameters offered in `env` ([`ParamSpec::shown`]): what the tool list and the help
    /// carry. The one filter; parsing still knows every parameter. The shell forms
    /// (`agent::tool_route`) name only required parameters and written groups, which a parameter
    /// offered in some states never is (a test there says so).
    pub fn params_in<'a>(&'a self, env: &'a super::Env) -> impl Iterator<Item = &'a ParamSpec> {
        self.params
            .iter()
            .filter(move |p| p.shown.is_none_or(|shown| shown(env)))
    }

    /// Does this call set one of the arguments that make it ask (`asks_when`)? What the command
    /// itself reads when the app asks (`run_python`). The arguments are read as the JSON the MCP
    /// route carries (a flag given is `true`, a parameter its text), through the one predicate
    /// [`asks_in`] that `ToolSpec::backend_asks` uses too.
    pub fn asked_by(&self, args: &super::args::Args) -> bool {
        asks_in(self.asks_when, &args.as_json())
    }

    /// Does a call need the chat that makes it (a card in that chat, a secret named by a run)?
    /// What OpenCode serves as its plugin's tools instead of through the shared MCP server, whose
    /// requests do not name a chat (ADR 2026-12-02).
    pub fn chat_bound(&self) -> bool {
        self.agent_only || self.secret_param.is_some()
    }
}

/// Is this argument value "set"? The one definition of every `asks_when` check: absent, null,
/// `false` and a blank string are not; anything else is.
pub fn value_is_set(v: &serde_json::Value) -> bool {
    use serde_json::Value;
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.trim().is_empty(),
        _ => true,
    }
}

/// Does a call with these arguments set any of `asks_when`? Arguments that are not an object are
/// not understood, so they count (fail closed). The one predicate of [`CommandSpec::asked_by`]
/// and `ToolSpec::backend_asks`.
pub fn asks_in(asks_when: &[&str], args: &serde_json::Value) -> bool {
    let Some(map) = args.as_object() else {
        return true;
    };
    asks_when
        .iter()
        .any(|a| map.get(*a).is_some_and(value_is_set))
}

pub(crate) const fn p(name: &'static str, desc: &'static str) -> ParamSpec {
    ParamSpec {
        name,
        required: false,
        desc,
        verbatim: false,
        literal: false,
        stdin: false,
        shown: None,
    }
}

/// A required parameter given as text or JSON (see [`ParamSpec::literal`]).
pub(crate) const fn reqt(name: &'static str, desc: &'static str) -> ParamSpec {
    ParamSpec {
        literal: true,
        ..req(name, desc)
    }
}

/// An optional JSON-valued parameter: verbatim (see [`ParamSpec::verbatim`]), parsed by the command.
pub(crate) const fn pj(name: &'static str, desc: &'static str) -> ParamSpec {
    ParamSpec {
        verbatim: true,
        ..p(name, desc)
    }
}

/// An optional parameter taken verbatim, not JSON: text the shell must not unescape or unquote.
pub(crate) const fn pv(name: &'static str, desc: &'static str) -> ParamSpec {
    ParamSpec {
        verbatim: true,
        ..p(name, desc)
    }
}

/// An optional verbatim parameter that carries program or long text: standard input in the shell
/// route (see [`ParamSpec::stdin`]), `-` for it.
pub(crate) const fn pvs(name: &'static str, desc: &'static str) -> ParamSpec {
    ParamSpec {
        stdin: true,
        ..pv(name, desc)
    }
}

/// A required JSON-valued parameter.
pub(crate) const fn reqj(name: &'static str, desc: &'static str) -> ParamSpec {
    ParamSpec {
        verbatim: true,
        ..req(name, desc)
    }
}

/// A required parameter taken verbatim, not JSON: a name, a path, a line of text.
pub(crate) const fn reqv(name: &'static str, desc: &'static str) -> ParamSpec {
    ParamSpec {
        verbatim: true,
        ..req(name, desc)
    }
}

/// A required verbatim parameter that carries program or long text (a script, a skill's body): the
/// shell route gives it on standard input (see [`ParamSpec::stdin`]).
pub(crate) const fn reqs(name: &'static str, desc: &'static str) -> ParamSpec {
    ParamSpec {
        stdin: true,
        ..reqv(name, desc)
    }
}

pub(crate) const fn req(name: &'static str, desc: &'static str) -> ParamSpec {
    ParamSpec {
        name,
        required: true,
        desc,
        verbatim: false,
        literal: false,
        stdin: false,
        shown: None,
    }
}

/// A Python program run in Writer's sandbox: `run_python`'s `code`, and `skill_update`'s (ADR
/// 2026-12-16), which is this declaration made optional. One parameter, given the same ways
/// everywhere: inline, `code=-` (standard input) or `code=@<vault file>` on the shell route.
pub(crate) const CODE: ParamSpec = reqs(
    "code",
    "the script: a whole program, print what you need to see",
);
/// How long such a program may run (`pysandbox::parse_timeout`, the one parser of it).
/// The numbers are the constants' own (`pysandbox::DEFAULT_TIMEOUT_SECS`, `MAX_TIMEOUT_SECS`).
pub(crate) const TIMEOUT: ParamSpec = p(
    "timeout",
    concat!(
        "seconds the script may run, default ",
        crate::pysandbox::default_timeout_secs!(),
        ", at most ",
        crate::pysandbox::max_timeout_secs!(),
        ". ",
        "From the shell, a run that would outlast the shell command's own time limit goes on in Writer and its output comes in a message; with no Writer app to take it, the run is cut at that limit."
    ),
);
pub(crate) const FILE: ParamSpec = p(
    "file",
    "file name, resolved like a wikilink (no folder, no extension)",
);
/// The `archived` flag of the commands that list or search files: they leave out the archive
/// folder (`crate::archive`) unless it is set. The one description the agent reads.
pub(crate) const ARCHIVED: (&str, &str) = (
    "archived",
    "also include files in the archive folder (left out by default); use it when the user asks about archived or old projects",
);
pub(crate) const PATH: ParamSpec = p("path", "exact vault-relative path, e.g. folder/note.md");

const RELOCATE_FLAGS: &[(&str, &str)] = &[
    (
        "dry-run",
        "print the plan (files and link counts) and change nothing",
    ),
    (
        "no-update-links",
        "do not rewrite links to the file (they are updated by default)",
    ),
];

pub(crate) const NO_FLAGS: &[(&str, &str)] = &[];
pub(crate) const NO_PARAMS: &[ParamSpec] = &[];
pub(crate) const NO_FORMATS: &[&str] = &[];
const GRAPH_FORMATS: &[&str] = &["text", "json", "tsv"];

/// `reads`, `writes` or `destroys` (a write that is also `destructive`) -> `CommandSpec::writes`;
/// anything else does not compile.
macro_rules! access {
    (reads) => {
        false
    };
    (writes) => {
        true
    };
    (destroys) => {
        true
    };
}

/// The same word -> `CommandSpec::destructive`.
macro_rules! destructive {
    (reads) => {
        false
    };
    (writes) => {
        false
    };
    (destroys) => {
        true
    };
}

pub(crate) use access;
pub(crate) use destructive;

macro_rules! cmd {
    ($name:expr, $group:expr, $summary:expr, $params:expr, $flags:expr, $formats:expr, $default:expr, $access:tt, $run:expr) => {
        CommandSpec {
            name: $name,
            group: $group,
            summary: $summary,
            params: $params,
            flags: $flags,
            formats: $formats,
            default_format: $default,
            run: $run,
            writes: $crate::cli::registry::access!($access),
            feature: None,
            open_world: false,
            destructive: $crate::cli::registry::destructive!($access),
            asks_when: &[],
            gate: None,
            note: None,
            mcp_default_flags: &[],
            secret_param: None,
            agent_only: false,
            approves_in_app: false,
            shell_forms: &[],
        }
    };
}
pub(crate) use cmd;

/// The `score` flag of the two search commands.
const SCORE_HELP: &str = "add score 0-1 (1 = best of this query) and match kind";

pub static COMMANDS: &[CommandSpec] = &[
    // Vault
    cmd!(
        "vault",
        "Vault",
        "Show the current vault (one value with info=)",
        &[p("info", "name | path | files | folders | size")],
        NO_FLAGS,
        NO_FORMATS,
        None,
        reads,
        cmd_files::vault
    ),
    cmd!(
        "vaults",
        "Vault",
        "List the vaults Writer knows (recent workspaces)",
        NO_PARAMS,
        &[
            ("total", "print only the count"),
            ("verbose", "include vault paths")
        ],
        NO_FORMATS,
        None,
        reads,
        cmd_files::vaults
    ),
    // Files and folders
    cmd!(
        "files",
        "Files",
        "List files",
        &[
            p("folder", "only files under this folder"),
            p("ext", "only this extension")
        ],
        &[("total", "print only the count"), ARCHIVED],
        NO_FORMATS,
        None,
        reads,
        cmd_files::files
    ),
    cmd!(
        "file",
        "Files",
        "Show information about a file",
        &[FILE, PATH],
        NO_FLAGS,
        NO_FORMATS,
        None,
        reads,
        cmd_files::file
    ),
    cmd!(
        "folders",
        "Files",
        "List folders",
        &[p("folder", "only folders under this folder")],
        &[("total", "print only the count"), ARCHIVED],
        NO_FORMATS,
        None,
        reads,
        cmd_files::folders
    ),
    cmd!(
        "folder",
        "Files",
        "Show information about a folder",
        &[
            req("path", "folder path"),
            p("info", "files | folders | size (one value only)")
        ],
        NO_FLAGS,
        NO_FORMATS,
        None,
        reads,
        cmd_files::folder
    ),
    // Content
    cmd!(
        "read",
        "Content",
        "Print a file's contents",
        &[FILE, PATH],
        NO_FLAGS,
        NO_FORMATS,
        None,
        reads,
        cmd_notes::read
    ),
    CommandSpec {
        asks_when: &["overwrite"],
        ..cmd!(
        "create",
        "Content",
        "Create a note",
        &[
            p("name", "note name (default Untitled)"),
            p("path", "exact path"),
            p("content", "initial text"),
            p("template", "note whose text is the starting content")
        ],
        &[
            ("overwrite", "replace an existing file"),
            ("open", "accepted, ignored (the app is not controlled)"),
            ("newtab", "accepted, ignored")
        ],
        NO_FORMATS,
        None,
        writes,
        cmd_notes::create
    )
    },
    cmd!(
        "append",
        "Content",
        "Append text to a file",
        &[
            FILE,
            PATH,
            req("content", "text to add"),
            p("heading", "append to the end of this section")
        ],
        &[(
            "inline",
            "no newline between the existing text and the new text"
        )],
        NO_FORMATS,
        None,
        writes,
        cmd_notes::append
    ),
    cmd!(
        "prepend",
        "Content",
        "Insert text after the frontmatter",
        &[
            FILE,
            PATH,
            req("content", "text to add"),
            p("heading", "insert right after this heading")
        ],
        &[("inline", "no newline after the new text")],
        NO_FORMATS,
        None,
        writes,
        cmd_notes::prepend
    ),
    cmd!(
        "move",
        "Content",
        "Move and/or rename a file and update links to it",
        &[
            FILE,
            PATH,
            p("to", "destination folder or path"),
            p(
                "name",
                "new file name, in the destination folder (extension kept if omitted)"
            ),
            p("format", "text | json")
        ],
        RELOCATE_FLAGS,
        &["text", "json"],
        Some("text"),
        destroys,
        cmd_notes::mv
    ),
    cmd!(
        "title",
        "Content",
        "Show, set or clear a note's display title (the title property); the file is not renamed",
        &[
            FILE,
            PATH,
            p(
                "set",
                "new display title (links showing the old title follow)"
            ),
            p("format", "text | json")
        ],
        &[
            (
                "clear",
                "remove the title property (the note shows its file name)"
            ),
            (
                "dry-run",
                "print the plan (files and link counts) and change nothing",
            ),
            (
                "no-update-links",
                "do not rewrite links that show the old title as their alias",
            ),
        ],
        &["text", "json"],
        Some("text"),
        writes,
        cmd_notes::title
    ),
    cmd!(
        "delete",
        "Content",
        "Move a file to the trash",
        &[FILE, PATH],
        &[("permanent", "delete for good instead of using the trash")],
        NO_FORMATS,
        None,
        destroys,
        cmd_notes::delete
    ),
    // Search
    CommandSpec {
        mcp_default_flags: &["score"],
        ..cmd!(
        "search",
        "Search",
        "List files whose text or name matches a query, best match first",
        &[
            req(
                "query",
                "words, \"phrase\", -word, a OR b, pre*, tag:/path:/file:/kind:/ext:, or /regex/"
            ),
            p("path", "limit to this folder"),
            p("limit", "maximum number of files"),
            p("format", "text | json")
        ],
        &[
            ("total", "print only the count"),
            ("case", "case sensitive"),
            ("score", SCORE_HELP),
            ARCHIVED
        ],
        &["text", "json"],
        Some("text"),
        reads,
        cmd_query::search
    )
    },
    CommandSpec {
        mcp_default_flags: &["score"],
        ..cmd!(
        "search:context",
        "Search",
        "Matching lines as path:line: text, best file first",
        &[
            req(
                "query",
                "words, \"phrase\", -word, a OR b, pre*, tag:/path:/file:/kind:/ext:, or /regex/"
            ),
            p("path", "limit to this folder"),
            p("limit", "maximum number of lines"),
            p("format", "text | json")
        ],
        &[
            ("case", "case sensitive"),
            ("score", SCORE_HELP),
            ARCHIVED
        ],
        &["text", "json"],
        Some("text"),
        reads,
        cmd_query::search_context
    )
    },
    // Properties
    cmd!(
        "properties",
        "Properties",
        "List properties (of one file, or the vault with counts)",
        &[
            FILE,
            PATH,
            p("name", "only this property"),
            p("sort", "count"),
            p("format", "yaml | json | tsv")
        ],
        &[
            ("total", "print only the count"),
            ("counts", "include occurrence counts"),
            ("types", "include each property's type")
        ],
        &["yaml", "json", "tsv"],
        Some("yaml"),
        reads,
        cmd_query::properties
    ),
    cmd!(
        "property:set",
        "Properties",
        "Set a property in a note's frontmatter",
        &[
            req("name", "property name, or a.b for a key in a map"),
            reqt(
                "value",
                "the value, always a string, read as JSON first: an array is a list ([\"[[A]]\",\"[[B]]\"], the exact form), an object an object, a \"string\" that exact text, and with no known type a number that reads back as written a number (else its text: 1.10, 1e3), true/false a checkbox and a date a date; a number is written as given; property:read format=json prints this (a list of maps or lists excepted). Not JSON: on the command line \\n is a newline; a list type takes one item per line or comma separated (a comma inside [[...]], brackets or quotes does not split; a url or relationships value splits only into URLs or links). A JSON array is never written as text unless type=text."
            ),
            p(
                "type",
                "list | text | multitext | number | checkbox | date | datetime | tags | aliases | relationships | enum | object | url; default, first that answers: the vault's recorded type (tags and aliases by name), the note's type in its own shape (a list only for a JSON array, or two or more links or URLs, when other notes hold lists), the other notes' type, the value's JSON kind, else text; the index is read only when that rule needs the other notes: type= skips it, except that a url or relationships value that is not a JSON array asks whether the vault holds lists"
            ),
            FILE,
            PATH
        ],
        NO_FLAGS,
        NO_FORMATS,
        None,
        writes,
        cmd_query::property_set
    ),
    cmd!(
        "property:read",
        "Properties",
        "Print a property value (a list one item per line); format=json prints the value as JSON (text in quotes, numbers, true/false, arrays, objects), what property:set value= takes back, except a list holding maps or lists, which it refuses",
        &[
            req("name", "property name, or a.b for a key in a map"),
            FILE,
            PATH,
            p("format", "text | json")
        ],
        NO_FLAGS,
        &["text", "json"],
        Some("text"),
        reads,
        cmd_query::property_read
    ),
    cmd!(
        "property:remove",
        "Properties",
        "Remove a property",
        &[
            req("name", "property name, or a.b for a key in a map"),
            FILE,
            PATH
        ],
        NO_FLAGS,
        NO_FORMATS,
        None,
        writes,
        cmd_query::property_remove
    ),
    // Tags
    cmd!(
        "tags",
        "Tags",
        "List tags",
        &[
            FILE,
            PATH,
            p("sort", "count"),
            p("format", "json | tsv | csv")
        ],
        &[
            ("total", "print only the count"),
            ("counts", "include counts")
        ],
        &["json", "tsv", "csv"],
        Some("tsv"),
        reads,
        cmd_query::tags
    ),
    cmd!(
        "tag",
        "Tags",
        "Show a tag",
        &[req("name", "tag, with or without #")],
        &[
            ("total", "print only the file count"),
            ("verbose", "include the file list")
        ],
        NO_FORMATS,
        None,
        reads,
        cmd_query::tag
    ),
    // Tasks
    cmd!(
        "tasks",
        "Tasks",
        "List tasks (filter= takes a Bases expression over task rows)",
        &[
            FILE,
            PATH,
            p("status", "status character"),
            p(
                "filter",
                "expression, e.g. task.due < today() && !task.checked"
            ),
            p("sort", "task property, e.g. task.due or task.urgency"),
            p("limit", "at most this many tasks"),
            p("format", "text | json | tsv | csv")
        ],
        &[
            ("total", "print only the count"),
            ("done", "completed only"),
            ("todo", "not completed only"),
            ("desc", "with sort=: descending"),
            ("verbose", "group by file with line numbers")
        ],
        &["text", "json", "tsv", "csv"],
        Some("text"),
        reads,
        cmd_query::tasks
    ),
    // Graph (SPECs/note-graph-spec.md 8.1)
    cmd!(
        "graph:neighbors",
        "Graph",
        "Notes within a few links of a note, with how each is reached",
        &[
            FILE,
            PATH,
            p("depth", "1 to 4 (default 2)"),
            p("kind", "link | embed | property (comma separated)"),
            p("label", "only this property name"),
            p("direction", "in | out | both (default both)"),
            p("limit", "most notes (default 50)"),
            p("format", "text | json | tsv")
        ],
        NO_FLAGS,
        GRAPH_FORMATS,
        Some("text"),
        reads,
        cmd_graph::neighbors
    ),
    cmd!(
        "graph:path",
        "Graph",
        "The shortest chain of links between two notes",
        &[
            req("from", "start note, resolved like a wikilink"),
            req("to", "end note"),
            p("maxdepth", "most links to follow (default 6)"),
            p("format", "text | json | tsv")
        ],
        NO_FLAGS,
        GRAPH_FORMATS,
        Some("text"),
        reads,
        cmd_graph::path
    ),
    cmd!(
        "graph:relationships",
        "Graph",
        "Property links (manager: [[X]]); with no file or label, the property names in use",
        &[
            FILE,
            PATH,
            p("label", "only this property name"),
            p("format", "text | json | tsv")
        ],
        NO_FLAGS,
        GRAPH_FORMATS,
        Some("text"),
        reads,
        cmd_graph::relationships
    ),
    cmd!(
        "graph:backlinks",
        "Graph",
        "Notes linking to a note, with kind, property, section and optionally the line",
        &[
            FILE,
            PATH,
            p("limit", "most links (default 20, 50 with context)"),
            p("format", "text | json | tsv")
        ],
        &[(
            "context",
            "add the line holding each link (capped, read from the note)"
        )],
        GRAPH_FORMATS,
        Some("text"),
        reads,
        cmd_graph::backlinks
    ),
    cmd!(
        "graph:related",
        "Graph",
        "Notes not linked to a note but sharing linked notes with it",
        &[
            FILE,
            PATH,
            p("limit", "most notes (default 10)"),
            p("format", "text | json | tsv")
        ],
        NO_FLAGS,
        GRAPH_FORMATS,
        Some("text"),
        reads,
        cmd_graph::related
    ),
    cmd!(
        "graph:hubs",
        "Graph",
        "The most linked notes",
        &[
            p("limit", "most notes (default 20)"),
            p("format", "text | json | tsv")
        ],
        NO_FLAGS,
        GRAPH_FORMATS,
        Some("text"),
        reads,
        cmd_graph::hubs
    ),
    cmd!(
        "graph:components",
        "Graph",
        "Groups of connected notes, largest first, with one example each",
        &[
            p("limit", "most groups (default 20)"),
            p("format", "text | json | tsv")
        ],
        NO_FLAGS,
        GRAPH_FORMATS,
        Some("text"),
        reads,
        cmd_graph::components
    ),
    cmd!(
        "graph:orphans",
        "Graph",
        "Notes with no link in or out",
        &[p("limit", "most notes"), p("format", "text | json | tsv")],
        &[(
            "incoming",
            "only notes nothing links to (links out allowed)"
        )],
        GRAPH_FORMATS,
        Some("text"),
        reads,
        cmd_graph::orphans
    ),
    cmd!(
        "graph:deadends",
        "Graph",
        "Notes with no outgoing link",
        &[p("limit", "most notes"), p("format", "text | json | tsv")],
        NO_FLAGS,
        GRAPH_FORMATS,
        Some("text"),
        reads,
        cmd_graph::deadends
    ),
    cmd!(
        "graph:unresolved",
        "Graph",
        "Links that match no file, with how many and which notes hold them",
        &[p("limit", "most links"), p("format", "text | json | tsv")],
        NO_FLAGS,
        GRAPH_FORMATS,
        Some("text"),
        reads,
        cmd_graph::unresolved
    ),
    // Structure
    cmd!(
        "outline",
        "Structure",
        "Headings of a file",
        &[FILE, PATH, p("format", "tree | md | json")],
        &[("total", "print only the count")],
        &["tree", "md", "json"],
        Some("tree"),
        reads,
        cmd_query::outline
    ),
    cmd!(
        "wordcount",
        "Structure",
        "Words and characters of a file",
        &[FILE, PATH],
        &[("words", "words only"), ("characters", "characters only")],
        NO_FORMATS,
        None,
        reads,
        cmd_query::wordcount
    ),
    // The running app (over the local socket, `ipc/`)
    cmd!(
        "status",
        "App",
        "Show whether Writer is running, its version and the open vaults",
        &[p("format", "text | json")],
        NO_FLAGS,
        &["text", "json"],
        Some("text"),
        reads,
        cmd_app::status
    ),
    cmd!(
        "open",
        "App",
        "Open a file in the vault's Writer window",
        &[
            FILE,
            PATH,
            p("line", "line to reveal (from 1)"),
            p("anchor", "heading slug to reveal")
        ],
        &[
            ("newtab", "open in a new tab"),
            ("launch", "start Writer first when it is not running")
        ],
        NO_FORMATS,
        None,
        writes,
        cmd_app::open
    ),
    cmd!(
        "reveal",
        "App",
        "Reveal a file or folder in the sidebar of the vault's Writer window",
        &[FILE, PATH],
        NO_FLAGS,
        NO_FORMATS,
        None,
        writes,
        cmd_app::reveal
    ),
    cmd!(
        "active",
        "App",
        "Show the active tab of the vault's Writer window: path, kind and line (never its text)",
        &[p("format", "text | json")],
        NO_FLAGS,
        &["text", "json"],
        Some("text"),
        reads,
        cmd_app::active
    ),
    // Skills
    cmd!(
        "skills:sync",
        "Skills",
        "Install or update the Writer-managed agent skills in this vault",
        NO_PARAMS,
        &[("check", "report what would change, write nothing")],
        NO_FORMATS,
        None,
        writes,
        cmd_skills::skills_sync
    ),
    cmd!(
        "skills:bundle",
        "Skills",
        "Print the folder and stamp of the skill bundle Writer hands to every agent chat",
        NO_PARAMS,
        NO_FLAGS,
        NO_FORMATS,
        None,
        reads,
        cmd_skills::skills_bundle
    ),
    // Meta
    cmd!(
        "mcp",
        "Meta",
        "Serve the commands as MCP tools on stdin and stdout, for an agent (one vault, from WRITER_VAULT or vault=; not a tool itself)",
        NO_PARAMS,
        NO_FLAGS,
        NO_FORMATS,
        None,
        reads,
        mcp::run
    ),
    cmd!(
        "tool",
        "Meta",
        "Run one tool of the agent with its arguments as a JSON object, for a backend plugin that serves it (one vault; not a tool itself)",
        &[
            req("name", "the tool's name, like skill_run"),
            req("session", "the backend's session id the call is made in (set by Writer's plugin; the app maps it to the chat)"),
            req("call", "the id of the tool call the plugin is running (set by Writer's plugin; the app serves it once, while it runs)"),
            reqj("arguments", "the tool's arguments as one JSON object, or - for standard input"),
        ],
        NO_FLAGS,
        NO_FORMATS,
        None,
        reads,
        mcp::run_tool
    ),
    cmd!(
        "shell_gate",
        "Meta",
        "Decide what to do with one shell command of the agent (allow, ask, deny, or the command to run instead) as JSON, for a backend plugin; not a tool itself",
        &[
            reqs("command", "the shell command, or - for standard input"),
            p(
                "cwd",
                "absolute directory the command starts in (the vault root when absent)"
            ),
        ],
        NO_FLAGS,
        NO_FORMATS,
        None,
        reads,
        super::shell_gate::run
    ),
    cmd!(
        "codemode_gate",
        "Meta",
        "Rewrite the literal shell calls of a codemode script (allow as written, or the script to run instead) as JSON, for a backend plugin; not a tool itself",
        &[
            reqs("code", "the codemode script, or - for standard input"),
            p(
                "cwd",
                "absolute directory the script's commands start in (the vault root when absent)"
            ),
        ],
        NO_FLAGS,
        NO_FORMATS,
        None,
        reads,
        super::shell_gate::codemode_run
    ),
    cmd!(
        "help",
        "Meta",
        "List commands, or show help for one",
        NO_PARAMS,
        NO_FLAGS,
        NO_FORMATS,
        None,
        reads,
        help
    ),
    cmd!(
        "version",
        "Meta",
        "Show the Writer version",
        NO_PARAMS,
        NO_FLAGS,
        NO_FORMATS,
        None,
        reads,
        version
    ),
];

/// Every command: the core table followed by the ones features contribute
/// (`features::Feature::cli_commands`). This, not `COMMANDS`, is what `find`, `help` and dispatch
/// read.
/// The commands a person can run in a shell: [`commands`] without the tools of the agent
/// (`CommandSpec::agent_only`, refused outside a chat). What `help` and the CLI skill's reference list.
pub fn shell_commands() -> impl Iterator<Item = &'static CommandSpec> {
    commands().filter(|c| !c.agent_only)
}

pub fn commands() -> impl Iterator<Item = &'static CommandSpec> {
    COMMANDS.iter().chain(crate::features::cli_commands())
}

pub fn find(name: &str) -> Option<&'static CommandSpec> {
    commands().find(|c| c.name == name)
}

/// Commands that were removed because a surviving one does the job (ADR 2026-11-19, prune the
/// CLI): the removed name and what to run instead. The one table; asking for a removed name exits
/// 2 and names the replacement, so old scripts and agents learn the new spelling. A name that is
/// still registered runs (the table only answers for names `find` does not know).
pub const REMOVED: &[(&str, &str)] = &[
    ("links", "graph:neighbors file=<name> direction=out depth=1"),
    ("backlinks", "graph:backlinks"),
    ("orphans", "graph:orphans incoming"),
    ("deadends", "graph:deadends"),
    ("unresolved", "graph:unresolved"),
    ("rename", "move file=<name> name=<new name>"),
    ("aliases", "property:read name=aliases"),
    (
        "task",
        "tasks to list, task:add, task:done or task:edit to change",
    ),
    ("excalidraw:connect", "excalidraw:add with edges"),
];

/// What replaces `name`, when it is a removed command.
pub fn removed(name: &str) -> Option<&'static str> {
    REMOVED.iter().find(|(n, _)| *n == name).map(|(_, r)| *r)
}

/// The error of a removed command.
pub fn removed_message(name: &str, replacement: &str) -> String {
    format!("{name} was removed: use {replacement}")
}

/// Every command grouped by its group name, in registry order (core and feature commands of one
/// group merge): what `help` and the skill reference print.
pub fn groups() -> Vec<(&'static str, Vec<&'static CommandSpec>)> {
    let mut out: Vec<(&'static str, Vec<&'static CommandSpec>)> = Vec::new();
    for c in shell_commands() {
        match out.iter_mut().find(|(g, _)| *g == c.group) {
            Some((_, list)) => list.push(c),
            None => out.push((c.group, vec![c])),
        }
    }
    out
}

/// Commands of the public Obsidian CLI that need a running Obsidian-style app
/// or features Writer does not have.
pub fn app_control(name: &str) -> bool {
    if find(name).is_some() {
        return false;
    }
    const EXACT: &[&str] = &[
        "search:open",
        "templates",
        "bookmarks",
        "bookmark",
        "diff",
        "history",
        "sync",
        "plugins",
        "themes",
        "snippets",
        "workspaces",
        "tabs",
        "web",
        "devtools",
        "eval",
        "commands",
        "hotkeys",
        "recents",
        "reload",
        "restart",
        "random",
        "unique",
        "daily",
        "workspace",
        "plugin",
        "theme",
        "snippet",
        "publish",
        "tab",
        "dev",
        "command",
        "hotkey",
        "template",
    ];
    const PREFIXES: &[&str] = &[
        "vault:",
        "daily:",
        "template:",
        "bookmark:",
        "history:",
        "sync:",
        "plugin:",
        "plugins:",
        "theme:",
        "themes:",
        "snippet:",
        "snippets:",
        "publish:",
        "workspace:",
        "tab:",
        "dev:",
        "hotkey:",
        "command:",
        "random:",
        "web:",
        "diff:",
        "unique:",
    ];
    EXACT.contains(&name) || PREFIXES.iter().any(|p| name.starts_with(p))
}

/// The help of a command as it is offered in `env` ([`CommandSpec::params_in`]).
pub fn help_for(spec: &CommandSpec, env: &super::Env) -> String {
    one_list(|| help_text(spec, env))
}

fn help_text(spec: &CommandSpec, env: &super::Env) -> String {
    let params: Vec<&ParamSpec> = spec.params_in(env).collect();
    let mut out = format!(
        "{}\n\nUsage: writer [vault=<name|id|path>] {}",
        spec.summary, spec.name
    );
    for p in &params {
        if p.required {
            out.push_str(&format!(" {}=<{}>", p.name, p.name));
        } else {
            out.push_str(&format!(" [{}=<{}>]", p.name, p.name));
        }
    }
    for (f, _) in spec.flags {
        out.push_str(&format!(" [{}]", super::args::flag_display(f)));
    }
    out.push('\n');
    if !params.is_empty() {
        out.push_str("\nParameters:\n");
        for p in &params {
            out.push_str(&format!(
                "  {:<10} {}{}\n",
                format!("{}=", p.name),
                p.desc,
                if p.required { " (required)" } else { "" }
            ));
        }
    }
    if !spec.flags.is_empty() {
        out.push_str("\nFlags:\n");
        for (f, d) in spec.flags {
            out.push_str(&format!("  {:<10} {d}\n", super::args::flag_display(f)));
        }
    }
    if let Some(d) = spec.default_format {
        out.push_str(&format!(
            "\nFormats: {} (default {d})\n",
            spec.formats.join(", ")
        ));
    }
    out.push_str("\nAdd --copy to copy the output to the clipboard.\n");
    out
}

fn help(ctx: &Ctx, args: &Args, _: &CommandSpec) -> Result<String, CliError> {
    match args.positional.as_slice() {
        [] => {
            let mut out = String::from(
                "Usage: writer [vault=<name|id|path>] <command> [param=value ...] [flag ...] [--copy]\n\nvault= must be the first argument; without it the vault containing the working directory is used.\nfile=<name> resolves like a wikilink; path=<path> is exact from the vault root.\n",
            );
            for (group, list) in groups() {
                out.push_str(&format!("\n{group}:\n"));
                for c in list {
                    out.push_str(&format!("  {:<16} {}\n", c.name, c.summary));
                }
            }
            out.push_str("\nRun `writer help <command>` for parameters and flags.\n");
            Ok(out)
        }
        [name] => match find(name) {
            Some(spec) => Ok(help_for(spec, ctx.env)),
            None if removed(name).is_some() => Err(CliError::Usage(removed_message(
                name,
                removed(name).unwrap_or_default(),
            ))),
            None if app_control(name) => Err(CliError::Usage(format!(
                "Not available in the Writer CLI: {name}"
            ))),
            None => Err(CliError::Usage(format!("unknown command \"{name}\""))),
        },
        _ => Err(CliError::Usage(
            "help takes at most one command name".into(),
        )),
    }
}

fn version(_: &Ctx, _: &Args, _: &CommandSpec) -> Result<String, CliError> {
    Ok(format!("writer {}\n", crate::writer_cli::VERSION))
}
