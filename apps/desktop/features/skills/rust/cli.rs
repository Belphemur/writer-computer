//! `writer skill_list`, `skill_create`, `skill_update` and `skill_run`: the agent's tools for
//! skills, written once. The MCP server serves every registry command as a tool (`cli::mcp`), so
//! they reach every backend with no wiring of their own. Tagged with the feature, so the CLI's one
//! gate answers "turned off" while `features.skills.enabled` (or the Agent's) is false, and no
//! tool is listed.
//!
//! The three that act do not act here. A skill is instructions every later chat follows, and a
//! script runs with what the skill declares, so each call goes to the running app over the socket
//! (`ipc.rs`, `write.rs`), which writes or runs only what the user approved on a card in the chat
//! (`review.rs`): the commands are `approves_in_app`, so no backend asks first and none can be in
//! a mode that skips the card. The agent cannot delete a skill or switch one off: there is no tool
//! for it, Settings is the user's.
//!
//! A result names secrets, never a value: this process has none, and the tools take names only.
//! What a call answers is an [`Outcome`] (`outcome.rs`): text for the model and one marker line
//! the card reads.

use super::ipc::{Reply, SkillRunArgs, WriteArgs};
use crate::agent::skills;
use crate::cli::args::Args;
use crate::cli::cmd_app;
use crate::cli::registry::{
    cmd, p, pj, pv, reqs, reqv, row, CommandSpec, Kind, ParamSpec, Show, NO_FLAGS, NO_FORMATS,
    NO_PARAMS,
};
use crate::cli::{CliError, Ctx, Env};
use crate::skills_spec::Severity;
use crate::skills_state;
use serde_json::{json, Value};

const FEATURE: Option<&str> = Some("skills");

const PLACE: ParamSpec = p(
    "place",
    "where the skill lives: vault (the default) or the vault-relative folder of a project",
);
const FILES: ParamSpec = pj(
    "files",
    "JSON object of the other files: a path under scripts/, references/ or assets/ to its whole text",
);
const SECRETS: ParamSpec = ParamSpec {
    show: Some(Show::SecretName),
    ..p(
        "secrets",
        "names of the secrets the script needs, separated by spaces, like JIRA_TOKEN: names only, never a value (the user types the values in Writer)",
    )
};

/// A skill's instructions: Markdown.
const MARKDOWN: Option<Show> = Some(Show::Code(Some("md")));

const PATHS: ParamSpec = ParamSpec {
    show: Some(Show::List),
    ..p(
    "paths",
    "folders of the user's home folder the script reads, one per line: the narrowest, like ~/.aws or ~/.aws/config, read-only unless the tool must write (add ` rw`). The user chooses on the card what is kept; never ~/.ssh or credential files (keys are secrets)",
)
};

const NETWORK: ParamSpec = p(
    "network",
    "online if the script needs the network, offline to take it away; left as it is when absent. Only the user's choice on the card is written; never edit SKILL.md for it. Online runs need Settings > Agent > Python > Network",
);

/// How long each run of the skill's scripts may take: `metadata.writer-timeout`, the one parser of
/// a run's timeout and its numbers (`pysandbox::DEFAULT_TIMEOUT_SECS`, `MAX_TIMEOUT_SECS`).
const RUN_TIMEOUT: ParamSpec = p(
    super::write::RUN_TIMEOUT,
    concat!(
        "seconds each run of the skill's scripts may take, default ",
        crate::pysandbox::default_timeout_secs!(),
        ", at most ",
        crate::pysandbox::max_timeout_secs!(),
        ": set it when a script needs longer, every skill_run then gets it; left as it is when absent. The user sees it on the card"
    ),
);

const CREATE_PARAMS: &[ParamSpec] = &[
    reqv("name", "the skill's name: lowercase letters, digits and single hyphens; it is the folder name"),
    reqv("description", "what the skill does and when to use it, at most 1024 characters: the line agents pick skills by"),
    ParamSpec {
        show: MARKDOWN,
        ..reqs("body", "the instructions (Markdown): when and how to run the script, short")
    },
    PLACE,
    FILES,
    SECRETS,
    PATHS,
    NETWORK,
    RUN_TIMEOUT,
];

