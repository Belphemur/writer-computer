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
mod card;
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

use crate::agent::api::{
    CARDS_OPEN, CARDS_STOPPED, CARD_ANSWER, CARD_VIEW, CHAT_ENDED, SKILL_SCRIPT, USER_SKILLS,
};
use crate::cli::registry::CommandSpec;
use crate::features::scope::FeatureScope;
use crate::features::{lifecycle, points, Feature, Host, HostKind, InvokeHandler, TauriFeature};
use crate::git::api::{IgnoreAnswer, IGNORE_LINES};
use crate::managed_skills::{BundledFile, BundledSkill};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tauri::Runtime;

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

/// The user's approval of the skill at `dir` as it is now, as its switch in Settings records it.
#[cfg(test)]
pub(crate) fn approve_for_tests(host: &Arc<dyn Host>, root: &Path, dir: &str) {
    let allow = secrets::allowances_of(host);
    trust::switched(&*allow, root, None, None, dir, false, true);
}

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
        let host = host.clone_host();
        let data_dir = host.app_data_dir();
        let allow = secrets::allowances_of(&host);
        // what the socket's handlers know of this Writer (`ipc.rs`): where the settings are, and the
        // secrets seam; in the scope for a host that names its features itself (`ipc::running`)
        let app = ipc::App {
            data_dir: data_dir.clone(),
            home: home_for(HostKind::running()),
            secrets: secrets::of(&host),
            allow: Arc::clone(&allow),
        };
        ipc::install(app.clone());
        scope.manage(app);
        // a skill's move or delete takes its "Always allow" along (the keychain document's typed
        // field), through the one place every per-path store follows a change
        crate::vault_events::follow(
            "skills.allowances",
            Arc::new(secrets::AllowFollower {
                allow: Arc::clone(&allow),
                drop_chat: {
                    let host = Arc::clone(&host);
                    Arc::new(move |root, rel| {
                        secrets::drop_chat_allowances(&*host, &secrets::under(root, rel))
                    })
                },
            }),
        );
        start_claude_folder(&host, scope)?;
        start_trust(&host, scope, allow)?;
        let (for_script, home) = (data_dir.clone(), home_for(HostKind::running()));
        points::provide(&*host, &USER_SKILLS, ID, move |ask| {
            Some(crate::skills_state::read_switches(
                &ask.root,
                data_dir.as_deref(),
            ))
        });
        // "does a card of this chat wait": answered (`true`) only when one does, so the question
        // goes on to whoever else may hold a card
        points::provide(&*host, &CARDS_OPEN, ID, |ask| {
            review::global()
                .has_open(&ask.root, &ask.chat_id, std::time::Instant::now())
                .then_some(true)
        });
        // a chat that ended can never answer its cards
        points::extend(&*host, &CHAT_ENDED, ID, |ended| {
            review::global().close_chat(&ended.root, &ended.chat_id)
        });
        // nor can one whose turn the user stopped
        points::extend(&*host, &CARDS_STOPPED, ID, |stopped| {
            review::global().close_chat(&stopped.root, &stopped.chat_id)
        });
        // a card shown where no code of this feature runs: a room, a desktop that follows a server
        points::provide(&*host, &CARD_VIEW, ID, {
            let (secrets, host) = (secrets::of(&host), Arc::clone(&host));
            move |ask| {
                let project = sessions_of(&*host)
                    .and_then(|s| s.by_chat(&ask.chat_id))
                    .map(|s| s.project_dir().to_path_buf());
                card::look(review::global(), &*secrets, project.as_deref(), ask)
            }
        });
        points::provide(&*host, &CARD_ANSWER, ID, {
            let (allow, host) = (secrets::allowances_of(&host), Arc::clone(&host));
            move |ask| {
                Some(card::answer(
                    review::global(),
                    &*allow,
                    &*sessions_of(&*host)?,
                    ask,
                ))
            }
        });
        // a `run_python` call that is a skill's script goes through `skill_run` (`script.rs`)
        points::provide(&*host, &SKILL_SCRIPT, ID, move |ask| {
            script::answer(for_script.as_deref(), home.as_deref(), ask)
        });
        Ok(())
    }

    /// A vault was opened (or the feature started with it open): its `.claude/skills` follows the
    /// setting, and the skills that are on the first time a vault opens after no-secret trust
    /// shipped are trusted.
    fn on_workspace_open(&self, host: &dyn Host, _label: &str, root: &Path) {
        if let Some(q) = state_of::<claude_folder::Queue>(host) {
            q.ask(root);
        }
        if let Some(jobs) = state_of::<trust::Jobs>(host) {
            jobs.send(trust::Job::Seed {
                root: root.to_path_buf(),
            });
        }
    }

    /// The feature switches off: what Writer made in `.claude/skills` goes, whatever the setting
    /// says (nothing hands skills over while Skills is off), and no queued refresh runs after.
    /// Not called at app exit, where the links stay: they are for Claude Code outside Writer. What
    /// every end needs (the queues close) is the scope's, registered where each queue starts.
    fn stop(&self, host: &dyn Host, scope: &FeatureScope) {
        let queue = scope.state::<claude_folder::Queue>();
        let (Some(data_dir), Some(q)) = (host.app_data_dir(), queue) else {
            return;
        };
        let roots: Vec<PathBuf> = host.open_windows().into_iter().map(|(_, r)| r).collect();
        q.stop(&roots, &data_dir);
    }
}

