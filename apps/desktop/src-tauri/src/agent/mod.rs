//! First-party agent pane backend. Spec: `SPECs/native-agent-spec.md`.
//!
//! This module currently holds the CONTRACT only:
//!
//! - `events` — the typed events/commands shared with the frontend (generated into `features/agent/web/bindings.ts`);
//! - `claude_stream` — pure mapping between the claude CLI's stream-json lines and those events,
//!   plus the stdin encoders and the argument vector.
//!
//! The process runner, session registry, chat store and project library are separate lanes (spec,
//! "Implementation plan") and add their own sibling modules here.

pub mod api;
pub mod backend;
pub mod bash_rules;
pub mod binary;
#[cfg(test)]
mod boundary_tests;
pub mod branch;
pub mod branch_notes;
pub(crate) mod call_changes;
pub mod card_note;
pub mod cards;
pub mod changes;
pub mod chat_fold;
pub mod chat_note_writer;
pub mod chat_store;
pub mod claude_adapter;
pub mod claude_mcp;
pub mod claude_signin;
pub mod claude_stream;
pub mod cli_launcher;
pub mod command_windows;
pub mod config_sync;
pub mod edit_inverse;
pub mod env;
pub mod events;
pub mod files;
pub mod follow;
pub mod gate_source;
#[cfg(test)]
pub(crate) mod golden_tests;
pub mod handoff;
pub mod host_chats;
pub mod host_settings;
pub mod kept_rules;
pub mod live_runs;
pub mod mcp_auth;
pub mod mcp_menu;
pub mod mcp_servers;
pub mod mcp_wiring;
pub mod memory;
pub mod model_cache;
pub mod pending_delete;
pub mod permission_rules;
pub mod permission_update;
pub mod ports;
pub mod program_file;
pub mod project;
pub mod project_context;
pub mod read_only_role;
pub mod roles;
pub mod route_memory;
pub mod runner;
#[cfg(all(test, unix))]
pub(crate) mod runner_tests;
pub mod session;
pub mod shell_gate;
pub mod shell_readonly;
pub mod shell_vars;
pub mod shell_writer;
pub mod skills;
pub mod skills_wiring;
pub mod start_assembly;
pub mod stdio_transport;
pub mod sub_tracker;
pub mod subagents;
pub mod title;
pub mod tool_keys;
pub mod tool_route;
pub mod tool_table;
#[cfg(test)]
mod tool_turn_tests;
pub mod transport;
#[cfg(test)]
pub(crate) mod transport_tests;
pub mod vault_config;
pub mod vault_identity;
pub mod writer_prompt;
