//! The gateway's pure, Tauri-free core (SPECs/server-mode-spec.md §6): chat↔Matrix mapping,
//! commands, policy, rendering, state and pairing. It never imports `tauri` or `matrix_sdk`.

pub mod agent;
pub mod commands;
pub mod config;
pub mod control;
pub mod engine;
mod outbox;
pub mod policy;
pub mod render;
pub mod store;
pub mod transport;

#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
mod tests;