/// The agent's chats, while the agent runs.
fn sessions_of(host: &dyn Host) -> Option<Arc<crate::agent::session::AgentSessions>> {
    crate::features::agent_sessions(&*host.features()?)
}

/// The state `T` of the started feature.
fn state_of<T: Send + Sync + 'static>(host: &dyn Host) -> Option<Arc<T>> {
    lifecycle::state_of::<T>(&*host.features()?, ID)
}

/// The home whose skills and folders count: the user's. A headless host has none: the agent user's
/// is one the host cannot read, and on a bare machine it is not a home the vault's chats are about.
fn home_for(kind: HostKind) -> Option<PathBuf> {
    match kind {
        HostKind::Desktop => crate::plugin_env::home_dir(),
        HostKind::Host => None,
    }
}

/// Starts the thread that trusts a skill the user saved in Writer, and the observer that feeds it
/// (ADR 2026-12-02, addendum "an enabled skill without secrets runs without a card"). The watcher
/// says which changed paths Writer wrote itself (`own`); a change nobody attributed to the app
/// reaches the thread as nothing, so an edit by the agent's tools or by another program is never
/// trusted.
fn start_trust(
    host: &Arc<dyn Host>,
    scope: &FeatureScope,
    allow: Arc<dyn run_allow::Allowances>,
) -> Result<(), String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let jobs = scope.manage(trust::Jobs::default());
    jobs.start(tx);
    let jobs = Arc::downgrade(&jobs);
    scope.on_stop({
        let jobs = jobs.clone();
        move || {
            if let Some(jobs) = jobs.upgrade() {
                jobs.stop();
            }
        }
    });
    let (data_dir, home) = (host.app_data_dir(), home_for(HostKind::running()));
    scope
        .spawn("skills-trust", move |token| {
            trust::work(
                rx,
                || token.is_cancelled(),
                |job| {
                    trust::run_job(allow.as_ref(), data_dir.as_deref(), home.as_deref(), &job);
                },
            )
        })
        .map_err(|e| e.to_string())?;
    let host = Arc::clone(host);
    scope
        .observe(Box::new(move |label, root, _paths, own| {
            // what the editor wrote at each path is read now, inside the time it is remembered
            let Some(state) = host.ensure_workspace_state(label) else {
                return;
            };
            let saves = trust::own_saves(root, &own, |p| crate::watcher::own_write(&state, p));
            if saves.is_empty() {
                return;
            }
            if let Some(jobs) = jobs.upgrade() {
                jobs.send(trust::Job::Resave {
                    root: root.to_path_buf(),
                    saves,
                });
            }
        }))
        .map_err(|e| e.to_string())
}

/// Starts what keeps `.claude/skills` at the switches: one thread that refreshes the vaults asked
/// for once a burst of changes is quiet, fed by the watcher's paths and by the vault-open hook, and
/// the answer to git's `git.ignore-lines`.
fn start_claude_folder(host: &Arc<dyn Host>, scope: &FeatureScope) -> Result<(), String> {
    let Some(data_dir) = host.app_data_dir() else {
        return Ok(()); // a runtime with no app data folder (tests) has nothing to keep
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let queue = scope.manage(claude_folder::Queue::default());
    queue.start(tx);
    let queue = Arc::downgrade(&queue);
    scope.on_stop({
        let queue = queue.clone();
        move || {
            if let Some(q) = queue.upgrade() {
                q.close();
            }
        }
    });
    {
        let (queue, data_dir) = (queue.clone(), data_dir.clone());
        scope
            .spawn("skills-claude-folder", move |token| {
                claude_folder::work(
                    rx,
                    || token.is_cancelled(),
                    |root| {
                        if let Some(q) = queue.upgrade() {
                            q.refresh(root, &data_dir, &[], false);
                        }
                    },
                )
            })
            .map_err(|e| e.to_string())?;
    }
    {
        let queue = queue.clone();
        scope
            .observe(Box::new(move |_label, root, paths, _own| {
                // only a change that can change what is wanted, and only while the setting is on:
                // turning it off is its own refresh (the page's apply)
                let Some(q) = queue.upgrade() else {
                    return;
                };
                if paths.iter().any(|p| q.relevant(root, p))
                    && crate::managed_skills::claude_folder::setting_on(&data_dir)
                {
                    q.ask(root);
                }
            }))
            .map_err(|e| e.to_string())?;
    }
    // the links git keeps out of sync, asked for by git on its own pass
    points::provide(&**host, &IGNORE_LINES, ID, move |ask| {
        let q = queue.upgrade()?;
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
