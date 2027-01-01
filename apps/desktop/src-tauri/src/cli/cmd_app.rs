//! The commands that talk to the running app (`ipc/`, ADR 2026-11-18, spec "Talking to the
//! running app"): `status`, `open`, `reveal`, `active`, and [`send`], the one way any handler
//! (a feature's too) asks the app. The rest of the CLI works headless on the files; these need
//! Writer to be running and say so (`CliError::NotRunning`, exit code 4) when it is not. `open
//! --launch` starts the app first.
//!
//! How a request reaches the app is the [`AppLink`] port of `Env` (ADR 2026-12-15): the socket
//! client in the `writer` binary ([`SocketLink`]), a direct dispatcher inside the app for the tools
//! it serves to a chat in-process (`ipc::server::DirectLink`). Both carry the typed args as the
//! named MessagePack value and the routing in its own envelope field (ADR 2026-12-20).

use super::args::Args;
use super::registry::CommandSpec;
use super::{CliError, Ctx, Env};
use crate::ipc::client::{self, ClientError};
use crate::ipc::commands::{
    ActiveArgs, ActiveReply, OpenArgs, OpenReply, RevealArgs, RevealReply, StatusArgs, StatusReply,
};
use crate::ipc::protocol::{ErrorCode, Routing};
use crate::ipc::registry::client_timeout;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{Map, Value};
use std::path::Path;
use std::time::{Duration, Instant};

/// How often `--launch` looks for the socket of the app it started.
const LAUNCH_POLL: Duration = Duration::from_millis(200);

pub(crate) fn map_error(e: ClientError) -> CliError {
    match &e {
        ClientError::NotRunning => CliError::NotRunning,
        // one wording with `Display`: plain timeout, or the restart hint when nothing arrived
        ClientError::Timeout | ClientError::NoAnswer => CliError::fail(e.to_string()),
        ClientError::VersionMismatch => CliError::fail(client::VERSION_MISMATCH),
        ClientError::Remote(r) if r.code == ErrorCode::UnsupportedVersion.as_str() => {
            CliError::fail(client::VERSION_MISMATCH)
        }
        ClientError::Remote(r) => CliError::Fail(r.message.clone()),
        ClientError::Protocol(m) => CliError::Fail(m.clone()),
    }
}

/// How a request of the CLI reaches the running app: one port, two implementations (ADR
/// 2026-12-15). Blocking: a handler runs on a thread of its own, never an async worker.
pub trait AppLink: Send + Sync {
    /// One request for the socket command `cmd`, with the vault the CLI resolved, the routing the
    /// environment names and the typed arguments' named wire value.
    fn call(
        &self,
        env: &Env,
        cmd: &str,
        vault: Option<&Path>,
        routing: Routing,
        args: rmpv::Value,
    ) -> Result<rmpv::Value, ClientError>;

