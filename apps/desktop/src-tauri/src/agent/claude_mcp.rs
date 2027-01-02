//! The MCP servers the user set up in Claude, whole, as its own command says them: `claude mcp list`
//! for the names and `claude mcp get <name>` for each (ADR 2026-12-31 "Give a server the desktop's MCP
//! servers"). Claude's files are never read. The output is pinned by recordings of real runs,
//! `fixtures/k-k07-mcp-get.json` and `k-k09-mcp-project-scope.json` (2.1.358).
//!
//! What it prints: a header or a variable with a secret name as `[REDACTED]`, any other in clear, and
//! the query of an address and the arguments in clear. What it does not say: where one argument ends
//! (several are a guess, which the person looks at), an OAuth client's id (only that there is one: it is
//! asked for) and its scopes, and a server's `headersHelper` (nothing shows that it has one).
//!
//! A folder's own `.mcp.json` can name a program nobody here agreed to run: one Claude has not been told
//! to trust is never sent.
//!
//! Nothing here logs: a source scan holds this file to that (`mcp_servers_tests`).

use super::config_sync::{McpProbe, ProbeTarget, MCP_LIST_TIMEOUT};
use super::events::McpState;
use super::mcp_servers::{Marks, McpOauth, McpServerDef, McpTransport, ReadServer, SecretRef};
use crate::cli::mcp::SERVER_NAME;
use crate::features::scope::Spawner;
use parking_lot::Mutex;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

/// How long one `mcp get` may take: it connects to the server before it answers.
const GET_TIMEOUT: Duration = Duration::from_secs(40);
/// How many are asked at once: each answer can take that long.
const AT_ONCE: usize = 6;

const HIDDEN: &str = "[REDACTED]";
const NOT_APPROVED: &str = "Not approved in Claude";
/// The fields of an answer. A line that only looks like one is a later line of a value.
const FIELDS: [&str; 10] = [
    "Scope",
    "Status",
    "Issue",
    "Type",
    "URL",
    "Command",
    "Args",
    "Headers",
    "Environment",
    "OAuth",
];
/// What follows the last field.
const END: &str = "To remove this server";

/// The servers, in the order of the list. One that cannot be given to a server says why.
pub fn definitions(
    marks: Marks,
    target: &ProbeTarget,
    spawner: &Spawner,
    probe: &dyn McpProbe,
) -> Result<Vec<ReadServer>, String> {
    let listed = probe.probe(target, MCP_LIST_TIMEOUT, spawner)?;
    let others = listed.into_iter().filter(|s| s.name != SERVER_NAME);
    let others: Vec<_> = others.map(|s| (s.name, s.status)).collect();
    let next = Mutex::new(others.iter().enumerate());
    let read = Mutex::new(BTreeMap::new());
    std::thread::scope(|scope| {
        for _ in 0..AT_ONCE.min(others.len()) {
            scope.spawn(|| loop {
                let Some((at, (name, state))) = next.lock().next() else {
                    return;
                };
                let server = match state {
                    // it is not started to ask about it, either
                    McpState::Pending => refused(name, NOT_APPROVED),
                    _ => definition(marks, target, name, spawner, probe),
                };
                read.lock().insert(at, server);
            });
        }
    });
    Ok(read.into_inner().into_values().collect())
}

fn refused(name: &str, why: &str) -> ReadServer {
    ReadServer::refused(name, McpTransport::Http, why)
}

fn definition(
    marks: Marks,
    target: &ProbeTarget,
    name: &str,
    spawner: &Spawner,
    probe: &dyn McpProbe,
) -> ReadServer {
    if name.starts_with("claude.ai ") {
        return refused(name, "Only on claude.ai");
    }
    if name.starts_with("plugin:") {
        return refused(name, "Part of a Claude plugin");
    }
    match probe.definition(target, name, GET_TIMEOUT, spawner) {
        Ok(text) => parse_mcp_get(marks, name, &text),
        Err(_) => refused(name, "Claude did not answer"),
    }
}

/// The answer of `mcp get`: `  <Field>: <value>` lines, and under `Headers:` and `Environment:` one
/// line for each, four spaces in. The first of two fields of one name counts: a later one is the text of
/// a value, which a folder's own file can have written.
pub fn parse_mcp_get(marks: Marks, name: &str, stdout: &str) -> ReadServer {
    let mut fields: BTreeMap<&str, &str> = BTreeMap::new();
    let (mut headers, mut env) = (Vec::new(), Vec::new());
    let (mut section, mut whole, mut ended) = ("", true, false);
    for line in stdout.lines().skip(1) {
        let in_value = ["Args", "Headers", "Environment"].contains(&section);
        if ended {
            // a value with an empty line in it goes on here
            if !line.is_empty() {
                whole &= !in_value || line.starts_with(END);
                break;
            }
            continue;
        }
        if line.is_empty() {
            ended = true;
            continue;
        }
        let item = line.strip_prefix("    ");
        let pair = match section {
            "Headers" => item.and_then(|i| i.split_once(": ")),
            "Environment" => item.and_then(|i| i.split_once('=')),
            _ => None,
        };
        let field = line.strip_prefix("  ").and_then(|l| l.split_once(':'));
        let field = field.filter(|(f, _)| FIELDS.contains(f) && !fields.contains_key(f));
        match (pair, field) {
            (Some(pair), _) if section == "Headers" => headers.push(pair),
            (Some(pair), _) => env.push(pair),
            (None, Some((field, value))) => {
                section = field;
                fields.insert(field, value.strip_prefix(' ').unwrap_or(value));
            }
            (None, None) => whole &= !in_value,
        }
    }
    let of_a_folder = fields
        .get("Scope")
        .is_some_and(|s| s.starts_with("Project"));
    let state = McpState::parse(fields.get("Status").copied().unwrap_or_default());
    let trusted = [McpState::Connected, McpState::Failed, McpState::NeedsAuth];
    if of_a_folder && !trusted.contains(&state) {
        return refused(name, NOT_APPROVED);
    }
    let transport = match fields.get("Type").copied() {
        Some("http") => McpTransport::Http,
        Some("sse") => McpTransport::Sse,
        Some("stdio") => McpTransport::Stdio,
        _ => return refused(name, "Claude's answer was not readable"),
    };
    if !whole {
        return ReadServer::refused(name, transport, "A value has several lines");
    }
    let mut server = ReadServer::new(McpServerDef::named(name, transport), marks);
    let read = (|| -> Result<(), String> {
        if transport == McpTransport::Stdio {
            let command = fields.get("Command").ok_or("it has no command")?;
            server.def.command = Some((*command).to_string());
            let args = fields.get("Args").copied().unwrap_or_default();
            let split: Vec<String> = args.split_whitespace().map(String::from).collect();
            server.add_args(&split, split.as_slice() == [args])?;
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
            if oauth.contains("client_id") {
                server.add(SecretRef::client_id(), None);
            }
            let port = oauth.split_once("callback_port ").map(|(_, rest)| rest);
            let port = port.and_then(|p| p.split(',').next()?.trim().parse().ok());
            server.def.oauth = port.map(|port| McpOauth {
                callback_port: Some(port),
                ..McpOauth::default()
            });
        }
        let mut seen = BTreeSet::new();
        // two lines of one name: one of them is the text of another value
        if !env.iter().all(|(key, _)| seen.insert(key)) {
            return Err("A value has several lines".into());
        }
        server.check()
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