const RUN_PARAMS: &[ParamSpec] = &[
    reqv("skill", "the name of the skill (skill_list shows them)"),
    reqv("script", "a Python file under that skill's scripts/, like scripts/run.py"),
    pj("args", "JSON list of strings: the script's command-line arguments, like [\"--dry-run\"]"),
    p("place", "vault, global or the project's folder, only when the skill's name is in more than one place"),
    ParamSpec { show: Some(Show::List), ..p("files", "vault files the script reads, only on a machine with no copy-on-write vault (the answer says so); otherwise the script starts at the vault root and sees all of it, so name nothing. Relative to the vault root, never your working directory (../ is refused)") },

];

/// Does the list served in `env` offer `code` (ADR 2026-12-16, section 3): the route of the one
/// predicate ([`super::write::python_route`]) from the settings' view, the only one a list has.
/// Asked once per list ([`crate::cli::registry::list_fact`]): every parameter and the note agree.
fn python_live(env: &Env) -> bool {
    crate::cli::registry::list_fact("skills.python-live", || {
        env.data_dir().is_ok_and(|dir| {
            let spawner = env.spawner();
            let offered = super::write::python_offered(&dir, |s| {
                let find = crate::cli::mcp::mcp_finder(env);
                let m = crate::pysandbox::Machine {
                    settings: s,
                    find: &find,
                    env: &[],
                    data_dir: &dir,
                    spawner: Some(&spawner),
                };
                crate::pysandbox::skill_code_runs(&m, || crate::pysandbox::sandbox_found(&find))
            });
            super::write::python_route(offered, true) == super::write::PythonRoute::Code
        })
    })
}

fn python_off(env: &Env) -> bool {
    !python_live(env)
}

/// `run_python`'s own `code` (one declaration, `cli/registry.rs`), optional here and offered only
/// while the sandbox is live: inline, `code=-` or `code=@<vault file>` on the shell route.
const CODE: ParamSpec = ParamSpec {
    required: false,
    shown: Some(python_live),
    ..crate::cli::registry::CODE
};

/// `run_python`'s own `timeout`, for `code`.
const TIMEOUT: ParamSpec = ParamSpec {
    shown: Some(python_live),
    ..crate::cli::registry::TIMEOUT
};

/// Exact text replacements, offered only while the sandbox is not live: JSON taken as written.
const EDITS: ParamSpec = ParamSpec {
    literal: true,
    shown: Some(python_off),
    ..p(
        "edits",
        "JSON list of exact text replacements, applied in order: [{\"file\":\"SKILL.md\",\"old\":\"exact text\",\"new\":\"replacement\",\"all\":false}]. file defaults to SKILL.md (its body only; the front matter changes through description, secrets, paths and network) or names an existing file under scripts/, references/ or assets/; old must be found exactly once unless all is true. A file in edits is not also given in body or files",
    )
};

const UPDATE_PARAMS: &[ParamSpec] = &[
    reqv("name", "the name of the skill to change"),
    PLACE,
    pv(
        "description",
        "the new description; left as it is when absent",
    ),
    // verbatim, not the standard-input one: that is `code`'s, as on `run_python`
    ParamSpec {
        show: MARKDOWN,
        ..pv("body", "the new instructions; left as they are when absent")
    },
    FILES,
    ParamSpec {
        show: Some(Show::SecretName),
        ..p(
            "secrets",
            "the new list of secret names, replacing the old; left as it is when absent",
        )
    },
    ParamSpec {
        show: Some(Show::List),
        ..p(
            "paths",
            "the new list of home folders, replacing the old; left as it is when absent. The user chooses on the card what is kept",
        )
    },
    NETWORK,
    RUN_TIMEOUT,
    CODE,
    TIMEOUT,
    EDITS,
];

