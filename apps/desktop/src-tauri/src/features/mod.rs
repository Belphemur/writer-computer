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
//! Adding a feature touches this file in two adjacent places: the `#[path]` `mod` line and the
//! entry in [`registry`] (`impl<R: Runtime> Feature<R> for WordCount`, see [`Feature`]):
//!
//! ```ignore
//! #[path = "../../../features/word-count/rust/mod.rs"]
//! mod word_count;
//! // in registry():  &word_count::WordCount,
//! ```
//!
//! Nothing else in Rust: not `lib.rs`, not `commands/mod.rs`, not `build.rs`. The contract test
//! fails when the folder, the manifest, the handlers, the capability file or the settings
//! fragment disagree.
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
//!   [`Feature::invoke_handler`]) and every thread a feature starts (the scope's `spawn`). A panic is logged once (feature id and boundary,
//!   never the payload: the panic hook logs that, redacted), the feature is `failed` for the
//!   session, its commands answer `FeatureUnavailable`, its hooks are skipped, its scope is
//!   released and the webview gets `features:failed`. What cannot unwind (an Objective-C exception, a segfault) is recovered on
//!   the next launch from the crash markers in [`recovery`]; native code that stays live is
//!   declared through [`native`]. Features contain nothing themselves: no `catch_unwind` in
//!   feature code.
//! - Hooks ([`Feature::start`], `on_workspace_open`, `on_workspace_close`, `stop`, `on_exit`) are
//!   called by this module's runner only for started features (enabled, and `start` succeeded);
//!   a feature started after launch gets `on_workspace_open` for every open window, a stopped one
//!   gets nothing; a failing hook is logged, never propagated. Teardown hooks run in reverse
//!   order.
//! - Pure contributions ([`Feature::cli_commands`], [`Feature::ipc_commands`],
//!   [`Feature::skills`], [`Feature::index_ddl`], [`Feature::file_kinds`])
//!   are read from every registered feature whatever the toggle (the index and the CLI have no
//!   settings layer; a toggle must never rebuild the index). The tables that run them stay
//!   where they were: `cli::registry`, `managed_skills`, `index::schema`.
//! - `start` at launch runs while `install` holds the settings read lock: it must not write
//!   settings (a start after launch holds no lock).

use crate::cli::registry::CommandSpec;
use crate::config::Settings;
use crate::error::AppError;
use crate::index::kinds::FileKind;
use crate::ipc::IpcCommand;
use crate::managed_skills::BundledSkill;
use crate::state::AppState;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tauri::ipc::Invoke;
use tauri::{AppHandle, Emitter, Manager, Runtime, Wry};

pub mod guidance;
mod lifecycle;
#[cfg(test)]
mod nesting;
pub mod points;
pub mod recovery;
pub mod scope;
pub mod secrets;

#[cfg(test)]
pub use lifecycle::exit;
#[allow(unused_imports)]
// the surface of the lifecycle for features and core; each is used somewhere
pub use lifecycle::{
    busy, exit_until, is_started, scope_of, settings_written, start_feature, started_ids, state_of,
    stop_feature, workspace_close, workspace_close_bounded, workspace_open, Busy, Running,
    STARTED_EVENT, STOPPED_EVENT,
};
use scope::FeatureScope;

/// Makes a stop look for leftovers after `delay`, with the release builds' enforcement (kill and
/// strike): tests of a stop that must leave nothing alive.
#[cfg(test)]
pub(crate) fn enforce_settle_for_test<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    delay: std::time::Duration,
) {
    lifecycle::set_settle(
        app,
        lifecycle::Settle {
            delay,
            enforce: true,
        },
    );
}

#[cfg(test)]
mod containment_tests;
#[cfg(test)]
mod contract_tests;
#[cfg(test)]
mod core_names_no_feature_tests;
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
#[path = "../../../features/code-files/rust/mod.rs"]
pub(crate) mod code_files;
#[path = "../../../features/dataview/rust/mod.rs"]
mod dataview;
#[path = "../../../features/excalidraw/rust/mod.rs"]
mod excalidraw;
#[path = "../../../features/git/rust/mod.rs"]
mod git;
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

/// The window a workspace hook runs for.
#[allow(dead_code)] // read by the first feature with a workspace hook (the agent pilot)
pub struct WindowCtx<'a> {
    pub label: &'a str,
    pub root: Option<&'a Path>,
}

/// A feature's commands, as the closure Tauri's `invoke_handler` takes.
pub type InvokeHandler<R> = Box<dyn Fn(Invoke<R>) -> bool + Send + Sync + 'static>;

