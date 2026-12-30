//! First-party features as built-in plugins (SPECs/builtin-plugins-spec.md, ADR
//! 2026-11-17 "build first-party features as built-in plugins").
//!
//! A feature is one folder, `apps/desktop/features/<id>/` (the id is kebab-case): `feature.json`
//! (the manifest: id, `enabledByDefault`, `rust.commands`, `rust.events`), `rust/` (the Rust
//! half), `web/` (the React half, collected by `src/lib/features`) and an optional
//! `settings.schema.json` fragment. Its Tauri commands live in their own plugin named after the
//! id, so they are called as `plugin:<id>|<command>` and are gated by the `<id>:allow-<command>`
//! permissions that `build.rs` generates from the manifest. A capability file
//! `src-tauri/capabilities/features/<id>.json` (picked up by tauri-build's default glob, no code)
//! grants `<id>:default` to the windows `main` and `w-*`, and nothing else.
//!
//! Adding a feature touches this file in up to three adjacent places: the `#[path]` `mod` line, the
//! entry in [`registry`] (`impl Feature for WordCount`, see [`Feature`]), and — when the feature
//! registers Tauri commands — the entry in [`tauri_registry`] (the contract test fails when either
//! list misses a command feature):
//!
//! ```ignore
//! #[path = "../../../features/word-count/rust/mod.rs"]
//! mod word_count;
//! // in REGISTRY:  &word_count::WordCount,
//! // in tauri_registry::<R>():  &word_count::WordCount,   (when it has commands)
//! ```
//!
//! Nothing else in Rust: not `lib.rs`, not `commands/mod.rs`, not `build.rs`. The contract test
//! fails when the folder, the manifest, the handlers, the capability file or the settings
//! fragment disagree.
//!
//! The trait is split for the headless host (SPECs/server-mode-spec.md 2.2, ADR 2026-12-22 "run
//! Writer headless as a self-hosted server..."): [`Feature`] is object-safe and Tauri-free, and
//! its hooks receive a [`host::Host`] (the desktop `TauriHost` or a headless host). Tauri-only
//! registration (a feature's `invoke_handler`) lives on [`TauriFeature<R>`], and
//! [`registry()`] / [`tauri_registry::<R>()`] serve the two halves.
//!
//! Rules every feature follows:
//! - Events are named `<id>:<name>`: Tauri accepts only alphanumerics, `-`, `/`, `:` and `_`
//!   (a `.` is rejected), and `src/lib/features/events.ts` enforces the same rule.
//! - A feature is started and stopped live ([`lifecycle`], ADR 2026-11-20): [`Feature::start`]
//!   receives a fresh [`scope::FeatureScope`] and everything the feature holds while it runs
//!   (threads, processes, timers, watcher observers, event listeners, its state) goes through
//!   that scope, so stopping it releases all of it; never `std::thread::spawn`, `Command::spawn`,
//!   `watcher::observe_paths` or `app.listen` in feature code (a source-scan test fails on it).
//!   Expensive state still builds on first use inside the scope's state.
//! - A command that panics inside its async body is caught by the async runtime, not by [`contain`]
//!   (which sees the synchronous part only); disk work goes through `commands::blocking`, which
//!   turns a panic of its closure into an error for the caller.
//! - Commands are `async` and do disk work through `commands::blocking` (the existing allowlist
//!   test scans this folder too).
//! - Failure containment (ADR 2026-11-17 "contain feature failures with unwinding panics", spec
//!   "Failure containment and recovery"): the release profile unwinds, and every boundary goes
//!   through [`guard`]: `start`, `stop`, the hooks, every command (the one wrapper is
//!   [`contain`], applied where the plugin is built, so a feature declares a plain
//!   [`TauriFeature::invoke_handler`]) and every thread a feature starts (the scope's `spawn`).
//!   A panic is logged once (feature id and boundary, never the payload: the panic hook logs
//!   that, redacted), the feature is `failed` for the session, its commands answer
//!   `FeatureUnavailable`, its hooks are skipped, its scope is released and the webview gets
//!   `features:failed`. What cannot unwind (an Objective-C exception, a segfault) is recovered
//!   on the next launch from the crash markers in [`recovery`]; native code that stays live is
//!   declared through [`native`]. Features contain nothing themselves: no `catch_unwind` in
//!   feature code.
//! - Hooks ([`Feature::start`], `on_workspace_open`, `on_workspace_close`, `stop`, `on_exit`) are
//!   called by this module's runner only for started features (enabled, and `start` succeeded);
//!   a feature started after launch gets `on_workspace_open` for every open window, a stopped
//!   one gets nothing; a failing hook is logged, never propagated. Teardown hooks run in reverse
//!   order.
//! - Pure contributions ([`Feature::cli_commands`], [`Feature::ipc_commands`],
//!   [`Feature::skills`], [`Feature::index_ddl`], [`Feature::file_kinds`])
//!   are read from every registered feature whatever the toggle (the index and the CLI have no
//!   settings layer; a toggle must never rebuild the index). The tables that run them stay
//!   where they were: `cli::registry`, `managed_skills`, `index::schema`.
//! - `start` at launch runs while `install` holds the settings read lock: it must not write
//!   settings (a start after launch holds no lock).

use crate::cli::registry::CommandSpec;
use crate::config::{ConfigValue, Settings};
use crate::error::AppError;
use crate::index::kinds::FileKind;
use crate::ipc::IpcCommand;
use crate::managed_skills::BundledSkill;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tauri::ipc::Invoke;
use tauri::{AppHandle, Manager, Runtime};

pub mod guidance;
pub mod host;
pub(crate) mod lifecycle;
#[cfg(test)]
mod nesting;
pub mod points;
pub mod recovery;
pub mod runtime;
pub mod scope;
pub mod secrets;

pub use host::{host_list, host_number, host_text, Host, HostKind, TauriHost, HOST_ENV};
#[cfg(test)]
pub(crate) use host::{HostGuard, SHIPPED_HOST_PLAN};
#[allow(unused_imports)]
pub use lifecycle::{Busy, Settle, STARTED_EVENT, STOPPED_EVENT, STRIKE_LIMIT};
#[allow(unused_imports)]
pub use runtime::{Boot, Containment, Features, Running};
use scope::FeatureScope;
pub(crate) use secrets::declared_host_keys;

/// Runs `body` with the host's Tauri `AppHandle<R>` (Wry in builds, MockRuntime in tests).
/// The temporary bridge for feature glue whose Tauri runtime is not yet extracted to the named
/// host ports; it fails closed: a `start` without a Tauri host returns an error the lifecycle
/// contains, and a hook logs one warning and does nothing.
macro_rules! tauri_app_body {
    ($host:expr, $app:ident => $body:expr) => {{
        if let Some($app) = crate::features::host::tauri_app::<tauri::Wry>($host) {
            Some($body)
        } else {
            #[cfg(test)]
            {
                crate::features::host::tauri_app::<tauri::test::MockRuntime>($host)
                    .map(|$app| $body)
            }
            #[cfg(not(test))]
            {
                None
            }
        }
    }};
}
pub(crate) use tauri_app_body;

macro_rules! with_tauri_app {
    (start, $host:expr, $id:expr, $app:ident => $body:expr) => {
        match crate::features::tauri_app_body!($host, $app => $body) {
            Some(result) => result,
            None => Err(format!("feature {} needs a Tauri host", $id)),
        }
    };
    ($hook:literal, $host:expr, $id:expr, $app:ident => $body:expr) => {
        match crate::features::tauri_app_body!($host, $app => $body) {
            Some(()) => {}
            None => log::warn!(
                "feature {}: {} skipped, a Tauri host is required",
                $id,
                $hook
            ),
        }
    };
}
pub(crate) use with_tauri_app;

/// Makes a stop look for leftovers after `delay`, with the release builds' enforcement (kill and
/// strike): tests of a stop that must leave nothing alive.
#[cfg(test)]
pub(crate) fn enforce_settle_for_test<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    delay: std::time::Duration,
) {
    if let Some(host) = TauriHost::from_app(app) {
        if let Some(features) = host.features() {
            lifecycle::set_settle(
                &features,
                Settle {
                    delay,
                    enforce: true,
                },
            );
        }
    }
}

#[cfg(test)]
mod containment_tests;
#[cfg(test)]
mod contract_tests;
#[cfg(test)]
pub(crate) mod core_names_no_feature_tests;
#[cfg(test)]
mod escape_hatch_tests;
#[cfg(test)]
pub(crate) mod fixture;
#[cfg(test)]
mod ipc_tests;
#[cfg(test)]
mod lifecycle_tests;
#[cfg(test)]
mod nesting_tests;

#[path = "../../../features/agent/rust/mod.rs"]
mod agent;
#[path = "../../../features/bases/rust/mod.rs"]
pub(crate) mod bases;
#[path = "../../../features/charts/rust/mod.rs"]
pub(crate) mod charts;
#[path = "../../../features/code-files/rust/mod.rs"]
pub(crate) mod code_files;
#[path = "../../../features/dataview/rust/mod.rs"]
mod dataview;
#[path = "../../../features/excalidraw/rust/mod.rs"]
mod excalidraw;
#[path = "../../../features/gateway/rust/mod.rs"]
pub(crate) mod gateway;
#[path = "../../../features/git/rust/mod.rs"]
pub(crate) mod git;
#[path = "../../../features/graph/rust/mod.rs"]
mod graph;
#[path = "../../../features/heading-colors/rust/mod.rs"]
mod heading_colors;
#[path = "../../../features/icons/rust/mod.rs"]
pub(crate) mod icons;
#[path = "../../../features/lint/rust/mod.rs"]
mod lint;
#[path = "../../../features/obsidian-host/rust/mod.rs"]
pub(crate) mod obsidian_host;
#[path = "../../../features/opencode/rust/mod.rs"]
pub(crate) mod opencode;
#[path = "../../../features/pdf/rust/mod.rs"]
pub(crate) mod pdf;
#[path = "../../../features/python/rust/mod.rs"]
mod python;
#[path = "../../../features/server/rust/mod.rs"]
mod server;
#[path = "../../../features/skills/rust/mod.rs"]
mod skills;
#[path = "../../../features/spellcheck/rust/mod.rs"]
mod spellcheck;
#[path = "../../../features/tasks/rust/mod.rs"]
mod tasks;

/// The parts of `feature.json` Rust reads. `build.rs` reads the same file for the ACL, so the
/// manifest is the only place a command name is declared.
// `name`, `version` and `rust` are read by the contract tests and by the contributions below.
#[allow(dead_code)]
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default = "default_true")]
    pub enabled_by_default: bool,
    #[serde(default)]
    pub rust: RustPart,
    #[serde(default)]
    pub contributes: Contributes,
    /// Hooks this feature owns (ADR 2026-11-20 "let features cooperate...").
    #[serde(default)]
    pub points: Vec<PointDecl>,
    /// Points of other features (or `core.*`) this feature adds behaviour to.
    #[serde(default)]
    pub extends: Vec<String>,
    /// The prefix of this feature's settings keys when it is not the feature id: a backend of the
    /// agent keeps its settings under `agent.<id>.` next to the agent's own. The contract test
    /// holds every key of the fragment to `<namespace>.`.
    #[serde(default)]
    pub settings_namespace: Option<String>,
    /// The feature this one is nested under (ADR 2026-12-02): it lives only while the parent
    /// does, and Settings lists it under the parent. One level deep, the parent exists: the
    /// contract test and `build.rs` hold both.
    #[serde(default)]
    pub parent: Option<String>,
    /// The feature runs on the headless host (`writer serve`) as well as the desktop
    /// (SPECs/server-mode-spec.md 2.2).
    #[serde(default)]
    pub host: bool,
    /// Host-only (implies `host`): the desktop must not load it, list it or merge its settings
    /// fragment even when its switch is on.
    #[serde(default)]
    pub host_only: bool,
    /// The feature's children are agent CLIs or sandboxes and therefore run with the host spawn
    /// identity (`writer-agent`); host-owned features such as `git` set it to `false`.
    /// A `host: true` manifest must state it explicitly (safe by default when omitted).
    #[serde(default)]
    pub spawns_agent_children: Option<bool>,
}

/// `hostOnly` implies `host` (SPECs/server-mode-spec.md 2.2); a manifest that breaks the rule is
/// refused by the registry test (and skipped by the plan at runtime).
pub fn check_host_flags(manifest: &Manifest) -> Result<(), String> {
    if manifest.host_only && !manifest.host {
        return Err(format!("{}: hostOnly requires host: true", manifest.id));
    }
    if manifest.host && manifest.spawns_agent_children.is_none() {
        return Err(format!(
            "{}: a host feature must state spawnsAgentChildren (true or false)",
            manifest.id
        ));
    }
    Ok(())
}

/// A point the feature owns: `id` is `<feature id>.<point>`, `kind` is `hook` (the only kind built).
#[allow(dead_code)]
#[derive(Debug, Clone, Deserialize)]
pub struct PointDecl {
    pub id: String,
    pub kind: String,
    pub side: String,
}

/// The parts of `contributes` Rust reads (the rest is the web half's). The id lists name what the
/// web half registers; the contract test checks their shape and a TypeScript test ties them to
/// the `defineFeature` call.
#[allow(dead_code)]
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Contributes {
    /// Secrets the feature owns (spec "Feature settings and secrets").
    #[serde(default)]
    pub secrets: Vec<secrets::SecretDecl>,
    #[serde(default)]
    pub docks: Vec<String>,
    #[serde(default)]
    pub sidebar_panels: Vec<String>,
    #[serde(default)]
    pub sidebar_actions: Vec<String>,
    #[serde(default)]
    pub status_items: Vec<String>,
    #[serde(default)]
    pub overlays: Vec<String>,
    /// Menu surface (`editor-body`, `sidebar-file`, ...) to contributed item ids.
    #[serde(default)]
    pub menus: BTreeMap<String, Vec<String>>,
}

