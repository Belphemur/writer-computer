//! The on-demand control connection for setup/status calls (`SPECs/server-mode-spec.md` §4.1,
//! §5.2): each call opens a TLS connection pinned to the stored certificate fingerprint,
//! authenticates with the host token (or pairs once with a code), runs one typed control call and
//! closes. The persistent connection belongs to phase 8.

use crate::control::client::{Connected, ControlClient};
use crate::control::protocol::{ControlError, Hello};
use crate::ipc::protocol::{from_wire, to_wire};
use serde::de::DeserializeOwned;
use serde::Serialize;
use std::net::{SocketAddr, ToSocketAddrs};
use std::time::Duration;

/// The control port used when an address has none.
pub const DEFAULT_PORT: u16 = 8443;
/// Commands whose host descriptor keeps the default deadline (`vault.info`, `logs.tail`,
/// `devices.*`, `credentials.status`).
pub const SHORT: Duration = crate::control::commands::DEFAULT_CALL_TIMEOUT;
/// `host.info`: the host descriptor's own deadline (three sequential 5 s probes plus margin).
pub const HOST_INFO: Duration = crate::serve::agents::STATUS_CALL_TIMEOUT;
/// `credentials.put`: the host descriptor's own deadline (auth import plus the store write).
pub const CREDENTIALS_PUT: Duration = crate::serve::agents::CREDENTIALS_PUT_TIMEOUT;
/// `secrets.import`: the host descriptor's own deadline.
pub const SECRETS_IMPORT: Duration = crate::control::secrets_import::TIMEOUT;
/// `mcp.*`: the host descriptors' own deadlines (`MCP_AUTH`: a start and a finish).
pub const MCP_LIST: Duration = crate::control::mcp::LIST_TIMEOUT;
pub const MCP_SET: Duration = crate::control::mcp::SET_TIMEOUT;
pub const MCP_AUTH: Duration = crate::control::mcp::AUTH_TIMEOUT;
pub const MCP_AUTH_CANCEL: Duration = crate::control::mcp::AUTH_CANCEL_TIMEOUT;
/// `agents.install` / `agents.update`: the host descriptor's own deadline (installer, probes and
/// auth import).
pub const INSTALL: Duration = crate::serve::agents::INSTALL_CALL_TIMEOUT;

// The host's control replies are the one shared shapes from the host control table (no second
// hand-kept copy: a rename cannot drift between host and desktop).
pub use crate::control::commands::{
    AgentsInstallReply, CredentialsStatusReply, GatewayStatus, HostInfo,
};
pub use crate::logging::tail::LogLine;
pub use crate::serve::agents::HostAgent;

/// Order a resolved host name's addresses so IPv4 comes first: a container published on
/// `127.0.0.1` is reachable as `localhost` even when the name also resolves to `::1`. The
/// resolver's order within a family is kept.
pub(crate) fn order_addrs(addrs: &mut [SocketAddr]) {
    addrs.sort_by_key(|addr| !addr.is_ipv4());
}

/// Parse `host:port` (a bare host gets the default control port) to every resolved address.
pub fn parse_addrs(address: &str) -> Result<Vec<SocketAddr>, String> {
    let trimmed = address
        .trim()
        .trim_start_matches("http://")
        .trim_start_matches("https://");
    if trimmed.is_empty() {
        return Err("the host address is empty".into());
    }
    if let Ok(addr) = trimmed.parse::<SocketAddr>() {
        return Ok(vec![addr]);
    }
    let with_port = if trimmed.contains(':') && !trimmed.starts_with('[') {
        trimmed.to_string()
    } else if trimmed.starts_with('[') {
        if trimmed.contains("]:") {
            trimmed.to_string()
        } else {
            format!("{trimmed}:{DEFAULT_PORT}")
        }
    } else {
        format!("{trimmed}:{DEFAULT_PORT}")
    };
    let mut addrs: Vec<SocketAddr> = with_port
        .to_socket_addrs()
        .map_err(|_| "the host address could not be resolved".to_string())?
        .collect();
    if addrs.is_empty() {
        return Err("the host address could not be resolved".to_string());
    }
    order_addrs(&mut addrs);
    Ok(addrs)
}

/// Parse `host:port` to its preferred address (the first of [`parse_addrs`]).
pub fn parse_addr(address: &str) -> Result<SocketAddr, String> {
    parse_addrs(address)?
        .into_iter()
        .next()
        .ok_or_else(|| "the host address could not be resolved".to_string())
}

/// The one deadline for a whole control call: connect attempts, TLS/Hello and the Call all fit
/// inside the timeout passed at entry.
fn deadline_in(timeout: Duration) -> tokio::time::Instant {
    tokio::time::Instant::now() + timeout
}