/// What `skill_update`'s description adds in this environment: the one partial-change parameter it
/// offers (ADR 2026-12-16, section 3).
fn partial_note(env: &Env) -> String {
    if python_live(env) {
        "To change part of a skill, send code: a Python script run in Writer's sandbox with a private copy of the skill's folder (SKILL.md, scripts/, references/, assets/) as its working directory; the files it leaves there are the change the user reviews. Standard library only, no network, no vault, no secrets; a file it deletes stays. It is the only change of its call (no body or files with it). Use body or files for a new file or a whole rewrite".into()
    } else {
        "To change part of a file, send edits: exact text replacements, so you do not resend the whole text. Use body or files for a new file or a whole rewrite".into()
    }
}

pub static COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        feature: FEATURE,
        row: row(Kind::Other, "Listed skills", "Listing skills"),
        ..cmd!(
            "skill_list",
            "Skills",
            "List the skills of the vault, its projects and the home: name, place, whether it is on, its secrets by name and what the validator found. Check it before making a skill, and prefer updating one to a near-duplicate",
            NO_PARAMS,
            NO_FLAGS,
            NO_FORMATS,
            None,
            reads,
            skill_list
        )
    },
    CommandSpec {
        feature: FEATURE,
        approves_in_app: true,
        // only the agent's MCP server serves them: a shell is refused (the approval is a card in
        // the chat that owns the server)
        agent_only: true,
        row: row(Kind::Edit, "Created skill", "Creating skill").titled(&["name"]).counted("skill", "skills"),
        ..cmd!(
            "skill_create",
            "Skills",
            "Create a skill in .agents/skills of the vault or a project: SKILL.md plus optional scripts/, references/ and assets/ files. Validates first and writes nothing on a finding. The call shows the user the files in a card and waits for the answer: approved, the skill is written in that same call. If it says it is still waiting, do not call again: Writer writes it when they approve and tells you in a message. Put the work in a script and keep the instructions to when and how to run it. One call carries at most 256 KiB of files: create the skill with its first files and add the rest with skill_update calls. A script may import sibling files from its own scripts/ folder. Needs the Writer app",
            CREATE_PARAMS,
            NO_FLAGS,
            NO_FORMATS,
            None,
            writes,
            skill_create
        )
    },
    CommandSpec {
        feature: FEATURE,
        approves_in_app: true,
        // only the agent's MCP server serves them: a shell is refused (the approval is a card in
        // the chat that owns the server)
        agent_only: true,
        note: Some(partial_note),
        row: row(Kind::Edit, "Updated skill", "Updating skill").titled(&["name"]).counted("skill", "skills").reports(),
        ..cmd!(
            "skill_update",
            "Skills",
            "Change a skill that exists: its description, instructions, files, secret names or network. Everything else in its SKILL.md stays as it is. Validates first. The call shows the user the resulting files in a card and waits for the answer: approved, the change is written in that same call. If it says it is still waiting, do not call again: Writer writes it when they approve and tells you in a message. paths (folders of the home folder) are a request: the user chooses on the card what is kept. One call carries at most 256 KiB of files, so a large skill grows over several calls (files you leave out stay). A script may import sibling files from its own scripts/ folder. You cannot delete a skill or switch it off",
            UPDATE_PARAMS,
            NO_FLAGS,
            NO_FORMATS,
            None,
            writes,
            skill_update
        )
    },
    CommandSpec {
        feature: FEATURE,
        approves_in_app: true,
        // only the agent's MCP server serves them: a shell is refused (the approval is a card in
        // the chat that owns the server)
        agent_only: true,
        gate: Some(crate::cli::scripts_refused),
        row: row(Kind::Execute, "Ran skill", "Running skill").titled(&["skill", "script"]).counted("skill run", "skill runs").reports(),
        ..cmd!(
            "skill_run",
            "Skills",
            "Run a skill's Python script in Writer's sandbox: the one way to run a skill's scripts (the shell refuses them). The call shows the user the script and its arguments in a card and waits for the answer: approved, it runs in that same call and returns its output. If it says it is still waiting, do not call again: Writer runs it when they approve and tells you in a message. The skill's own declared secrets are used by name, never ones you name. A script may import sibling files from its own scripts/ folder, and reads the skill's other folders by a path relative to itself (an entry in scripts/ reads Path(__file__).parent.parent / 'references'; one nested deeper walks up to the folder that holds SKILL.md): the whole skill runs with it, and the script may change files in its own references/ and assets/ where its card says so (SKILL.md and scripts/ stay read-only). Only Python runs",
            RUN_PARAMS,
            NO_FLAGS,
            NO_FORMATS,
            None,
            writes,
            skill_run
        )
    },
];