impl Contributes {
    /// Every id-list point as (point name, ids): one table for the checks that walk them all.
    #[cfg(test)]
    pub fn id_lists(&self) -> Vec<(String, &Vec<String>)> {
        let mut lists = vec![
            ("docks".to_string(), &self.docks),
            ("sidebarPanels".to_string(), &self.sidebar_panels),
            ("sidebarActions".to_string(), &self.sidebar_actions),
            ("statusItems".to_string(), &self.status_items),
            ("overlays".to_string(), &self.overlays),
        ];
        lists.extend(
            self.menus
                .iter()
                .map(|(s, ids)| (format!("menus.{s}"), ids)),
        );
        lists
    }
}

#[allow(dead_code)]
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RustPart {
    #[serde(default)]
    pub commands: Vec<String>,
    #[serde(default)]
    pub events: Vec<String>,
    /// The `Feature` hooks the feature implements (`start`, `stop`, `onWorkspaceOpen`,
    /// `onWorkspaceClose`, `onExit`): documentation for the Features section, vocabulary checked by the contract test.
    #[serde(default)]
    pub hooks: Vec<String>,
    /// Commands the app registers itself (they are not a plugin's, so a plugin name or ACL would
    /// change their IPC names) that this feature's kill switch and failure state gate: [`gate`]
    /// answers `FeatureUnavailable` for them while the feature is off. Not part of `has_rust`.
    #[serde(default, rename = "gatedCommands")]
    pub gated_commands: Vec<String>,
    /// The ids of the file kinds the feature contributes ([`Feature::file_kinds`]): the contract
    /// test ties them to the code. Not part of `has_rust`.
    #[serde(default, rename = "fileKinds")]
    pub file_kinds: Vec<String>,
}

fn default_true() -> bool {
    true
}

impl Manifest {
    /// Does the feature have a Rust half? A feature without commands, events or hooks is
    /// TypeScript-only: no plugin, no ACL, nothing in [`registry`].
    #[cfg(test)]
    pub fn has_rust(&self) -> bool {
        !self.rust.commands.is_empty()
            || !self.rust.events.is_empty()
            || !self.rust.hooks.is_empty()
            || !self.rust.gated_commands.is_empty()
    }

    /// The settings key of this feature's kill switch.
    pub fn enabled_key(&self) -> String {
        format!("features.{}.enabled", self.id)
    }
}

/// A feature's commands, as the closure Tauri's `invoke_handler` takes.
pub type InvokeHandler<R> = Box<dyn Fn(Invoke<R>) -> bool + Send + Sync + 'static>;

/// One first-party feature, object-safe and Tauri-free so both the desktop and a headless host
/// run the same registry. Every method but `manifest_source` has a default, so a feature states
/// only what it needs.
pub trait Feature: Send + Sync {
    /// `include_str!` of the feature's `feature.json` (the id, the kill-switch default, the
    /// commands and events).
    fn manifest_source(&self) -> &'static str;
    /// `include_str!` of the feature's `settings.schema.json` fragment, if it has settings.
    fn settings_source(&self) -> Option<&'static str> {
        None
    }

    /// The feature switches on: at launch, in Settings > Features, or "Turn back on". Build the
    /// state (`scope.manage`) and start whatever runs (`scope.spawn`, `process`, `timer`,
    /// `observe`, `listen`): the scope releases it all when the feature stops, so the feature
    /// keeps nothing in a static. An `Err` is logged and the feature is off for the session (no
    /// hook runs). At launch it runs while the settings read lock is held: never write settings.
    fn start(&self, _host: &dyn Host, _scope: &FeatureScope) -> Result<(), String> {
        Ok(())
    }
    /// The feature switches off or fails over, before its scope is dropped: flush what must not
    /// be lost (a pending save). Not called for a feature that failed, nor at app exit (`on_exit`).
    fn stop(&self, _host: &dyn Host) {}
    /// A window now has a workspace root (open, switch or restore), and for every such window
    /// when the feature is started after launch.
    #[allow(dead_code)] // no feature uses it yet
    fn on_workspace_open(&self, _host: &dyn Host, _label: &str, _root: &Path) {}
    /// A window was destroyed or left its workspace (and, at a stop, every window): stop what it
    /// started for `label`.
    fn on_workspace_close(&self, _host: &dyn Host, _label: &str) {}
    /// `RunEvent::Exit`.
    fn on_exit(&self, _host: &dyn Host) {}

    /// The feature is not running: it did not start at launch (switched off, safe mode, a
    /// failed setup) or it stopped (switched off, failed). Put back the core flag it feeds
    /// (`icons::set_enabled`, the code-files policy) to its off state; `start` sets it on. This
    /// is the one place a flag follows the feature, so a failed feature never leaves it on.
    fn off(&self) {}
    /// A global setting was written (and once at startup, before `install`), whether or not the
    /// feature runs: feed the core state that depends on settings other than the switch. Runs
    /// under the settings lock: read `settings`, never write it.
    fn apply_settings(&self, _settings: &Settings) {}

    /// The feature's control surface (`gateway.*`): reached through the registry so the control
    /// command table names no feature internals. `None` for every feature but the gateway.
    fn control_call(
        &self,
        _host: &dyn Host,
        _command: &str,
        _args: &crate::control::protocol::ControlArgs,
    ) -> Option<Result<serde_json::Value, crate::ipc::protocol::IpcError>> {
        None
    }

    /// Does this feature handle `command` on the control seam? Used to refuse a failed feature's
    /// commands with `FeatureOff` without running its handler.
    fn handles_control_command(&self, _command: &str) -> bool {
        false
    }

    /// Does this feature still answer `command` when it failed this session (a read-only status
    /// probe)? False for every mutating command.
    fn control_call_when_failed(&self, _command: &str) -> bool {
        false
    }

    /// The host's chat session store for control follow/ownership/actions, when this feature
    /// owns one (the gateway's host agent). `None` for every other feature; the default keeps
    /// the control channel free of feature names.
    fn control_chat_sessions(
        &self,
        _host: &dyn Host,
    ) -> Option<std::sync::Arc<crate::agent::session::AgentSessions>> {
        None
    }

    /// Close a host-owned chat's agent session and drop its feature-side state (the gateway's
    /// host agent: clears its opens/sinks/writer slots and closes the session). The neutral seam
    /// the handoff uses instead of naming the feature's session store.
    fn close_host_chat(&self, _host: &dyn Host, _chat_id: &str) {}

    /// Flush a host-owned chat's pending note write before the control channel reads the note
    /// (the gateway's host agent flushes its `ChatNoteWriter` slot past the debounce). The
    /// neutral seam beside [`close_host_chat`], walked the same way. `Err`: the chat could not be
    /// saved, so the note on disk is older than the chat.
    fn flush_host_chat(
        &self,
        _host: &dyn Host,
        _chat_id: &str,
    ) -> Result<(), crate::agent::chat_store::ChatStoreError> {
        Ok(())
    }

    /// A host-owned chat note changed through the control channel (archive/delete from a paired
    /// desktop), where the write is marked as Writer's own and the watcher observer ignores it.
    /// The feature that owns the chat reacts (the gateway reconciles its chat bindings).
    fn host_chat_changed(&self, _host: &dyn Host, _chat_id: &str) {}

    /// Secret names an agent chat of this feature asked for and the host has not answered yet
    /// (names only, never values): the gateway's pending `SecretRequest`s for the control channel.
    fn pending_secret_names(&self, _host: &dyn Host) -> Vec<String> {
        Vec::new()
    }

    /// Every pending host-agent secret request for `name` as `(chat_id, request_id, project)`
    /// in deterministic order (the agent consumer's grant scope; names only, never values).
    fn pending_secret_targets(
        &self,
        _host: &dyn Host,
        _name: &str,
    ) -> Vec<(String, String, Option<String>)> {
        Vec::new()
    }

    /// Store a host-agent secret value and answer the pending request of that name through the
    /// agent core's normal secret path. False when no live chat of this feature asked for it.
    fn answer_secret(&self, _host: &dyn Host, _name: &str) -> bool {
        false
    }

    /// The agent session store a non-agent feature owns (the gateway's chats), for the host
    /// chat lookup (issue #121 M4). `None` for features with no agent chats.
    fn chat_sessions(&self, _host: &dyn Host) -> Option<Arc<crate::agent::session::AgentSessions>> {
        None
    }

    /// `writer` CLI commands, appended to `cli::registry::COMMANDS`.
    fn cli_commands(&self) -> &'static [CommandSpec] {
        &[]
    }
    /// Commands the `writer` CLI may send to the running app over the local socket, added to
    /// the core allowlist `ipc::commands::CORE` while the feature runs (`ipc::Registry`). Pure
    /// data like `cli_commands`: each names this feature in `IpcCommand::feature`, so the server
    /// answers `feature_off` while its switch is off or it failed. A handler is plain async code
    /// over `ipc::Call`; vault confinement is `Call::confine_existing`, never a path check of
    /// its own.
    fn ipc_commands(&self) -> &'static [IpcCommand] {
        &[]
    }
    /// The kinds of reader of secrets this feature owns (`secret_consumers`): Settings > Secrets
    /// shows one toggle per consumer of a live feature, and a consumer whose feature is off reads
    /// nothing. Pure data.
    fn secret_consumers(&self) -> &'static [crate::secret_consumers::Consumer] {
        &[]
    }
    /// Managed agent skills, appended to `managed_skills::SKILLS` (changing one needs a
    /// `BUNDLE_VERSION` bump, a test says so).
    fn skills(&self) -> &'static [BundledSkill] {
        &[]
    }
    /// SQL appended to the vault index schema; part of the index schema version.
    fn index_ddl(&self) -> Option<&'static str> {
        None
    }
    /// The file kinds the feature adds to listing and search (`index::kinds`): the suffixes it
    /// owns, the gate that lists it and, optionally, the extractor that makes its files
    /// searchable by content. Pure data like `cli_commands`, read whatever the toggle: the
    /// kind's gate decides whether it is listed. Each id is named in `rust.fileKinds`.
    fn file_kinds(&self) -> &'static [FileKind] {
        &[]
    }
    /// What the feature tells every agent about its tool and the shell commands the tool
    /// replaces ([`guidance`]). Pure data read in the app and in the `writer` MCP process, only
    /// while the feature is on; `None` when the tool cannot run (nothing to promise).
    fn agent_guidance(
        &self,
        _data_dir: &Path,
        _find: &guidance::Finder<'_>,
    ) -> Option<guidance::Guidance> {
        None
    }
    /// The version rule of one agent backend this feature owns, for a found version. Asked by
    /// the headless host's `host.info` even when the feature itself is not started on that host
    /// (and its `agent.backends` point therefore has no answer): `None` when this feature does
    /// not own `backend`'s version rule.
    fn agent_version_policy(
        &self,
        _backend: &str,
        _version: Option<&str>,
    ) -> Option<crate::agent::backend::VersionPolicy> {
        None
    }

    fn manifest(&self) -> Result<Manifest, serde_json::Error> {
        serde_json::from_str(self.manifest_source())
    }
}

/// The Tauri-only half of a feature: registration that needs a runtime (`invoke_handler`). A
/// feature with commands implements this for every runtime; the desktop glue registers their
/// plugins, and a headless host registers none. `manifest_source` and the pure data come from
/// [`Feature`].
pub trait TauriFeature<R: Runtime>: Feature {
    /// The feature's commands as one invoke handler (`None` without commands). The runner builds
    /// the Tauri plugin named after the id around it and wraps it in [`contain`]: the feature
    /// never builds a plugin or guards a command itself.
    fn invoke_handler(&self) -> Option<InvokeHandler<R>> {
        None
    }
}

/// The registered features, in startup order (teardown runs reversed).
static REGISTRY: &[&'static dyn Feature] = &[
    &agent::Agent,
    &bases::Bases,
    &charts::Charts,
    &code_files::CodeFiles,
    &dataview::Dataview,
    &excalidraw::Excalidraw,
    &git::Git,
    &graph::Graph,
    &heading_colors::HeadingColors,
    &icons::Icons,
    &lint::Lint,
    &obsidian_host::ObsidianHost,
    &opencode::Opencode,
    &pdf::Pdf,
    &python::Python,
    &server::Server,
    &skills::Skills,
    &spellcheck::Spellcheck,
    &tasks::Tasks,
    &gateway::Gateway,
];

/// Every registered first-party feature, in startup order (teardown runs reversed). A
/// TypeScript-only feature is not listed: its manifest alone is enough.
pub fn registry() -> &'static [&'static dyn Feature] {
    REGISTRY
}

/// The features of `features` that `host_kind` runs (`HostKind::runs_feature`), in order: the
/// one host-kind filter for readers that walk a feature list (settings fragments, `apply_settings`,
/// guidance).
pub fn runnable(
    features: &[&'static dyn Feature],
    host_kind: HostKind,
) -> Vec<&'static dyn Feature> {
    let all = manifests_of(features);
    features
        .iter()
        .copied()
        .filter(|f| f.manifest().is_ok_and(|m| host_kind.runs_feature(&m, &all)))
        .collect()
}

/// The features that register Tauri command plugins, in startup order. A headless host ignores
/// this list (it registers no Tauri command handlers).
#[allow(unused_mut)]
pub fn tauri_registry<R: Runtime>() -> Vec<&'static dyn TauriFeature<R>> {
    let mut list: Vec<&'static dyn TauriFeature<R>> = vec![
        &agent::Agent,
        &bases::Bases,
        &charts::Charts,
        &dataview::Dataview,
        &excalidraw::Excalidraw,
        &git::Git,
        &graph::Graph,
        &icons::Icons,
        &lint::Lint,
        &opencode::Opencode,
        &server::Server,
        &skills::Skills,
        &spellcheck::Spellcheck,
        &tasks::Tasks,
    ];
    #[cfg(test)]
    list.push(&fixture::FixtureHello);
    list
}

/// The switch rule: `features.<id>.enabled` when it is a boolean, else the manifest default.
/// One rule for the settings layer (`is_enabled`), the live host (`own_switch`) and the CLI.
fn switch_bool(value: Option<bool>, manifest: &Manifest) -> bool {
    value.unwrap_or(manifest.enabled_by_default)
}