/// The time left until `deadline`; an elapsed deadline is the timeout error at once, never a
/// fresh wait.
fn remaining(deadline: tokio::time::Instant) -> Result<Duration, ControlError> {
    deadline
        .checked_duration_since(tokio::time::Instant::now())
        .filter(|left| !left.is_zero())
        .ok_or_else(crate::control::client::timed_out)
}

/// Run `fut` under the overall `deadline`; an elapsed deadline is `elapsed`.
async fn until_deadline<T, E>(
    deadline: tokio::time::Instant,
    fut: impl std::future::Future<Output = Result<T, E>>,
    elapsed: E,
) -> Result<T, E> {
    match tokio::time::timeout_at(deadline, fut).await {
        Err(_) => Err(elapsed),
        Ok(result) => result,
    }
}

/// Turns a host address into socket addresses, blocking: [`parse_addrs`], or a stalled stand-in
/// in a test.
pub(crate) type Resolver = fn(&str) -> Result<Vec<SocketAddr>, String>;

/// Resolve `address` inside the call's one deadline (issue #121 S12): a stuck resolver never
/// outlives the control budget. Run it under [`block_on`], which does not wait for the resolver
/// thread either.
pub(crate) async fn resolve_addrs_within(
    resolver: Resolver,
    address: &str,
    deadline: tokio::time::Instant,
) -> Result<Vec<SocketAddr>, ControlError> {
    let text = address.to_string();
    until_deadline(
        deadline,
        async move {
            tokio::task::spawn_blocking(move || resolver(&text))
                .await
                .map_err(|_| ControlError::unavailable("the host address could not be resolved"))?
                .map_err(ControlError::invalid_args)
        },
        crate::control::client::timed_out(),
    )
    .await
}

/// The certificate at the address is not the pinned one: maybe another service on that address,
/// so it says nothing about the pairing.
fn is_certificate_mismatch(error: &ControlError) -> bool {
    error.code == crate::control::protocol::ControlErrorCode::Unauthorized
        && error.message.contains("certificate")
}

/// The host itself (its certificate matched) refused the device token: this desktop was revoked
/// or its pairing replaced, and only pairing again helps.
pub(crate) fn token_refused(error: &ControlError) -> bool {
    error.code == crate::control::protocol::ControlErrorCode::Unauthorized
        && !is_certificate_mismatch(error)
}

/// Connect to an address from `addrs` with the pinned TLS connection and Hello (issue #121
/// S6): a real answer from the host (unauthorized token, bad request, unsupported version) stops
/// at once; a certificate mismatch may be another local service, so it is preferred over later
/// connect errors without stopping; every attempt gets only a share of the remaining deadline so
/// one silent address never uses the whole budget.
pub(crate) async fn connect_any(
    addrs: &[SocketAddr],
    pin: &str,
    hello: Hello,
    deadline: tokio::time::Instant,
) -> Result<Connected, ControlError> {
    use crate::control::protocol::ControlErrorCode;
    remaining(deadline)?;
    until_deadline(
        deadline,
        async {
            let mut last: Option<ControlError> = None;
            let mut cert_mismatch: Option<ControlError> = None;
            let total = addrs.len().max(1);
            for (index, &addr) in addrs.iter().enumerate() {
                let left = remaining(deadline)?;
                let share = (left / (total - index) as u32)
                    .max(Duration::from_millis(150))
                    .min(left);
                match ControlClient::connect(addr, pin, "writer-host", hello.clone(), share).await {
                    Ok(connected) => return Ok(connected),
                    Err(e) => {
                        if is_certificate_mismatch(&e) {
                            if cert_mismatch.is_none() {
                                cert_mismatch = Some(e);
                            }
                            continue;
                        }
                        // an answer from the host at this address is authoritative
                        if matches!(
                            e.code,
                            ControlErrorCode::Unauthorized
                                | ControlErrorCode::BadRequest
                                | ControlErrorCode::UnsupportedVersion
                        ) {
                            return Err(e);
                        }
                        last = Some(e);
                    }
                }
            }
            Err(cert_mismatch.or(last).unwrap_or_else(|| {
                ControlError::new(
                    ControlErrorCode::Unavailable,
                    "the host address could not be resolved",
                )
            }))
        },
        crate::control::client::timed_out(),
    )
    .await
}

/// Runs `fut` on a runtime of its own and returns as soon as it is done: a name lookup still
/// stuck in the system resolver is left behind, never waited for.
pub(crate) fn block_on<T>(fut: impl std::future::Future<Output = T>) -> Result<T, String> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "the control client runtime did not start".to_string())?;
    let out = rt.block_on(fut);
    rt.shutdown_background();
    Ok(out)
}

fn error_text(error: ControlError) -> String {
    error.message
}

