//! The Rust half of the built-in feature `git` (ADR 2026-11-18 "sync vaults with a built-in Git
//! feature", spec `SPECs/git-sync-spec.md`; phase 1: local version history).
//!
//! The engine is Tauri-free and lives in `crate::git` (repository access through gix, the commit
//! message builder, the managed ignore block, the cadence state machine) so `writer git:*` runs
//! the very same code. This folder is the glue:
//!
//! - `runtime.rs`: the vaults of the open windows, one ticker thread (a second's sleep, contained
//!   by `features::spawn`), the watcher observer, and the reactions to the agent's points;
//! - `commands.rs`: `plugin:git|git_*` (status, setup, commit now, pause);
//! - `host.rs`: the same history on a headless host: the control commands `git.*` and what an agent
//!   there asks for;
//! - `cli.rs`: `writer git:status`, `git:log` (reads) and `git:commit` (write), which the MCP
//!   server turns into tools with no wiring of its own;
//! - the `writer-git` agent skill (`../skills/`).
//!
//! **How it cooperates.** The agent owns three points (the hooks `agent.turn-started` and
//! `agent.turn-finished`, the provider `agent.turn-baseline` that answers "this file as it was when
//! the turn started" from the commit made at turn start, only when git can vouch for it, contract in
//! `crate::agent::api`); this feature extends them from `start` (ADR 2026-11-20 "let
//! features cooperate through owned points..."). The agent never learns git exists, and git works
//! alone: with the agent off it is still the history of the user's edits. The watcher is observed
//! through `watcher::observe_paths` (the one source of file changes, no second watcher).
//!
//! **Resources.** Everything the feature runs is owned by one struct, `runtime::Vaults`, kept in
//! the feature's scope (`scope.manage`) from `start`: the vaults' cadence state, the "stopped" and
//! "committing" flags. The ticker is a scope thread (it sleeps on the scope's token), the watcher
//! observer is `scope.observe`d and the point extensions are retracted when the scope stops
//! (the lifecycle retracts every point the feature id extended); the observer and the
//! points call back into `Vaults`, which answers nothing after `shutdown()`. Busy is "a commit is
//! in progress". No static holds feature state and no raw thread is started.
//!
//! **Off, or on but the vault not set up**: nothing runs. With `features.git.enabled` off no
//! point is extended, its commands answer `FeatureUnavailable`, the web half goes at once, the CLI
//! commands answer "turned off" and the skill is not installed. A vault that is not set up
//! (Settings > Git) gets no commit, no timer action and no error from any hook.

mod bindings;
mod cli;
mod commands;
mod host;
mod host_ssh;
mod ipc;
pub(crate) mod runtime;
pub(crate) mod sync;
impl<R: Runtime> TauriFeature<R> for Git {
    fn invoke_handler(&self) -> Option<InvokeHandler<R>> {
        Some(Box::new(bindings::builder::<R>().invoke_handler()))
    }
}

#[cfg(test)]
mod tests;

use crate::agent::api::{TURN_BASELINE, TURN_FINISHED, TURN_STARTED};
use crate::cli::registry::CommandSpec;
use crate::control::protocol::ControlArgs;
use crate::features::points;
use crate::features::scope::FeatureScope;
use crate::features::{Feature, Host, InvokeHandler, TauriFeature};
use crate::ipc::protocol::IpcError;
use crate::ipc::IpcCommand;
use crate::managed_skills::{BundledFile, BundledSkill};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;
use tauri::Runtime;

pub struct Git;

/// The `writer` CLI process has no feature lifecycle: with Git on in the global config it installs
/// the same conflicts provider `start` does, so a CLI write never stamps a conflicted note.
pub(crate) fn apply_for_cli(data_dir: &std::path::Path) {
    if crate::features::cli_enabled(data_dir, runtime::ID) {
        crate::note_stamp::provide_conflicts(Some(crate::git::conflicts::is_conflicted));
        crate::cli::versions::provide(Some(cli::versions_live));
    }
}