fn switch_value(value: Option<&ConfigValue>, manifest: &Manifest) -> bool {
    switch_bool(value.and_then(|v| v.as_bool()), manifest)
}

/// Is the feature switched on? `features.<id>.enabled` at the global scope (a vault's config can
/// not switch a feature of the app), the manifest default when the setting is absent.
pub fn is_enabled(settings: &Settings, manifest: &Manifest) -> bool {
    switch_value(
        settings.get_global_or_default(&manifest.enabled_key()),
        manifest,
    )
}

/// Why a feature is switched off ([`off_reason`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Off {
    /// Its own switch.
    Itself,
    /// Its parent's switch (the parent's name, for "turned off with Agent").
    WithParent(String),
    /// No switch: this host does not run the feature ([`HostKind::runs_feature`]).
    NotHere(HostKind),
}

/// The manifests of `features` (the unreadable are skipped).
fn manifests_of(features: &[&'static dyn Feature]) -> Vec<Manifest> {
    features.iter().filter_map(|f| f.manifest().ok()).collect()
}

/// Why `manifest` is not switched on, or `None`: its own switch (`own` reads one manifest's
/// switch) first, then its parent's. The one rule of nesting (ADR 2026-12-02), read by the app's
/// settings, the CLI, the skills and the plan; a parent missing from `all` counts as on (the
/// contract test refuses such a manifest).
pub fn off_reason(
    manifest: &Manifest,
    all: &[Manifest],
    own: impl Fn(&Manifest) -> bool,
) -> Option<Off> {
    if !own(manifest) {
        return Some(Off::Itself);
    }
    let parent = all
        .iter()
        .find(|m| Some(&m.id) == manifest.parent.as_ref())?;
    (!own(parent)).then(|| Off::WithParent(parent.name.clone()))
}

/// [`off_reason`] is `None`.
pub fn switched_on(manifest: &Manifest, all: &[Manifest], own: impl Fn(&Manifest) -> bool) -> bool {
    off_reason(manifest, all, own).is_none()
}

/// The features `install` sets up: enabled ones (and whose parent is) with a readable manifest.
/// A setting for an id that is not in `features` is never looked at, so a stale
/// `features.gone.enabled` is ignored.
pub fn plan(
    features: &[&'static dyn Feature],
    settings: &Settings,
    host: HostKind,
) -> Vec<&'static dyn Feature> {
    let all = manifests_of(features);
    features
        .iter()
        .copied()
        .filter(|f| match f.manifest() {
            Ok(m) => {
                if let Err(e) = check_host_flags(&m) {
                    log::error!("feature manifest host flags are invalid, feature skipped: {e}");
                    false
                } else if !host.runs_feature(&m, &all) {
                    if switched_on(&m, &all, |m| is_enabled(settings, m)) {
                        host.log_skipped(&m, &all);
                    }
                    false
                } else {
                    switched_on(&m, &all, |m| is_enabled(settings, m))
                }
            }
            Err(e) => {
                log::error!("feature manifest is unreadable, feature skipped: {e}");
                false
            }
        })
        .collect()
}

// ---------- Failure containment ----------

/// Event sent to every window when a feature failed in Rust; payload [`FailedPayload`]. The web
/// host switches that feature's web half off for the session.
pub const FAILED_EVENT: &str = "features:failed";

#[derive(Debug, Clone, Serialize)]
pub struct FailedPayload {
    pub id: String,
    pub boundary: String,
}

/// A feature that failed this session: where and when (unix ms).
#[derive(Debug, Clone, Serialize)]
pub struct Failure {
    pub id: String,
    pub boundary: String,
    pub at: u64,
}

/// What the webview needs after startup: safe mode, the settings the last crash turned off
/// (the notice), this session's failures, which features are started and which are busy
/// (Settings > Features).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub safe_mode: bool,
    pub crash_disabled: Vec<recovery::Disable>,
    pub failures: Vec<Failure>,
    /// The features whose Rust half is up: the web half of one with a Rust half registers only
    /// once its id is here (and on `features:started`).
    pub started: Vec<String>,
    /// Started features that are doing work the user would lose by turning them off.
    pub busy: Vec<Busy>,
}