/// The typed arguments a tool call forwards to the app: every field comes through `only`, so the
/// forwarded set is exactly `keys` (`ToolBinding.keys`).
fn write_args(tool: &str, args: &Args, keys: &[&str]) -> Result<WriteArgs, CliError> {
    let only = |key: &str| {
        keys.contains(&key)
            .then(|| args.get(key).map(str::to_string))
            .flatten()
    };
    let files = match only("files") {
        Some(raw) if !raw.trim().is_empty() => Some(
            serde_json::from_str::<std::collections::BTreeMap<String, String>>(&raw)
                .map_err(|_| CliError::fail("files= is a JSON object of path to text"))?,
        ),
        _ => None,
    };
    Ok(WriteArgs {
        tool: tool.to_string(),
        name: only("name"),
        description: only("description"),
        body: only("body"),
        place: only("place"),
        files,
        secrets: only("secrets"),
        paths: only("paths"),
        network: only("network"),
        run_timeout: only("run_timeout"),
        code: only("code"),
        timeout: only("timeout"),
        edits: only("edits"),
    })
}

fn from_app(ctx: &Ctx, cmd: &str, args: impl serde::Serialize) -> Result<Reply, CliError> {
    let root = ctx.root()?.canonicalize()?;
    cmd_app::call_app_typed(ctx, cmd, Some(&root), args).map_err(|e| match e {
        // a request over the socket's limit cannot be sent at all: say the limit for
        // this command (ADR 2026-12-12-...-write-limit), from the one constants, never literals
        CliError::Fail(m) if m.contains("too large") => CliError::fail(if cmd == "skills:run" {
            format!(
                "this run call is over the {} KiB one call to Writer can carry: reduce its arguments or its files list",
                crate::ipc::protocol::MAX_MESSAGE_BYTES / 1024
            )
        } else {
            format!(
                "this call is over the {} KiB of files Writer takes at once for a skill write: send the skill's files over several skill_update calls (what a call leaves out stays)",
                crate::skills_store::MAX_WRITE_CALL_BYTES / 1024
            )
        }),
        other => other,
    })
}

/// The names of `params`, in order: what a tool forwards is what it declares.
const fn names<const N: usize>(params: &[ParamSpec]) -> [&'static str; N] {
    let mut out = [""; N];
    let mut i = 0;
    while i < N {
        out[i] = params[i].name;
        i += 1;
    }
    out
}

const CREATE_NAMES: [&str; CREATE_PARAMS.len()] = names(CREATE_PARAMS);
const UPDATE_NAMES: [&str; UPDATE_PARAMS.len()] = names(UPDATE_PARAMS);

/// The arguments `skills:write` and `skills:run` forward, each its tool's declared parameters
/// (the socket commands' bindings in `ipc.rs` read the same lists, so the digest the app
/// recomputes follows what the CLI sends). `skill_create`'s:
pub(super) const WRITE_KEYS: &[&str] = &CREATE_NAMES;
/// `skill_update`'s: the write's, and the partial-change producers (ADR 2026-12-16) only an
/// update takes.
pub(super) const UPDATE_KEYS: &[&str] = &UPDATE_NAMES;
const RUN_NAMES: [&str; RUN_PARAMS.len()] = names(RUN_PARAMS);
/// `skill_run`'s.
pub(super) const RUN_KEYS: &[&str] = &RUN_NAMES;

fn write_tool(ctx: &Ctx, args: &Args, tool: &str) -> Result<String, CliError> {
    let keys = if tool == "skill_update" {
        UPDATE_KEYS
    } else {
        WRITE_KEYS
    };
    // a write answers its outcome, a line, or the report of an update's script that failed
    answered(from_app(
        ctx,
        "skills:write",
        write_args(tool, args, keys)?,
    )?)
}