/// Run one call on an authenticated connection.
#[allow(clippy::too_many_arguments)]
pub fn call<T, A>(
    address: &str,
    pin: &str,
    token: &str,
    device_id: &str,
    device_name: &str,
    timeout: Duration,
    cmd: &str,
    args: Option<&A>,
) -> Result<T, String>
where
    T: DeserializeOwned,
    A: Serialize,
{
    call_typed(
        address,
        pin,
        token,
        device_id,
        device_name,
        timeout,
        cmd,
        args,
    )
    .map_err(error_text)
}

/// The `Hello` of a paired desktop: the id it goes by now, with the ids it had before, so a host
/// that knows it under an old one finds its record. Read again for every connection: a client
/// started before the host name changed keeps the id it was given.
pub(crate) fn token_hello(device_id: &str, device_name: &str, token: &str) -> Hello {
    let identity = crate::device::identity_of(device_id);
    Hello::with_token(identity.id, device_name, token).replacing(identity.previous)
}

/// [`call`] keeping the typed [`ControlError`] (code and message) so callers classify
/// `Unauthorized` by code, never by matching message text. An error from before the call itself was
/// begun, the connection's or the deadline's, is marked [`ControlError::unsent`].
#[allow(clippy::too_many_arguments)]
pub fn call_typed<T, A>(
    address: &str,
    pin: &str,
    token: &str,
    device_id: &str,
    device_name: &str,
    timeout: Duration,
    cmd: &str,
    args: Option<&A>,
) -> Result<T, ControlError>
where
    T: DeserializeOwned,
    A: Serialize,
{
    let address = address.to_string();
    block_on(async move {
        let deadline = deadline_in(timeout);
        let calling = std::cell::Cell::new(false);
        until_deadline(
            deadline,
            async {
                let addrs = resolve_addrs_within(parse_addrs, &address, deadline).await?;
                let hello = token_hello(device_id, device_name, token);
                let connected = connect_any(&addrs, pin, hello, deadline).await?;
                let Connected::Welcome { mut client, .. } = connected else {
                    return Err(ControlError::new(
                        crate::control::protocol::ControlErrorCode::Unauthorized,
                        "the host did not accept the device token",
                    ));
                };
                let args = match args {
                    Some(args) => to_wire(args).map_err(|e| {
                        ControlError::new(
                            e.code,
                            format!("the request could not be encoded: {}", e.message),
                        )
                    })?,
                    None => rmpv::Value::Map(Vec::new()),
                };
                calling.set(true);
                let reply = client.call(cmd, args).await?;
                decode_reply(reply).map_err(|_| {
                    ControlError::new(
                        crate::control::protocol::ControlErrorCode::Internal,
                        "the host's answer could not be read",
                    )
                })
            },
            crate::control::client::timed_out(),
        )
        .await
        .map_err(|e| if calling.get() { e } else { e.unsent() })
    })
    .map_err(|e| ControlError::unavailable(e).unsent())?
}

/// Decode one control reply: named maps through the IPC decoder that knows enums (a card's
/// answers), arrays (`logs.tail`, `devices.list`) through the dynamic decoder. Both reject a wrong
/// shape.
pub(crate) fn decode_reply<T: DeserializeOwned>(value: rmpv::Value) -> Result<T, String> {
    match value {
        rmpv::Value::Map(_) => from_wire(value),
        other => rmpv::ext::from_value(other).map_err(|e| e.to_string()),
    }
}

/// The result of pairing with a one-time code: returned as soon as `PairIssued` arrives (the
/// host has already stored the device, so the desktop stores the record + token now; `host.info`
/// is a best-effort follow-up, never a reason to lose the token).
pub struct Paired {
    pub token: String,
    pub host_device_id: String,
    pub host_id: String,
    /// `None` until the best-effort `host.info` reads the version (`HostRecord.version` is
    /// optional).
    pub host_version: Option<String>,
}

/// Send `Hello { pair_code }` and return the `PairIssued` token; the pin and the expected host
/// id are already known from the pairing output.
pub fn pair(
    address: &str,
    pin: &str,
    device_id: &str,
    device_name: &str,
    expected_host_id: &str,
    code: &str,
    timeout: Duration,
) -> Result<Paired, ControlError> {
    let address = address.to_string();
    block_on(async move {
        let deadline = deadline_in(timeout);
        until_deadline(
            deadline,
            async {
                let addrs = resolve_addrs_within(parse_addrs, &address, deadline).await?;
                let hello = Hello::with_pair_code(device_id, device_name, code);
                let connected = connect_any(&addrs, pin, hello, deadline).await?;
                let Connected::PairIssued {
                    client: _client,
                    issued,
                } = connected
                else {
                    return Err(ControlError::internal(
                        "the host did not answer the pairing code",
                    ));
                };
                Ok(Paired {
                    token: issued.token,
                    host_device_id: issued.device_id,
                    host_id: expected_host_id.to_string(),
                    host_version: None,
                })
            },
            crate::control::client::timed_out(),
        )
        .await
    })
    .map_err(ControlError::unavailable)?
}