    /// A tool's handler panicked inside the app: reported against the feature of its command
    /// (`None`: core), the way the socket reports a feature command that panics (ADR 2026-11-17).
    /// Nothing to report from the `writer` binary, whose panic ends its own process.
    fn command_panicked(&self, _feature: Option<&'static str>) {}

    /// Hears what the tool that runs changes in the vault (`vault_writes`): it is the turn's, for its
    /// Changes card, its Undo and its version. The `writer` binary's server cannot
    /// say which chat called it (one serves every chat of a vault): the app sees that call in the
    /// backend's own stream and watches the vault meanwhile (`mcp::writes_out_of_the_app`).
    fn ledger(&self) -> Option<Box<dyn crate::vault_writes::Ledger>> {
        None
    }
}

/// The `writer` binary's link: the local socket of the running app (`ipc::client`).
pub struct SocketLink;

impl AppLink for SocketLink {
    fn call(
        &self,
        env: &Env,
        cmd: &str,
        vault: Option<&Path>,
        routing: Routing,
        args: rmpv::Value,
    ) -> Result<rmpv::Value, ClientError> {
        let dir = crate::settings_snapshot::host_dir()
            .map_or_else(|| env.data_dir(), Ok)
            .map_err(|_| ClientError::Protocol("no app data directory".into()))?;
        let vault = vault.map(|v| v.to_string_lossy().into_owned());
        client::call(
            &dir,
            cmd,
            vault.as_deref(),
            &routing,
            args,
            client_timeout(cmd),
        )
    }
}

/// The dynamic MessagePack value of an answer as the JSON value the CLI handlers print for
/// `format=json`. The socket's wire is MessagePack only; this is the CLI's own result view.
/// Lossy display only (`ipc::protocol::value_to_json` is the separate lossless projection the
/// call digest requires; never dedupe them, the digest projection must stay lossless).
pub(crate) fn wire_to_json(value: rmpv::Value) -> Value {
    use rmpv::Value as W;
    match value {
        W::Nil => Value::Null,
        W::Boolean(b) => Value::Bool(b),
        W::Integer(i) => {
            if let Some(n) = i.as_i64() {
                Value::Number(n.into())
            } else if let Some(n) = i.as_u64() {
                Value::Number(n.into())
            } else {
                Value::Null
            }
        }
        W::F32(f) => serde_json::Number::from_f64(f as f64)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        W::F64(f) => serde_json::Number::from_f64(f)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        W::String(s) => Value::String(s.as_str().unwrap_or_default().to_string()),
        W::Binary(bytes) | W::Ext(_, bytes) => {
            Value::Array(bytes.into_iter().map(|b| Value::Number(b.into())).collect())
        }
        W::Array(items) => Value::Array(items.into_iter().map(wire_to_json).collect()),
        W::Map(entries) => {
            let mut map = Map::new();
            for (key, value) in entries {
                let key = match key {
                    W::String(s) => s.as_str().unwrap_or_default().to_string(),
                    other => other.to_string(),
                };
                map.insert(key, wire_to_json(value));
            }
            Value::Object(map)
        }
    }
}

fn wire_of<A: Serialize>(args: &A) -> Result<rmpv::Value, ClientError> {
    crate::ipc::protocol::to_wire(args).map_err(|e| ClientError::Remote(e.into()))
}

/// One wire request whose answer is decoded straight into the command's own `Reply` type: the
/// one place the CLI turns a wire answer into a typed reply. Replies go through `from_wire`, not
/// `from_value`: a `Reply` can be an externally tagged enum (the skills `Reply`), which only the
/// named codec reads from its map form.
fn call_wire<R: DeserializeOwned>(
    ctx: &Ctx,
    cmd: &str,
    vault: Option<&Path>,
    routing: Routing,
    wire: rmpv::Value,
) -> Result<R, ClientError> {
    let value = ctx.env.app.call(ctx.env, cmd, vault, routing, wire)?;
    crate::ipc::protocol::from_wire(value).map_err(|_| {
        ClientError::Protocol("Writer answered in a shape this version does not know".into())
    })
}

/// One request to the app, its raw wire value as JSON: only for `format=json` output.
pub(crate) fn send<A: Serialize>(
    ctx: &Ctx,
    cmd: &str,
    vault: Option<&Path>,
    args: &A,
) -> Result<Value, ClientError> {
    let wire = wire_of(args)?;
    ctx.env
        .app
        .call(ctx.env, cmd, vault, with_agent_call(ctx), wire)
        .map(wire_to_json)
}

/// One request to the app for `cmd`, decoded into the command's own `Reply` type.
pub(crate) fn send_typed<R: DeserializeOwned, A: Serialize>(
    ctx: &Ctx,
    cmd: &str,
    vault: Option<&Path>,
    args: &A,
) -> Result<R, ClientError> {
    let wire = wire_of(args)?;
    call_wire(ctx, cmd, vault, with_agent_call(ctx), wire)
}

/// [`send_typed`] with the routing named by the caller (a look or a reduced request).
pub(crate) fn send_routed_typed<R: DeserializeOwned, A: Serialize>(
    ctx: &Ctx,
    cmd: &str,
    vault: Option<&Path>,
    routing: &Routing,
    args: &A,
) -> Result<R, ClientError> {
    let wire = wire_of(args)?;
    call_wire(ctx, cmd, vault, routing.clone(), wire)
}

/// One request to the running app for a feature's socket command (`Feature::ipc_commands`):
/// the typed answer, or the CLI error (`NotRunning` when there is no app).
pub(crate) fn call_app_typed<R: DeserializeOwned, A: Serialize>(
    ctx: &Ctx,
    cmd: &str,
    vault: Option<&Path>,
    args: A,
) -> Result<R, CliError> {
    send_typed(ctx, cmd, vault, &args).map_err(map_error)
}

/// [`send_typed`], and when the app is not running and `launch` is set, start it on the vault, wait
/// for its socket (up to `Env::launch_wait`) and send again.
fn send_or_launch<R: DeserializeOwned, A: Serialize>(
    ctx: &Ctx,
    cmd: &str,
    vault: &Path,
    args: &A,
    launch: bool,
) -> Result<R, CliError> {
    let wire = wire_of(args).map_err(map_error)?;
    let routing = with_agent_call(ctx);
    match call_wire(ctx, cmd, Some(vault), routing.clone(), wire.clone()) {
        Err(ClientError::NotRunning) if launch => {}
        other => return other.map_err(map_error),
    }
    ctx.env
        .launcher
        .launch(Some(vault))
        .map_err(|e| CliError::Fail(e.to_string()))?;
    let deadline = Instant::now() + ctx.env.launch_wait;
    loop {
        match call_wire(ctx, cmd, Some(vault), routing.clone(), wire.clone()) {
            Err(ClientError::NotRunning) if Instant::now() < deadline => {
                std::thread::sleep(LAUNCH_POLL);
            }
            other => return other.map_err(map_error),
        }
    }
}

fn want_json(args: &Args, spec: &CommandSpec) -> Result<bool, CliError> {
    Ok(args.format(spec)? == "json")
}

fn as_json(v: &Value) -> String {
    format!("{}\n", serde_json::to_string_pretty(v).unwrap_or_default())
}

pub fn status(ctx: &Ctx, args: &Args, spec: &CommandSpec) -> Result<String, CliError> {
    let json = want_json(args, spec)?;
    // `status` works without a vault (outside any vault the app's own list is the answer).
    let vault = ctx.root().ok().map(Path::to_path_buf);
    if json {
        let v = send(ctx, "status", vault.as_deref(), &StatusArgs {}).map_err(map_error)?;
        return Ok(as_json(&v));
    }
    let reply: StatusReply = call_app_typed(ctx, "status", vault.as_deref(), StatusArgs {})?;
    let mut out = format!("Writer {} is running\n", reply.version);
    for p in reply.vaults {
        out.push_str(&format!("vault\t{p}\n"));
    }
    if let Some(open) = reply.vault_open {
        out.push_str(&format!(
            "this vault is {}\n",
            if open { "open" } else { "not open" }
        ));
    }
    Ok(out)
}

pub fn open(ctx: &Ctx, args: &Args, _: &CommandSpec) -> Result<String, CliError> {
    let target = ctx.target(args)?;
    let line = match args.get("line") {
        Some(line) => Some(
            line.parse::<u64>()
                .ok()
                .filter(|n| *n >= 1)
                .ok_or_else(|| CliError::Usage("line= must be a whole number from 1".into()))?,
        ),
        None => None,
    };
    let call = OpenArgs {
        path: target.rel.clone(),
        new_tab: args.flag("newtab").then_some(true),
        line,
        anchor: args.get("anchor").map(str::to_string),
    };
    let reply: OpenReply = send_or_launch(ctx, "open", ctx.root()?, &call, args.flag("launch"))?;
    Ok(format!("Opened {}\n", reply.path))
}

/// The sidebar shows folders too: a `path=` may name a folder, a `file=` is always a file.
pub fn reveal(ctx: &Ctx, args: &Args, _: &CommandSpec) -> Result<String, CliError> {
    let rel = match (args.get("file"), args.get("path")) {
        (None, Some(path)) => {
            let c = ctx.confine(path)?;
            if !c.abs.exists() {
                return Err(CliError::fail(format!("not found: {}", c.rel)));
            }
            c.rel
        }
        _ => ctx.target(args)?.rel,
    };
    let call = RevealArgs { path: rel.clone() };
    let reply: RevealReply = call_app_typed(ctx, "reveal", Some(ctx.root()?), call)?;
    Ok(format!("Revealed {}\n", reply.path))
}

pub fn active(ctx: &Ctx, args: &Args, spec: &CommandSpec) -> Result<String, CliError> {
    let json = want_json(args, spec)?;
    let vault = ctx.root()?;
    if json {
        let v = send(ctx, "active", Some(vault), &ActiveArgs {}).map_err(map_error)?;
        return Ok(as_json(&v));
    }
    let reply: ActiveReply = call_app_typed(ctx, "active", Some(vault), ActiveArgs {})?;
    let Some(path) = reply.path else {
        return Ok("No active note\n".into());
    };
    let mut out = format!("path\t{path}\n");
    if let Some(kind) = reply.kind {
        out.push_str(&format!("kind\t{kind}\n"));
    }
    if let Some(line) = reply.line {
        out.push_str(&format!("line\t{line}\n"));
    }
    Ok(out)
}

/// Who a call is made for, from the process's `AgentCall` (`WRITER_CHAT`, `WRITER_CHAT_KEY`,
/// `WRITER_MCP_SESSION`, plugin call): the envelope's routing. The route is not named: the app
/// tells it from the key, so a client cannot claim one.
pub fn with_agent_call(ctx: &Ctx) -> Routing {
    let mut routing = Routing::default();
    if let Some(m) = ctx.env.mcp.get() {
        routing.chat = m.chat.clone();
        routing.session = m.session.clone();
        routing.call = m.call.clone();
        routing.chat_key = m.key.clone();
    }
    routing
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::args::Args;
    use crate::cli::{Ctx, Env};
    use crate::ipc::protocol;
    use std::sync::Arc;

    struct TypedLink;

    impl AppLink for TypedLink {
        fn call(
            &self,
            _: &Env,
            cmd: &str,
            _: Option<&Path>,
            _: Routing,
            _: rmpv::Value,
        ) -> Result<rmpv::Value, ClientError> {
            match cmd {
                "status" => protocol::to_wire(&StatusReply {
                    version: "1.2.3".into(),
                    vaults: vec!["/v".into()],
                    vault_open: Some(true),
                }),
                "active" => protocol::to_wire(&ActiveReply {
                    path: Some("Notes/A.md".into()),
                    kind: Some("markdown".into()),
                    line: Some(7),
                }),
                other => panic!("unexpected {other}"),
            }
            .map_err(|e| ClientError::Protocol(e.message))
        }
    }

    /// The core handlers decode the app's answer into `StatusReply` / `ActiveReply` and print
    /// from the typed fields.
    #[test]
    fn status_and_active_decode_into_their_typed_replies() {
        let data = tempfile::tempdir().unwrap();
        let vault = tempfile::tempdir().unwrap();
        let env = Env {
            app: Arc::new(TypedLink),
            ..Env::for_tests(Some(data.path().to_path_buf()))
        };
        let ctx = Ctx::new(&env, vault.path(), None);
        let args = Args::new(vec![], vec![]);
        let out = status(&ctx, &args, crate::cli::registry::find("status").unwrap()).unwrap();
        assert_eq!(
            out,
            "Writer 1.2.3 is running\nvault\t/v\nthis vault is open\n"
        );
        let out = active(&ctx, &args, crate::cli::registry::find("active").unwrap()).unwrap();
        assert_eq!(out, "path\tNotes/A.md\nkind\tmarkdown\nline\t7\n");
    }
}
