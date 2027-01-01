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
mod followed_cards;
mod followed_send;
mod git_setup;
mod login;
mod loopback;
mod mcp_setup;
pub(crate) mod mcp_signin;
mod questions;
mod remote_setup;
mod secret_send;
pub(crate) mod store;
mod terminal;
mod update;

use crate::features::scope::FeatureScope;
use crate::features::{Feature, Host, InvokeHandler, TauriFeature};
use tauri::{AppHandle, Manager, Runtime};

pub struct Server;

impl Feature for Server {
    fn manifest_source(&self) -> &'static str {
        include_str!("../feature.json")
    }

    fn start(&self, host: &dyn Host, scope: &FeatureScope) -> Result<(), String> {
        crate::features::with_tauri_app!(start, host, "server", app => start_in(app, scope))
    }

    /// A window that closes without its page saying so (a reload of it opens the step again).
    fn on_workspace_close(&self, host: &dyn Host, label: &str) {
        let drafts = host
            .features()
            .and_then(|f| crate::features::lifecycle::state_of::<mcp_setup::Drafts>(&f, "server"));
        if let Some(drafts) = drafts {
            drafts.close(label, None);
        }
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
    // a second `manage` keeps the first
    app.manage(std::sync::Arc::new(connections::Running::default()));
    let running = std::sync::Arc::clone(&app.state::<std::sync::Arc<connections::Running>>());
    let registry = connections::ConnectionRegistry::with_running(scope.spawner(), running);
    let connections = scope.manage(registry);
    let weak_connections = std::sync::Arc::downgrade(&connections);
    scope.on_stop(move || {
        if let Some(registry) = weak_connections.upgrade() {
            registry.stop_all();
        }
    });
    scope.manage(remote_setup::RemoteChecks::new(scope.spawner()));
    scope.manage(followed_send::Sends::default());
    let browser = std::sync::Arc::new(crate::system_open::open_url);
    let signs = mcp_signin::SignIns::new(scope.spawner(), browser);
    let drafts = scope.manage(mcp_setup::Drafts::new(signs));
    let weak_drafts = std::sync::Arc::downgrade(&drafts);
    scope.on_stop(move || {
        if let Some(drafts) = weak_drafts.upgrade() {
            drafts.clear();
        }
    });
    scope.manage(git_setup::Forges::new(scope.spawner()));
    let told = app.clone();
    connections.on_operation(move || commands::hosts_changed(&told));
    let weak_connections = std::sync::Arc::downgrade(&connections);
    scope.busy_probe(move || {
        let starting = weak_connections.upgrade()?.is_starting();
        starting.then(|| "a server that is starting or being updated".to_string())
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
mod remote_setup_tests;
#[cfg(test)]
mod secret_send_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod update_tests;