/// Where a guarded piece of code runs. The name is what the log, the event and the markers carry.
#[derive(Debug, Clone, Copy)]
pub enum Boundary {
    /// `Feature::start`.
    Setup,
    /// `Feature::stop`.
    Stop,
    WorkspaceOpen,
    WorkspaceClose,
    Exit,
    /// A command handler (the synchronous part: see the module docs).
    Command,
    /// A thread or timer started through [`spawn`].
    Thread(&'static str),
    /// Native code declared through [`native`], blamed on this setting when the process dies in it.
    Native(&'static str),
    /// A contribution to a point another feature owns (`points::extend`).
    Hook(&'static str),
}

impl Boundary {
    fn name(&self) -> String {
        match self {
            Boundary::Setup => "setup".into(),
            Boundary::Stop => "stop".into(),
            Boundary::WorkspaceOpen => "on_workspace_open".into(),
            Boundary::WorkspaceClose => "on_workspace_close".into(),
            Boundary::Exit => "on_exit".into(),
            Boundary::Command => "command".into(),
            Boundary::Thread(name) => format!("thread:{name}"),
            Boundary::Native(_) => "native".into(),
            Boundary::Hook(point) => format!("hook:{point}"),
        }
    }

    /// Code that may crash natively or abort gets a marker; commands and threads run too often
    /// for file IO and are covered by `catch_unwind` alone.
    fn marks_inside(&self) -> bool {
        !matches!(
            self,
            Boundary::Command | Boundary::Thread(_) | Boundary::Hook(_)
        )
    }

    fn setting(&self) -> Option<String> {
        match self {
            Boundary::Native(setting) => Some((*setting).to_string()),
            _ => None,
        }
    }
}

/// Reads what the last run left (markers, startup counter), turns off the setting of a feature
/// the last run died in (through the one settings write path), counts this launch as not ready
/// until [`mark_ready`], and clears the stale markers. Call before [`install`].
pub fn boot(app_data_dir: &Path, settings: &mut Settings) -> Boot {
    let files = recovery::Files::new(app_data_dir);
    let found = files.read_all();
    let plan = recovery::recover(&found, recovery::run_id(), &|key| {
        settings
            .get_global_or_default(key)
            .and_then(|v| v.as_bool())
            .unwrap_or(true)
    });
    for d in &plan.disable {
        match settings.set_global(&d.setting, crate::config::ConfigValue::Bool(false)) {
            Ok(()) => log::warn!(
                "feature {} crashed the last run in {}; {} was turned off",
                d.id,
                d.boundary,
                d.setting
            ),
            Err(e) => log::error!("feature {}: could not turn {} off: {e}", d.id, d.setting),
        }
    }
    if plan.safe_mode {
        log::warn!(
            "{} launches in a row did not finish starting: safe mode (every feature off for this run)",
            found.failed_startups
        );
    }
    files.clear_found();
    files.write_failed_startups(found.failed_startups.saturating_add(1));
    Boot::from_parts(Some(files), plan.safe_mode, plan.disable)
}

/// The Tauri-free runtime of an app whose features are installed (tests read its containment and
/// points directly).
#[cfg(test)]
pub(crate) fn containment<R: Runtime>(app: &AppHandle<R>) -> Option<Arc<Features>> {
    app.try_state::<Arc<Features>>().map(|f| f.inner().clone())
}

/// The failures and recovery report, the started and the busy features, for the webview.
pub fn status<R: Runtime>(app: &AppHandle<R>) -> Status {
    let Some(host) = TauriHost::from_app(app) else {
        return Status {
            safe_mode: false,
            crash_disabled: Vec::new(),
            failures: Vec::new(),
            started: Vec::new(),
            busy: Vec::new(),
        };
    };
    let Some(features) = host.features() else {
        return Status {
            safe_mode: false,
            crash_disabled: Vec::new(),
            failures: Vec::new(),
            started: Vec::new(),
            busy: Vec::new(),
        };
    };
    status_of(&features)
}

fn status_of(features: &Features) -> Status {
    let mut status = features.containment.status();
    status.started = lifecycle::started_ids(features);
    status.busy = lifecycle::busy(features);
    status
}

/// The first finished start on any host: this launch got far enough, the startup counter resets.
/// Idempotent (it runs for every desktop page load, and once on the headless host when it has
/// lived for a short while or is asked to stop: `serve::cli::READY_AFTER`).
pub fn mark_ready_host(host: &dyn Host) {
    if let Some(features) = host.features() {
        features.containment.mark_ready();
    }
}

/// The first window finished loading: this launch got far enough, the startup counter resets.
/// Idempotent (it runs for every page load). The desktop host delegates to [`mark_ready_host`].
pub fn mark_ready<R: Runtime>(app: &AppHandle<R>) {
    if let Some(host) = TauriHost::from_app(app) {
        mark_ready_host(&host);
    }
}

/// "Restart normally" out of safe mode: the counter resets, the caller restarts the app.
pub fn forget_failed_startups<R: Runtime>(app: &AppHandle<R>) {
    if let Some(features) = app.try_state::<Arc<Features>>() {
        features.containment.forget_failed_startups();
    }
}

/// Marks the feature failed for the session, logs it once (id and boundary only; the panic hook
/// already logged the redacted payload) and tells the webview.
pub(crate) fn fail_with(features: &Features, host: &dyn Host, id: &str, boundary: &str, log: bool) {
    features.containment.record(id, boundary);
    if log {
        log::error!("feature {id} failed in {boundary} and is turned off for this session");
    }
    let payload = FailedPayload {
        id: id.to_string(),
        boundary: boundary.to_string(),
    };
    host.emit(
        FAILED_EVENT,
        serde_json::to_value(payload).unwrap_or_default(),
    );
    // a failed feature keeps no processes, threads or state
    lifecycle::stop_after_failure(features, host, id);
}

/// The one guard every feature boundary runs through: `f` under `catch_unwind`. A panic marks the
/// feature `failed`, is logged and announced, and comes back as an `Err`; the marker of a
/// boundary that may crash natively is written before `f` and removed after it.
pub(crate) fn guard_with<T>(
    features: &Features,
    host: &dyn Host,
    id: &str,
    boundary: Boundary,
    f: impl FnOnce() -> T,
) -> Result<T, String> {
    let token = boundary
        .marks_inside()
        .then(|| features.containment.enter(id, &boundary));
    let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    if let Some(token) = token {
        features.containment.leave(token);
    }
    match out {
        Ok(v) => Ok(v),
        Err(_payload) => {
            let name = boundary.name();
            fail_with(features, host, id, &name, true);
            Err(format!("panic in {name}"))
        }
    }
}

/// [`guard_with`] for the Tauri app: resolves the host from `app`.
pub fn guard<R: Runtime, T>(
    app: &AppHandle<R>,
    id: &str,
    boundary: Boundary,
    f: impl FnOnce() -> T,
) -> Result<T, String> {
    let Some(host) = TauriHost::from_app(app) else {
        return std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
            .map_err(|_| format!("panic in {}", boundary.name()));
    };
    let Some(features) = host.features() else {
        return std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
            .map_err(|_| format!("panic in {}", boundary.name()));
    };
    guard_with(&features, &host, id, boundary, f)
}

/// Declares native code of feature `id` that stays live until a clean exit (an event monitor, a
/// native observer). `f` installs it under a marker; once it succeeds the feature is recorded in
/// `active-native.json`, so that a crash while the code is live turns `setting` off on the next
/// launch. No feature uses it today (the mouse monitor that did was removed, ADR 2026-11-17
/// "deliver mouse side buttons with DOM events only"); it is the API for the next native feature.
#[allow(dead_code)]
pub fn native<R: Runtime, T>(
    app: &AppHandle<R>,
    id: &str,
    setting: &'static str,
    f: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let installed = guard(app, id, Boundary::Native(setting), f)??;
    if let Some(features) = app.try_state::<Arc<Features>>() {
        features.containment.set_active(id, setting);
    }
    Ok(installed)
}

/// The one command-layer wrapper: a failed feature's commands answer `FeatureUnavailable`
/// instead of running, and a panic in the synchronous part of a handler fails the feature and
/// rejects the call (the resolver is cloned first, a panicking handler cannot answer).
pub fn contain<R: Runtime>(
    id: String,
    handler: InvokeHandler<R>,
) -> impl Fn(Invoke<R>) -> bool + Send + Sync + 'static {
    move |invoke| {
        let app = invoke.message.webview().app_handle().clone();
        let unavailable = || AppError::FeatureUnavailable(id.clone());
        let Some(host) = TauriHost::from_app(&app) else {
            return handler(invoke);
        };
        let Some(features) = host.features() else {
            return handler(invoke);
        };
        if features.containment.is_failed(&id) {
            invoke.resolver.reject(unavailable());
            return true;
        }
        let resolver = invoke.resolver.clone();
        match guard_with(&features, &host, &id, Boundary::Command, || handler(invoke)) {
            Ok(handled) => handled,
            Err(_) => {
                resolver.reject(unavailable());
                true
            }
        }
    }
}

/// One manifest's own switch: `features.<id>.enabled` read live from the global settings (every
/// window shares them), the manifest default while the settings are not loaded.
fn own_switch(host: &dyn Host, manifest: &Manifest) -> bool {
    switch_value(
        host.global_setting(&manifest.enabled_key()).as_ref(),
        manifest,
    )
}

/// Is the feature switched on, with its parent's switch ([`off_reason`])? The one read of the
/// switches: the lifecycle decides to start or stop from it, and nothing else asks whether the
/// feature is usable ([`is_live`] does).
pub(crate) fn switch_of(features: &Features, host: &dyn Host, manifest: &Manifest) -> bool {
    switched_on(manifest, &lifecycle::all_manifests(features), |m| {
        own_switch(host, m)
    })
}

/// Is the feature usable right now: started (its Rust half is up), not failed this session, not
/// safe mode, and its parent (if it has one) started and not failed either. The one liveness:
/// the lifecycle starts and stops a feature from its switch and its parent's
/// (`lifecycle::reconcile`), so a switch just written applies here once `settings_written` ran.
/// Every Rust-side gate asks this (a gated command, a point, the IPC allowlist, held skills).
pub fn is_live_host(host: &dyn Host, id: &str) -> bool {
    let Some(features) = host.features() else {
        return false;
    };
    let up = |id: &str| !features.containment.is_failed(id) && lifecycle::is_started(&features, id);
    !features.containment.is_safe_mode()
        && up(id)
        && lifecycle::parent_of(&features, id).is_none_or(|parent| up(&parent))
}

pub fn is_live<R: Runtime>(app: &AppHandle<R>, id: &str) -> bool {
    TauriHost::from_app(app).is_some_and(|host| is_live_host(&host, id))
}

/// Wraps the app's invoke handler for a feature whose commands stay registered by the app: a
/// command named in `manifest.rust.gated_commands` runs only while [`is_live`] and through
/// [`contain`] (a failed feature answers `FeatureUnavailable`, a panic fails the feature); every
/// other command goes straight to `handler`.
pub fn gate<R: Runtime>(
    manifest: Manifest,
    handler: impl Fn(Invoke<R>) -> bool + Send + Sync + 'static,
) -> impl Fn(Invoke<R>) -> bool + Send + Sync + 'static {
    let handler = Arc::new(handler);
    let inner = handler.clone();
    let contained = contain(manifest.id.clone(), Box::new(move |invoke| inner(invoke)));
    move |invoke| {
        if !manifest
            .rust
            .gated_commands
            .iter()
            .any(|c| c == invoke.message.command())
        {
            return handler(invoke);
        }
        let app = invoke.message.webview().app_handle().clone();
        if !is_live(&app, &manifest.id) {
            invoke
                .resolver
                .reject(AppError::FeatureUnavailable(manifest.id.clone()));
            return true;
        }
        contained(invoke)
    }
}

#[cfg(test)]
pub(crate) fn fail_for_test<R: Runtime>(app: &AppHandle<R>, id: &str) {
    if let Some(host) = TauriHost::from_app(app) {
        if let Some(features) = host.features() {
            fail_with(&features, &host, id, "test", false);
        }
    }
}

/// A feature's commands run only while the feature is started (its Rust half is up): otherwise
/// the call answers `FeatureUnavailable`, so a web half that registered early, or a stale
/// window, never calls into state that is not there.
fn started_only<R: Runtime>(id: String, handler: InvokeHandler<R>) -> InvokeHandler<R> {
    Box::new(move |invoke| {
        let app = invoke.message.webview().app_handle().clone();
        if !is_started(&app, &id) {
            invoke
                .resolver
                .reject(AppError::FeatureUnavailable(id.clone()));
            return true;
        }
        handler(invoke)
    })
}

/// The Tauri plugin of a feature's commands: named after the id, handler gated by "started" and
/// contained.
fn plugin_of<R: Runtime>(id: &str, handler: InvokeHandler<R>) -> tauri::plugin::TauriPlugin<R> {
    // `Builder::new` wants a `'static` name; a feature id lives for the process, a few bytes.
    let name: &'static str = Box::leak(id.to_string().into_boxed_str());
    tauri::plugin::Builder::new(name)
        .invoke_handler(contain(
            id.to_string(),
            started_only(id.to_string(), handler),
        ))
        .build()
}

fn id_of(f: &dyn Feature) -> String {
    f.manifest().map(|m| m.id).unwrap_or_default()
}

/// Adds the plugin of every feature that has commands (started or not: a command of a feature
/// that is off answers `FeatureUnavailable`, and one switched on later needs no restart), then
/// starts the planned features through [`lifecycle::start_planned`] → `reconcile`, the same
/// single path every later toggle takes too. Called once from `setup`, after the settings layer
/// exists (the webview already exists too, as for the updater plugin). A feature whose `start` or
/// plugin fails is logged and skipped; the app and the other features keep starting. In safe mode
/// (`boot`) no feature starts.
pub fn install<R: Runtime>(app: &AppHandle<R>, settings: &Settings, boot: Boot) {
    install_with(app, registry().to_vec(), settings, boot);
}

fn install_with<R: Runtime>(
    app: &AppHandle<R>,
    features: Vec<&'static dyn Feature>,
    settings: &Settings,
    boot: Boot,
) {
    let features = Arc::new(Features::new(boot, features, HostKind::Desktop));
    app.manage(Arc::clone(&features));
    let host = TauriHost::new(app.clone(), Arc::clone(&features));
    let wanted: Vec<String> = features.all().iter().map(|f| id_of(*f)).collect();
    let handlers: Vec<(&'static dyn TauriFeature<R>, String)> = tauri_registry::<R>()
        .into_iter()
        .map(|f| (f, id_of(f)))
        .filter(|(_, id)| wanted.contains(id))
        .collect();
    add_plugins(app, &features, &host, handlers);
    install_roots(&host, &features, settings);
}

#[cfg(test)]
fn install_features<R: Runtime>(
    app: &AppHandle<R>,
    features: Vec<&'static dyn Feature>,
    settings: &Settings,
) {
    install_booted(app, features, settings, Boot::none());
}

#[cfg(test)]
fn install_booted<R: Runtime>(
    app: &AppHandle<R>,
    features: Vec<&'static dyn Feature>,
    settings: &Settings,
    boot: Boot,
) {
    install_with(app, features, settings, boot);
}

fn add_plugins<R: Runtime>(
    app: &AppHandle<R>,
    features: &Features,
    host: &TauriHost<R>,
    handlers: Vec<(&'static dyn TauriFeature<R>, String)>,
) {
    for (f, id) in handlers {
        let added = guard_with(features, host, &id, Boundary::Setup, || {
            match f.invoke_handler() {
                Some(handler) => app
                    .plugin(plugin_of(&id, handler))
                    .map_err(|e| e.to_string()),
                None => Ok(()),
            }
        })
        .and_then(|r| r);
        if let Err(e) = added {
            // a panic was announced by the guard; a plain error is announced here
            if !e.starts_with("panic in ") {
                fail_with(features, host, &id, "setup", false);
            }
            log::error!(
                "feature {id} could not add its commands and is disabled for this session: {e}"
            );
        }
    }
}

/// The host-neutral install core: starts the planned features, leaves the off flags of the others
/// in their off state, and refreshes the skill bundle. Shared by the desktop [`install`] and a
/// headless host (no Tauri plugin registration). The host kind is the one `features` was built
/// with, so the launch plan and the live lifecycle cannot disagree.
pub fn install_roots(host: &dyn Host, features: &Arc<Features>, settings: &Settings) {
    let safe_mode = features.containment.is_safe_mode();
    if !safe_mode {
        let planned = plan(features.all(), settings, features.host_kind);
        for (id, error) in lifecycle::start_planned(features, host, planned) {
            log::error!("feature {id} failed to start and is disabled for this session: {error}");
        }
    }
    // a feature that is not running leaves its core flag in the off state
    for f in features.all() {
        let id = id_of(*f);
        if !lifecycle::is_started(features, &id) {
            let _ = guard_with(features, host, &id, Boundary::Stop, || f.off());
        }
    }
    // the skill bundle of this run, once every feature has its state, off the thread that runs
    // the setup (the app's setup names the folder; a test runtime has none and writes nothing).
    // A chat that starts before it is written simply has no bundle.
    if host.skills_bundle_home().is_some() {
        let host = host.clone_host();
        let spawned = std::thread::Builder::new()
            .name("skills-bundle".into())
            .spawn(move || {
                // under the toggle lock, like every switch: the live set it reads is the one it
                // writes, and a switch cannot slip in between and be overwritten by a stale set
                if let Some(features) = host.features() {
                    lifecycle::under_toggle(&features, || {
                        refresh_skills_bundle_host(&*host, crate::managed_skills::Sweep::Startup);
                        // no chat of this run exists yet: the folders of user skills left by earlier
                        // runs go (ADR 2026-12-02)
                        if let Some(home) = host.skills_bundle_home() {
                            crate::managed_skills::sweep_user_skills(&home);
                        }
                    });
                }
            });
        if let Err(e) = spawned {
            log::warn!("skill bundle: could not start the writer thread: {e}");
        }
    }
}

/// Feeds every desktop feature's settings-dependent core state (`Feature::apply_settings`): at
/// startup and after every global write, under the settings lock.
pub fn apply_settings(settings: &Settings) {
    apply_settings_of(registry(), settings, HostKind::Desktop);
}

/// [`apply_settings`] for the headless host's view (`HostKind::Host`, the one host-kind rule).
pub fn apply_settings_host(settings: &Settings) {
    apply_settings_of(registry(), settings, HostKind::Host);
}

fn apply_settings_of(features: &[&'static dyn Feature], settings: &Settings, host_kind: HostKind) {
    for f in runnable(features, host_kind) {
        f.apply_settings(settings);
    }
}

/// The joined guidance of the features that are on, for the agent's system block, the MCP
/// `initialize` answer and the shell deny (ADR 2026-12-01). Read for the desktop host.
pub fn agent_guidance(data_dir: &Path, find: &guidance::Finder<'_>) -> guidance::Guidance {
    agent_guidance_of(registry(), data_dir, find, HostKind::Desktop)
}

/// Backend ids a chat may name: Claude plus every registered feature extending
/// `agent.backends` (the desktop's list; independent of which features are live on a host).
pub fn registered_agent_backends() -> Vec<String> {
    let mut out = vec![crate::agent::api::BACKEND_CLAUDE.to_string()];
    for f in registry() {
        let Ok(m) = f.manifest() else { continue };
        if m.extends.iter().any(|p| p == "agent.backends") && !out.contains(&m.id) {
            out.push(m.id);
        }
    }
    out
}

/// Backend ids usable on `host`: Claude plus every registered `agent.backends` feature that is
/// live on `host` and answers the point.
pub fn live_agent_backends(
    host: &dyn Host,
    points: &crate::features::points::Points,
) -> Vec<String> {
    let mut out = vec![crate::agent::api::BACKEND_CLAUDE.to_string()];
    for f in registry() {
        let Ok(m) = f.manifest() else { continue };
        if !m.extends.iter().any(|p| p == "agent.backends") {
            continue;
        }
        if !is_live_host(host, &m.id) {
            continue;
        }
        if points.ask(&crate::agent::api::BACKENDS, &m.id).is_some() && !out.contains(&m.id) {
            out.push(m.id);
        }
    }
    out
}

/// The default agent backend for a host chat: `agent.default-backend` when it is a live
/// backend, else Claude (the twin of the web picker's `resolveDefaultBackend`).
pub fn default_agent_backend(
    host: &dyn Host,
    points: Option<&crate::features::points::Points>,
) -> String {
    let live = match points {
        Some(points) => live_agent_backends(host, points),
        None => vec![crate::agent::api::BACKEND_CLAUDE.to_string()],
    };
    let wanted = host
        .global_setting("agent.default-backend")
        .and_then(|v| v.text())
        .unwrap_or_default();
    if !wanted.is_empty() && live.iter().any(|id| id == &wanted) {
        wanted
    } else {
        crate::agent::api::BACKEND_CLAUDE.to_string()
    }
}

/// [`agent_guidance`] for a headless host, over every feature it can run (`HostKind::Host`): what the
/// host's agent sessions tell the agent about the features' tools.
pub fn agent_guidance_host(host: &dyn Host) -> guidance::Guidance {
    let Some(features) = host.features() else {
        return guidance::Guidance::default();
    };
    let Some(dir) = host.app_data_dir() else {
        return guidance::Guidance::default();
    };
    let live = runnable(features.all(), HostKind::Host);
    let find = |n: &str| crate::plugin_env::which(n).ok().flatten();
    guidance::collect(&live, &dir, &find)
}

/// Route one feature control command (`gateway.*`) to the feature that handles it (its
/// `Feature::control_call`), under the feature boundary guard. A feature that failed this
/// session refuses every command except the read-only status probe with `FeatureOff` (nothing
/// is written); a feature that is merely off still answers its config/status commands. `None`
/// when no feature knows the command. The desktop never loads the gateway, so this is a host
/// control path only.
pub fn control_call(
    host: &dyn Host,
    command: &str,
    args: &crate::control::protocol::ControlArgs,
) -> Option<Result<serde_json::Value, crate::ipc::protocol::IpcError>> {
    let features = host.features();
    for f in registry() {
        if let Some(fs) = &features {
            let id = f.manifest().map(|m| m.id).unwrap_or_default();
            if fs.containment.is_failed(&id) {
                if !f.handles_control_command(command) {
                    continue;
                }
                if !f.control_call_when_failed(command) {
                    return Some(Err(crate::ipc::protocol::IpcError::new(
                        crate::ipc::protocol::ErrorCode::FeatureOff,
                        "the feature failed this session",
                    )));
                }
            }
        }
        let outcome = match &features {
            Some(fs) => {
                let id = f.manifest().map(|m| m.id).unwrap_or_default();
                guard_with(fs, host, &id, Boundary::Command, || {
                    f.control_call(host, command, args)
                })
            }
            None => Ok(f.control_call(host, command, args)),
        };
        match outcome {
            Ok(Some(result)) => return Some(result),
            Ok(None) => continue,
            Err(message) => {
                return Some(Err(crate::ipc::protocol::IpcError::new(
                    crate::ipc::protocol::ErrorCode::Internal,
                    message,
                )))
            }
        }
    }
    None
}

/// Every live feature's pending host-agent secret request names (names only).
pub fn pending_secret_names(host: &dyn Host) -> Vec<String> {
    let mut names = Vec::new();
    for f in registry() {
        let id = f.manifest().map(|m| m.id).unwrap_or_default();
        if !is_live_host(host, &id) {
            continue;
        }
        names.extend(f.pending_secret_names(host));
    }
    names.sort();
    names.dedup();
    names
}

/// Every pending host-agent secret request for `name` across the live host features, sorted
/// deterministically.
pub fn pending_secret_targets(
    host: &dyn Host,
    name: &str,
) -> Vec<(String, String, Option<String>)> {
    let mut targets = Vec::new();
    for f in registry() {
        let id = f.manifest().map(|m| m.id).unwrap_or_default();
        if !is_live_host(host, &id) {
            continue;
        }
        targets.extend(f.pending_secret_targets(host, name));
    }
    targets.sort();
    targets.dedup();
    targets
}

/// Answer the pending host-agent secret request `name` through the owning live feature.
pub fn answer_secret(host: &dyn Host, name: &str) -> bool {
    for f in registry() {
        let id = f.manifest().map(|m| m.id).unwrap_or_default();
        if !is_live_host(host, &id) {
            continue;
        }
        if f.answer_secret(host, name) {
            return true;
        }
    }
    false
}

fn agent_guidance_of(
    features: &[&'static dyn Feature],
    data_dir: &Path,
    find: &guidance::Finder<'_>,
    host_kind: HostKind,
) -> guidance::Guidance {
    let live = runnable(features, host_kind);
    guidance::collect(&live, data_dir, find)
}

/// Feature CLI commands, for `cli::registry`.
pub fn cli_commands() -> Vec<&'static CommandSpec> {
    cli_commands_of(registry())
}

fn cli_commands_of(features: &[&'static dyn Feature]) -> Vec<&'static CommandSpec> {
    features.iter().flat_map(|f| f.cli_commands()).collect()
}

/// File kinds of every registered feature, for `index::kinds`.
pub fn file_kinds() -> Vec<&'static FileKind> {
    file_kinds_of(registry())
}

fn file_kinds_of(features: &[&'static dyn Feature]) -> Vec<&'static FileKind> {
    features.iter().flat_map(|f| f.file_kinds()).collect()
}

/// The ids of the registered features `is_on` says are off: what a kind gated by a feature switch
/// reads (`code_files::Policy::features_off`). `is_on` is the caller's way to read the switch
/// (live settings in the app, [`cli_enabled`] in the CLI), like [`held_skills`].
pub fn switched_off(is_on: impl Fn(&Manifest) -> bool) -> std::collections::HashSet<String> {
    let all = manifests_of(registry());
    all.iter()
        .filter(|m| !switched_on(m, &all, &is_on))
        .map(|m| m.id.clone())
        .collect()
}

/// The secret consumers of the features that are live right now, in registry order: what
/// Settings > Secrets offers a toggle for.
pub fn live_secret_consumers<R: Runtime>(
    app: &AppHandle<R>,
) -> Vec<crate::secret_consumers::Consumer> {
    registry()
        .iter()
        .filter(|f| {
            f.manifest()
                .is_ok_and(|m| !f.secret_consumers().is_empty() && is_live(app, &m.id))
        })
        .flat_map(|f| f.secret_consumers().iter().copied())
        .collect()
}

/// IPC commands of every registered feature, for the CLI client's per-command wait.
pub fn ipc_commands() -> Vec<&'static IpcCommand> {
    ipc_commands_of(registry())
}

fn ipc_commands_of(features: &[&'static dyn Feature]) -> Vec<&'static IpcCommand> {
    features.iter().flat_map(|f| f.ipc_commands()).collect()
}

/// The IPC commands of the features that are started: what the app's
/// socket accepts besides the core commands. A feature that is off, or failed to start, adds none.
pub fn running_ipc_commands<R: Runtime>(app: &AppHandle<R>) -> Vec<&'static IpcCommand> {
    let Some(features) = app.try_state::<Arc<Features>>() else {
        return Vec::new();
    };
    ipc_commands_of(&lifecycle::running_features(&features))
}

/// A socket command of feature `id` panicked: the feature is failed for the session, like at any
/// other boundary.
pub fn fail_ipc_command<R: Runtime>(app: &AppHandle<R>, id: &str) {
    if let Some(host) = TauriHost::from_app(app) {
        fail_ipc_command_host(&host, id);
    }
}

/// [`fail_ipc_command`] on any host (the headless host's `ipc::Host`).
pub fn fail_ipc_command_host(host: &dyn Host, id: &str) {
    if let Some(features) = host.features() {
        fail_with(&features, host, id, "ipc", true);
    }
}

/// Why feature `id` serves nothing on a `host`, for code that has no settings layer (the `writer`
/// CLI and every tool, in the app or not): the host does not run it
/// ([`HostKind::runs_feature`]), or it is switched off in the global `config` file in `data_dir`
/// ([`is_enabled`]'s rule over [`off_reason`]). `None` when it is on, and for an id that is not a
/// registered feature (the CLI never gates what is not a feature). The one gate of a feature's
/// commands and tools, whatever route asks (`cli::feature_off`). With no data folder there is no
/// switch to read: the manifest's default.
pub fn cli_off(data_dir: Option<&Path>, id: &str, host: HostKind) -> Option<Off> {
    let all = manifests_of(registry());
    let manifest = all.iter().find(|m| m.id == id)?;
    if !host.runs_feature(manifest, &all) {
        return Some(Off::NotHere(host));
    }
    off_reason(manifest, &all, |m| cli_switch(data_dir, m))
}

fn cli_switch(data_dir: Option<&Path>, manifest: &Manifest) -> bool {
    // the settings of a host that cannot be read are not the defaults
    if crate::settings_snapshot::unreadable().is_some() {
        return false;
    }
    switch_bool(
        data_dir.and_then(|d| crate::config::read_global_bool(d, &manifest.enabled_key())),
        manifest,
    )
}

/// The features whose switch is off in the global `config` file, whatever this host runs: the
/// file kinds a switch gates, which the app reads from its settings the same way, so the app and
/// the `writer` commands beside it agree on the one index they share.
pub fn cli_switched_off(data_dir: &Path) -> std::collections::HashSet<String> {
    switched_off(|m| cli_switch(Some(data_dir), m))
}

/// The `writer` process has no feature lifecycle: each feature that keeps a piece of state the CLI
/// reads (the code-files policy, the icons switch, the version history's answer) installs it
/// here from the global settings file. The one place the launcher asks them, so `cli/` names none.
pub fn apply_for_cli(data_dir: &Path) {
    code_files::apply_for_cli(data_dir);
    icons::apply_for_cli(data_dir);
    git::apply_for_cli(data_dir);
}

/// [`cli_off`] is `None` on the host this process is ([`HostKind::running`]).
pub fn cli_enabled(data_dir: &Path, id: &str) -> bool {
    cli_off(Some(data_dir), id, HostKind::running()).is_none()
}

/// The bundled skills whose feature is switched off, by name: the sync neither installs nor
/// updates them (what is already installed stays as it is). `is_on` is the caller's way to read
/// the switch (live settings in the app, [`cli_enabled`] in the CLI).
pub fn held_skills(is_on: impl Fn(&Manifest) -> bool) -> Vec<&'static str> {
    held_skills_of(registry(), is_on)
}

fn held_skills_of(
    features: &[&'static dyn Feature],
    is_on: impl Fn(&Manifest) -> bool,
) -> Vec<&'static str> {
    let all = manifests_of(features);
    features
        .iter()
        .filter(|f| f.manifest().is_ok_and(|m| !switched_on(&m, &all, &is_on)))
        .flat_map(|f| f.skills())
        .map(|s| s.name)
        .collect()
}

/// [`held_skills`] for the running app: a feature that is off, failed or in safe mode holds its
/// skills ([`is_live`]).
pub fn held_skills_live<R: Runtime>(app: &AppHandle<R>) -> Vec<&'static str> {
    held_skills(|m| is_live(app, &m.id))
}

fn held_skills_live_host(host: &dyn Host) -> Vec<&'static str> {
    held_skills(|m| is_live_host(host, &m.id))
}

/// Where the app keeps Writer's skill bundle (`managed_skills::ensure_bundle`): managed by the
/// app's setup only, so a test runtime (which never sets it) never writes into an app data folder.
pub struct SkillsBundleHome(pub PathBuf);

/// Makes the skill bundle hold the core skills and the skills of the features that are live now
/// ([`held_skills_live`]): at startup (`sweep`: also removes what an earlier swap left) and after
/// every change of what is live (`lifecycle::reconcile`). The caller holds the toggle lock (inside
/// `reconcile`; at startup through `lifecycle::under_toggle`), so reading the live set and writing
/// the bundle are one step. A running session keeps the folder it was given: a write adds a new
/// folder and keeps the others (`managed_skills::bundle_dir`). Blocking, a few small files; failures are logged, never
/// raised: a chat without the bundle still runs.
pub fn refresh_skills_bundle_host(host: &dyn Host, sweep: crate::managed_skills::Sweep) {
    let Some(home) = host.skills_bundle_home() else {
        return;
    };
    let held = held_skills_live_host(host);
    let live: Vec<&BundledSkill> = crate::managed_skills::all_skills()
        .filter(|s| !held.contains(&s.name))
        .collect();
    match crate::managed_skills::ensure_bundle(&home, &live, sweep) {
        Ok((_, crate::managed_skills::BundleWritten::Unchanged)) => {}
        Ok((_, written)) => log::info!("skill bundle {written:?}: {} skills", live.len()),
        Err(e) => log::warn!("skill bundle not written: {e}"),
    }
}

#[cfg(test)]
pub fn refresh_skills_bundle<R: Runtime>(app: &AppHandle<R>, sweep: crate::managed_skills::Sweep) {
    let Some(host) = TauriHost::from_app(app) else {
        return;
    };
    refresh_skills_bundle_host(&host, sweep);
}

/// Feature skills, for `managed_skills`.
pub fn skills() -> Vec<&'static BundledSkill> {
    skills_of(registry())
}

fn skills_of(features: &[&'static dyn Feature]) -> Vec<&'static BundledSkill> {
    features.iter().flat_map(|f| f.skills()).collect()
}

/// Settings fragments (`settings.schema.json` of each feature), for `config::settings_schema`,
/// which appends their entries to the core file. Every registered feature counts whatever its
/// toggle: a setting must keep its default and its place in the UI while the feature is off.
/// The settings fragments of the features `host_kind` runs (spec 2.2), in the order of
/// `features`: the one host-kind rule (`HostKind::runs_feature`), so a `hostOnly` feature and a
/// child of a `hostOnly` parent stay out of the desktop view, and only host features enter the
/// host view.
pub fn settings_fragments_of(
    features: &[&'static dyn Feature],
    host_kind: HostKind,
) -> Vec<&'static str> {
    runnable(features, host_kind)
        .into_iter()
        .filter_map(|f| f.settings_source())
        .collect()
}

/// Feature DDL, for `index::schema`.
pub fn index_ddl() -> Vec<&'static str> {
    index_ddl_of(registry())
}

fn index_ddl_of(features: &[&'static dyn Feature]) -> Vec<&'static str> {
    features.iter().filter_map(|f| f.index_ddl()).collect()
}

/// Suffix of the index schema version: empty when no feature adds DDL (an app without such a
/// feature never rebuilds its indexes), else a hash of every DDL feature's id, manifest version
/// and DDL (a changed table or a bumped contract version rebuilds the cache). Registered
/// features count whatever their toggle, so switching one never rebuilds the index.
pub fn index_schema_suffix() -> String {
    index_schema_suffix_of(registry())
}

fn index_schema_suffix_of(features: &[&'static dyn Feature]) -> String {
    let mut hash: u64 = 0xcbf29ce484222325; // FNV-1a: stable across builds and platforms
    let mut any = false;
    for f in features {
        let Some(ddl) = f.index_ddl() else { continue };
        any = true;
        let m = f
            .manifest()
            .expect("feature manifest parses (contract test)");
        for b in
            m.id.bytes()
                .chain([0])
                .chain(m.version.bytes())
                .chain([0])
                .chain(ddl.bytes())
        {
            hash ^= b as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
    }
    if any {
        format!("+{hash:016x}")
    } else {
        String::new()
    }
}

// ---------- app-based lifecycle adapters ----------

/// Is the feature started (its Rust half is up)?
pub fn is_started<R: Runtime>(app: &AppHandle<R>, id: &str) -> bool {
    TauriHost::from_app(app).is_some_and(|host| {
        host.features()
            .is_some_and(|features| lifecycle::is_started(&features, id))
    })
}

/// The ids of the started features.
#[allow(dead_code)]
pub fn started_ids<R: Runtime>(app: &AppHandle<R>) -> Vec<String> {
    app.try_state::<Arc<Features>>()
        .map(|f| lifecycle::started_ids(&f))
        .unwrap_or_default()
}

/// What the started features are busy with (those that are idle are absent).
#[allow(dead_code)]
pub fn busy<R: Runtime>(app: &AppHandle<R>) -> Vec<Busy> {
    app.try_state::<Arc<Features>>()
        .map(|f| lifecycle::busy(&f))
        .unwrap_or_default()
}

/// The agent feature's session store on any host (the one lookup that names the `agent` id).
pub fn agent_sessions(features: &Features) -> Option<Arc<crate::agent::session::AgentSessions>> {
    lifecycle::state_of::<crate::agent::session::AgentSessions>(features, "agent")
}

/// The host chat session store for control follow/ownership/chat actions: the first live host
/// feature that answers [`Feature::control_chat_sessions`]. Unlike [`host_chat_sessions`] this is
/// not called on tool lookups, so a host agent feature may lazily ensure its sessions.
pub fn control_chat_sessions(
    host: &dyn Host,
) -> Option<std::sync::Arc<crate::agent::session::AgentSessions>> {
    let features = host.features()?;
    for f in registry() {
        let id = f.manifest().ok()?.id;
        if lifecycle::is_started(&features, &id) {
            if let Some(sessions) = f.control_chat_sessions(host) {
                return Some(sessions);
            }
        }
    }
    None
}

/// Close a host-owned chat through whichever live host feature owns its agent session (the
/// gateway's host agent): its `AgentPort::close_chat` cancels and closes the session and drops
/// the feature's opens/sinks/writer state. No feature names are read here.
pub fn close_host_chat(host: &dyn Host, chat_id: &str) {
    let Some(features) = host.features() else {
        return;
    };
    for f in registry() {
        let Some(id) = f.manifest().ok().map(|m| m.id) else {
            continue;
        };
        if lifecycle::is_started(&features, &id) {
            f.close_host_chat(host, chat_id);
        }
    }
}

/// Flush a host-owned chat's pending note write through whichever live host feature owns its
/// note writer (the gateway's host agent). No feature names are read here. See
/// [`Feature::flush_host_chat`].
pub fn flush_host_chat(
    host: &dyn Host,
    chat_id: &str,
) -> Result<(), crate::agent::chat_store::ChatStoreError> {
    let Some(features) = host.features() else {
        return Ok(());
    };
    for f in registry() {
        let Some(id) = f.manifest().ok().map(|m| m.id) else {
            continue;
        };
        if lifecycle::is_started(&features, &id) {
            f.flush_host_chat(host, chat_id)?;
        }
    }
    Ok(())
}

/// Notify whichever live host feature owns `chat_id` that a control-channel chat action changed
/// its note (archive/delete, marked as Writer's own write). No feature names are read here.
pub fn host_chat_changed(host: &dyn Host, chat_id: &str) {
    let Some(features) = host.features() else {
        return;
    };
    for f in registry() {
        let Some(id) = f.manifest().ok().map(|m| m.id) else {
            continue;
        };
        if lifecycle::is_started(&features, &id) {
            f.host_chat_changed(host, chat_id);
        }
    }
}

/// The chat session store for a host chat lookup: the agent feature's own, else the first live
/// feature that owns agent chats (the gateway's shared store, issue #121 M4).
pub fn host_chat_sessions(
    features: &Features,
    host: &dyn Host,
) -> Option<Arc<crate::agent::session::AgentSessions>> {
    agent_sessions(features).or_else(|| {
        features.all().iter().find_map(|f| {
            let id = f.manifest().ok()?.id;
            lifecycle::is_started(features, &id)
                .then(|| f.chat_sessions(host))
                .flatten()
        })
    })
}

/// The Python feature's scope on any host (its spawner owns an in-app run's processes).
pub fn python_scope(features: &Features) -> Option<FeatureScope> {
    lifecycle::scope_of(features, "python")
}

/// The started feature's scope.
#[cfg(test)]
pub fn scope_of<R: Runtime>(app: &AppHandle<R>, id: &str) -> Option<FeatureScope> {
    app.try_state::<Arc<Features>>()
        .and_then(|f| lifecycle::scope_of(&f, id))
}

/// The state of type `T` that feature `id` keeps in its scope (`FeatureScope::manage`): `None`
/// while the feature is not started. Commands and core code reach a feature's state only here.
pub fn state_of<R: Runtime, T: Send + Sync + 'static>(
    app: &AppHandle<R>,
    id: &str,
) -> Option<Arc<T>> {
    app.try_state::<Arc<Features>>()
        .and_then(|f| lifecycle::state_of::<T>(&f, id))
}

/// Runs `f` under the toggle lock. Not reentrant: never call it from `f` or from a function that
/// already holds the lock.
#[allow(dead_code)]
pub(crate) fn under_toggle<R: Runtime>(app: &AppHandle<R>, f: impl FnOnce()) {
    if let Some(features) = app.try_state::<Arc<Features>>() {
        lifecycle::under_toggle(&features, f);
    } else {
        f();
    }
}

/// Starts feature `f`: the explicit path of tests; the app goes through `reconcile`.
#[cfg_attr(not(test), allow(dead_code))]
pub fn start_feature<R: Runtime>(
    app: &AppHandle<R>,
    f: &'static dyn Feature,
) -> Result<(), String> {
    let Some(host) = TauriHost::from_app(app) else {
        return Err("features are not installed".into());
    };
    let Some(features) = host.features() else {
        return Err("features are not installed".into());
    };
    lifecycle::start_feature(&features, &host, f)
}

/// Stops feature `id`.
#[cfg_attr(not(test), allow(dead_code))]
pub fn stop_feature<R: Runtime>(app: &AppHandle<R>, id: &str, graceful: bool) {
    let Some(host) = TauriHost::from_app(app) else {
        return;
    };
    let Some(features) = host.features() else {
        return;
    };
    lifecycle::stop_feature(&features, &host, id, graceful);
}

/// A global setting was written: when it is a feature's switch, start or stop that feature to
/// match (turning it on also forgets a failure and the strikes: "Turn back on"). Call it after
/// the write, with no settings lock held; it can take seconds when a feature stops.
pub fn settings_written<R: Runtime>(app: &AppHandle<R>, key: &str) {
    let Some(host) = TauriHost::from_app(app) else {
        return;
    };
    let Some(features) = host.features() else {
        return;
    };
    lifecycle::settings_written(&features, &host, key);
}

/// A window now has a workspace root (the desktop hook runner; the headless host and desktop
/// both open vaults through [`crate::workspace::open_host`]).
#[cfg(test)]
pub fn workspace_open<R: Runtime>(app: &AppHandle<R>, label: &str, root: &Path) {
    if let Some(host) = TauriHost::from_app(app) {
        lifecycle::workspace_open(&host, label, root);
    }
}

/// A window left its workspace for another: ordered, inline, nothing cut, so the next vault's
/// open never meets a late hook of this one.
pub fn workspace_close<R: Runtime>(app: &AppHandle<R>, label: &str) {
    if let Some(host) = TauriHost::from_app(app) {
        lifecycle::workspace_close(&host, label);
    }
}

/// A window was destroyed (on its teardown thread): the same hooks, each bounded.
pub fn workspace_close_bounded<R: Runtime>(
    app: &AppHandle<R>,
    label: &str,
    limit: crate::close::Limit,
) {
    if let Some(host) = TauriHost::from_app(app) {
        lifecycle::workspace_close_bounded(&host, label, limit);
    }
}

/// The app is exiting (tests: under the default deadline; `lib.rs` uses [`exit_until`]):
/// `on_exit` hooks in reverse, then every scope is released without waiting.
#[cfg(test)]
pub fn exit<R: Runtime>(app: &AppHandle<R>) {
    exit_until(app, std::time::Instant::now() + crate::close::CLOSE_TOTAL);
}

/// [`exit`] under a deadline the caller already started.
pub fn exit_until<R: Runtime>(app: &AppHandle<R>, until: std::time::Instant) {
    if let Some(host) = TauriHost::from_app(app) {
        lifecycle::exit_until(&host, until);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ConfigValue;
    use crate::state::AppState;
    use std::sync::Mutex;
    use tauri::test::mock_app;

    pub(super) fn settings_with(dir: &std::path::Path, values: &[(&str, bool)]) -> Settings {
        let mut s = Settings::new(dir.to_path_buf()).unwrap();
        for (k, v) in values {
            s.set_global(k, ConfigValue::Bool(*v)).unwrap();
        }
        s
    }

    #[derive(Clone, Copy)]
    enum Mode {
        Ok,
        Error,
        Panic,
        /// Starts fine; its window-close and exit hooks never return.
        HangOnClose,
        /// Starts fine; its window-close hook takes a moment.
        SlowOnClose,
    }

    /// A feature that records every hook into a log shared with the test.
    struct Probe {
        manifest: &'static str,
        log: &'static Mutex<Vec<String>>,
        mode: Mode,
        ddl: Option<&'static str>,
    }

    impl Probe {
        fn hang_if_asked(&self, label: &str) {
            let wait = match self.mode {
                Mode::HangOnClose => 60_000,
                Mode::SlowOnClose => 400,
                _ => return,
            };
            std::thread::sleep(std::time::Duration::from_millis(wait));
            self.note(&format!("closed({label})"));
        }

        fn note(&self, what: &str) {
            let id = Feature::manifest(self).unwrap().id;
            self.log.lock().unwrap().push(format!("{what}:{id}"));
        }
    }

    impl Feature for Probe {
        fn manifest_source(&self) -> &'static str {
            self.manifest
        }
        fn start(&self, _host: &dyn Host, _scope: &FeatureScope) -> Result<(), String> {
            self.note("setup");
            match self.mode {
                Mode::Ok | Mode::HangOnClose | Mode::SlowOnClose => Ok(()),
                Mode::Error => Err("forced setup error".into()),
                Mode::Panic => panic!("forced setup panic"),
            }
        }
        fn on_workspace_open(&self, _host: &dyn Host, label: &str, _root: &Path) {
            self.note(&format!("open({label})"));
        }
        fn on_workspace_close(&self, _host: &dyn Host, label: &str) {
            self.note(&format!("close({label})"));
            self.hang_if_asked(label);
        }
        fn on_exit(&self, _host: &dyn Host) {
            self.note("exit");
            self.hang_if_asked("exit");
        }
        fn index_ddl(&self) -> Option<&'static str> {
            self.ddl
        }
    }

    const A: &str = r#"{"id":"probe-a","name":"A","version":"1.0.0"}"#;
    const B: &str = r#"{"id":"probe-b","name":"B","version":"1.0.0"}"#;

    fn entries(log: &Mutex<Vec<String>>) -> Vec<String> {
        log.lock().unwrap().clone()
    }

    #[test]
    fn every_command_feature_is_in_the_tauri_registry_and_the_fixture_exercises_both_traits() {
        let tauri_ids: Vec<String> = tauri_registry::<tauri::Wry>()
            .iter()
            .map(|f| id_of(*f))
            .collect();
        let with_commands: Vec<String> = registry()
            .iter()
            .filter(|f| f.manifest().is_ok_and(|m| !m.rust.commands.is_empty()))
            .map(|f| id_of(*f))
            .collect();
        for id in &with_commands {
            assert!(
                tauri_ids.contains(id),
                "{id}: feature.json lists commands but tauri_registry has no handler entry"
            );
        }
        assert!(tauri_ids.contains(&"fixture-hello".to_string()));
        assert!(
            !registry().iter().any(|f| id_of(*f) == "fixture-hello"),
            "the fixture is not a shipped registry entry"
        );
        let as_feature: &'static dyn Feature = &fixture::FixtureHello;
        assert_eq!(as_feature.ipc_commands().len(), fixture::IPC_COMMANDS.len());
        let handler: Option<InvokeHandler<tauri::Wry>> =
            <fixture::FixtureHello as TauriFeature<tauri::Wry>>::invoke_handler(
                &fixture::FixtureHello,
            );
        assert!(handler.is_some());
    }

    #[test]
    fn the_plan_skips_host_only_on_desktop_and_runs_host_features_on_the_host() {
        let dir = tempfile::tempdir().unwrap();
        let s = settings_with(dir.path(), &[]);
        let list: Vec<&'static dyn Feature> = vec![
            &fixture::FixtureHello,
            &fixture::FixtureOff,
            &fixture::FixtureHostOnly,
        ];
        let ids = |kind: HostKind, settings: &Settings| -> Vec<String> {
            plan(&list, settings, kind).into_iter().map(id_of).collect()
        };
        assert_eq!(
            ids(HostKind::Desktop, &s),
            ["fixture-hello"],
            "hostOnly never loads on the desktop"
        );
        assert_eq!(
            ids(HostKind::Host, &s),
            ["fixture-host-only"],
            "the host runs only host: true features; the default-off fixture stays off"
        );
        let on = settings_with(
            dir.path(),
            &[
                ("features.fixture-off.enabled", true),
                ("features.fixture-host-only.enabled", true),
            ],
        );
        assert_eq!(
            ids(HostKind::Desktop, &on),
            ["fixture-hello", "fixture-off"],
            "hostOnly stays out of the desktop plan even with its switch on"
        );
        assert_eq!(
            ids(HostKind::Host, &on),
            ["fixture-off", "fixture-host-only"],
            "fixture-hello has no host: true flag"
        );
        let shipped: Vec<String> = plan(registry(), &on, HostKind::Desktop)
            .into_iter()
            .map(id_of)
            .collect();
        for id in ["agent", "git", "skills", "python", "opencode"] {
            assert!(shipped.contains(&id.to_string()), "{id} missing");
        }
        assert!(!shipped.iter().any(|id| id.starts_with("gateway")));
    }

    #[test]
    fn host_only_implies_host_and_every_registered_manifest_follows_the_rule() {
        let bad: Manifest =
            serde_json::from_str(r#"{"id":"bad","name":"Bad","hostOnly":true}"#).unwrap();
        assert!(check_host_flags(&bad)
            .unwrap_err()
            .contains("hostOnly requires host: true"));
        let missing: Manifest =
            serde_json::from_str(r#"{"id":"missing","name":"Missing","host":true}"#).unwrap();
        assert!(check_host_flags(&missing)
            .unwrap_err()
            .contains("must state spawnsAgentChildren"));
        for f in registry().iter().copied().chain(fixture::registry()) {
            let m = f.manifest().unwrap();
            assert_eq!(check_host_flags(&m), Ok(()), "{}: bad host flags", m.id);
        }
        let host_only = fixture::FixtureHostOnly.manifest().unwrap();
        assert!(host_only.host && host_only.host_only);
        let child = fixture::FixtureHostChild.manifest().unwrap();
        assert_eq!(check_host_flags(&child), Ok(()));
    }

    #[test]
    fn host_only_fragments_are_in_the_host_schema_and_out_of_the_desktop_view() {
        let list: Vec<&'static dyn Feature> = vec![
            &fixture::FixtureHostOnlyParent,
            &fixture::FixtureDesktopChild,
            &fixture::FixtureHostOnly,
            &fixture::FixtureHello,
        ];
        assert_eq!(
            settings_fragments_of(&list, HostKind::Desktop),
            [fixture::SETTINGS]
        );
        assert_eq!(
            settings_fragments_of(&list, HostKind::Host),
            [fixture::HOST_ONLY_SETTINGS]
        );
        let desktop = crate::config::schema_of(&list, HostKind::Desktop);
        assert!(desktop.iter().any(|d| d.key.starts_with("fixture-hello.")));
        assert!(!desktop.iter().any(|d| d.key == "fixture-host-only.mode"));
        assert!(!desktop
            .iter()
            .any(|d| d.key == "fixture-desktop-child.mode"));
        let host = crate::config::schema_of(&list, HostKind::Host);
        assert!(host.iter().any(|d| d.key == "fixture-host-only.mode"));
        assert!(!host.iter().any(|d| d.key.starts_with("fixture-hello.")));
        assert!(!host.iter().any(|d| d.key == "fixture-desktop-child.mode"));
    }

    #[test]
    fn the_registry_lists_the_features_and_every_entry_has_a_valid_manifest() {
        let ids: Vec<String> = registry()
            .iter()
            .map(|f| f.manifest().expect("manifest parses").id)
            .collect();
        assert_eq!(
            ids,
            [
                "agent",
                "bases",
                "charts",
                "code-files",
                "dataview",
                "excalidraw",
                "git",
                "graph",
                "heading-colors",
                "icons",
                "lint",
                "obsidian-host",
                "opencode",
                "pdf",
                "python",
                "server",
                "skills",
                "spellcheck",
                "tasks",
                "gateway"
            ]
        );
    }

    #[test]
    fn fragments_are_read_from_every_registered_feature_whatever_its_toggle() {
        let all = settings_fragments_of(registry(), HostKind::Desktop);
        assert!(all.iter().any(|f| f.contains("\"agent.binary-path\"")));
        // the core defaults include the agent's, so a disabled feature keeps its settings
        assert!(crate::config::default_settings().contains_key("agent.pane-width"));
        assert_eq!(
            settings_fragments_of(&fixture::registry(), HostKind::Desktop).len(),
            1
        );
    }

    #[test]
    fn install_registers_enabled_features_only() {
        let dir = tempfile::tempdir().unwrap();
        let on = settings_with(dir.path(), &[]);
        assert_eq!(
            plan(&fixture::registry(), &on, HostKind::Desktop).len(),
            1,
            "default is on"
        );

        let dir = tempfile::tempdir().unwrap();
        let off = settings_with(dir.path(), &[("features.fixture-hello.enabled", false)]);
        assert!(plan(&fixture::registry(), &off, HostKind::Desktop).is_empty());
    }

    #[test]
    fn a_setting_for_an_unknown_feature_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let s = settings_with(
            dir.path(),
            &[
                ("features.ghost.enabled", false),
                ("features.fixture-hello.enabled", true),
            ],
        );
        assert_eq!(plan(&fixture::registry(), &s, HostKind::Desktop).len(), 1);
    }

    #[test]
    fn a_stale_line_of_a_removed_feature_is_harmless() {
        // `features.mouse-buttons.enabled = false` stays in configs written before that feature was
        // removed: an unknown key, never read, kept on disk, and the features still plan.
        let dir = tempfile::tempdir().unwrap();
        let mut s = settings_with(dir.path(), &[("features.mouse-buttons.enabled", false)]);
        assert!(!crate::config::default_settings().contains_key("features.mouse-buttons.enabled"));
        let reloaded = Settings::new(dir.path().to_path_buf()).unwrap();
        assert_eq!(
            plan(registry(), &reloaded, HostKind::Desktop).len(),
            19,
            "the agent, bases, charts, code-files, dataview, excalidraw, git, graph, heading-colors, icons, lint, obsidian-host, opencode, pdf, python, server, skills, spellcheck and tasks still start"
        );
        // an unrelated write keeps the line instead of tripping over it
        s.set_global(
            "features.agent.enabled",
            crate::config::ConfigValue::Bool(true),
        )
        .unwrap();
        let text = std::fs::read_to_string(dir.path().join("config")).unwrap();
        assert!(text.contains("features.mouse-buttons.enabled"), "{text}");
    }

    #[test]
    fn a_broken_manifest_skips_the_feature_instead_of_aborting() {
        static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());
        static BROKEN: Probe = Probe {
            manifest: "{ not json",
            log: &LOG,
            mode: Mode::Ok,
            ddl: None,
        };
        let dir = tempfile::tempdir().unwrap();
        let s = settings_with(dir.path(), &[]);
        let features: Vec<&'static dyn Feature> = vec![&BROKEN];
        assert!(plan(&features, &s, HostKind::Desktop).is_empty());
    }

    #[test]
    fn a_disabled_feature_is_never_set_up_and_gets_no_hooks() {
        static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());
        static P: Probe = Probe {
            manifest: A,
            log: &LOG,
            mode: Mode::Ok,
            ddl: None,
        };
        let dir = tempfile::tempdir().unwrap();
        let s = settings_with(dir.path(), &[("features.probe-a.enabled", false)]);
        let app = mock_app();
        install_features(app.handle(), vec![&P], &s);
        workspace_open(app.handle(), "main", Path::new("/vault"));
        workspace_close(app.handle(), "main");
        exit(app.handle());
        assert!(entries(&LOG).is_empty(), "{:?}", entries(&LOG));
    }

    const C: &str = r#"{"id":"probe-c","name":"C","version":"1.0.0"}"#;

    #[test]
    fn a_window_teardown_leaves_the_calling_thread_and_the_exit_waits_for_it() {
        use crate::close::{Limit, Teardowns};
        use std::time::{Duration, Instant};
        static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());
        static SLOW: Probe = Probe {
            manifest: A,
            log: &LOG,
            mode: Mode::SlowOnClose,
            ddl: None,
        };
        let dir = tempfile::tempdir().unwrap();
        let s = settings_with(dir.path(), &[]);
        let app = mock_app();
        install_features(app.handle(), vec![&SLOW], &s);
        let teardowns = Teardowns::default();
        let handle = app.handle().clone();
        let started = Instant::now();
        // what `Destroyed` does: hand the ordered sequence to a thread and return
        teardowns.begin("w-1", move || {
            workspace_close_bounded(&handle, "w-1", Limit::each(Duration::from_secs(5)));
        });
        assert!(
            started.elapsed() < Duration::from_millis(150),
            "Destroyed returned after {:?}",
            started.elapsed()
        );
        // the exit waits for it, up to its deadline
        let late = teardowns.wait(Instant::now() + Duration::from_millis(30));
        assert_eq!(
            late,
            ["w-1"],
            "the hook is still sleeping at a short deadline"
        );
        assert!(teardowns
            .wait(Instant::now() + Duration::from_secs(10))
            .is_empty());
        assert!(
            entries(&LOG).iter().any(|e| e == "closed(w-1):probe-a"),
            "{:?}",
            entries(&LOG)
        );
    }

    use std::collections::BTreeMap;
    static SWITCH_MAP: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());

    /// A feature whose close hook is slow and removes its window's entry: late, it would remove
    /// the next vault's.
    struct Switch;
    impl Feature for Switch {
        fn manifest_source(&self) -> &'static str {
            A
        }
        fn on_workspace_open(&self, _host: &dyn Host, label: &str, root: &Path) {
            let root = Some(root)
                .map(|r| r.display().to_string())
                .unwrap_or_default();
            SWITCH_MAP.lock().unwrap().insert(label.to_string(), root);
        }
        fn on_workspace_close(&self, _host: &dyn Host, label: &str) {
            std::thread::sleep(std::time::Duration::from_millis(250));
            SWITCH_MAP.lock().unwrap().remove(label);
        }
    }
    static SWITCH: Switch = Switch;

