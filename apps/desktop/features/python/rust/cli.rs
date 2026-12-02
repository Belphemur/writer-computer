//! `writer run_python`: the one tool, written once. The MCP server serves every registry command
//! as a tool (`cli::mcp`), so this command is `run_python` for every agent backend; run by hand it
//! is the same sandboxed run. `run_python` is declared as a read: the sandbox leaves the vault, the network and the
//! home folder out of reach, so a call needs no permission prompt in any mode (ADR 2026-11-30).
//! Tagged with the feature, so the CLI's one gate answers "turned off" while
//! `features.python.enabled` is false and the tool is not listed.
//!
//! `run_python_online` is the same run with the network on, a write so every call asks, and
//! refused while `agent.python.network` is off.
//!
//! This is the glue (parameters, settings, environment); the run is `crate::pysandbox`.

use crate::cli::args::Args;
use crate::cli::registry::{cmd, p, req, reqv, CommandSpec, NO_FLAGS, NO_FORMATS, NO_PARAMS};
use crate::cli::{CliError, Ctx, Env};
use crate::pysandbox::{self, Request, Settings};
use std::path::Path;

const FEATURE: Option<&str> = Some("python");

const ONLINE: &str = "run_python_online";

type Param = crate::cli::registry::ParamSpec;

const CODE: Param = reqv(
    "code",
    "the script: a whole program, print what you need to see",
);
const DEPENDENCIES: Param = p(
    "dependencies",
    "packages, one per line, installed with uv before the run (numpy>=1.26); needs uv",
);
const FILES: Param = p("files", "vault-relative files or folders the script may read, one per line; they appear read-only under vault/ in its working directory");
const TIMEOUT: Param = p(
    "timeout",
    "seconds the script may run, default 30, at most 300",
);
/// The online tool's only: an offline script has no network to use a key on.
const SECRETS: Param = p(
    "secrets",
    concat!(
        "names of secrets the user stored in Writer and granted to the agent, one per line (JIRA_TOKEN). ",
        crate::never_sees!(),
        " Writer puts the value in this run's environment (os.environ[\"JIRA_TOKEN\"]) and replaces it with [JIRA_TOKEN] in the output. Use list_secrets for the names. The first call asks the user and comes back waiting; call again with the same arguments after they answer"
    ),
);

const PARAMS: &[Param] = &[CODE, DEPENDENCIES, FILES, TIMEOUT];
const ONLINE_PARAMS: &[Param] = &[CODE, DEPENDENCIES, FILES, TIMEOUT, SECRETS];

/// Two tools over one engine: the permission layers decide by tool name, never by argument, so
/// "needs the network" has to be a tool of its own. Offline is a read (no prompt in any mode);
/// online is a write (asks on every call).
pub static COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        feature: FEATURE,
        ..cmd!(
            "run_python",
            "Python",
            "Run a Python script in a sandbox and return its exit code, stdout and stderr: no network, reads only the vault files listed in files, writes only a temporary folder deleted afterwards. Prefer it to shell commands for calculations and data work",
            PARAMS,
            NO_FLAGS,
            NO_FORMATS,
            None,
            reads,
            run_python
        )
    },
    CommandSpec {
        feature: FEATURE,
        open_world: true,
        secret_param: Some("secrets"),
        gate: Some(online_gate),
        ..cmd!(
            "run_python_online",
            "Python",
            concat!("Like run_python, with network access, for HTTP and downloads (urllib, or requests via dependencies): prefer it to shell curl. Asks the user each time, because a script that can read listed files and reach the network can send them out. Takes secrets by name: ", crate::never_sees!(), " Off unless the user enabled it in settings; not on Linux yet"),
            ONLINE_PARAMS,
            NO_FLAGS,
            NO_FORMATS,
            None,
            writes,
            run_python
        )
    },
    // Tools only `writer mcp` serves, and only while the Python sandbox can run: a shell cannot
    // call them (`mcp_only`), and they open nothing but a card in the chat that owns the server.
    CommandSpec {
        feature: FEATURE,
        mcp_only: true,
        gate: Some(sandbox_gate),
        ..cmd!(
            "list_secrets",
            "Python",
            concat!("List the names of the secrets the user stored in Writer and granted to the agent, with the ones already approved for this project marked. ", crate::never_sees!(), " (secrets=NAME)"),
            NO_PARAMS,
            NO_FLAGS,
            NO_FORMATS,
            None,
            reads,
            list_secrets
        )
    },
    CommandSpec {
        feature: FEATURE,
        mcp_only: true,
        gate: Some(sandbox_gate),
        ..cmd!(
            "ask_user_for_secret",
            "Python",
            concat!("Asks the user to store a secret in Writer under NAME. ", crate::never_sees!(), " Returns at once; stop and wait for the user's answer, which you get with their next message. Never ask for a value in chat, and never read key files"),
            ASK_PARAMS,
            NO_FLAGS,
            NO_FORMATS,
            None,
            reads,
            ask_user_for_secret
        )
    },
];

