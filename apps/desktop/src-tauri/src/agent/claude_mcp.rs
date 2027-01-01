//! The MCP servers the user set up in Claude, whole, as its own command says them: `claude mcp list`
//! for the names and `claude mcp get <name>` for each (ADR 2026-12-31 "Give a server the desktop's MCP
//! servers"). Claude's files are never read. The output is pinned by a recording of a real run,
//! `fixtures/k-k07-mcp-get.json` (2.1.358).
//!
//! What it prints: a header or a variable with a secret name as `[REDACTED]`, any other in clear, and
//! the query of an address and the arguments in clear. What it does not say: where one argument ends
//! (they are split at spaces here), a server's `headersHelper`, and an OAuth client's id and scopes.
//!
//! Nothing here logs: a source scan holds this file to that (`mcp_servers_tests`).

use super::config_sync::{McpProbe, ProbeTarget, MCP_LIST_TIMEOUT};
use super::mcp_servers::{McpOauth, McpServerDef, McpTransport, ReadServer, SecretRef};
use crate::cli::mcp::SERVER_NAME;
use crate::features::scope::Spawner;
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::time::Duration;

/// How long one `mcp get` may take: it connects to the server before it answers.
const GET_TIMEOUT: Duration = Duration::from_secs(40);
/// How many are asked at once: each answer can take that long.
const AT_ONCE: usize = 6;

const HIDDEN: &str = "[REDACTED]";

/// The servers, in the order of the list. One that cannot be given to a server says why.
pub fn definitions(
    target: &ProbeTarget,
    spawner: &Spawner,
    probe: &dyn McpProbe,
) -> Result<Vec<ReadServer>, String> {
    let listed = probe.probe(target, MCP_LIST_TIMEOUT, spawner)?;
    let names = listed.into_iter().map(|s| s.name);
    let names: Vec<String> = names.filter(|n| n != SERVER_NAME).collect();
    let next = Mutex::new(names.iter().enumerate());
    let read = Mutex::new(BTreeMap::new());
    std::thread::scope(|scope| {
        for _ in 0..AT_ONCE.min(names.len()) {
            scope.spawn(|| loop {
                let Some((at, name)) = next.lock().next() else {
                    return;
                };
                let server = definition(target, name, spawner, probe);
                read.lock().insert(at, server);
            });
        }
    });
    Ok(read.into_inner().into_values().collect())
}

fn definition(
    target: &ProbeTarget,
    name: &str,
    spawner: &Spawner,
    probe: &dyn McpProbe,
) -> ReadServer {
    let refused = |why: &str| ReadServer::refused(name, McpTransport::Http, why);
    if name.starts_with("claude.ai ") {
        return refused("Only on claude.ai");
    }
    if name.starts_with("plugin:") {
        return refused("Part of a Claude plugin");
    }
    match probe.definition(target, name, GET_TIMEOUT, spawner) {
        Ok(text) => parse_mcp_get(name, &text),
        Err(_) => refused("Claude did not answer"),
    }
}

/// The answer of `mcp get`: `  <Field>: <value>` lines, and under `Headers:` and `Environment:` one
/// line for each, four spaces in.
pub fn parse_mcp_get(name: &str, stdout: &str) -> ReadServer {
    let mut fields: BTreeMap<&str, &str> = BTreeMap::new();
    let (mut headers, mut env) = (Vec::new(), Vec::new());
    let mut section = "";
    for line in stdout.lines() {
        if let Some(item) = line.strip_prefix("    ") {
            match section {
                "Headers" => headers.extend(item.split_once(": ")),
                "Environment" => env.extend(item.split_once('=')),
                _ => {}
            }
        } else if let Some((field, value)) = line.strip_prefix("  ").and_then(|l| l.split_once(':'))
        {
            section = field;
            fields.insert(field, value.trim());
        }
    }
    let transport = match fields.get("Type").copied() {
        Some("http") => McpTransport::Http,
        Some("sse") => McpTransport::Sse,
        Some("stdio") => McpTransport::Stdio,
        _ => {
            return ReadServer::refused(
                name,
                McpTransport::Http,
                "Claude's answer was not readable",
            )
        }
    };
    let mut server = ReadServer::new(McpServerDef::named(name, transport));
    let read = (|| -> Result<(), String> {
        if transport == McpTransport::Stdio {
            let command = fields.get("Command").ok_or("it has no command")?;
            server.def.command = Some((*command).to_string());
            let args = fields.get("Args").copied().unwrap_or_default();
            let args: Vec<String> = args.split_whitespace().map(String::from).collect();
            server.add_args(&args)?;
        } else {
            server.add_url(fields.get("URL").ok_or("it has no address")?)?;
        }
        for (key, value) in &headers {
            server.add(SecretRef::header(key)?, seen(value));
        }
        for (key, value) in &env {
            server.add(SecretRef::env(key)?, seen(value));
        }
        // "client_id configured, callback_port 3118": the id itself is not said
        if let Some(oauth) = fields.get("OAuth") {
            let port = oauth.split_once("callback_port ").map(|(_, rest)| rest);
            let port = port.and_then(|p| p.split(',').next()?.trim().parse().ok());
            server.def.oauth = port.map(|port| McpOauth {
                callback_port: Some(port),
                ..McpOauth::default()
            });
        }
        server.def.check()
    })();
    match read {
        Ok(()) => server,
        Err(why) => ReadServer::refused(name, transport, why),
    }
}

/// A value the CLI says.
fn seen(value: &str) -> Option<&str> {
    Some(value).filter(|v| *v != HIDDEN)
}
