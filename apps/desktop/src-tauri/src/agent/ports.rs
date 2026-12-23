//! Seams between the process runner (lane 1) and the code other lanes own. The runner never
//! imports `project*.rs` or `chat_store.rs`; it calls these traits through [`AgentPorts`], which
//! starts with working defaults so the runner is usable on its own.
//!
//! - Lane 3 (projects) implements [`ProjectPort`] and installs it once at startup with
//!   `AgentPorts::set_project(Arc::new(...))` (a one-line change in `lib.rs` setup).
//! - Lane 4 (chat store) implements [`ChatPort`] and installs it with `AgentPorts::set_chats`.
//!
//! Every method is synchronous and may block on disk: the runner calls them from blocking
//! threads only, never from the async pool and never while holding a session lock. Nothing here
//! may log note contents (spec section 8).

use super::events::AgentPermissionMode;
use super::mcp_wiring::ToolsAdapter;
use super::project_context::SpawnSources;
use super::roles::Rendered;
use super::shell_gate::{GateSource, NoGateData};
use super::skills_wiring::SkillsAdapter;
use super::tool_route::Route;
use super::writer_prompt::MemoryNote;
use crate::features::guidance::Guidance;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// `agent.inject-agents-md` (spec 4.5). A missing or unknown value is `Auto`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InjectAgentsMd {
    #[default]
    Auto,
    Always,
    Never,
}

impl InjectAgentsMd {
    pub fn parse(s: Option<&str>) -> Self {
        match s.map(str::trim) {
            Some("always") => Self::Always,
            Some("never") => Self::Never,
            _ => Self::Auto,
        }
    }
}

/// What the instruction layering needs at spawn time.
#[derive(Debug, Clone)]
pub struct SpawnContext<'a> {
    /// Canonical vault root.
    pub root: &'a Path,
    /// The CLI's working directory, already resolved by [`ProjectPort::resolve_cwd`].
    pub cwd: &'a Path,
    /// Vault-relative project folder, `None` for a vault-root chat.
    pub project_path: Option<&'a str>,
    /// Installed CLI version (`2.1.325`), `None` when the probe failed. Older than 2.1.325
    /// means "inject as if `always`" (spec 4.5, 7).
    pub cli_version: Option<&'a str>,
    pub inject_agents_md: InjectAgentsMd,
    /// `StartSessionRequest.append_system_prompt` as the UI sent it.
    pub requested_prompt: Option<&'a str>,
    /// The managed `writer` skills are installed for the spawned CLI (selects the Writer block's
    /// variant and whether sub-agents get Bash).
    pub writer_cli: bool,
    /// The sub-agent roles the backend adapter produced for this session (`None`: orchestration is
    /// off); the Writer block's orchestration line is rendered from them.
    pub orchestration: Option<&'a Rendered>,
    /// Where this chat's memory is (`agent.memory` = `vault`); the Writer block's memory line.
    pub memory: Option<MemoryNote<'a>>,
    /// The chat's backend: how the Writer block names Writer's tools.
    pub tools: &'a dyn ToolsAdapter,
    /// The chat's backend: how a text for the model names one of Writer's skills.
    pub skills: &'a dyn SkillsAdapter,
    /// The bundled skills that teach vault queries and are in the chat's bundle.
    pub query_skills: &'a [&'static str],
    /// What the features on tell every agent about their tools, joined
    /// ([`GuidancePort`]); the Writer block's guidance line. `None`: no line.
    pub guidance: Option<&'a str>,
    /// The route this launch is rendered for (`tool_route::Route`): on the shell route no text
    /// names an MCP tool.
    pub route: Route,
    /// On the shell route, the route note (`tool_route::note`) the Writer block carries.
    pub route_note: Option<&'a str>,
    /// Where the project's sources resolve and the manifest built once for this spawn, shared by
    /// every route's rendering.
    pub sources: &'a SpawnSources<'a>,
}

/// Facts about a chat's CLI session, reported to the chat store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatSessionInfo {
    pub chat_id: String,
    pub session_id: String,
    #[serde(default)]
    pub cli_version: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub project_path: Option<String>,
}

/// Lane 3. Project context and working directory.
pub trait ProjectPort: Send + Sync {
    /// The CLI's cwd: the project folder, or the vault root for `None`. MUST be canonical,
    /// existing, a directory and inside `root` (symlink escapes refused).
    fn resolve_cwd(&self, root: &Path, project_path: Option<&str>) -> Result<PathBuf, String>;