/// The text of the app's answer, a failed one as a failed tool call (`Reply::rendered`, the one
/// rendering: a run's report ends with the app's marker, a failed one too).
fn answered(reply: Reply) -> Result<String, CliError> {
    match reply {
        Reply::Said { ok, text } => said(ok, text),
        reply => match reply.rendered() {
            (true, text) => Ok(text),
            (false, text) => Err(CliError::fail(text)),
        },
    }
}

/// The app's answer was a line (the user denied the review, stopped the turn, the chat ended).
fn said(ok: bool, text: String) -> Result<String, CliError> {
    if ok {
        Ok(format!("{text}\n"))
    } else {
        Err(CliError::fail(text))
    }
}

fn skill_create(ctx: &Ctx, args: &Args, _: &CommandSpec) -> Result<String, CliError> {
    write_tool(ctx, args, "skill_create")
}

fn skill_update(ctx: &Ctx, args: &Args, _: &CommandSpec) -> Result<String, CliError> {
    write_tool(ctx, args, "skill_update")
}

/// A run is the app's own (`skills:run`, in `ipc.rs`): it checks the approval, runs the script on
/// the Python feature's scope with the skill's own secrets, and answers the scrubbed report. This
/// side only forwards the call and renders the answer.
fn skill_run(ctx: &Ctx, args: &Args, _: &CommandSpec) -> Result<String, CliError> {
    let call = SkillRunArgs {
        skill: args.require("skill")?.to_string(),
        script: args.require("script")?.to_string(),
        args: args.get("args").map(str::to_string),
        place: args.get("place").map(str::to_string),
        files: args.get("files").map(str::to_string),
    };
    // a failed script is a failed tool call: the whole report is the error text
    answered(from_app(ctx, "skills:run", call)?)
}