static SKILLS: &[BundledSkill] = &[BundledSkill {
    name: "writer-git",
    query: false,
    cli_route: false,
    files: &[BundledFile {
        rel: "SKILL.md",
        content: include_str!("../skills/writer-git/SKILL.md"),
    }],
}];

impl Feature for Git {
    fn manifest_source(&self) -> &'static str {
        include_str!("../feature.json")
    }

    fn settings_source(&self) -> Option<&'static str> {
        Some(include_str!("../settings.schema.json"))
    }

    fn cli_commands(&self) -> &'static [CommandSpec] {
        cli::COMMANDS
    }

    fn skills(&self) -> &'static [BundledSkill] {
        SKILLS
    }

    fn ipc_commands(&self) -> &'static [IpcCommand] {
        ipc::COMMANDS
    }

    fn start(&self, host: &dyn Host, scope: &FeatureScope) -> Result<(), String> {
        if host
            .features()
            .is_some_and(|f| f.host_kind == crate::features::HostKind::Host)
        {
            crate::git::ssh::remove_left_keys();
        }
        // the Git feature answers which notes a sync could not settle, for the stamp keys' owner
        // (`note_stamp::provide_conflicts`); retracted when the feature stops
        crate::note_stamp::provide_conflicts(Some(crate::git::conflicts::is_conflicted));
        scope.on_stop(|| crate::note_stamp::provide_conflicts(None));
        // and where a core command may save its work as a version (`cli::versions`)
        crate::cli::versions::provide(Some(cli::versions_live));
        scope.on_stop(|| crate::cli::versions::provide(None));
        let vaults = scope.manage(runtime::Vaults::default());
        let weak = Arc::downgrade(&vaults);
        scope.on_stop({
            let (w, host) = (weak.clone(), host.clone_host());
            move || {
                if let Some(v) = w.upgrade() {
                    // the stampers go: the index reads `updated_at` from the files again
                    let labels = v.labels();
                    v.shutdown();
                    for label in labels {
                        runtime::stamp_switch_changed(&*host, &label);
                    }
                }
            }
        });
        scope.busy_probe({
            let w = weak.clone();
            move || {
                w.upgrade()
                    .and_then(|v| v.busy_reason())
                    .map(str::to_string)
            }
        });
        let handle = host.clone_host();
        points::extend(host, &TURN_STARTED, runtime::ID, move |args| {
            runtime::turn_started(&*handle, args)
        });
        let handle = host.clone_host();
        points::provide(host, &TURN_BASELINE, runtime::ID, move |query| {
            runtime::turn_baseline(&*handle, query)
        });
        let handle = host.clone_host();
        points::extend(host, &TURN_FINISHED, runtime::ID, move |args| {
            runtime::turn_finished(&*handle, args)
        });
        // every write in the vault, Writer's own included, resets the quiet timer
        scope
            .observe(Box::new(move |label, root, paths, _own| {
                if let Some(v) = weak.upgrade() {
                    v.written(label, root, &paths, Instant::now());
                }
            }))
            .map_err(|e| e.to_string())
    }

    fn on_workspace_open(&self, host: &dyn Host, label: &str, root: &Path) {
        if let Some(v) = runtime::vaults(host) {
            v.open(label, root);
            runtime::start_ticker(host);
        }
    }

    fn on_workspace_close(&self, host: &dyn Host, label: &str) {
        runtime::flush(host, label);
        if let Some(v) = runtime::vaults(host) {
            v.close(label);
        }
    }

    fn handles_control_command(&self, command: &str) -> bool {
        command.starts_with("git.")
    }

    fn control_call(
        &self,
        host: &dyn Host,
        command: &str,
        args: &ControlArgs,
    ) -> Option<Result<serde_json::Value, IpcError>> {
        host::control(host, command, args)
    }

    fn control_call_when_failed(&self, command: &str) -> bool {
        command == "git.status"
    }

    fn on_exit(&self, host: &dyn Host) {
        if let Some(v) = runtime::vaults(host) {
            for label in v.labels() {
                runtime::flush(host, &label);
            }
            v.shutdown();
        }
    }
}