    /// The text for `--append-system-prompt` (shadowed `AGENTS.md` text, project header, source
    /// manifest). `Ok(None)` appends nothing. The value is never logged by the runner.
    fn append_system_prompt(&self, ctx: &SpawnContext<'_>) -> Result<Option<String>, String>;

    /// `writer-agent-mode` of the project's `project.md`, when set and valid. The runner applies
    /// it only when the UI asked for the default `manual` mode.
    fn project_permission_mode(
        &self,
        _root: &Path,
        _project_path: Option<&str>,
    ) -> Option<AgentPermissionMode> {
        None
    }

    /// A chat started in the project: bump `copilot-project-last-used`. Failures are the
    /// implementation's to log; the runner ignores them.
    fn touch_last_used(&self, _root: &Path, _project_path: &str) {}
}

/// Lane 4. Hooks the runner calls so the chat note stays in step with the CLI session.
pub trait ChatPort: Send + Sync {
    /// `system/init` arrived (repeats every turn; implementations must be idempotent).
    fn session_started(&self, _root: &Path, _info: &ChatSessionInfo) {}

    /// `--resume` found no conversation, so the runner started a NEW CLI session for the same
    /// chat. Persist `writer-chat-session-id = new_session_id` and keep `writer-chat-id`.
    fn session_replaced(
        &self,
        _root: &Path,
        _chat_id: &str,
        _old_session_id: &str,
        _new_session_id: &str,
    ) {
    }

    /// Text to put in front of the first user message of a replaced session: a capped replay of
    /// the note's last turns (spec 9, "Resumed from notes"). `None` seeds nothing.
    fn replay_seed(&self, _root: &Path, _chat_id: &str) -> Option<String> {
        None
    }
}

/// The user's list and number settings, read when a chat's process is spawned (the MCP servers switched off
/// reach the next start, a restart included, without the web re-sending them). The Tauri half
/// answers from the window's settings (`config::global_list`); the core's default knows none.
pub trait SettingsPort: Send + Sync {
    /// The list setting `key` of window `label` (empty when unset).
    fn list(&self, label: &str, key: &str) -> Vec<String>;

    /// The number setting `key` of window `label` (`None` when unset: the schema default).
    fn number(&self, _label: &str, _key: &str) -> Option<f64> {
        None
    }
}

/// Default [`SettingsPort`]: every list is empty.
#[derive(Debug, Default)]
pub struct NoSettings;

impl SettingsPort for NoSettings {
    fn list(&self, _label: &str, _key: &str) -> Vec<String> {
        Vec::new()
    }
}

/// What the features that are on tell every agent about their tools and the shell commands those
/// tools replace (ADR 2026-12-01), read when a chat's session starts. The Tauri half answers
/// from `features::agent_guidance`; the core's default has none and never names a feature.
pub trait GuidancePort: Send + Sync {
    fn guidance(&self) -> Guidance;
}

/// Default [`GuidancePort`]: nothing to tell.
#[derive(Debug, Default)]
pub struct NoGuidance;

impl GuidancePort for NoGuidance {
    fn guidance(&self) -> Guidance {
        Guidance::default()
    }
}

/// One tool call Writer serves to a chat in-process (ADR 2026-12-15), as its link to the app is
/// asked for.
pub struct InAppCall {
    pub chat: String,
    /// The backend's id of the tool call (Claude: `_meta["claudecode/toolUseId"]`), when it gave one:
    /// a card the call raises is shown under that row.
    pub tool_call: Option<String>,
    /// Is the chat's process that made the call still the chat's? A call whose process is gone is
    /// dropped (its card wait ends).
    pub alive: Arc<dyn Fn() -> bool + Send + Sync>,
}

/// How a tool Writer serves to a chat in-process asks the running app (`cli::AppLink`, ADR
/// 2026-12-15): the app's direct dispatcher, bound to the chat whose channel carried the call. The
/// Tauri half installs it; the core's default has no app and says so.
pub trait AppLinkPort: Send + Sync {
    fn link(&self, call: InAppCall) -> Arc<dyn crate::cli::AppLink>;
}

/// Default [`AppLinkPort`]: no app to ask.
#[derive(Debug, Default)]
pub struct NoApp;

impl AppLinkPort for NoApp {
    fn link(&self, _: InAppCall) -> Arc<dyn crate::cli::AppLink> {
        Arc::new(NoAppLink)
    }
}

/// A link with no app behind it: every request is answered "Writer is not running".
#[derive(Debug, Default)]
pub struct NoAppLink;

impl crate::cli::AppLink for NoAppLink {
    fn call(
        &self,
        _: &crate::cli::Env,
        _: &str,
        _: Option<&Path>,
        _: crate::ipc::protocol::Routing,
        _: rmpv::Value,
    ) -> Result<rmpv::Value, crate::ipc::client::ClientError> {
        Err(crate::ipc::client::ClientError::NotRunning)
    }
}

/// Default [`ProjectPort`]: confine the project folder inside the vault, append only what the UI
/// sent. Lane 3 replaces it.
#[derive(Debug, Default)]
pub struct DefaultProject;

impl ProjectPort for DefaultProject {
    fn resolve_cwd(&self, root: &Path, project_path: Option<&str>) -> Result<PathBuf, String> {
        let root = root
            .canonicalize()
            .map_err(|e| format!("vault root: {e}"))?;
        let Some(rel) = project_path.filter(|p| !p.is_empty()) else {
            return Ok(root);
        };
        let rel_path = Path::new(rel);
        if rel_path.is_absolute()
            || rel_path
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err("project path must be inside the vault".into());
        }
        let cwd = root
            .join(rel_path)
            .canonicalize()
            .map_err(|e| format!("project folder: {e}"))?;
        if !cwd.starts_with(&root) || !cwd.is_dir() {
            return Err("project path must be a folder inside the vault".into());
        }
        Ok(cwd)
    }