/// One first-party feature. Generic over the runtime so the same registry runs under Tauri's mock
/// runtime in tests; implement it for every runtime (`impl<R: Runtime> Feature<R> for X`). Every
/// method but `manifest_source` has a no-op default, so a feature states only what it needs.
pub trait Feature<R: Runtime>: Send + Sync {
    /// `include_str!` of the feature's `feature.json` (the id, the kill-switch default, the
    /// commands and events).
    fn manifest_source(&self) -> &'static str;
    /// `include_str!` of the feature's `settings.schema.json` fragment, if it has settings.
    fn settings_source(&self) -> Option<&'static str> {
        None
    }

    /// The feature's commands as one invoke handler (`None` without commands). The runner builds
    /// the Tauri plugin named after the id around it and wraps it in [`contain`]: the feature
    /// never builds a plugin or guards a command itself.
    fn invoke_handler(&self) -> Option<InvokeHandler<R>> {
        None
    }

    /// The feature switches on: at launch, in Settings > Features, or "Turn back on". Build the
    /// state (`scope.manage`) and start whatever runs (`scope.spawn`, `process`, `timer`,
    /// `observe`, `listen`): the scope releases it all when the feature stops, so the feature
    /// keeps nothing in a static. An `Err` is logged and the feature is off for the session (no
    /// hook runs). At launch it runs while the settings read lock is held: never write settings.
    fn start(&self, _app: &AppHandle<R>, _scope: &FeatureScope) -> Result<(), String> {
        Ok(())
    }
    /// The feature switches off or fails over, before its scope is dropped: flush what must not
    /// be lost (a pending save). Not called for a feature that failed, nor at app exit (`on_exit`).
    fn stop(&self, _app: &AppHandle<R>) {}
    /// A window now has a workspace root (open, switch or restore), and for every such window
    /// when the feature is started after launch.
    #[allow(dead_code)] // no feature uses it yet
    fn on_workspace_open(&self, _app: &AppHandle<R>, _window: &WindowCtx<'_>) {}
    /// A window was destroyed or left its workspace (and, at a stop, every window): stop what it
    /// started for `label`.
    fn on_workspace_close(&self, _app: &AppHandle<R>, _label: &str) {}
    /// `RunEvent::Exit`.
    fn on_exit(&self, _app: &AppHandle<R>) {}

    /// The feature is not running: it did not start at launch (switched off, safe mode, a
    /// failed setup) or it stopped (switched off, failed). Put back the core flag it feeds
    /// (`icons::set_enabled`, the code-files policy) to its off state; `start` sets it on. This
    /// is the one place a flag follows the feature, so a failed feature never leaves it on.
    fn off(&self) {}
    /// A global setting was written (and once at startup, before `install`), whether or not the
    /// feature runs: feed the core state that depends on settings other than the switch. Runs
    /// under the settings lock: read `settings`, never write it.
    fn apply_settings(&self, _settings: &Settings) {}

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

    /// The vault folder this feature keeps out of search and listings, vault-relative (the Agent's
    /// archive folder, `SPECs/search-spec.md` "Archive"); `None` when it keeps out none. Pure data
    /// like [`Self::agent_guidance`], asked only while the feature is on, by the app and by the
    /// `writer` CLI alike through [`search_exclusion`] and [`cli_search_exclusion`]: core names no
    /// feature and no setting.
    fn search_exclusion(&self, _ask: &SearchScope<'_>) -> Option<String> {
        None
    }

    fn manifest(&self) -> Result<Manifest, serde_json::Error> {
        serde_json::from_str(self.manifest_source())
    }
}

/// What [`Feature::search_exclusion`] is asked.
pub struct SearchScope<'a> {
    /// The vault root (canonical).
    pub root: &'a Path,
    /// A global setting's raw value by key: the window's settings in the app, the global `config`
    /// file in the CLI.
    pub setting: &'a dyn Fn(&str) -> Option<String>,
}

/// The first answer of the features that are on ([`Feature::search_exclusion`]); `live` says
/// whether feature `id` is on. A feature that is off is not asked in effect: its answer is
/// dropped, so nothing is kept out of search while it is off.
fn first_exclusion<R: Runtime>(
    features: &[&'static dyn Feature<R>],
    ask: &SearchScope<'_>,
    live: impl Fn(&str) -> bool,
) -> Option<String> {
    // a feature that is off is never asked (as `guidance::collect` does)
    features.iter().find_map(|f| {
        let id = f.manifest().ok()?.id;
        if !live(&id) {
            return None;
        }
        f.search_exclusion(ask)
    })
}

/// The folder search and listings leave out in the app, for the window `label` over `root`: the
/// answer of a live feature, read from that window's settings at each call so a change applies
/// to the next search.
pub fn search_exclusion<R: Runtime>(
    app: &AppHandle<R>,
    label: &str,
    root: &Path,
) -> Option<String> {
    let setting = |key: &str| crate::config::global_string(app, label, key);
    first_exclusion(
        &registry::<R>(),
        &SearchScope {
            root,
            setting: &setting,
        },
        |id| is_live(app, id),
    )
}

/// [`search_exclusion`] for the `writer` CLI, which has no app: the global `config` file in
/// `data_dir` (none: the settings' defaults) and the features' switches in it ([`cli_off`]).
pub fn cli_search_exclusion(data_dir: Option<&Path>, root: &Path) -> Option<String> {
    let setting = |key: &str| data_dir.and_then(|d| crate::config::read_global_string(d, key));
    first_exclusion(
        &registry::<Wry>(),
        &SearchScope {
            root,
            setting: &setting,
        },
        |id| data_dir.is_none_or(|d| cli_off(d, id).is_none()),
    )
}

/// Every registered first-party feature, in startup order (teardown runs reversed). A
/// TypeScript-only feature is not listed: its manifest alone is enough.
pub fn registry<R: Runtime>() -> Vec<&'static dyn Feature<R>> {
    vec![
        &agent::Agent,
        &bases::Bases,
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
        &skills::Skills,
        &spellcheck::Spellcheck,
        &tasks::Tasks,
    ]
}

