//! The Rust half of the built-in feature `python` (ADR 2026-11-30 "Run the agent's Python in a
//! sandbox through Writer's MCP server", spec `SPECs/agent-python-sandbox-spec.md`).
//!
//! The engine is Tauri-free and lives in `crate::pysandbox` (toolchain, sandbox, staging, the run).
//! This folder is the glue and the contributions:
//!
//! - `cli.rs`: the `writer run_python` command. The MCP server turns every registry command into
//!   a tool, so the tool reaches Claude, OpenCode and any later backend with no wiring of its own;
//! - the `writer-python` agent skill (`../skills/`), contributed to the managed skills;
//! - `guidance.rs`: the instruction to use `run_python` and the shell commands denied for it
//!   (`Feature::agent_guidance`, ADR 2026-12-01).
//!
//! One hook, `start` (ADR 2026-12-10): the run folders of an earlier boot (a crash left them, with
//! the run's own `/tmp` inside) are deleted at startup. There is no state and no Tauri command. Switch off (`features.python.enabled`):
//! `writer run_python` answers that the feature is off (so the tool is not listed), and the skill is
//! not installed.

mod asks;
mod cli;
mod guidance;
pub(crate) mod ipc;

use crate::cli::registry::CommandSpec;
use crate::features::scope::FeatureScope;
use crate::features::{Feature, Host};
use crate::managed_skills::{BundledFile, BundledSkill};
use std::path::Path;

pub struct Python;

static SKILLS: &[BundledSkill] = &[BundledSkill {
    name: "writer-python",
    query: false,
    cli_route: false,
    files: &[BundledFile {
        rel: "SKILL.md",
        content: include_str!("../skills/writer-python/SKILL.md"),
    }],
}];

impl Feature for Python {
    fn manifest_source(&self) -> &'static str {
        include_str!("../feature.json")
    }

    /// A crash leaves a run's folder behind: the ones of an earlier boot go at startup.
    fn start(&self, host: &dyn Host, scope: &FeatureScope) -> Result<(), String> {
        if let Some(data_dir) = host.app_data_dir() {
            let _ = scope.spawner().spawn("python-runs-sweep", move |_| {
                crate::pysandbox::sweep_old_runs(&data_dir)
            });
        }
        Ok(())
    }

    fn settings_source(&self) -> Option<&'static str> {
        Some(include_str!("../settings.schema.json"))
    }

    fn cli_commands(&self) -> &'static [CommandSpec] {
        cli::COMMANDS
    }

    fn ipc_commands(&self) -> &'static [crate::ipc::IpcCommand] {
        ipc::COMMANDS
    }

    fn secret_consumers(&self) -> &'static [crate::secret_consumers::Consumer] {
        &[crate::pysandbox::secrets::CONSUMER]
    }

    fn skills(&self) -> &'static [BundledSkill] {
        SKILLS
    }

    fn skills_apply(&self, host: &dyn Host) -> bool {
        !crate::pysandbox::on_host::refuses(host.spawn_identity().as_ref())
    }

    fn agent_guidance(
        &self,
        data_dir: &Path,
        find: &crate::features::guidance::Finder<'_>,
    ) -> Option<crate::features::guidance::Guidance> {
        guidance::of(data_dir, find)
    }
}

#[cfg(test)]
mod tests;
