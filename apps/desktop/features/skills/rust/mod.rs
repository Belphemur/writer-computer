//! The Rust half of the built-in feature `skills`, nested under Agent (ADR 2026-12-02 "Manage
//! vault and project skills in a Skills feature under Agent", spec `SPECs/agent-skills-spec.md`).
//!
//! The rules live in Tauri-free core modules: `skills_spec` (the one validator), `skills_state`
//! (the switches), `skills_store` (the one write path), `agent::skills` (the scan) and
//! `managed_skills::user_dir` (the folder of links a chat is handed). This folder is the glue:
//!
//! - `cli.rs`: `skill_list`, `skill_create`, `skill_update`, `skill_run`, the agent's tools through
//!   the MCP server; the three that act forward to the app (`ipc.rs`), where `write.rs` writes or
//!   runs only what the user approved on a card (`review.rs`), whatever the backend's mode;
//! - `guidance.rs`: the system-prompt paragraph (a complex or repeated task belongs in a skill),
//!   worded by `agent.skills.auto-create`;
//! - `commands.rs` / `core.rs`: Settings > Agent > Skills and the New skill form;
//! - `secrets.rs`: the one seam to the secrets store;
//! - `claude_folder.rs`: with `workspace.claude-skills-folder` on, `.claude/skills` as links to the
//!   skills that are on (for Claude Code outside Writer), kept at the switches by the file watcher;
//! - the `writer-skills` agent skill (`../skills/`);
//! - `script.rs`: answers the agent's `agent.skill-script` point (a `run_python` call that is a skill's
//!   script goes through `skill_run`);
//! - `start`: answers the agent's `agent.user-skills` point with the switches while it is live.
//!
//! Switch off (`features.skills.enabled`, or the Agent's): the point has no answer, so no skill of
//! Writer's storage is handed to a chat or listed in the `/` menu, the three tools are not served,
//! the page goes; Writer's own bundled skills follow their own features.

mod bindings;
mod claude_folder;
mod cli;
mod commands;
mod core;
mod guidance;
impl<R: Runtime> TauriFeature<R> for Skills {
    /// The `plugin:skills|skills_*` commands; the list is `bindings::builder`.
    fn invoke_handler(&self) -> Option<InvokeHandler<R>> {
        Some(Box::new(bindings::builder::<R>().invoke_handler()))
    }
}

#[cfg(test)]
pub(crate) mod ipc;
#[cfg(not(test))]
mod ipc;
mod keep;
mod manifests;
mod outcome;
mod review;
mod run_allow;
#[cfg(test)]
pub(crate) mod script;
#[cfg(not(test))]
mod script;
mod secrets;
mod trust;
mod write;

use crate::agent::api::{CARDS_OPEN, CHAT_ENDED, SKILL_SCRIPT, USER_SKILLS};
use crate::cli::registry::CommandSpec;
use crate::features::scope::FeatureScope;
use crate::features::{points, Feature, Host, InvokeHandler, TauriFeature};
use crate::git::api::{IgnoreAnswer, IGNORE_LINES};
use crate::managed_skills::{BundledFile, BundledSkill};
use std::path::Path;
use tauri::{AppHandle, Manager, Runtime};

pub(crate) use claude_folder::Pending as ClaudeFolderPending;

pub struct Skills;

pub(crate) const ID: &str = "skills";

static SKILLS: &[BundledSkill] = &[BundledSkill {
    name: "writer-skills",
    query: false,
    cli_route: false,
    files: &[BundledFile {
        rel: "SKILL.md",
        content: include_str!("../skills/writer-skills/SKILL.md"),
    }],
}];