/// Is the feature switched on? `features.<id>.enabled` at the global scope (a vault's config can
/// not switch a feature of the app), the manifest default when the setting is absent.
pub fn is_enabled(settings: &Settings, manifest: &Manifest) -> bool {
    settings
        .get_global_or_default(&manifest.enabled_key())
        .and_then(|v| v.as_bool())
        .unwrap_or(manifest.enabled_by_default)
}

/// Why a feature is switched off ([`off_reason`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Off {
    /// Its own switch.
    Itself,
    /// Its parent's switch (the parent's name, for "turned off with Agent").
    WithParent(String),
}

/// The manifests of `features` (the unreadable are skipped).
fn manifests_of<R: Runtime>(features: &[&'static dyn Feature<R>]) -> Vec<Manifest> {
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
pub fn plan<R: Runtime>(
    features: Vec<&'static dyn Feature<R>>,
    settings: &Settings,
) -> Vec<&'static dyn Feature<R>> {
    let all = manifests_of(&features);
    features
        .into_iter()
        .filter(|f| match f.manifest() {
            Ok(m) => switched_on(&m, &all, |m| is_enabled(settings, m)),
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

/// What startup read from the last run and decided; handed to [`install`].
pub struct Boot {
    files: Option<recovery::Files>,
    safe_mode: bool,
    crashed: Vec<recovery::Disable>,
}

impl Boot {
    /// No markers, no safe mode (tests, and the mock-runtime apps).
    pub fn none() -> Self {
        Self {
            files: None,
            safe_mode: false,
            crashed: Vec::new(),
        }
    }
}

/// Reads what the last run left (markers, startup counter), turns off the setting of a feature
/// the last run died in (through the one settings write path), counts this launch as not ready
/// until [`mark_ready`], and clears the stale markers. Call before [`install`].
pub fn boot(app_data_dir: &Path, settings: &mut Settings) -> Boot {
    let files = recovery::Files::new(app_data_dir);
    let found = files.read_all();
    let plan = recovery::recover(&found, std::process::id(), &|key| {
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
    Boot {
        files: Some(files),
        safe_mode: plan.safe_mode,
        crashed: plan.disable,
    }
}

/// Per-app containment state (managed): failed features, the marker stacks and the recovery report.
pub struct Containment {
    files: Option<recovery::Files>,
    pid: u32,
    safe_mode: bool,
    crashed: Vec<recovery::Disable>,
    failures: Mutex<BTreeMap<String, Failure>>,
    /// Leaks per feature after a stop (`lifecycle::STRIKE_LIMIT` fail it for the session).
    strikes: Mutex<BTreeMap<String, u32>>,
    /// Close hooks per feature that have started and not finished (an overrun one included): the
    /// exit does not start the feature's own exit hook while one is still going.
    closing: Mutex<BTreeMap<String, u32>>,
    /// Open `inside` markers, innermost last; the file holds the innermost.
    inside: Mutex<Vec<(u64, recovery::Marker)>>,
    active: Mutex<Vec<recovery::Active>>,
    next_token: std::sync::atomic::AtomicU64,
    ready: std::sync::atomic::AtomicBool,
}

impl Containment {
    fn new(boot: Boot) -> Self {
        Self {
            files: boot.files,
            pid: std::process::id(),
            safe_mode: boot.safe_mode,
            crashed: boot.crashed,
            failures: Mutex::new(BTreeMap::new()),
            strikes: Mutex::new(BTreeMap::new()),
            closing: Mutex::new(BTreeMap::new()),
            inside: Mutex::new(Vec::new()),
            active: Mutex::new(Vec::new()),
            next_token: std::sync::atomic::AtomicU64::new(0),
            ready: std::sync::atomic::AtomicBool::new(false),
        }
    }

    pub fn is_failed(&self, id: &str) -> bool {
        self.failures.lock().contains_key(id)
    }

    pub fn is_safe_mode(&self) -> bool {
        self.safe_mode
    }

    /// The leak strikes counted against the feature (tests of a stop that must leave nothing).
    #[cfg(test)]
    pub(crate) fn strikes_of(&self, id: &str) -> u32 {
        self.strikes.lock().get(id).copied().unwrap_or(0)
    }

    /// Counts a leak against the feature; returns its strikes so far.
    fn strike(&self, id: &str) -> u32 {
        let mut strikes = self.strikes.lock();
        let n = strikes.entry(id.to_string()).or_insert(0);
        *n += 1;
        *n
    }

    /// The user turned the feature back on: its failure and its strikes are forgotten.
    fn forget(&self, id: &str) {
        self.failures.lock().remove(id);
        self.strikes.lock().remove(id);
    }

    /// A close or exit hook of the feature overran a limit it was really given: it counts a
    /// strike, and three fail the feature (as three leaks do).
    fn overran<R: Runtime>(&self, app: &AppHandle<R>, id: &str) {
        if self.strike(id) >= lifecycle::STRIKE_LIMIT {
            fail(app, id, "close hook", true);
        }
    }

    /// A close hook of the feature started (counted until [`Self::close_hook_ended`]).
    fn close_hook_started(&self, id: &str) {
        *self.closing.lock().entry(id.to_string()).or_insert(0) += 1;
    }

    fn close_hook_ended(&self, id: &str) {
        let mut closing = self.closing.lock();
        if let Some(n) = closing.get_mut(id) {
            *n -= 1;
            if *n == 0 {
                closing.remove(id);
            }
        }
    }

    /// Is a close hook of the feature still going?
    pub(crate) fn is_closing(&self, id: &str) -> bool {
        self.closing.lock().contains_key(id)
    }

    fn record(&self, id: &str, boundary: &str) {
        self.failures.lock().insert(
            id.to_string(),
            Failure {
                id: id.to_string(),
                boundary: boundary.to_string(),
                at: recovery::now_ms(),
            },
        );
    }

    fn enter(&self, id: &str, boundary: &Boundary) -> u64 {
        let token = self
            .next_token
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let marker = recovery::Marker {
            id: id.to_string(),
            boundary: boundary.name(),
            pid: self.pid,
            at: recovery::now_ms(),
            setting: boundary.setting(),
        };
        let mut stack = self.inside.lock();
        if let Some(files) = &self.files {
            files.write_inside(&marker);
        }
        stack.push((token, marker));
        token
    }

    fn leave(&self, token: u64) {
        let mut stack = self.inside.lock();
        stack.retain(|(t, _)| *t != token);
        if let Some(files) = &self.files {
            match stack.last() {
                Some((_, outer)) => files.write_inside(outer),
                None => files.clear_inside(),
            }
        }
    }

    fn set_active(&self, id: &str, setting: &str) {
        let mut list = self.active.lock();
        list.retain(|a| !(a.id == id && a.setting.as_deref() == Some(setting)));
        list.push(recovery::Active {
            id: id.to_string(),
            pid: self.pid,
            at: recovery::now_ms(),
            setting: Some(setting.to_string()),
        });
        if let Some(files) = &self.files {
            files.write_active(&list);
        }
    }

    /// A clean exit: nothing is live any more.
    fn clean_exit(&self) {
        self.active.lock().clear();
        if let Some(files) = &self.files {
            files.write_active(&[]);
            files.clear_inside();
        }
    }

    pub fn status(&self) -> Status {
        Status {
            safe_mode: self.safe_mode,
            crash_disabled: self.crashed.clone(),
            failures: self.failures.lock().values().cloned().collect(),
            started: Vec::new(),
            busy: Vec::new(),
        }
    }
}

fn containment<R: Runtime>(app: &AppHandle<R>) -> Option<tauri::State<'_, Containment>> {
    app.try_state::<Containment>()
}

/// The failures and recovery report, the started and the busy features, for the webview.
pub fn status<R: Runtime>(app: &AppHandle<R>) -> Status {
    let mut status = containment(app).map_or_else(
        || Status {
            safe_mode: false,
            crash_disabled: Vec::new(),
            failures: Vec::new(),
            started: Vec::new(),
            busy: Vec::new(),
        },
        |c| c.status(),
    );
    status.started = started_ids(app);
    status.busy = busy(app);
    status
}

/// The first window finished loading: this launch got far enough, the startup counter resets.
/// Idempotent (it runs for every page load).
pub fn mark_ready<R: Runtime>(app: &AppHandle<R>) {
    let Some(c) = containment(app) else { return };
    if c.ready.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return;
    }
    if let Some(files) = &c.files {
        files.write_failed_startups(0);
    }
}

/// "Restart normally" out of safe mode: the counter resets, the caller restarts the app.
pub fn forget_failed_startups<R: Runtime>(app: &AppHandle<R>) {
    if let Some(files) = containment(app).and_then(|c| c.files.clone()) {
        files.write_failed_startups(0);
    }
}

/// Marks the feature failed for the session, logs it once (id and boundary only; the panic hook
/// already logged the redacted payload) and tells the webview.
fn fail<R: Runtime>(app: &AppHandle<R>, id: &str, boundary: &str, log: bool) {
    if let Some(c) = containment(app) {
        c.record(id, boundary);
    }
    if log {
        log::error!("feature {id} failed in {boundary} and is turned off for this session");
    }
    let payload = FailedPayload {
        id: id.to_string(),
        boundary: boundary.to_string(),
    };
    if let Err(e) = app.emit(FAILED_EVENT, payload) {
        log::warn!("feature {id}: could not announce its failure: {e}");
    }
    // a failed feature keeps no processes, threads or state
    lifecycle::stop_after_failure(app, id);
}

/// The one guard every feature boundary runs through: `f` under `catch_unwind`. A panic marks the
/// feature `failed`, is logged and announced, and comes back as an `Err`; the marker of a
/// boundary that may crash natively is written before `f` and removed after it.
pub fn guard<R: Runtime, T>(
    app: &AppHandle<R>,
    id: &str,
    boundary: Boundary,
    f: impl FnOnce() -> T,
) -> Result<T, String> {
    let state = containment(app);
    let token = state
        .as_ref()
        .filter(|_| boundary.marks_inside())
        .map(|c| c.enter(id, &boundary));
    let out = catch_unwind(AssertUnwindSafe(f));
    if let (Some(c), Some(token)) = (&state, token) {
        c.leave(token);
    }
    match out {
        Ok(v) => Ok(v),
        Err(_payload) => {
            let name = boundary.name();
            fail(app, id, &name, true);
            Err(format!("panic in {name}"))
        }
    }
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
    if let Some(c) = containment(app) {
        c.set_active(id, setting);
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
        if containment(&app).is_some_and(|c| c.is_failed(&id)) {
            invoke.resolver.reject(unavailable());
            return true;
        }
        let resolver = invoke.resolver.clone();
        match guard(&app, &id, Boundary::Command, || handler(invoke)) {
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
fn own_switch<R: Runtime>(app: &AppHandle<R>, manifest: &Manifest) -> bool {
    let Some(state) = app
        .try_state::<AppState>()
        .and_then(|s| s.get(crate::MAIN_WINDOW_LABEL))
    else {
        return manifest.enabled_by_default;
    };
    let settings = state.settings.read();
    settings
        .as_ref()
        .map_or(manifest.enabled_by_default, |s| is_enabled(s, manifest))
}

/// Is the feature switched on, with its parent's switch ([`off_reason`])? The one read of the
/// switches: the lifecycle decides to start or stop from it, and nothing else asks whether the
/// feature is usable ([`is_live`] does).
pub(crate) fn switch_of<R: Runtime>(app: &AppHandle<R>, manifest: &Manifest) -> bool {
    switched_on(manifest, &lifecycle::all_manifests(app), |m| {
        own_switch(app, m)
    })
}

/// Is the feature usable right now: started (its Rust half is up), not failed this session, not
/// safe mode, and its parent (if it has one) started and not failed either. The one liveness:
/// the lifecycle starts and stops a feature from its switch and its parent's
/// (`lifecycle::reconcile`), so a switch just written applies here once `settings_written` ran.
/// Every Rust-side gate asks this (a gated command, a point, the IPC allowlist, held skills).
pub fn is_live<R: Runtime>(app: &AppHandle<R>, id: &str) -> bool {
    let up = |id: &str| !containment(app).is_some_and(|c| c.is_failed(id)) && is_started(app, id);
    !containment(app).is_some_and(|c| c.safe_mode)
        && up(id)
        && lifecycle::parent_of(app, id).is_none_or(|parent| up(&parent))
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
    fail(app, id, "test", false);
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

fn id_of<R: Runtime>(f: &dyn Feature<R>) -> String {
    f.manifest().map(|m| m.id).unwrap_or_default()
}

/// Adds the plugin of every feature that has commands (started or not: a command of a feature
/// that is off answers `FeatureUnavailable`, and one switched on later needs no restart), then
/// starts the enabled ones through [`start_feature`], the path every later toggle takes too.
/// Called once from `setup`, after the settings layer exists (the webview already exists too, as
/// for the updater plugin). A feature whose `start` or plugin fails is logged and skipped; the
/// app and the other features keep starting. In safe mode (`boot`) no feature starts.
pub fn install<R: Runtime>(app: &AppHandle<R>, settings: &Settings, boot: Boot) {
    install_booted(app, registry::<R>(), settings, boot);
}

#[cfg(test)]
fn install_features<R: Runtime>(
    app: &AppHandle<R>,
    features: Vec<&'static dyn Feature<R>>,
    settings: &Settings,
) {
    install_booted(app, features, settings, Boot::none());
}

fn install_booted<R: Runtime>(
    app: &AppHandle<R>,
    features: Vec<&'static dyn Feature<R>>,
    settings: &Settings,
    boot: Boot,
) {
    let safe_mode = boot.safe_mode;
    app.manage(Containment::new(boot));
    app.manage(Running::new(features.clone()));
    app.manage(points::Points::default());
    for f in &features {
        let id = id_of(*f);
        let added = guard(app, &id, Boundary::Setup, || match f.invoke_handler() {
            Some(handler) => app
                .plugin(plugin_of(&id, handler))
                .map_err(|e| e.to_string()),
            None => Ok(()),
        })
        .and_then(|r| r);
        if let Err(e) = added {
            // a panic was announced by the guard; a plain error is announced here
            if !e.starts_with("panic in ") {
                fail(app, &id, "setup", false);
            }
            log::error!(
                "feature {id} could not add its commands and is disabled for this session: {e}"
            );
        }
    }
    if !safe_mode {
        for (id, error) in lifecycle::start_planned(app, plan(features.clone(), settings)) {
            log::error!("feature {id} failed to start and is disabled for this session: {error}");
        }
    }
    // a feature that is not running leaves its core flag in the off state
    for f in features {
        let id = id_of(f);
        if !is_started(app, &id) {
            let _ = guard(app, &id, Boundary::Stop, || f.off());
        }
    }
    // the skill bundle of this run, once every feature has its state, off the thread that runs
    // the setup (the app's setup names the folder; a test runtime has none and writes nothing).
    // A chat that starts before it is written simply has no bundle.
    if app.try_state::<SkillsBundleHome>().is_some() {
        let app = app.clone();
        let spawned = std::thread::Builder::new()
            .name("skills-bundle".into())
            .spawn(move || {
                // under the toggle lock, like every switch: the live set it reads is the one it
                // writes, and a switch cannot slip in between and be overwritten by a stale set
                lifecycle::under_toggle(&app, || {
                    refresh_skills_bundle(&app, crate::managed_skills::Sweep::Startup);
                    // no chat of this run exists yet: the folders of user skills left by earlier
                    // runs go (ADR 2026-12-02)
                    if let Some(home) = app.try_state::<SkillsBundleHome>() {
                        crate::managed_skills::sweep_user_skills(&home.0);
                    }
                })
            });
        if let Err(e) = spawned {
            log::warn!("skill bundle: could not start the writer thread: {e}");
        }
    }
}

/// Feeds every feature's settings-dependent core state (`Feature::apply_settings`): at startup
/// and after every global write, under the settings lock.
pub fn apply_settings(settings: &Settings) {
    for f in registry::<Wry>() {
        f.apply_settings(settings);
    }
}

// Contributions: pure data. The registry is read for `Wry` only because a runtime must be
// named; none of these methods touch it.

/// The joined guidance of the features that are on, for the agent's system block, the MCP
/// `initialize` answer and the shell deny (ADR 2026-12-01).
pub fn agent_guidance(data_dir: &Path, find: &guidance::Finder<'_>) -> guidance::Guidance {
    guidance::collect(&registry::<Wry>(), data_dir, find)
}

/// Feature CLI commands, for `cli::registry`.
pub fn cli_commands() -> Vec<&'static CommandSpec> {
    cli_commands_of(&registry::<Wry>())
}

fn cli_commands_of<R: Runtime>(features: &[&'static dyn Feature<R>]) -> Vec<&'static CommandSpec> {
    features.iter().flat_map(|f| f.cli_commands()).collect()
}

/// File kinds of every registered feature, for `index::kinds`.
pub fn file_kinds() -> Vec<&'static FileKind> {
    file_kinds_of(&registry::<Wry>())
}

fn file_kinds_of<R: Runtime>(features: &[&'static dyn Feature<R>]) -> Vec<&'static FileKind> {
    features.iter().flat_map(|f| f.file_kinds()).collect()
}

/// The ids of the registered features `is_on` says are off: what a kind gated by a feature switch
/// reads (`code_files::Policy::features_off`). `is_on` is the caller's way to read the switch
/// (live settings in the app, [`cli_enabled`] in the CLI), like [`held_skills`].
pub fn switched_off(is_on: impl Fn(&Manifest) -> bool) -> std::collections::HashSet<String> {
    let all = manifests_of(&registry::<Wry>());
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
    registry::<R>()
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
    ipc_commands_of(&registry::<Wry>())
}

fn ipc_commands_of<R: Runtime>(features: &[&'static dyn Feature<R>]) -> Vec<&'static IpcCommand> {
    features.iter().flat_map(|f| f.ipc_commands()).collect()
}

/// The IPC commands of the features that are started: what the app's
/// socket accepts besides the core commands. A feature that is off, or failed to start, adds none.
pub fn running_ipc_commands<R: Runtime>(app: &AppHandle<R>) -> Vec<&'static IpcCommand> {
    app.try_state::<Running<R>>()
        .map(|running| ipc_commands_of(&running.features()))
        .unwrap_or_default()
}

/// A socket command of feature `id` panicked: the feature is failed for the session, like at any
/// other boundary.
pub fn fail_ipc_command<R: Runtime>(app: &AppHandle<R>, id: &str) {
    fail(app, id, "ipc", true);
}

/// Why feature `id` is off, for a process that has no settings layer (the `writer` CLI): reads
/// the global `config` file in `data_dir`, like [`is_enabled`] over [`Settings`] (the setting,
/// else the manifest default), through [`off_reason`]. `None` when it is on, and for an id that
/// is not a registered feature (the CLI never gates what is not a feature).
pub fn cli_off(data_dir: &Path, id: &str) -> Option<Off> {
    let all = manifests_of(&registry::<Wry>());
    let own = |m: &Manifest| {
        crate::config::read_global_bool(data_dir, &m.enabled_key()).unwrap_or(m.enabled_by_default)
    };
    off_reason(all.iter().find(|m| m.id == id)?, &all, own)
}

/// [`cli_off`] is `None`.
pub fn cli_enabled(data_dir: &Path, id: &str) -> bool {
    cli_off(data_dir, id).is_none()
}

/// The bundled skills whose feature is switched off, by name: the sync neither installs nor
/// updates them (what is already installed stays as it is). `is_on` is the caller's way to read
/// the switch (live settings in the app, [`cli_enabled`] in the CLI).
pub fn held_skills(is_on: impl Fn(&Manifest) -> bool) -> Vec<&'static str> {
    held_skills_of(&registry::<Wry>(), is_on)
}

fn held_skills_of<R: Runtime>(
    features: &[&'static dyn Feature<R>],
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
pub fn refresh_skills_bundle<R: Runtime>(app: &AppHandle<R>, sweep: crate::managed_skills::Sweep) {
    let Some(home) = app.try_state::<SkillsBundleHome>() else {
        return;
    };
    let held = held_skills_live(app);
    let live: Vec<&BundledSkill> = crate::managed_skills::all_skills()
        .filter(|s| !held.contains(&s.name))
        .collect();
    match crate::managed_skills::ensure_bundle(&home.0, &live, sweep) {
        Ok((_, crate::managed_skills::BundleWritten::Unchanged)) => {}
        Ok((_, written)) => log::info!("skill bundle {written:?}: {} skills", live.len()),
        Err(e) => log::warn!("skill bundle not written: {e}"),
    }
}

/// Feature skills, for `managed_skills`.
pub fn skills() -> Vec<&'static BundledSkill> {
    skills_of(&registry::<Wry>())
}

fn skills_of<R: Runtime>(features: &[&'static dyn Feature<R>]) -> Vec<&'static BundledSkill> {
    features.iter().flat_map(|f| f.skills()).collect()
}

/// Settings fragments (`settings.schema.json` of each feature), for `config::settings_schema`,
/// which appends their entries to the core file. Every registered feature counts whatever its
/// toggle: a setting must keep its default and its place in the UI while the feature is off.
pub fn settings_fragments() -> Vec<&'static str> {
    settings_fragments_of(&registry::<Wry>())
}

fn settings_fragments_of<R: Runtime>(features: &[&'static dyn Feature<R>]) -> Vec<&'static str> {
    features
        .iter()
        .filter_map(|f| f.settings_source())
        .collect()
}

/// Feature DDL, for `index::schema`.
pub fn index_ddl() -> Vec<&'static str> {
    index_ddl_of(&registry::<Wry>())
}

fn index_ddl_of<R: Runtime>(features: &[&'static dyn Feature<R>]) -> Vec<&'static str> {
    features.iter().filter_map(|f| f.index_ddl()).collect()
}

/// Suffix of the index schema version: empty when no feature adds DDL (an app without such a
/// feature never rebuilds its indexes), else a hash of every DDL feature's id, manifest version
/// and DDL (a changed table or a bumped contract version rebuilds the cache). Registered
/// features count whatever their toggle, so switching one never rebuilds the index.
pub fn index_schema_suffix() -> String {
    index_schema_suffix_of(&registry::<Wry>())
}

fn index_schema_suffix_of<R: Runtime>(features: &[&'static dyn Feature<R>]) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ConfigValue;
    use std::sync::Mutex;
    use tauri::test::mock_app;

    /// A feature that keeps a folder out of search, over the fixture's manifest (id `fixture-hello`).
    struct Excluder;
    impl Feature<tauri::test::MockRuntime> for Excluder {
        fn manifest_source(&self) -> &'static str {
            super::fixture::MANIFEST
        }
        fn search_exclusion(&self, ask: &SearchScope<'_>) -> Option<String> {
            (ask.setting)("fixture.folder").or_else(|| Some("Shelf".into()))
        }
    }

    #[test]
    fn a_search_exclusion_counts_only_while_the_feature_is_on() {
        let features: [&'static dyn Feature<tauri::test::MockRuntime>; 1] = [&Excluder];
        let root = std::path::Path::new("/vault");
        let setting = |k: &str| (k == "fixture.folder").then(|| "Old".to_string());
        let ask = SearchScope {
            root,
            setting: &setting,
        };
        assert_eq!(
            first_exclusion(&features, &ask, |id| id == "fixture-hello").as_deref(),
            Some("Old")
        );
        assert_eq!(first_exclusion(&features, &ask, |_| false), None);
        let none = |_: &str| None;
        let ask = SearchScope {
            root,
            setting: &none,
        };
        assert_eq!(
            first_exclusion(&features, &ask, |_| true).as_deref(),
            Some("Shelf")
        );
        assert_eq!(
            first_exclusion::<tauri::test::MockRuntime>(&[], &ask, |_| true),
            None
        );
    }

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
            let id = Feature::<tauri::test::MockRuntime>::manifest(self)
                .unwrap()
                .id;
            self.log.lock().unwrap().push(format!("{what}:{id}"));
        }
    }

    impl<R: Runtime> Feature<R> for Probe {
        fn manifest_source(&self) -> &'static str {
            self.manifest
        }
        fn start(&self, _app: &AppHandle<R>, _scope: &FeatureScope) -> Result<(), String> {
            self.note("setup");
            match self.mode {
                Mode::Ok | Mode::HangOnClose | Mode::SlowOnClose => Ok(()),
                Mode::Error => Err("forced setup error".into()),
                Mode::Panic => panic!("forced setup panic"),
            }
        }
        fn on_workspace_open(&self, _app: &AppHandle<R>, w: &WindowCtx<'_>) {
            self.note(&format!("open({})", w.label));
        }
        fn on_workspace_close(&self, _app: &AppHandle<R>, label: &str) {
            self.note(&format!("close({label})"));
            self.hang_if_asked(label);
        }
        fn on_exit(&self, _app: &AppHandle<R>) {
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
    fn the_registry_lists_the_features_and_every_entry_has_a_valid_manifest() {
        let ids: Vec<String> = registry::<Wry>()
            .iter()
            .map(|f| f.manifest().expect("manifest parses").id)
            .collect();
        assert_eq!(
            ids,
            [
                "agent",
                "bases",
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
                "skills",
                "spellcheck",
                "tasks"
            ]
        );
    }

    #[test]
    fn fragments_are_read_from_every_registered_feature_whatever_its_toggle() {
        let all = settings_fragments();
        assert!(all.iter().any(|f| f.contains("\"agent.binary-path\"")));
        // the core defaults include the agent's, so a disabled feature keeps its settings
        assert!(crate::config::default_settings().contains_key("agent.pane-width"));
        assert_eq!(settings_fragments_of(&fixture::registry::<Wry>()).len(), 1);
    }

    #[test]
    fn install_registers_enabled_features_only() {
        let dir = tempfile::tempdir().unwrap();
        let on = settings_with(dir.path(), &[]);
        assert_eq!(
            plan(fixture::registry::<Wry>(), &on).len(),
            1,
            "default is on"
        );

        let dir = tempfile::tempdir().unwrap();
        let off = settings_with(dir.path(), &[("features.fixture-hello.enabled", false)]);
        assert!(plan(fixture::registry::<Wry>(), &off).is_empty());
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
        assert_eq!(plan(fixture::registry::<Wry>(), &s).len(), 1);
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
            plan(registry::<Wry>(), &reloaded).len(),
            17,
            "the agent, bases, code-files, dataview, excalidraw, git, graph, heading-colors, icons, lint, obsidian-host, opencode, pdf, python, skills, spellcheck and tasks still start"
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
        let features: Vec<&'static dyn Feature<Wry>> = vec![&BROKEN];
        assert!(plan(features, &s).is_empty());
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
    impl<R: Runtime> Feature<R> for Switch {
        fn manifest_source(&self) -> &'static str {
            A
        }
        fn on_workspace_open(&self, _app: &AppHandle<R>, w: &WindowCtx<'_>) {
            let root = w.root.map(|r| r.display().to_string()).unwrap_or_default();
            SWITCH_MAP.lock().unwrap().insert(w.label.to_string(), root);
        }
        fn on_workspace_close(&self, _app: &AppHandle<R>, label: &str) {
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
        let c = app.state::<Containment>();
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
        let c = app.state::<Containment>();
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
        assert_eq!(app.state::<Containment>().strikes_of("probe-a"), 0);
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
        let plain: Vec<&'static dyn Feature<Wry>> = vec![&PLAIN];
        assert!(cli_commands_of(&plain).is_empty());
        assert!(skills_of(&plain).is_empty());
        assert!(index_ddl_of(&plain).is_empty());
        assert_eq!(
            index_schema_suffix_of(&plain),
            "",
            "no DDL: the core schema version is unchanged"
        );

        let with: Vec<&'static dyn Feature<Wry>> = vec![&PLAIN, &WITH_DDL];
        assert_eq!(index_ddl_of(&with), ["CREATE TABLE feature_b(id INTEGER);"]);
        let suffix = index_schema_suffix_of(&with);
        assert!(suffix.starts_with('+') && suffix.len() == 17, "{suffix}");
        assert_eq!(suffix, index_schema_suffix_of(&with), "stable");
        let v2: Vec<&'static dyn Feature<Wry>> = vec![&WITH_DDL_V2];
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
                "bases",
                "base:views",
                "base:create",
                "base:query",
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
            == Some(if c.name.starts_with("project:") {
                "agent"
            } else if c.name.starts_with("excalidraw:") {
                "excalidraw"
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
            })));
        let skills: Vec<_> = skills().iter().map(|s| s.name).collect();
        assert_eq!(
            skills,
            [
                "writer-bases",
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
            crate::cli::registry::COMMANDS.len() + 38
        );
        assert_eq!(
            crate::managed_skills::all_skills().count(),
            crate::managed_skills::SKILLS.len() + 7
        );
    }

    #[test]
    fn a_feature_that_is_off_holds_exactly_its_skills_and_the_cli_reads_the_switch_from_the_file() {
        let off = |m: &Manifest| m.id != "bases";
        assert_eq!(held_skills(off), ["writer-bases"]);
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
}