    #[test]
    fn a_vault_switch_closes_inline_so_a_slow_hook_never_outlives_the_next_open() {
        let dir = tempfile::tempdir().unwrap();
        let s = settings_with(dir.path(), &[]);
        let app = mock_app();
        install_features(app.handle(), vec![&SWITCH], &s);
        workspace_open(app.handle(), "inline", Path::new("/vault-a"));
        // the switch: close the old vault's work, then open the new one
        workspace_close(app.handle(), "inline");
        workspace_open(app.handle(), "inline", Path::new("/vault-b"));
        std::thread::sleep(std::time::Duration::from_millis(400));
        assert_eq!(
            SWITCH_MAP.lock().unwrap().get("inline").map(String::as_str),
            Some("/vault-b"),
            "the new vault's entry survived the old vault's slow close"
        );
    }

    #[test]
    fn a_vault_switch_through_blocking_frees_the_caller_and_keeps_its_order() {
        use std::time::{Duration, Instant};
        let dir = tempfile::tempdir().unwrap();
        let s = settings_with(dir.path(), &[]);
        let app = mock_app();
        install_features(app.handle(), vec![&SWITCH], &s);
        workspace_open(app.handle(), "async", Path::new("/vault-a"));
        let handle = app.handle().clone();
        let started = Instant::now();
        // what `open_workspace` does: the whole ordered switch on the blocking pool
        let switch = tauri::async_runtime::spawn(crate::commands::blocking(move || {
            workspace_close(&handle, "async");
            workspace_open(&handle, "async", Path::new("/vault-b"));
            Ok(())
        }));
        assert!(
            started.elapsed() < Duration::from_millis(150),
            "the caller waited {:?} for a slow close hook",
            started.elapsed()
        );
        tauri::async_runtime::block_on(switch).unwrap().unwrap();
        assert_eq!(
            SWITCH_MAP.lock().unwrap().get("async").map(String::as_str),
            Some("/vault-b")
        );
    }

