//! What the python feature tells every agent (ADR 2026-12-01, `crate::features::guidance`): use
//! `run_python` instead of the shell's `python`, and deny those shell commands unless the person
//! lets the shell keep them (`agent.python.shell`). Said once here, delivered by the core to the
//! Writer system block, the MCP `initialize` answer and each backend's permission rules.
//!
//! Promised only when the tool can run: the sandbox and a runtime are found. HTTP through
//! `run_python` (`online=true`) is named, and `curl` and `wget` denied, only while the network is
//! available (the setting is on, not Linux).

use super::cli;
use crate::features::guidance::{Finder, Guidance};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// The setting's value that lets the shell keep its Python (default: blocked).
const SHELL_ALLOWED: &str = "allowed";

pub(super) const RUN: &str = "Use the `run_python` tool (Writer's sandbox) for Python, calculations and data work, not python, pip, uv or uvx in the shell.";
/// For the shell route (`Guidance::shell_route`): the tool as the shell takes it, its form coming
/// from the registry through the route note.
pub(super) const SHELL_ROUTE: &str = "If `run_python` is not offered as a tool, call it as `writer run_python`, never python, pip, uv or uvx.";
/// Outside the vault nothing is visible until named (ADR 2026-12-04); the `files=` description
/// carries the rest, and the secrets are taught by their own tool.
pub(super) const PATHS: &str = "`files=`: vault-relative; `~/` outside it.";
pub(super) const ONLINE: &str = "For HTTP use `run_python` with `online=true`, not curl or wget.";

/// The shell commands `run_python` replaces.
pub(super) const SHELL_PYTHON: &[&str] = &["python", "python3", "pip", "pip3", "uv run", "uvx"];
/// The ones `run_python online=true` replaces, denied only while the network is available.
pub(super) const SHELL_ONLINE: &[&str] = &["curl", "wget"];

/// What decides the guidance.
pub(super) struct Facts {
    /// `run_python` can run (`pysandbox::available`).
    pub available: bool,
    /// `run_python` may have the network (`cli::online_refusal` has no reason).
    pub online: bool,
    /// `agent.python.shell` is `allowed`.
    pub shell_allowed: bool,
}

/// A sentence about `run_python` as the shell route says it: the tool becomes the command.
fn as_command(line: &str) -> String {
    let command = format!("`{}`", crate::agent::tool_route::command_name("run_python"));
    line.replace("`run_python` tool", &format!("{command} command"))
        .replace("`run_python`", &command)
}

pub(super) fn guidance(f: &Facts) -> Option<Guidance> {
    if !f.available {
        return None;
    }
    let mut instructions = vec![RUN.to_string(), PATHS.to_string()];
    let mut replaced: Vec<&str> = SHELL_PYTHON.to_vec();
    if f.online {
        instructions.push(ONLINE.to_string());
        replaced.extend(SHELL_ONLINE);
    }
    let shell_instructions = instructions.iter().map(|l| as_command(l)).collect();
    Some(Guidance {
        instructions,
        // the same sentences with the tool named as the `writer` command
        shell_instructions,
        shell_denied: if f.shell_allowed {
            Vec::new()
        } else {
            replaced.into_iter().map(str::to_string).collect()
        },
        shell_route: vec![SHELL_ROUTE.to_string()],
    })
}

/// A sandbox that worked once keeps working for the process: the probe starts a program, so it
/// is not repeated (a missing one is probed again, the person may have installed it).
static SANDBOX_FOUND: AtomicBool = AtomicBool::new(false);

fn sandbox_found(os: crate::platform::Os, find: &Finder<'_>) -> bool {
    SANDBOX_FOUND.load(Ordering::Relaxed)
        || (crate::pysandbox::host(os, find).is_ok() && {
            SANDBOX_FOUND.store(true, Ordering::Relaxed);
            true
        })
}

/// Can `run_python` run here (a sandbox and a runtime, looked up by `find`)? What the secrets
/// tools wait for (`cli::sandbox_gate`), the way the guidance does.
pub(super) fn live(data_dir: &Path, find: &Finder<'_>) -> bool {
    crate::pysandbox::runtime_found(&cli::settings(data_dir), find)
        && sandbox_found(crate::platform::Os::current(), find)
}

/// The facts the settings in `data_dir` decide, given whether the tool can run here.
pub(super) fn facts(data_dir: &Path, os: crate::platform::Os, available: bool) -> Facts {
    Facts {
        available,
        online: cli::online_refusal(os, cli::settings(data_dir).network).is_none(),
        shell_allowed: crate::config::read_global_string(data_dir, "agent.python.shell")
            .is_some_and(|v| v.trim() == SHELL_ALLOWED),
    }
}

/// [`guidance`] for this machine, from the global settings in `data_dir`; `find` looks programs up
/// (the caller decides how, see [`Finder`]).
pub(super) fn of(data_dir: &Path, find: &Finder<'_>) -> Option<Guidance> {
    let os = crate::platform::Os::current();
    guidance(&facts(data_dir, os, live(data_dir, find)))
}
