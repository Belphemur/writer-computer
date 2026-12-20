//! `git:sync` over the CLI-to-app socket (ADR 2026-11-18 point 13): with Writer running, the CLI
//! asks the vault's window to sync (the web handler `git:sync`, which calls the same
//! `git_sync_now` command as the panel's button), so the app's scheduler owns the run and a
//! conflict reaches the app. A vault that is not open in Writer answers `{"open": false}` and the
//! CLI syncs headless with the same engine. `git:resolve` goes the same way: the window settles the
//! conflict with the merge view's own command (its editors are told, its lock held), headless when
//! the vault is not open.

use crate::ipc::protocol::IpcError;
use crate::ipc::registry::{boxed, Adapted, Call, CommandDescriptor, IpcCommand, Rpc, VaultRule};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::time::Duration;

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
        boxed(async move { in_window(call, "git:sync", serde_json::json!({})).await })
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
            in_window(
                call,
                "git:resolve",
                serde_json::json!({ "path": args.path, "take": args.take }),
            )
            .await
        })
    }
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

pub static COMMANDS: &[IpcCommand] = &[
    IpcCommand { endpoint: &SYNC },
    IpcCommand { endpoint: &RESOLVE },
];