    /// The pattern of `open_workspace`: the switch lock, the old vault's close, the new open.
    fn switch_to(
        app: &AppHandle<tauri::test::MockRuntime>,
        label: &str,
        root: &'static str,
        now: &Mutex<String>,
    ) {
        app.state::<AppState>().with_switch(label, |_| {
            workspace_close(app, label);
            workspace_open(app, label, Path::new(root));
            *now.lock().unwrap() = root.to_string();
        });
    }

    #[test]
    fn two_switches_of_one_window_never_interleave_and_the_features_follow_the_last() {
        use std::sync::Arc;
        let dir = tempfile::tempdir().unwrap();
        let s = settings_with(dir.path(), &[]);
        let app = mock_app();
        app.manage(AppState::new());
        app.state::<AppState>().get_or_create("two");
        install_features(app.handle(), vec![&SWITCH], &s);
        let now = Arc::new(Mutex::new(String::new()));
        let switches: Vec<_> = ["/a", "/b"]
            .into_iter()
            .map(|root| {
                let (h, now) = (app.handle().clone(), now.clone());
                tauri::async_runtime::spawn(crate::commands::blocking(move || {
                    switch_to(&h, "two", root, &now);
                    Ok(())
                }))
            })
            .collect();
        for sw in switches {
            tauri::async_runtime::block_on(sw).unwrap().unwrap();
        }
        let last = now.lock().unwrap().clone();
        assert_eq!(
            SWITCH_MAP.lock().unwrap().get("two").map(String::as_str),
            Some(last.as_str()),
            "the feature's entry matches the window's final root"
        );
    }