    fn append_system_prompt(&self, ctx: &SpawnContext<'_>) -> Result<Option<String>, String> {
        Ok(ctx.requested_prompt.map(str::to_string))
    }
}

/// Default [`ChatPort`]: nothing to persist.
#[derive(Debug, Default)]
pub struct NoChats;

impl ChatPort for NoChats {}

/// The installed ports. Managed by `AgentSessions`; cheap to clone the `Arc`s out of.
/// The user's "Always allow" for a tool call that uses stored secrets, kept per secret and per
/// project in the secrets store (the Keychain; never in a file the agent could write). Blocking:
/// the runner calls it outside its session lock. A store that cannot be read or written answers
/// "not approved" and an error, so a call asks again and nothing is remembered elsewhere.
pub trait ApprovalsPort: Send + Sync {
    /// Is every secret in `names` approved for `project` (none: a call without secrets)?
    fn approved(&self, _project: &Path, _names: &[String]) -> bool {
        false
    }
    fn approve(&self, _project: &Path, _names: &[String]) -> Result<(), String> {
        Err(crate::secret_confirm::UNAVAILABLE.into())
    }
    /// "Allow for this chat" of `names` and the folders `grants` (any code, until the chat ends):
    /// confirmed natively first, nothing is stored. An error leaves the card open and no allowance.
    fn approve_for_chat(
        &self,
        _names: &[String],
        _folders: &[crate::pysandbox::grants::Folder],
        _online: bool,
    ) -> Result<(), String> {
        Err(crate::secret_confirm::UNAVAILABLE.into())
    }
    /// The user's folder choices (writable beyond the table, unix sockets): read when a card is
    /// answered, so the approval keeps which folders had sockets allowed (ADR 2026-12-04). A store
    /// that cannot be read has none.
    fn folder_choices(&self) -> crate::pysandbox::grants::Choices {
        crate::pysandbox::grants::Choices::default()
    }
    /// Writer's own saved shell rules for `project` ("Always allow" on a shell card, both
    /// backends; `bash_rules::covered_by` matches them). A store that cannot be read has none, so
    /// a command asks.
    fn shell_rules(&self, _project: &Path) -> Vec<String> {
        Vec::new()
    }
    /// The native confirmation of "For this chat" for shell rules (nothing is stored: the chat
    /// keeps them); an error leaves the card open.
    fn confirm_shell_chat(&self, _rules: &[String]) -> Result<(), String> {
        Err(crate::secret_confirm::UNAVAILABLE.into())
    }
    /// Saves the rules the user ticked on a shell card (confirmed in the native dialog first); an
    /// error leaves the card open.
    fn allow_shell(&self, _project: &Path, _rules: &[String]) -> Result<(), String> {
        Err(crate::secret_confirm::UNAVAILABLE.into())
    }
}

struct NoApprovals;
impl ApprovalsPort for NoApprovals {}