impl Feature for Skills {
    fn manifest_source(&self) -> &'static str {
        include_str!("../feature.json")
    }

    fn settings_source(&self) -> Option<&'static str> {
        Some(include_str!("../settings.schema.json"))
    }

    fn cli_commands(&self) -> &'static [CommandSpec] {
        cli::COMMANDS
    }

    /// `skills:write` and `skills:run`: the agent's tools reach the app here, where the user's
    /// card is the approval (`write.rs`).
    fn ipc_commands(&self) -> &'static [crate::ipc::IpcCommand] {
        ipc::COMMANDS
    }

    fn skills(&self) -> &'static [BundledSkill] {
        SKILLS
    }

    fn agent_guidance(
        &self,
        data_dir: &Path,
        _find: &crate::features::guidance::Finder<'_>,
    ) -> Option<crate::features::guidance::Guidance> {
        guidance::of(data_dir)
    }

    /// The agent asks "which of the user's skills may this chat be handed" when a chat starts and
    /// when the `/` menu lists skills; the answer is the two switch files, read each time.
    fn start(&self, host: &dyn Host, scope: &FeatureScope) -> Result<(), String> {
        crate::features::with_tauri_app!(start, host, "skills", app => start_in(app, host, scope))
    }

    /// A vault was opened (or the feature started with it open): its `.claude/skills` follows the
    /// setting.
    fn on_workspace_open(&self, host: &dyn Host, label: &str, root: &Path) {
        crate::features::with_tauri_app!(
            "on_workspace_open",
            host,
            "skills",
            app => on_open_in(app, label, root)
        )
    }

    /// The feature switches off: what Writer made in `.claude/skills` goes, whatever the setting
    /// says (nothing hands skills over while Skills is off), and no queued refresh runs after.
    /// Not called at app exit, where the links stay: they are for Claude Code outside Writer. What
    /// every end needs (the queues close) is the scope's, registered where each queue starts.
    fn stop(&self, host: &dyn Host) {
        crate::features::with_tauri_app!("stop", host, "skills", app => stop_in(app))
    }
}

fn start_in<R: Runtime>(
    app: &AppHandle<R>,
    host: &dyn Host,
    scope: &FeatureScope,
) -> Result<(), String> {
    let data_dir = app.path().app_data_dir().ok();
    // what the socket's handlers know of the app (`ipc.rs`): where the settings are, and the
    // secrets seam
    ipc::install(ipc::App {
        data_dir: data_dir.clone(),
        secrets: ipc::secrets_for(app),
        allow: secrets::allowances_of(app),
    });
    // a skill's move or delete takes its "Always allow" along (the keychain document's typed
    // field), through the one place every per-path store follows a change
    crate::vault_events::follow(
        "skills.allowances",
        std::sync::Arc::new(secrets::AllowFollower {
            allow: secrets::allowances_of(app),
            drop_chat: {
                let app = app.clone();
                std::sync::Arc::new(move |root, rel| {
                    secrets::drop_chat_allowances(&app, &secrets::under(root, rel))
                })
            },
        }),
    );
    start_claude_folder(app, host, scope)?;
    start_trust(app, scope, data_dir.clone())?;
    let for_script = data_dir.clone();
    points::provide(host, &USER_SKILLS, ID, move |ask| {
        Some(crate::skills_state::read_switches(
            &ask.root,
            data_dir.as_deref(),
        ))
    });
    // "does a card of this chat wait": answered (`true`) only when one does, so the question
    // goes on to whoever else may hold a card
    points::provide(host, &CARDS_OPEN, ID, |ask| {
        review::global()
            .has_open(&ask.root, &ask.chat_id, std::time::Instant::now())
            .then_some(true)
    });
    // a chat that ended can never answer its cards
    points::extend(host, &CHAT_ENDED, ID, |ended| {
        review::global().close_chat(&ended.root, &ended.chat_id)
    });
    // a `run_python` call that is a skill's script goes through `skill_run` (`script.rs`)
    points::provide(host, &SKILL_SCRIPT, ID, move |ask| {
        script::answer(for_script.as_deref(), ask)
    });
    Ok(())
}

fn on_open_in<R: Runtime>(app: &AppHandle<R>, label: &str, root: &Path) {
    let _ = label;
    if let Some(q) = app.try_state::<claude_folder::Queue>() {
        q.ask(root);
    }
    // the skills that are on the first time a vault opens after no-secret trust shipped
    if let Some(jobs) = app.try_state::<trust::Jobs>() {
        jobs.send(trust::Job::Seed {
            root: root.to_path_buf(),
        });
    }
}

fn stop_in<R: Runtime>(app: &AppHandle<R>) {
    let (Ok(data_dir), Some(q)) = (
        app.path().app_data_dir(),
        app.try_state::<claude_folder::Queue>(),
    ) else {
        return;
    };
    let roots = app
        .try_state::<crate::state::AppState>()
        .map(|s| s.open_roots())
        .unwrap_or_default();
    q.stop(&roots, &data_dir);
}