    #[test]
    fn a_teardown_during_an_open_waits_for_it_and_leaves_no_entry_for_the_window() {
        use std::time::Duration;
        let dir = tempfile::tempdir().unwrap();
        let s = settings_with(dir.path(), &[]);
        let app = mock_app();
        app.manage(AppState::new());
        app.state::<AppState>().get_or_create("gone");
        install_features(app.handle(), vec![&SWITCH], &s);
        let opening = {
            let h = app.handle().clone();
            std::thread::spawn(move || {
                h.state::<AppState>().with_switch("gone", |_| {
                    workspace_open(&h, "gone", Path::new("/a"));
                    std::thread::sleep(Duration::from_millis(200));
                });
            })
        };
        std::thread::sleep(Duration::from_millis(50));
        // the window's `Destroyed` teardown, as `lib.rs` runs it
        let teardown = {
            let h = app.handle().clone();
            std::thread::spawn(move || {
                h.state::<AppState>().with_switch("gone", |_| {
                    workspace_close(&h, "gone");
                    h.state::<AppState>().remove("gone");
                })
            })
        };
        opening.join().unwrap();
        assert!(teardown.join().unwrap().is_some());
        assert!(
            SWITCH_MAP.lock().unwrap().get("gone").is_none(),
            "no entry for a dead window"
        );
        assert!(app.state::<AppState>().get("gone").is_none());
        // a switch that waited behind the teardown does not bring the window back
        let late = app.state::<AppState>().with_switch("gone", |_| ());
        assert!(late.is_none());
    }

