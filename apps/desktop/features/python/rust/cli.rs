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
use crate::cli::registry::{cmd, p, reqv, CommandSpec, NO_FLAGS, NO_FORMATS};
use crate::cli::{CliError, Ctx, Env};
use crate::features::scope::Spawner;
use crate::pysandbox::{self, Context, Limits, Request, Settings};
use std::path::{Path, PathBuf};
use std::time::Duration;

const FEATURE: Option<&str> = Some("python");

const ONLINE: &str = "run_python_online";

const PARAMS: &[crate::cli::registry::ParamSpec] = &[
    reqv("code", "the script: a whole program, print what you need to see"),
    p("dependencies", "packages, one per line, installed with uv before the run (numpy>=1.26); needs uv"),
    p("files", "vault-relative files or folders the script may read, one per line; they appear read-only under vault/ in its working directory"),
    p("timeout", "seconds the script may run, default 30, at most 300"),
];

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
        gate: Some(online_gate),
        ..cmd!(
            "run_python_online",
            "Python",
            "Like run_python, with network access, for HTTP and downloads (urllib, or requests via dependencies): prefer it to shell curl. Asks the user each time, because a script that can read listed files and reach the network can send them out. Off unless the user enabled it in settings; not on Linux yet",
            PARAMS,
            NO_FLAGS,
            NO_FORMATS,
            None,
            writes,
            run_python
        )
    },
];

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
    use crate::config::{read_global_bool, read_global_string};
    Settings {
        binary: read_global_string(data_dir, "agent.python.binary")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from),
        network: read_global_bool(data_dir, "agent.python.network").unwrap_or(false),
    }
}

/// `timeout=` in seconds: absent is the default; anything else is a whole number in range.
pub(super) fn timeout(text: Option<&str>) -> Result<Duration, CliError> {
    let secs = match text {
        None => pysandbox::DEFAULT_TIMEOUT_SECS,
        Some(t) => t
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|s| (1..=pysandbox::MAX_TIMEOUT_SECS).contains(s))
            .ok_or_else(|| {
                CliError::Usage(format!(
                    "timeout= is a number of seconds from 1 to {}",
                    pysandbox::MAX_TIMEOUT_SECS
                ))
            })?,
    };
    Ok(Duration::from_secs(secs))
}

fn run_python(ctx: &Ctx, args: &Args, spec: &CommandSpec) -> Result<String, CliError> {
    let code = args.require("code")?;
    if code.trim().is_empty() {
        return Err(CliError::Usage("code= is empty".into()));
    }
    let request = Request {
        code: code.to_string(),
        dependencies: args.get("dependencies").unwrap_or("").to_string(),
        files: args
            .get("files")
            .map(crate::pysandbox::file_list)
            .unwrap_or_default(),
        timeout: timeout(args.get("timeout"))?,
    };
    let data_dir = ctx.env.data_dir()?;
    let vault_root = ctx.root()?.canonicalize()?;
    let find = |name: &str| crate::plugin_env::which(name).ok().flatten();
    let sandbox = pysandbox::host(crate::platform::Os::current(), &find)
        .map_err(|e| CliError::fail(e.to_string()))?;
    // the agent's child environment (secrets stripped); the run keeps a few names of it
    let env = crate::agent::env::child_env(
        crate::host_env::vars_utf8().into_iter(),
        &crate::plugin_env::login_path(),
        None,
    );
    // the offline tool never has the network, whatever the setting says; the online one is only
    // served while the setting is on (`online_gate`)
    let mut settings = settings(&data_dir);
    settings.network = spec.name == ONLINE;
    let spawner = Spawner::detached();
    let run = Context {
        settings,
        data_dir,
        vault_root,
        env,
        find: &find,
        sandbox: sandbox.as_ref(),
        spawner: &spawner,
        limits: Limits::default(),
    };
    let report = pysandbox::run(&run, &request).map_err(|e| CliError::fail(e.to_string()))?;
    if report.succeeded() {
        Ok(report.render())
    } else {
        // a failed script is a failed tool call: the whole report is the error text
        Err(CliError::fail(report.render()))
    }
}