/// Starts the thread that trusts a skill the user saved in Writer, and the observer that feeds it
/// (ADR 2026-12-02, addendum "an enabled skill without secrets runs without a card"). The watcher
/// says which changed paths Writer wrote itself (`own`); a change nobody attributed to the app
/// reaches the thread as nothing, so an edit by the agent's tools or by another program is never
/// trusted.
fn start_trust<R: Runtime>(
    app: &AppHandle<R>,
    scope: &FeatureScope,
    data_dir: Option<std::path::PathBuf>,
) -> Result<(), String> {
    if app.try_state::<trust::Jobs>().is_none() {
        app.manage(trust::Jobs::default());
    }
    let (tx, rx) = std::sync::mpsc::channel();
    app.state::<trust::Jobs>().start(tx);
    let handle = app.clone();
    scope.on_stop(move || handle.state::<trust::Jobs>().stop());
    let allow = secrets::allowances_of(app);
    scope
        .spawn("skills-trust", move |token| {
            trust::work(
                rx,
                || token.is_cancelled(),
                |job| {
                    let home = crate::plugin_env::home_dir();
                    trust::run_job(allow.as_ref(), data_dir.as_deref(), home.as_deref(), &job);
                },
            )
        })
        .map_err(|e| e.to_string())?;
    let handle = app.clone();
    scope
        .observe(Box::new(move |label, root, _paths, own| {
            // what the editor wrote at each path is read now, inside the time it is remembered
            let state = handle
                .state::<crate::state::AppState>()
                .get_or_create(label);
            let saves = trust::own_saves(root, &own, |p| crate::watcher::own_write(&state, p));
            if saves.is_empty() {
                return;
            }
            if let Some(jobs) = handle.try_state::<trust::Jobs>() {
                jobs.send(trust::Job::Resave {
                    root: root.to_path_buf(),
                    saves,
                });
            }
        }))
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Starts what keeps `.claude/skills` at the switches: one thread that refreshes the vaults asked
/// for once a burst of changes is quiet, fed by the watcher's paths and by the vault-open hook, and
/// the answer to git's `git.ignore-lines`.
fn start_claude_folder<R: Runtime>(
    app: &AppHandle<R>,
    host: &dyn Host,
    scope: &FeatureScope,
) -> Result<(), String> {
    let Ok(data_dir) = app.path().app_data_dir() else {
        return Ok(()); // a runtime with no app data folder (tests) has nothing to keep
    };
    if app.try_state::<claude_folder::Queue>().is_none() {
        app.manage(claude_folder::Queue::default());
    }
    let (tx, rx) = std::sync::mpsc::channel();
    app.state::<claude_folder::Queue>().start(tx.clone());
    let handle = app.clone();
    scope.on_stop(move || handle.state::<claude_folder::Queue>().close());
    {
        let handle = app.clone();
        scope
            .spawn("skills-claude-folder", move |token| {
                claude_folder::work(
                    rx,
                    || token.is_cancelled(),
                    |root| {
                        if let Some(q) = handle.try_state::<claude_folder::Queue>() {
                            q.refresh(root, &data_dir, &[], false);
                        }
                    },
                )
            })
            .map_err(|e| e.to_string())?;
    }
    let handle = app.clone();
    scope
        .observe(Box::new(move |_label, root, paths, _own| {
            // only a change that can change what is wanted, and only while the setting is on:
            // turning it off is its own refresh (the page's apply)
            let Ok(dir) = handle.path().app_data_dir() else {
                return;
            };
            let Some(q) = handle.try_state::<claude_folder::Queue>() else {
                return;
            };
            if paths.iter().any(|p| q.relevant(root, p))
                && crate::managed_skills::claude_folder::setting_on(&dir)
            {
                q.ask(root);
            }
        }))
        .map_err(|e| e.to_string())?;
    // the links git keeps out of sync, asked for by git on its own pass
    let handle = app.clone();
    points::provide(host, &IGNORE_LINES, ID, move |ask| {
        let q = handle.try_state::<claude_folder::Queue>()?;
        Some(match q.ignore_lines(&ask.root) {
            Some((lines, generation)) => IgnoreAnswer::Lines { lines, generation },
            // no refresh has looked at this vault yet: git keeps what it has
            None => IgnoreAnswer::NotYet,
        })
    });
    Ok(())
}

#[cfg(test)]
mod tests;
