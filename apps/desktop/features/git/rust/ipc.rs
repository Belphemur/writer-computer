//! `git:sync` over the CLI-to-app socket (ADR 2026-11-18 point 13): with Writer running, the CLI
//! asks the vault's window to sync (the web handler `git:sync`, which calls the same
//! `git_sync_now` command as the panel's button), so the app's scheduler owns the run and a
//! conflict reaches the app. A vault that is not open in Writer answers `{"open": false}` and the
//! CLI syncs headless with the same engine. `git:resolve` goes the same way: the window settles the
//! conflict with the merge view's own command (its editors are told, its lock held), headless when
//! the vault is not open. A headless host has no window: it settles both itself (`host.rs`).
//! `git:tool` is a host's alone: the history is in its own folder, so the `writer mcp` of a backend
//! there has the host run the `git_*` tools (`CommandSpec::in_host`).

use crate::agent::ports::InAppCall;
use crate::cli::mcp::{self, InHost, InHostReply};
use crate::cli::Env;
use crate::features::scope::Spawner;
use crate::features::{Host, HostKind};
use crate::ipc::protocol::{ErrorCode, IpcError};
use crate::ipc::registry::{boxed, Adapted, Call, CommandDescriptor, IpcCommand, Rpc, VaultRule};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;

/// The socket command that runs a `git_*` tool in the host.
pub const TOOL: &str = "git:tool";

/// A sync with a slow remote.
const SYNC_TIMEOUT: Duration = Duration::from_secs(150);

/// Settling a conflict: local work only.
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncArgs {}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncReply {
    pub open: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pushed: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pulled: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflicted: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ahead: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub behind: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl SyncReply {
    /// The vault is open and its sync did not go through.
    pub fn failed(error: String) -> SyncReply {
        SyncReply {
            open: true,
            error: Some(error),
            ..SyncReply::default()
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolveArgs {
    pub path: String,
    pub take: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ResolveReply {
    pub open: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub struct GitSync;
pub struct GitResolve;

impl Rpc for GitSync {
    type Args = SyncArgs;
    type Reply = SyncReply;

    fn name(&self) -> &'static str {
        "git:sync"
    }

    fn call(
        &self,
        call: Call,
        _: SyncArgs,
    ) -> crate::ipc::BoxFuture<'static, Result<SyncReply, IpcError>> {
        boxed(async move {
            if let Some(host) = server_of(&call) {
                let root = call.vault()?.root.clone();
                return on_server(move || super::host::sync_for_agent(&*host, &root)).await;
            }
            in_window(call, "git:sync", serde_json::json!({})).await
        })
    }
}

impl Rpc for GitResolve {
    type Args = ResolveArgs;
    type Reply = ResolveReply;

    fn name(&self) -> &'static str {
        "git:resolve"
    }

    fn call(
        &self,
        call: Call,
        args: ResolveArgs,
    ) -> crate::ipc::BoxFuture<'static, Result<ResolveReply, IpcError>> {
        boxed(async move {
            if let Some(host) = server_of(&call) {
                let root = call.vault()?.root.clone();
                return on_server(move || super::host::resolve_for_agent(&*host, &root, &args))
                    .await;
            }
            in_window(
                call,
                "git:resolve",
                serde_json::json!({ "path": args.path, "take": args.take }),
            )
            .await
        })
    }
}

pub struct GitTool;

impl Rpc for GitTool {
    type Args = InHost;
    type Reply = InHostReply;

    fn name(&self) -> &'static str {
        TOOL
    }

    fn call(
        &self,
        call: Call,
        args: InHost,
    ) -> crate::ipc::BoxFuture<'static, Result<InHostReply, IpcError>> {
        boxed(async move {
            let no_server = || IpcError::new(ErrorCode::Unavailable, "this is for a Writer server");
            let host = server_of(&call).ok_or_else(no_server)?;
            let link = host.app_link_port().ok_or_else(no_server)?;
            let data = call.host.data_dir().ok_or_else(no_server)?;
            let root = call.vault()?.root.clone();
            let wanted = call.wanted.clone();
            on_server(move || {
                // it waited for a thread: whoever asked may be gone, and the tool may write
                if !wanted.still() {
                    let why = "the caller closed the connection";
                    return Err(IpcError::new(ErrorCode::Unavailable, why));
                }
                // the server of a backend is of no chat, and none of these tools needs one
                let link = link.link(InAppCall {
                    chat: String::new(),
                    tool_call: None,
                    alive: Arc::new(move || wanted.still()),
                });
                let env = Env::in_the_app(data, Spawner::detached(), link);
                Ok(mcp::run_in_host(TOOL, args, &root, &env))
            })
            .await?
        })
    }
}

/// The headless host that answers `call`: it has no window to ask, so it does the work itself.
fn server_of(call: &Call) -> Option<Arc<dyn Host>> {
    let host = call.host.feature_host()?;
    let kind = host.features()?.host_kind;
    (kind == HostKind::Host).then_some(host)
}

/// `work` off the host's runtime thread: it runs git and waits for the network.
async fn on_server<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, IpcError> {
    let work = move || {
        // a test's thread says for itself that it is a host's
        #[cfg(test)]
        let _kind = crate::features::HostGuard::host();
        work()
    };
    tokio::task::spawn_blocking(work).await.map_err(|_| {
        IpcError::new(
            crate::ipc::ErrorCode::Internal,
            "the version history did not finish",
        )
    })
}

/// Asks the vault's window to run `topic` with `args`; `{"open": false}` when it is not open.
async fn in_window<R: DeserializeOwned>(
    call: Call,
    topic: &str,
    args: serde_json::Value,
) -> Result<R, IpcError> {
    let vault = call.vault()?.clone();
    if !vault.open {
        let value = serde_json::json!({ "open": false });
        return serde_json::from_value(value).map_err(|_| {
            IpcError::new(
                crate::ipc::ErrorCode::Internal,
                "could not encode the answer",
            )
        });
    }
    let mut answer = call.host.ask_window(&vault.root, topic, args).await?;
    if let Some(map) = answer.as_object_mut() {
        map.insert("open".into(), serde_json::json!(true));
    }
    serde_json::from_value(answer).map_err(|_| {
        IpcError::new(
            crate::ipc::ErrorCode::Internal,
            "the window answered in an unknown shape",
        )
    })
}

static SYNC: Adapted<GitSync> = Adapted::new(
    GitSync,
    CommandDescriptor {
        vault: VaultRule::Optional,
        timeout: SYNC_TIMEOUT,
        feature: Some(super::runtime::ID),
        tools: &[],
    },
);

static RESOLVE: Adapted<GitResolve> = Adapted::new(
    GitResolve,
    CommandDescriptor {
        vault: VaultRule::Optional,
        timeout: RESOLVE_TIMEOUT,
        feature: Some(super::runtime::ID),
        tools: &[],
    },
);

static RUN: Adapted<GitTool> = Adapted::new(
    GitTool,
    CommandDescriptor {
        vault: VaultRule::MustBeOpen,
        // the longest of them is a sync
        timeout: SYNC_TIMEOUT.saturating_add(RESOLVE_TIMEOUT),
        feature: Some(super::runtime::ID),
        tools: &[],
    },
);

pub static COMMANDS: &[IpcCommand] = &[
    IpcCommand { endpoint: &RUN },
    IpcCommand { endpoint: &SYNC },
    IpcCommand { endpoint: &RESOLVE },
];