/// What every tool that names a secret tells the model, said the same way each time
/// (`crate::never_sees!`, also in the descriptions above and pinned in the skill by a test).
const NEVER_SEES: &str = crate::never_sees!();

const ASK_PARAMS: &[Param] = &[
    req("name", "the secret's name, like JIRA_TOKEN: capitals, digits and underscores, starting with a letter"),
    req("reason", "one or two sentences the user reads: what the script does with it"),
    p("hint", "where the user gets it, such as Atlassian > Account settings > API tokens"),
];

/// The secrets tools are served while the Python sandbox can run: the same test as the agent's
/// guidance, looked up over this process's own PATH (a login shell is never started here).
fn sandbox_gate(env: &Env) -> Option<String> {
    let live = env
        .data_dir()
        .is_ok_and(|dir| super::guidance::live(&dir, &crate::cli::mcp::mcp_finder()));
    (!live).then(|| "the Python sandbox is not available, so there are no secrets tools".into())
}

/// The chat this server belongs to, given by Writer's wiring (`mcp chat=<id>`). A shared server
/// (OpenCode) has none: the app tells the asking chat by its running turn.
fn chat_of(ctx: &Ctx) -> Option<String> {
    ctx.env.mcp.get().and_then(|m| m.chat.clone())
}

/// The arguments of a request of the secrets tools, with the chat when there is one.
fn with_chat(
    ctx: &Ctx,
    mut call: serde_json::Map<String, serde_json::Value>,
) -> serde_json::Map<String, serde_json::Value> {
    if let Some(chat) = chat_of(ctx) {
        call.insert("chat".into(), serde_json::json!(chat));
    }
    call
}

fn to_app(
    ctx: &Ctx,
    command: &str,
    args: serde_json::Map<String, serde_json::Value>,
) -> Result<serde_json::Value, CliError> {
    match crate::cli::cmd_app::call_app(ctx, command, Some(ctx.root()?), args) {
        Err(CliError::NotRunning) => Err(CliError::fail("Writer is not running")),
        other => other,
    }
}

