//! What the socket's commands need from the running app, as one narrow port. The Tauri glue
//! (`commands/ipc.rs`) implements it over the `AppHandle` and the windows; the tests implement it
//! with a fake. Nothing in `ipc/` names a Tauri type.

use super::protocol::IpcError;
use serde_json::Value;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait Host: Send + Sync + 'static {
    fn app_version(&self) -> String;
    /// The canonical roots of the vaults that have a window.
    fn open_vaults(&self) -> Vec<PathBuf>;
    /// Is the built-in feature `id` usable right now (on, not failed, not in safe mode)?
    fn feature_live(&self, id: &str) -> bool;
    /// A command's task panicked: mark the feature that contributed it (if any) as failed, like
    /// any other feature boundary (`features::guard`).
    fn command_panicked(&self, feature: Option<&'static str>);
    /// Open the vault's window when it has none, and bring it to the front when `focus`.
    fn open_vault_window<'a>(
        &'a self,
        root: &'a Path,
        focus: bool,
    ) -> BoxFuture<'a, Result<(), IpcError>>;
    /// Ask the vault's window to do `topic` with `payload` and wait for its answer. The window
    /// answers through the registered web handler for the topic
    /// (`src/lib/ipc-requests.ts`); a window that is not ready yet is waited for.
    fn ask_window<'a>(
        &'a self,
        root: &'a Path,
        topic: &'a str,
        payload: Value,
    ) -> BoxFuture<'a, Result<Value, IpcError>>;
    /// The secrets store (the one Keychain document), for the commands that hand a value to a
    /// consumer. `None` where the host has none (a test host). Reads the keyring: call from
    /// blocking code.
    fn secrets(&self) -> Option<&crate::plugin_secrets::PluginSecrets> {
        None
    }
    /// Writer's app data folder, where the Python engine keeps its runs and environments. `None`
    /// where the host has none (a test host).
    fn data_dir(&self) -> Option<PathBuf> {
        None
    }
    /// An engine for online Python runs, when the host has one to give (a test's fake). `None`:
    /// the command builds this machine's from [`Host::data_dir`].
    fn python_engine(&self) -> Option<std::sync::Arc<crate::pysandbox::Engine>> {
        None
    }
    /// The Python feature's spawner (its owning scope), which owns an in-app run's processes so
    /// stopping the feature, closing the vault or quitting kills them. `None` while the feature is
    /// not started: such a run is refused, never run unowned.
    fn python_spawner(&self) -> Option<crate::features::scope::Spawner> {
        None
    }
    /// The live chat `chat_id`, for a request that comes from the chat's own MCP server (a request
    /// for a secret). `None` when there is no such chat or it has no live session.
    fn chat(&self, _chat_id: &str) -> Option<std::sync::Arc<dyn ChatHandle>> {
        None
    }
    /// The chat a request from a SHARED server (one server for every chat of the vault `root`)
    /// belongs to: the one chat whose turn is running. Refused, with the words the agent reads,
    /// when none or several are.
    fn route_chat(&self, _root: &Path) -> Result<std::sync::Arc<dyn ChatHandle>, String> {
        Err(
            "this tool needs the Writer chat that started the agent; it is not available here"
                .into(),
        )
    }
}

/// An online run that wants secrets, as the app observed it: what the approval card shows and what
/// a one-shot ticket is tied to.
pub struct RunApproval<'a> {
    pub names: &'a [String],
    /// The hash of the script, requirements, names and staged file contents (`call_digest`),
    /// computed by the app.
    pub digest: &'a str,
    /// The call as the card shows it, in the tool's own argument shape (`code`, `dependencies`,
    /// `files`, `timeout`, `secrets`).
    pub input: Value,
}

/// What the socket's commands may do to one chat: nothing that carries a value.
pub trait ChatHandle: Send + Sync {
    /// The chat's id, as the card in its pane knows it: what a ticket for a skill write or run is
    /// bound to.
    fn id(&self) -> String;
    /// The chat's working folder (canonical): the project its approvals are kept for.
    fn project(&self) -> PathBuf;
    /// The vault the chat belongs to (canonical): a request for another vault is refused.
    fn root(&self) -> PathBuf;
    /// Writer's own approval of an online run that uses `run.names`: `true` when the values may be
    /// read now (the project's "Always allow" covers them, or a one-shot ticket for this exact call
    /// was consumed); `false` when a card is open and the call must wait. Decided in the app,
    /// whatever the backend's permission mode. A chat that is not live is an error, before any
    /// approval is looked at.
    fn approve_run(&self, run: &RunApproval) -> Result<bool, String>;
    /// Opens a card in the chat asking the user for a secret named `name`. Replaces the chat's
    /// open request. Returns the request's id.
    fn ask_secret(
        &self,
        name: &str,
        reason: &str,
        hint: Option<&str>,
        exists: bool,
    ) -> Result<String, String>;
    /// One prompt for a secret's value that is not a request card: a skill's review card that
    /// names secrets not stored yet. Takes a slot of the same counters a request does (3 a turn,
    /// 10 a chat), and is refused with the words the agent reads once the chat is muted or over
    /// them. Counted when the card is created, not at each "Save…" the user presses.
    fn count_secret_prompt(&self) -> Result<(), String>;
}
