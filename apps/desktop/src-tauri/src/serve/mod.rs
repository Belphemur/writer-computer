//! The headless host (`writer serve`, SPECs/server-mode-spec.md 2.1–2.2): its `ServeHost` port
//! over the feature composition root, the CLI mode and the health record. This module tree names
//! no Tauri types; the desktop keeps its own `TauriHost`.

pub mod agents;
pub mod cli;
pub mod health;
pub mod host;
pub mod secret_move;
pub mod secrets;

pub use host::{ServeHost, ServeIpcHost};

/// The one implicit session label of the headless host (stands in for the desktop window label in
/// `StartParams.label`, `AgentSessions`, the git runtime's vault map and the watcher).
pub const SERVE_LABEL: &str = "serve";

#[cfg(all(test, unix))]
pub(crate) mod agent_files_tests;
#[cfg(all(test, unix))]
pub(crate) mod agent_host_tests;
#[cfg(all(test, unix))]
pub(crate) mod agent_send_tests;
#[cfg(test)]
pub(crate) mod feature_tests;
#[cfg(test)]
mod git_tests;
#[cfg(all(test, unix))]
mod mcp_auth_tests;
#[cfg(all(test, unix))]
mod mcp_tests;
#[cfg(test)]
mod secrets_import_tests;
#[cfg(test)]
mod setting_tests;
#[cfg(test)]
mod tests;