fn skill_list(ctx: &Ctx, _: &Args, _: &CommandSpec) -> Result<String, CliError> {
    let root = ctx.root()?.canonicalize()?;
    let data_dir = ctx.env.data_dir().ok();
    let projects: Vec<String> = crate::agent::project::list(&root, false)
        .map(|v| v.into_iter().map(|p| p.info.path).collect())
        .unwrap_or_default();
    let switches = skills_state::read_switches(&root, data_dir.as_deref());
    let home = crate::plugin_env::home_dir();
    let found = skills::inventory(&root, &projects, home.as_deref(), None, &switches)
        .map_err(|e| CliError::fail(e.to_string()))?;
    let rows: Vec<Value> = found
        .iter()
        .map(|s| {
            let place = match (s.scope, &s.project) {
                ("project", Some(p)) => format!("project:{p}"),
                (scope, _) => scope.to_string(),
            };
            json!({
                "name": s.name,
                "place": place,
                "folder": s.dir,
                "on": s.enabled,
                "native": s.native,
                "agentMade": s.agent_made,
                "hasScripts": s.has_scripts,
                "secrets": s.secrets,
                "folders": s.folders,
                "findings": s.findings.iter().map(|f| json!({
                    "severity": if f.severity == Severity::Error { "error" } else { "hint" },
                    "message": f.message,
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    serde_json::to_string_pretty(&rows).map_err(|e| CliError::fail(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_commands_name_the_feature_and_the_ones_that_act_are_approved_in_the_app() {
        assert_eq!(COMMANDS.len(), 4);
        for c in COMMANDS {
            assert_eq!(c.feature, Some("skills"), "{}", c.name);
        }
        let by = |n: &str| COMMANDS.iter().find(|c| c.name == n).unwrap();
        assert!(!by("skill_list").writes && !by("skill_list").approves_in_app);
        for n in ["skill_create", "skill_update", "skill_run"] {
            // a write for read-only roles and Plan mode, but no backend card: the app's card is it
            assert!(by(n).writes && by(n).approves_in_app, "{n}");
            assert!(by(n).agent_only, "{n}: not from a shell");
            assert!(!by(n).destructive, "{n}: the backend never asks");
        }
    }

    #[test]
    fn no_description_tells_the_agent_to_repeat_a_call_for_the_approval() {
        for c in crate::cli::registry::commands().filter(|c| c.approves_in_app) {
            assert!(!c.summary.contains("repeated"), "{}", c.name);
            for (at, _) in c.summary.match_indices("call again") {
                assert!(
                    c.summary[..at].ends_with("not "),
                    "{}: call again, not negated",
                    c.name
                );
            }
        }
    }

    #[test]
    fn create_and_update_take_the_network_as_text_the_app_forwards() {
        // `online` / `offline` (an update needs a way to take it away, which a flag cannot say), so
        // it is a text parameter on both and forwarded like `paths`
        for n in ["skill_create", "skill_update"] {
            let c = COMMANDS.iter().find(|c| c.name == n).unwrap();
            let net = c.params.iter().find(|p| p.name == "network").unwrap();
            assert!(!net.required, "{n}");
            assert!(net.desc.contains("never edit SKILL.md"), "{n}");
            assert!(c.flags.iter().all(|f| f.0 != "network"), "{n}");
        }
        let a = Args::new(vec![("name", "x"), ("network", "online")], vec![]);
        assert_eq!(
            write_args("skill_create", &a, WRITE_KEYS)
                .unwrap()
                .network
                .as_deref(),
            Some("online")
        );
    }

    /// The summaries are literals (a `&'static str`), so a test holds them to the one constant
    /// (ADR 2026-12-12-...-write-limit): the limit and the module rule cannot drift from the store.
    #[test]
    fn the_descriptions_state_the_one_call_limit_and_the_module_rule() {
        let kib = crate::skills_store::MAX_WRITE_CALL_BYTES / 1024;
        let by = |n: &str| COMMANDS.iter().find(|c| c.name == n).unwrap();
        for n in ["skill_create", "skill_update"] {
            assert!(by(n).summary.contains(&format!("{kib} KiB")), "{n}");
            assert!(!by(n).summary.contains("64 KiB"), "{n}");
        }
        for n in ["skill_create", "skill_update", "skill_run"] {
            assert!(
                by(n)
                    .summary
                    .contains("import sibling files from its own scripts/ folder"),
                "{n}"
            );
        }
        // ADR 2026-12-12 addendum 2026-12-15: a run reads its skill's data relative to itself
        assert!(by("skill_run").summary.contains("relative to itself"));
    }

    /// ADR 2026-12-16: the update's Python is `run_python`'s own `code` and `timeout` (one
    /// declaration), made optional and offered only while the sandbox is live.
    #[test]
    fn code_and_timeout_are_run_pythons_own_parameters() {
        let param = |cmd: &str, name: &str| {
            crate::cli::registry::find(cmd)
                .unwrap()
                .params
                .iter()
                .find(|p| p.name == name)
                .unwrap()
        };
        for name in ["code", "timeout"] {
            let (mine, theirs) = (param("skill_update", name), param("run_python", name));
            assert_eq!(
                (mine.desc, mine.verbatim, mine.literal, mine.stdin),
                (theirs.desc, theirs.verbatim, theirs.literal, theirs.stdin),
                "{name}"
            );
            assert!(!mine.required && mine.shown.is_some(), "{name}");
        }
        let edits = param("skill_update", "edits");
        assert!(edits.literal && !edits.verbatim && edits.shown.is_some());
        // skill_create forwards neither
        for k in ["code", "edits", "timeout"] {
            assert!(!WRITE_KEYS.contains(&k) && UPDATE_KEYS.contains(&k), "{k}");
        }
    }

    fn set_python(dir: &std::path::Path, on: bool) {
        let mut s = crate::config::Settings::new(dir.to_path_buf()).unwrap();
        s.set_global(
            "features.python.enabled",
            crate::config::ConfigValue::Bool(on),
        )
        .unwrap();
    }

    fn env_with_python(on: bool) -> (tempfile::TempDir, crate::cli::Env) {
        let dir = tempfile::tempdir().unwrap();
        set_python(dir.path(), on);
        let mut env = crate::cli::Env::system();
        env.app_data_dir = Some(dir.path().to_path_buf());
        (dir, env)
    }

    fn offered(env: &crate::cli::Env) -> (Vec<String>, String, String) {
        let spec = COMMANDS.iter().find(|c| c.name == "skill_update").unwrap();
        let schema = crate::cli::mcp::input_schema(spec, env);
        let mut keys: Vec<String> = schema["properties"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        keys.sort();
        (
            keys,
            crate::cli::registry::help_for(spec, env),
            crate::cli::mcp::description(spec, env),
        )
    }

    /// One route at a time (ADR 2026-12-16, section 3): the tool schema, the help and the summary
    /// carry `code` while the sandbox is live and `edits` while it is not; `body` and `files` in
    /// both. The live state needs a sandbox and python3 on this machine (skipped otherwise).
    #[test]
    fn the_list_the_help_and_the_summary_carry_only_the_live_partial_change() {
        let (_d, off) = env_with_python(false);
        let (keys, help, summary) = offered(&off);
        assert!(keys.contains(&"edits".to_string()), "{keys:?}");
        assert!(
            !keys.iter().any(|k| k == "code" || k == "timeout"),
            "{keys:?}"
        );
        assert!(help.contains("edits=") && !help.contains("code="), "{help}");
        assert!(
            summary.contains("send edits") && !summary.contains("code"),
            "{summary}"
        );
        for k in ["body", "files"] {
            assert!(keys.contains(&k.to_string()), "{k}");
        }
        let (_d2, on) = env_with_python(true);
        if !python_live(&on) {
            eprintln!("skipped: no sandbox or no python3 here, so the live list cannot be shown");
            return;
        }
        let (keys, help, summary) = offered(&on);
        assert!(keys.contains(&"code".to_string()) && keys.contains(&"timeout".to_string()));
        assert!(!keys.contains(&"edits".to_string()), "{keys:?}");
        assert!(help.contains("code=") && !help.contains("edits="), "{help}");
        assert!(
            summary.contains("send code") && !summary.contains("edits"),
            "{summary}"
        );
        // a switch changes the next list, in the same data dir
        set_python(_d2.path(), false);
        let (keys_after, _, _) = offered(&on);
        assert!(keys_after.contains(&"edits".to_string()), "{keys_after:?}");
        assert!(!keys_after.contains(&"code".to_string()), "{keys_after:?}");
    }

    /// R1: a blank `files` is dropped on both sides: `write_args` maps it to `None` (the request
    /// omits the key) and the tool input's `files: ""` or whitespace digests like that request.
    #[test]
    fn blank_files_is_dropped_by_write_args_and_digests_like_the_request() {
        use crate::ipc::call_digest::{digest_of_input, digest_of_request, digest_of_tool_input};
        use crate::ipc::protocol;
        let binding = crate::ipc::call_digest::binding_for_tool("skill_update").unwrap();
        let registry = crate::ipc::registry::Registry::new(crate::features::ipc_commands());
        let desc = registry.find("skills:write").unwrap().descriptor();
        for raw in ["", "   "] {
            let a = Args::new(vec![("name", "demo"), ("files", raw)], vec![]);
            let args = write_args("skill_update", &a, UPDATE_KEYS).unwrap();
            assert!(args.files.is_none(), "{raw:?}");
            let wire = protocol::to_wire(&args).unwrap();
            let (tool, from_request) = digest_of_request(desc, &wire).unwrap();
            assert_eq!(tool, "skill_update");
            let input = json!({"tool": "skill_update", "name": "demo", "files": raw});
            assert_eq!(from_request, digest_of_input(binding, &input), "{raw:?}");
            assert_eq!(
                digest_of_tool_input("skill_update", &input),
                Some(from_request),
                "{raw:?}"
            );
        }
    }

    /// Every key a tool's binding names is forwarded by `write_args` and reaches the wire map:
    /// the hand-written literal and the key table cannot drift apart silently.
    #[test]
    fn write_args_forwards_every_key_its_binding_names() {
        use crate::ipc::protocol;
        for (tool, keys) in [("skill_create", WRITE_KEYS), ("skill_update", UPDATE_KEYS)] {
            for key in keys {
                let marker = format!("value-for-{key}");
                let value: &str = if *key == "files" {
                    "{\"a.txt\":\"x\"}"
                } else {
                    &marker
                };
                let a = Args::new(vec![(*key, value)], vec![]);
                let wire = protocol::to_wire(&write_args(tool, &a, keys).unwrap()).unwrap();
                let rmpv::Value::Map(entries) = wire else {
                    panic!("{tool} {key}: WriteArgs is a named map");
                };
                let carried = entries
                    .iter()
                    .find(|(k, _)| k.as_str() == Some(*key))
                    .unwrap_or_else(|| panic!("{tool} {key}: not on the wire"));
                if *key == "files" {
                    assert!(matches!(carried.1, rmpv::Value::Map(_)), "{tool} {key}");
                } else {
                    assert_eq!(carried.1.as_str(), Some(value), "{tool} {key}");
                }
            }
        }
    }

    /// The fields of `WriteArgs` (besides `tool`) are exactly the `skill_update` binding's keys,
    /// so a key added to one without the other fails here.
    #[test]
    fn write_args_fields_match_update_keys() {
        use crate::ipc::protocol;
        let all = WriteArgs {
            tool: "skill_update".into(),
            name: Some("n".into()),
            description: Some("d".into()),
            body: Some("b".into()),
            place: Some("vault".into()),
            files: Some(std::collections::BTreeMap::new()),
            secrets: Some("S".into()),
            paths: Some("~".into()),
            network: Some("online".into()),
            run_timeout: Some("30".into()),
            code: Some("print(1)".into()),
            timeout: Some("30".into()),
            edits: Some("[]".into()),
        };
        let rmpv::Value::Map(entries) = protocol::to_wire(&all).unwrap() else {
            panic!("WriteArgs is a named map");
        };
        let mut fields: Vec<&str> = entries
            .iter()
            .filter_map(|(k, _)| k.as_str())
            .filter(|k| *k != "tool")
            .collect();
        fields.sort_unstable();
        let mut keys = UPDATE_KEYS.to_vec();
        keys.sort_unstable();
        assert_eq!(fields, keys);
    }

    #[test]
    fn a_call_forwards_only_the_arguments_it_names() {
        let a = Args::new(
            vec![
                ("name", "x"),
                ("description", "d"),
                ("body", "b"),
                ("place", "vault"),
                ("files", "{\"a.txt\":\"x\"}"),
                ("secrets", "S"),
                ("paths", "~"),
                ("network", "online"),
                ("run_timeout", "30"),
                ("code", "print(1)"),
                ("timeout", "30"),
                ("edits", "[]"),
                ("other", "ignored"),
            ],
            vec![],
        );
        let m = write_args("skill_create", &a, WRITE_KEYS).unwrap();
        assert_eq!(m.tool, "skill_create");
        assert_eq!(m.name.as_deref(), Some("x"));
        assert_eq!(m.description.as_deref(), Some("d"));
        assert_eq!(m.body.as_deref(), Some("b"));
        assert_eq!(m.place.as_deref(), Some("vault"));
        assert_eq!(
            m.files
                .as_ref()
                .and_then(|f| f.get("a.txt"))
                .map(String::as_str),
            Some("x")
        );
        assert_eq!(m.secrets.as_deref(), Some("S"));
        assert_eq!(m.paths.as_deref(), Some("~"));
        assert_eq!(m.network.as_deref(), Some("online"));
        assert_eq!(m.run_timeout.as_deref(), Some("30"));
        // the create binding does not name the update-only partial-change keys
        assert!(m.code.is_none() && m.timeout.is_none() && m.edits.is_none());
        // a key not in `keys` is not forwarded even when the call carries it
        let m = write_args("skill_create", &a, &["name"]).unwrap();
        assert_eq!(m.name.as_deref(), Some("x"));
        assert!(
            m.description.is_none()
                && m.body.is_none()
                && m.place.is_none()
                && m.files.is_none()
                && m.secrets.is_none()
                && m.paths.is_none()
                && m.network.is_none()
                && m.run_timeout.is_none()
                && m.code.is_none()
                && m.timeout.is_none()
                && m.edits.is_none()
        );
    }
}