pub struct AgentPorts {
    approvals: RwLock<Arc<dyn ApprovalsPort>>,
    project: RwLock<Arc<dyn ProjectPort>>,
    chats: RwLock<Arc<dyn ChatPort>>,
    settings: RwLock<Arc<dyn SettingsPort>>,
    guidance: RwLock<Arc<dyn GuidancePort>>,
    shell_gate: RwLock<Arc<dyn GateSource>>,
    app_link: RwLock<Arc<dyn AppLinkPort>>,
}

impl Default for AgentPorts {
    fn default() -> Self {
        Self {
            approvals: RwLock::new(Arc::new(NoApprovals)),
            project: RwLock::new(Arc::new(DefaultProject)),
            chats: RwLock::new(Arc::new(NoChats)),
            settings: RwLock::new(Arc::new(NoSettings)),
            guidance: RwLock::new(Arc::new(NoGuidance)),
            shell_gate: RwLock::new(Arc::new(NoGateData)),
            app_link: RwLock::new(Arc::new(NoApp)),
        }
    }
}

impl AgentPorts {
    pub fn project(&self) -> Arc<dyn ProjectPort> {
        Arc::clone(&self.project.read())
    }

    pub fn chats(&self) -> Arc<dyn ChatPort> {
        Arc::clone(&self.chats.read())
    }

    pub fn settings(&self) -> Arc<dyn SettingsPort> {
        Arc::clone(&self.settings.read())
    }

    pub fn guidance(&self) -> Arc<dyn GuidancePort> {
        Arc::clone(&self.guidance.read())
    }

    /// What the shell gate reads at each call (skills, folders, the network setting).
    pub fn shell_gate(&self) -> Arc<dyn GateSource> {
        Arc::clone(&self.shell_gate.read())
    }

    pub fn set_shell_gate(&self, source: Arc<dyn GateSource>) {
        *self.shell_gate.write() = source;
    }

    pub fn approvals(&self) -> Arc<dyn ApprovalsPort> {
        Arc::clone(&self.approvals.read())
    }

    pub fn set_approvals(&self, port: Arc<dyn ApprovalsPort>) {
        *self.approvals.write() = port;
    }

    pub fn set_guidance(&self, port: Arc<dyn GuidancePort>) {
        *self.guidance.write() = port;
    }

    pub fn set_settings(&self, port: Arc<dyn SettingsPort>) {
        *self.settings.write() = port;
    }

    pub fn set_project(&self, port: Arc<dyn ProjectPort>) {
        *self.project.write() = port;
    }

    pub fn set_chats(&self, port: Arc<dyn ChatPort>) {
        *self.chats.write() = port;
    }

    /// How the in-process tools of a chat reach the app (ADR 2026-12-15), read at each call.
    pub fn app_link(&self) -> Arc<dyn AppLinkPort> {
        Arc::clone(&self.app_link.read())
    }

    pub fn set_app_link(&self, port: Arc<dyn AppLinkPort>) {
        *self.app_link.write() = port;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inject_setting_defaults_to_auto() {
        assert_eq!(InjectAgentsMd::parse(None), InjectAgentsMd::Auto);
        assert_eq!(InjectAgentsMd::parse(Some("bogus")), InjectAgentsMd::Auto);
        assert_eq!(
            InjectAgentsMd::parse(Some("always")),
            InjectAgentsMd::Always
        );
        assert_eq!(
            InjectAgentsMd::parse(Some(" never ")),
            InjectAgentsMd::Never
        );
    }

    #[test]
    fn default_project_confines_cwd() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("Projects/Demo")).unwrap();
        std::fs::write(root.join("note.md"), "x").unwrap();
        let p = DefaultProject;
        assert_eq!(p.resolve_cwd(&root, None).unwrap(), root);
        assert_eq!(
            p.resolve_cwd(&root, Some("Projects/Demo")).unwrap(),
            root.join("Projects/Demo")
        );
        assert!(p.resolve_cwd(&root, Some("../x")).is_err());
        assert!(p.resolve_cwd(&root, Some("/etc")).is_err());
        assert!(
            p.resolve_cwd(&root, Some("note.md")).is_err(),
            "not a folder"
        );
        assert!(p.resolve_cwd(&root, Some("missing")).is_err());
        #[cfg(unix)]
        {
            let outside = tempfile::tempdir().unwrap();
            std::os::unix::fs::symlink(outside.path(), root.join("escape")).unwrap();
            assert!(
                p.resolve_cwd(&root, Some("escape")).is_err(),
                "symlink escape"
            );
        }
    }
}