    #[test]
    fn hooks_that_overrun_are_cut_struck_and_logged_and_the_next_window_still_runs_them() {
        use crate::close::Limit;
        use std::time::{Duration, Instant};
        static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());
        static HANGS_A: Probe = Probe {
            manifest: A,
            log: &LOG,
            mode: Mode::HangOnClose,
            ddl: None,
        };
        static HANGS_B: Probe = Probe {
            manifest: B,
            log: &LOG,
            mode: Mode::HangOnClose,
            ddl: None,
        };
        static FINE: Probe = Probe {
            manifest: C,
            log: &LOG,
            mode: Mode::Ok,
            ddl: None,
        };
        let dir = tempfile::tempdir().unwrap();
        let s = settings_with(dir.path(), &[]);
        let app = mock_app();
        install_features(app.handle(), vec![&HANGS_A, &HANGS_B, &FINE], &s);
        let limit = Duration::from_millis(150);
        let started = Instant::now();
        let until = || Instant::now() + Duration::from_secs(30);
        let lines = containment_tests::captured_log(|| {
            // reverse order: C runs, then B and A are each cut at their limit
            workspace_close_bounded(
                app.handle(),
                "w-1",
                Limit {
                    each: limit,
                    until: Some(until()),
                },
            );
        });
        // the two hung hooks (60 s each) are cut at their limit: far less than one hang, with room
        // for a loaded CI runner (a 4x-limit bound failed there at 1.06 s)
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
        let log = entries(&LOG);
        assert!(log.iter().any(|e| e == "close(w-1):probe-c"), "{log:?}");
        assert!(
            lines.iter().filter(|l| l.contains("took over")).count() >= 2,
            "{lines:?}"
        );
        let fs = app.state::<Arc<Features>>();
        let c = &fs.containment;
        assert_eq!((c.strikes_of("probe-a"), c.strikes_of("probe-b")), (1, 1));
        assert_eq!(c.strikes_of("probe-c"), 0);
        // a second window: the hooks run again (strikes, not a skip list)
        workspace_close_bounded(
            app.handle(),
            "w-2",
            Limit {
                each: limit,
                until: Some(until()),
            },
        );
        let log = entries(&LOG);
        for want in [
            "close(w-2):probe-a",
            "close(w-2):probe-b",
            "close(w-2):probe-c",
        ] {
            assert!(log.iter().any(|e| e == want), "{want} in {log:?}");
        }
        assert_eq!(c.strikes_of("probe-a"), 2);
        // the exit does not start an exit hook of a feature whose close hook is still stuck
        exit_until(app.handle(), Instant::now() + Duration::from_secs(30));
        let log = entries(&LOG);
        assert!(log.iter().any(|e| e == "exit:probe-c"), "{log:?}");
        assert!(
            !log.iter()
                .any(|e| e == "exit:probe-a" || e == "exit:probe-b"),
            "{log:?}"
        );
    }

    #[test]
    fn a_slow_teardown_outlives_a_short_exit_deadline_and_fast_exit_hooks_are_not_struck() {
        use crate::close::{Limit, Teardowns};
        use std::time::{Duration, Instant};
        static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());
        static SLOW: Probe = Probe {
            manifest: A,
            log: &LOG,
            mode: Mode::SlowOnClose,
            ddl: None,
        };
        static FAST: Probe = Probe {
            manifest: B,
            log: &LOG,
            mode: Mode::Ok,
            ddl: None,
        };
        let dir = tempfile::tempdir().unwrap();
        let s = settings_with(dir.path(), &[]);
        let app = mock_app();
        install_features(app.handle(), vec![&SLOW, &FAST], &s);
        let teardowns = Teardowns::default();
        let handle = app.handle().clone();
        let until = Instant::now() + Duration::from_secs(30);
        teardowns.begin("w-1", move || {
            workspace_close_bounded(&handle, "w-1", Limit::until(until));
        });
        // the slow close hook is running
        let fs = app.state::<Arc<Features>>();
        let c = &fs.containment;
        let t0 = Instant::now();
        while !c.is_closing("probe-a") && t0.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(c.is_closing("probe-a"));
        // a short exit deadline: the exit waits for the teardown that long, then goes on
        let exit_until_at = Instant::now() + Duration::from_millis(100);
        let late = teardowns.wait(exit_until_at);
        assert_eq!(late, ["w-1"], "the teardown outlives the exit deadline");
        exit_until(app.handle(), Instant::now() + Duration::from_secs(10));
        let log = entries(&LOG);
        assert!(log.iter().any(|e| e == "exit:probe-b"), "{log:?}");
        assert!(
            !log.iter().any(|e| e == "exit:probe-a"),
            "the slow feature's on_exit never starts while its close hook runs: {log:?}"
        );
        assert_eq!((c.strikes_of("probe-a"), c.strikes_of("probe-b")), (0, 0));
        assert!(teardowns
            .wait(Instant::now() + Duration::from_secs(10))
            .is_empty());
    }

    #[test]
    fn a_hook_whose_deadline_already_passed_is_skipped_and_never_struck() {
        use std::time::{Duration, Instant};
        static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());
        static FINE: Probe = Probe {
            manifest: A,
            log: &LOG,
            mode: Mode::Ok,
            ddl: None,
        };
        let dir = tempfile::tempdir().unwrap();
        let s = settings_with(dir.path(), &[]);
        let app = mock_app();
        install_features(app.handle(), vec![&FINE], &s);
        std::thread::sleep(Duration::from_millis(5));
        exit_until(app.handle(), Instant::now() - Duration::from_millis(1));
        assert!(
            entries(&LOG).iter().all(|e| e != "exit:probe-a"),
            "{:?}",
            entries(&LOG)
        );
        assert_eq!(
            app.state::<Arc<Features>>()
                .containment
                .strikes_of("probe-a"),
            0
        );
    }

    #[test]
    fn hooks_run_in_order_and_teardown_in_reverse() {
        static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());
        static PA: Probe = Probe {
            manifest: A,
            log: &LOG,
            mode: Mode::Ok,
            ddl: None,
        };
        static PB: Probe = Probe {
            manifest: B,
            log: &LOG,
            mode: Mode::Ok,
            ddl: None,
        };
        let dir = tempfile::tempdir().unwrap();
        let s = settings_with(dir.path(), &[]);
        let app = mock_app();
        install_features(app.handle(), vec![&PA, &PB], &s);
        workspace_open(app.handle(), "w-1", Path::new("/vault"));
        workspace_close(app.handle(), "w-1");
        exit(app.handle());
        assert_eq!(
            entries(&LOG),
            [
                "setup:probe-a",
                "setup:probe-b",
                "open(w-1):probe-a",
                "open(w-1):probe-b",
                "close(w-1):probe-b",
                "close(w-1):probe-a",
                "exit:probe-b",
                "exit:probe-a",
            ]
        );
    }

    #[test]
    fn a_failing_or_panicking_setup_is_isolated_and_the_app_still_starts() {
        static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());
        static BAD: Probe = Probe {
            manifest: A,
            log: &LOG,
            mode: Mode::Error,
            ddl: None,
        };
        static WORSE: Probe = Probe {
            manifest: B,
            log: &LOG,
            mode: Mode::Panic,
            ddl: None,
        };
        const C: &str = r#"{"id":"probe-c","name":"C"}"#;
        static GOOD: Probe = Probe {
            manifest: C,
            log: &LOG,
            mode: Mode::Ok,
            ddl: None,
        };
        let dir = tempfile::tempdir().unwrap();
        let s = settings_with(dir.path(), &[]);
        let app = mock_app();
        install_features(app.handle(), vec![&BAD, &WORSE, &GOOD], &s);
        assert_eq!(
            started_ids(app.handle()),
            ["probe-c"],
            "only the healthy feature runs"
        );
        let failed: Vec<String> = status(app.handle())
            .failures
            .iter()
            .map(|f| f.id.clone())
            .collect();
        assert_eq!(failed, ["probe-a", "probe-b"]);

        // the failed features get no hooks
        LOG.lock().unwrap().clear();
        workspace_open(app.handle(), "main", Path::new("/vault"));
        assert!(
            entries(&LOG).contains(&"open(main):probe-c".to_string())
                && !entries(&LOG).iter().any(|e| e == "open(main):probe-a"),
            "{:?}",
            entries(&LOG)
        );
    }

    #[test]
    fn contributions_are_collected_from_features() {
        static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());
        static PLAIN: Probe = Probe {
            manifest: A,
            log: &LOG,
            mode: Mode::Ok,
            ddl: None,
        };
        static WITH_DDL: Probe = Probe {
            manifest: B,
            log: &LOG,
            mode: Mode::Ok,
            ddl: Some("CREATE TABLE feature_b(id INTEGER);"),
        };
        static WITH_DDL_V2: Probe = Probe {
            manifest: r#"{"id":"probe-b","name":"B","version":"2.0.0"}"#,
            log: &LOG,
            mode: Mode::Ok,
            ddl: Some("CREATE TABLE feature_b(id INTEGER);"),
        };
        let plain: Vec<&'static dyn Feature> = vec![&PLAIN];
        assert!(cli_commands_of(&plain).is_empty());
        assert!(skills_of(&plain).is_empty());
        assert!(index_ddl_of(&plain).is_empty());
        assert_eq!(
            index_schema_suffix_of(&plain),
            "",
            "no DDL: the core schema version is unchanged"
        );

        let with: Vec<&'static dyn Feature> = vec![&PLAIN, &WITH_DDL];
        assert_eq!(index_ddl_of(&with), ["CREATE TABLE feature_b(id INTEGER);"]);
        let suffix = index_schema_suffix_of(&with);
        assert!(suffix.starts_with('+') && suffix.len() == 17, "{suffix}");
        assert_eq!(suffix, index_schema_suffix_of(&with), "stable");
        let v2: Vec<&'static dyn Feature> = vec![&WITH_DDL_V2];
        assert_ne!(
            suffix,
            index_schema_suffix_of(&v2),
            "manifest version counts"
        );
    }

    #[test]
    fn the_registered_features_add_exactly_their_contributions_to_the_core_tables() {
        let names: Vec<_> = cli_commands().iter().map(|c| c.name).collect();
        assert_eq!(
            names,
            [
                "project:archive",
                "project:unarchive",
                "temp_list",
                "temp_read",
                "temp_write",
                "bases",
                "base:views",
                "base:create",
                "base:query",
                "chart:create",
                "chart:update",
                "chart:read",
                "chart:data",
                "chart:preview",
                "chart:export",
                "dql",
                "excalidraw:create",
                "excalidraw:add",
                "excalidraw:update",
                "excalidraw:read",
                "excalidraw:lint",
                "excalidraw:export",
                "excalidraw:preview",
                "git:status",
                "git:log",
                "git:diff",
                "git:show",
                "git:restore",
                "git:sync",
                "git:resolve",
                "git:commit",
                "icon:set",
                "icon:get",
                "icon:remove",
                "lint",
                "lint:fix",
                "run_python",
                "list_secrets",
                "ask_user_for_secret",
                "skill_list",
                "skill_create",
                "skill_update",
                "skill_run",
                "check",
                "task:add",
                "task:done",
                "task:edit"
            ]
        );
        assert!(cli_commands().iter().all(|c| c.feature
            == Some(
                if c.name.starts_with("project:") || c.name.starts_with("temp_") {
                    "agent"
                } else if c.name.starts_with("excalidraw:") {
                    "excalidraw"
                } else if c.name.starts_with("chart:") {
                    "charts"
                } else if c.name.starts_with("git:") {
                    "git"
                } else if c.name.starts_with("icon:") {
                    "icons"
                } else if c.name.starts_with("task:") {
                    "tasks"
                } else if c.name == "dql" {
                    "dataview"
                } else if c.name == "lint" || c.name == "lint:fix" {
                    "lint"
                } else if c.name.starts_with("run_python")
                    || c.name == "list_secrets"
                    || c.name == "ask_user_for_secret"
                {
                    "python"
                } else if c.name.starts_with("skill_") {
                    "skills"
                } else if c.name == "check" {
                    "spellcheck"
                } else {
                    "bases"
                }
            )));
        let skills: Vec<_> = skills().iter().map(|s| s.name).collect();
        assert_eq!(
            skills,
            [
                "writer-bases",
                "writer-charts",
                "writer-excalidraw",
                "writer-diagram",
                "writer-git",
                "writer-lint",
                "writer-python",
                "writer-skills"
            ]
        );
        assert!(index_ddl().is_empty());
        assert_eq!(index_schema_suffix(), "");
        assert!(crate::index::schema_version()
            .chars()
            .all(|c| c.is_ascii_digit()));
        assert_eq!(
            crate::cli::registry::commands().count(),
            crate::cli::registry::COMMANDS.len() + 47
        );
        assert_eq!(
            crate::managed_skills::all_skills().count(),
            crate::managed_skills::SKILLS.len() + 8
        );
    }

    #[test]
    fn a_feature_that_is_off_holds_exactly_its_skills_and_the_cli_reads_the_switch_from_the_file() {
        let off = |m: &Manifest| m.id != "bases";
        assert_eq!(held_skills(off), ["writer-bases"]);
        assert_eq!(held_skills(|m| m.id != "charts"), ["writer-charts"]);
        assert!(held_skills(|_| true).is_empty());

        let dir = tempfile::tempdir().unwrap();
        assert!(
            cli_enabled(dir.path(), "bases"),
            "no config: the manifest default"
        );
        std::fs::write(
            dir.path().join("config"),
            "features.bases.enabled = false\n",
        )
        .unwrap();
        assert!(!cli_enabled(dir.path(), "bases"));
        std::fs::write(dir.path().join("config"), "features.bases.enabled = true\n").unwrap();
        assert!(cli_enabled(dir.path(), "bases"));
        assert!(
            cli_enabled(dir.path(), "not-a-feature"),
            "only features are gated"
        );
    }

    #[test]
    fn desktop_readers_skip_a_host_only_feature_and_the_host_runs_them() {
        use std::sync::atomic::{AtomicBool, Ordering};
        static APPLIED: AtomicBool = AtomicBool::new(false);
        struct HostOnlyProbe;
        impl Feature for HostOnlyProbe {
            fn manifest_source(&self) -> &'static str {
                fixture::HOST_ONLY_MANIFEST
            }
            fn apply_settings(&self, _settings: &Settings) {
                APPLIED.store(true, Ordering::SeqCst);
            }
            fn agent_guidance(
                &self,
                _data_dir: &Path,
                _find: &guidance::Finder<'_>,
            ) -> Option<guidance::Guidance> {
                Some(guidance::Guidance {
                    instructions: vec!["Use the gateway.".into()],
                    ..guidance::Guidance::default()
                })
            }
        }
        static PROBE: HostOnlyProbe = HostOnlyProbe;
        let list: [&'static dyn Feature; 1] = [&PROBE];
        let dir = tempfile::tempdir().unwrap();
        let settings = settings_with(dir.path(), &[]);
        let find = |_: &str| None;

        APPLIED.store(false, Ordering::SeqCst);
        apply_settings_of(&list, &settings, HostKind::Desktop);
        assert!(
            !APPLIED.load(Ordering::SeqCst),
            "the desktop skips a hostOnly feature"
        );
        assert!(agent_guidance_of(&list, dir.path(), &find, HostKind::Desktop).is_empty());

        apply_settings_of(&list, &settings, HostKind::Host);
        assert!(
            APPLIED.load(Ordering::SeqCst),
            "the host runs its apply_settings"
        );
        assert_eq!(
            agent_guidance_of(&list, dir.path(), &find, HostKind::Host).instructions,
            ["Use the gateway."]
        );
    }
}
