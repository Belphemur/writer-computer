//! Writer's skills for a chat (ADR 2026-12-01 "Give Writer's skills to every agent session
//! through its backend adapter"): the one seam a backend implements to be handed the bundle
//! (`managed_skills::Bundle`, the same folder for every backend) and to name its skills. Tauri-free;
//! nothing here is one backend's format. Beside [`ToolsAdapter`](super::mcp_wiring::ToolsAdapter),
//! as the MCP server's seam is, and for the same reason.
//!
//! **Required.** [`SkillsAdapter`] is a supertrait of [`RoleAdapter`](super::roles::RoleAdapter),
//! the value every backend descriptor ([`Backend::new`](super::backend::Backend::new)) takes, so a
//! backend that does not implement it does not compile (E0277): there is no `Option` and no default
//! method to forget. The contract test `every_registered_backend_hands_over_the_bundle`
//! (`backend.rs`) asks every registered backend, the `agent.backends` ones included, for its
//! launch, and fails when one does not carry the bundle's path.
//!
//! Skill names in any text for the model come from [`SkillsAdapter::skill_name`], never as a
//! literal (a test scan of `agent/` says so, `boundary_tests.rs`).

use super::mcp_wiring::Launch;
use super::skills::{DiskSkill, Refusals};
use crate::managed_skills::{Bundle, UserSkills};

/// How a backend takes the bundle: what it adds to the process or the config it starts.
pub type SkillsLaunch = Launch;

/// One backend's translation of Writer's skill bundle. Pure: no IO, no Tauri.
pub trait SkillsAdapter: std::fmt::Debug {
    /// How the backend is handed the bundle (Claude: argv `--plugin-dir <bundle>`; OpenCode: the
    /// bundle's `skills` folder added to the config's `skills` paths).
    /// (Named apart from `ToolsAdapter::launch`: both traits are supertraits of `RoleAdapter`, and
    /// the same name would make every call on a concrete adapter ambiguous.)
    fn launch_bundle(&self, bundle: &Bundle) -> SkillsLaunch;

    /// Whether this backend has its own tool route for Writer's tools and so can leave the
    /// CLI-route skills out when Writer's MCP server is wired (ADR 2026-12-01, addendum 2026-12-08).
    /// Claude keeps them: its shell fallback needs both forms when the server is blocked.
    fn leaves_out_cli_skills_with_mcp(&self) -> bool {
        false
    }

    /// How the backend names a bundled skill to the model and to the user (Claude:
    /// `writer:<name>`, the plugin's namespace; OpenCode: `<name>`).
    fn skill_name(&self, name: &str) -> String;

    /// How the backend is handed the chat's user skills (ADR 2026-12-02): the folder of links to
    /// the vault's, the project's and the home's skills that are on and valid
    /// (`managed_skills::UserSkills`). Beside the bundle, never instead of it (Claude: a second
    /// `--plugin-dir`; OpenCode: the folder's `skills` path in the config).
    fn launch_user_skills(&self, skills: &UserSkills) -> SkillsLaunch;

    /// How the backend names one of those skills to the model and the user (Claude:
    /// `skills:<name>`, the plugin's namespace; OpenCode: `<name>`).
    fn user_skill_name(&self, name: &str) -> String;

    /// What this backend must be told about the skills it loads by itself from `.claude/skills`
    /// (ADR 2026-12-02 Addendum (3)): the names Writer does not hand over, and the names it must
    /// refuse. `all` is the inventory of the chat's places, `bundled` Writer's bundled names.
    /// Claude: `skills::native_refusals`; a backend that keys skills by bare name:
    /// `skills::name_keyed_refusals`.
    fn refusals(&self, all: &[DiskSkill], bundled: &[String]) -> Refusals;
}

/// The paths a launch carries, whatever its shape: the argv values or the config text. For the
/// contract test, which asks "is the bundle in there".
#[cfg(test)]
pub(crate) fn launch_text(launch: &SkillsLaunch) -> String {
    match launch {
        Launch::Argv(args) => args.join("\n"),
        Launch::Env(vars) => vars
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("\n"),
        Launch::Config(text) => text.clone(),
        Launch::ArgvFile { flag, content } => format!("{flag}\n{content}"),
    }
}