fn list_secrets(ctx: &Ctx, _: &Args, _: &CommandSpec) -> Result<String, CliError> {
    let answer = to_app(
        ctx,
        super::ipc::LIST,
        with_chat(ctx, serde_json::Map::new()),
    )?;
    let rows = answer
        .get("secrets")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    if rows.is_empty() {
        return Ok(format!(
            "No secret is granted to the agent. {NEVER_SEES} Use ask_user_for_secret to ask the user to add one\n"
        ));
    }
    let mut out = format!("{NEVER_SEES}\n");
    for r in rows {
        let approved = r.get("approved").and_then(serde_json::Value::as_bool) == Some(true);
        out.push_str(&format!(
            "{}{}\n",
            r.get("name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or(""),
            if approved {
                " (approved for this project)"
            } else {
                ""
            }
        ));
    }
    Ok(out)
}

fn ask_user_for_secret(ctx: &Ctx, args: &Args, _: &CommandSpec) -> Result<String, CliError> {
    let name = args.require("name")?.trim().to_string();
    let mut call = with_chat(ctx, serde_json::Map::new());
    call.insert("name".into(), serde_json::json!(name));
    call.insert("reason".into(), serde_json::json!(args.require("reason")?));
    if let Some(h) = args.get("hint") {
        call.insert("hint".into(), serde_json::json!(h));
    }
    to_app(ctx, super::ipc::ASK, call)?;
    Ok(format!(
        "Asked the user to add `{name}`; wait for their answer.\n"
    ))
}

/// Why `run_python_online` is not available: not on Linux (its sandboxes cannot keep a script from
/// localhost and the host's local sockets while the network is on, ADR 2026-11-30), and not while
/// the person has not turned it on. Not available means not served as a tool at all. Also what the
/// agent's guidance asks (`guidance.rs`), so the instruction names the tool only while it is served.
pub(super) fn online_refusal(os: crate::platform::Os, network_on: bool) -> Option<String> {
    if os == crate::platform::Os::Linux {
        return Some("run_python_online is not available on Linux yet: its sandbox cannot keep a script from localhost and the host's local sockets while the network is on. Use run_python".into());
    }
    (!network_on).then(|| "run_python_online is off: the user can turn on Python online runs in Writer's settings (Agent). Use run_python for work that needs no network".into())
}

fn online_gate(env: &Env) -> Option<String> {
    let on = env.data_dir().is_ok_and(|dir| settings(&dir).network);
    online_refusal(crate::platform::Os::current(), on)
}

/// `agent.python.*` from the global config file in `data_dir` (the CLI reads it like the other
/// features' settings; the app writes it).
pub(super) fn settings(data_dir: &Path) -> Settings {
    pysandbox::settings_from_config(data_dir)
}

fn run_python(ctx: &Ctx, args: &Args, spec: &CommandSpec) -> Result<String, CliError> {
    let code = args.require("code")?;
    if code.trim().is_empty() {
        return Err(CliError::Usage("code= is empty".into()));
    }
    // the offline tool has no `secrets` parameter, so `validate` already refused it by name
    let names = secret_names(args, spec)?;
    // validated here too, so a bad value fails before the app is asked
    let timeout = pysandbox::parse_timeout(args.get("timeout")).map_err(CliError::Usage)?;
    if !names.is_empty() {
        return run_in_app(ctx, args, &names);
    }
    let request = Request {
        code: code.to_string(),
        dependencies: args.get("dependencies").unwrap_or("").to_string(),
        files: args
            .get("files")
            .map(crate::pysandbox::file_list)
            .unwrap_or_default(),
        timeout,
        secrets: Vec::new(),
    };
    let engine = pysandbox::Engine::system(ctx.env.data_dir()?)
        .map_err(|e| CliError::fail(e.to_string()))?;
    // the offline tool never has the network, whatever the setting says; the online one is only
    // served while the setting is on (`online_gate`)
    let report = engine
        .run(
            ctx.root()?.canonicalize()?,
            &request,
            spec.name == ONLINE,
            None,
            &crate::features::scope::Spawner::detached(),
        )
        .map_err(|e| CliError::fail(e.to_string()))?;
    render(report.succeeded(), report.render())
}

/// A failed script is a failed tool call: the whole report is the error text.
fn render(ok: bool, text: String) -> Result<String, CliError> {
    if ok {
        Ok(text)
    } else {
        Err(CliError::fail(text))
    }
}

/// The secret names an online call asks for (empty for any other call), checked here before the
/// app is asked anything.
fn secret_names(args: &Args, spec: &CommandSpec) -> Result<Vec<String>, CliError> {
    match spec.secret_param {
        Some(param) => crate::pysandbox::secrets::parse_names(args.get(param).unwrap_or(""))
            .map_err(CliError::Usage),
        None => Ok(Vec::new()),
    }
}

/// A call that names secrets runs in the running Writer app, never here: this process cannot read
/// the Keychain and is never handed a value. It sends the call (script, dependencies, files, timeout,
/// secret names) and gets back the scrubbed report. The app grants, shows the user what will run,
/// reads the Keychain and runs the sandbox; without the user's approval of this exact call it
/// answers at once that it is waiting, and nothing runs.
fn run_in_app(ctx: &Ctx, args: &Args, names: &[String]) -> Result<String, CliError> {
    let mut call = with_chat(ctx, serde_json::Map::new());
    for key in ["code", "dependencies", "files", "timeout"] {
        if let Some(v) = args.get(key) {
            call.insert(key.into(), serde_json::json!(v));
        }
    }
    call.insert("secrets".into(), serde_json::json!(names.join("\n")));
    let answer = match crate::cli::cmd_app::call_app(ctx, super::ipc::RUN_ONLINE, Some(ctx.root()?), call) {
        Ok(a) => a,
        Err(CliError::NotRunning) => {
            return Err(CliError::fail(
                "run_python_online was not run: a run that uses secrets runs in the Writer app, which is not running",
            ))
        }
        Err(e) => return Err(e),
    };
    let text = answer
        .get("text")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_string();
    render(
        answer.get("ok").and_then(serde_json::Value::as_bool) == Some(true),
        text,
    )
}
