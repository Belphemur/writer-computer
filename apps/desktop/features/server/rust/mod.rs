//! The desktop `server` feature (`SPECs/server-mode-spec.md` §5.2): the host list
//! (`<app data>/servers.json`), the on-demand control client calls (setup, pairing, test,
//! status, agents, credentials, logs, devices), and the Docker target runner. The persistent
//! control connection and live follow/ownership belong to later phases; every call here opens a
//! connection, authenticates, calls, and closes.

mod bindings;
mod commands;
pub(crate) mod control;
pub(crate) mod store;

use crate::features::{Feature, InvokeHandler, TauriFeature};
use tauri::Runtime;

pub struct Server;

impl Feature for Server {
    fn manifest_source(&self) -> &'static str {
        include_str!("../feature.json")
    }
}

impl<R: Runtime> TauriFeature<R> for Server {
    fn invoke_handler(&self) -> Option<InvokeHandler<R>> {
        Some(Box::new(bindings::builder::<R>().invoke_handler()))
    }
}

#[cfg(test)]
mod tests;
