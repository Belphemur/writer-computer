//! The desktop `server` feature (`SPECs/server-mode-spec.md` §5.2): the host list
//! (`<app data>/servers.json`), the persistent control connection (`connection.rs` /
//! `connections.rs`: live follow subscriptions, multiplexed calls, host `Ask` handling), the
//! on-demand control client calls (setup, pairing, test, status, agents, credentials, logs,
//! devices), and the Docker target runner. On-demand calls open a connection, authenticate,
//! call, and close.

mod bindings;
mod commands;
pub(crate) mod connection;
pub(crate) mod connections;
pub(crate) mod control;
mod login;
mod questions;
pub(crate) mod store;
mod terminal;

use crate::features::scope::FeatureScope;
use crate::features::{Feature, Host, InvokeHandler, TauriFeature};
use tauri::{AppHandle, Runtime};

pub struct Server;

impl Feature for Server {
    fn manifest_source(&self) -> &'static str {
        include_str!("../feature.json")
    }

    fn start(&self, host: &dyn Host, scope: &FeatureScope) -> Result<(), String> {
        crate::features::with_tauri_app!(start, host, "server", app => start_in(app, scope))
    }
}

fn start_in<R: Runtime>(app: &AppHandle<R>, scope: &FeatureScope) -> Result<(), String> {
    let logins = scope.manage(login::LoginRegistry::new(scope.spawner()));
    let weak = std::sync::Arc::downgrade(&logins);
    scope.on_stop(move || {
        if let Some(logins) = weak.upgrade() {
            logins.kill_all();
        }
    });
    let connections = scope.manage(connections::ConnectionRegistry::new(scope.spawner()));
    let weak_connections = std::sync::Arc::downgrade(&connections);
    scope.on_stop(move || {
        if let Some(registry) = weak_connections.upgrade() {
            registry.stop_all();
        }
    });
    let told = app.clone();
    connections.on_operation(move || commands::hosts_changed(&told));
    let weak_connections = std::sync::Arc::downgrade(&connections);
    scope.busy_probe(move || {
        let starting = weak_connections.upgrade()?.is_starting();
        starting.then(|| "a server that is starting".to_string())
    });
    // off the main thread: the host list and the keychain are read there
    let app = app.clone();
    let spawned = scope.spawn("server-connect", move |token| {
        commands::connect_configured_hosts(&app, &connections, &token);
    });
    if let Err(e) = spawned {
        log::warn!(target: "server", "the configured servers were not connected: {e}");
    }
    Ok(())
}

impl<R: Runtime> TauriFeature<R> for Server {
    fn invoke_handler(&self) -> Option<InvokeHandler<R>> {
        Some(Box::new(bindings::builder::<R>().invoke_handler()))
    }
}

#[cfg(test)]
mod tests;
