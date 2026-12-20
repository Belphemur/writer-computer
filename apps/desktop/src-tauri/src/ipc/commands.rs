//! The core commands of the socket (ADR 2026-11-18, point 4; typed framework ADR 2026-12-20):
//! `status`, `open`, `reveal`, `active`. Each is one `Rpc` implementation with its own `Args` and
//! `Reply` structs, over the [`Host`](super::host::Host) port; paths are confined by
//! `Call::confine_existing` (`vault_ops`), and no command returns note text.

use super::host::BoxFuture;
use super::protocol::{IpcError, DEFAULT_COMMAND_TIMEOUT};
use super::registry::{boxed, Adapted, Call, CommandDescriptor, IpcCommand, Rpc, VaultRule};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;

/// `open` may have to create the vault's window and wait for it to load.
const OPEN_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatusArgs {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusReply {
    pub version: String,
    pub vaults: Vec<String>,
    pub vault_open: Option<bool>,
}

pub struct Status;

impl Rpc for Status {
    type Args = StatusArgs;
    type Reply = StatusReply;

    fn name(&self) -> &'static str {
        "status"
    }

    fn call(&self, call: Call, _: StatusArgs) -> BoxFuture<'static, Result<StatusReply, IpcError>> {
        boxed(status(call))
    }
}

/// App version, the open vaults and, when a vault was named, whether it is open.
async fn status(call: Call) -> Result<StatusReply, IpcError> {
    let vaults: Vec<String> = call.host.open_vaults().iter().map(|p| text(p)).collect();
    Ok(StatusReply {
        version: call.host.app_version(),
        vaults,
        vault_open: call.vault.as_ref().map(|v| v.open),
    })
}

static STATUS: Adapted<Status> = Adapted::new(
    Status,
    CommandDescriptor {
        vault: VaultRule::Optional,
        timeout: DEFAULT_COMMAND_TIMEOUT,
        feature: None,
        tools: &[],
    },
);

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenArgs {
    pub path: String,
    #[serde(rename = "newTab", default)]
    pub new_tab: Option<bool>,
    #[serde(default)]
    pub line: Option<u64>,
    #[serde(default)]
    pub anchor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenReply {
    pub path: String,
}

pub struct Open;

impl Rpc for Open {
    type Args = OpenArgs;
    type Reply = OpenReply;

    fn name(&self) -> &'static str {
        "open"
    }

    fn call(&self, call: Call, args: OpenArgs) -> BoxFuture<'static, Result<OpenReply, IpcError>> {
        boxed(open(call, args))
    }
}

/// Open a vault file in the vault's window, through the window's own open path (the one links
/// and the quick switcher use). `newTab`, `line` and `anchor` are the options of that path.
async fn open(call: Call, args: OpenArgs) -> Result<OpenReply, IpcError> {
    let new_tab = args.new_tab.unwrap_or(false);
    let line = match args.line {
        Some(0) => return Err(IpcError::invalid_args("line must be a whole number from 1")),
        other => other,
    };
    let anchor = args.anchor.filter(|a| !a.is_empty());
    if line.is_some() && anchor.is_some() {
        return Err(IpcError::invalid_args("give line or anchor, not both"));
    }
    let file = call.confine_existing(&args.path, true).await?;
    let root = call.vault()?.root.clone();
    call.host.open_vault_window(&root, true).await?;
    let payload = serde_json::json!({
        "path": text(&file.abs),
        "newTab": new_tab,
        "line": line,
        "anchor": anchor,
    });
    call.host.ask_window(&root, "open", payload).await?;
    Ok(OpenReply { path: file.rel })
}

static OPEN: Adapted<Open> = Adapted::new(
    Open,
    CommandDescriptor {
        vault: VaultRule::OpensIt,
        timeout: OPEN_TIMEOUT,
        feature: None,
        tools: &[],
    },
);

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevealArgs {
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevealReply {
    pub path: String,
}

pub struct Reveal;

impl Rpc for Reveal {
    type Args = RevealArgs;
    type Reply = RevealReply;

    fn name(&self) -> &'static str {
        "reveal"
    }

    fn call(
        &self,
        call: Call,
        args: RevealArgs,
    ) -> BoxFuture<'static, Result<RevealReply, IpcError>> {
        boxed(reveal(call, args))
    }
}

/// Reveal a file or folder in the sidebar tree.
async fn reveal(call: Call, args: RevealArgs) -> Result<RevealReply, IpcError> {
    let entry = call.confine_existing(&args.path, false).await?;
    let root = call.vault()?.root.clone();
    call.host
        .ask_window(
            &root,
            "reveal",
            serde_json::json!({ "path": text(&entry.abs) }),
        )
        .await?;
    Ok(RevealReply { path: entry.rel })
}

static REVEAL: Adapted<Reveal> = Adapted::new(
    Reveal,
    CommandDescriptor {
        vault: VaultRule::MustBeOpen,
        timeout: DEFAULT_COMMAND_TIMEOUT,
        feature: None,
        tools: &[],
    },
);

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActiveArgs {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveReply {
    pub path: Option<String>,
    pub kind: Option<String>,
    pub line: Option<u64>,
}

pub struct Active;

impl Rpc for Active {
    type Args = ActiveArgs;
    type Reply = ActiveReply;

    fn name(&self) -> &'static str {
        "active"
    }

    fn call(&self, call: Call, _: ActiveArgs) -> BoxFuture<'static, Result<ActiveReply, IpcError>> {
        boxed(active(call))
    }
}

/// The active tab of the vault's window: vault-relative path, kind and cursor line. The window's
/// answer is reduced to exactly those three fields here, so an answer that carried text (a bug in
/// the web handler) still cannot leave the app.
async fn active(call: Call) -> Result<ActiveReply, IpcError> {
    let root = call.vault()?.root.clone();
    let answer = call
        .host
        .ask_window(&root, "active", serde_json::json!({}))
        .await?;
    Ok(sanitize_active(&root, &answer))
}

pub(crate) fn sanitize_active(root: &Path, answer: &serde_json::Value) -> ActiveReply {
    let path = answer
        .get("path")
        .and_then(serde_json::Value::as_str)
        .and_then(|p| Path::new(p).strip_prefix(root).ok())
        .and_then(crate::index::paths::rel_to_string);
    let kind = answer
        .get("kind")
        .and_then(serde_json::Value::as_str)
        .filter(|k| k.len() <= 32 && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
        .map(str::to_string);
    let line = answer
        .get("line")
        .and_then(serde_json::Value::as_u64)
        .filter(|l| *l >= 1);
    ActiveReply { path, kind, line }
}

static ACTIVE: Adapted<Active> = Adapted::new(
    Active,
    CommandDescriptor {
        vault: VaultRule::MustBeOpen,
        timeout: DEFAULT_COMMAND_TIMEOUT,
        feature: None,
        tools: &[],
    },
);

pub static CORE: &[IpcCommand] = &[
    IpcCommand { endpoint: &STATUS },
    IpcCommand { endpoint: &OPEN },
    IpcCommand { endpoint: &REVEAL },
    IpcCommand { endpoint: &ACTIVE },
];

fn text(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}
