//! The user's MCP servers in OpenCode, whole, and a server's entry as its config takes it (ADR
//! 2026-12-31 "Give a server the desktop's MCP servers").
//!
//! - [`definitions`]: from `GET /api/config`, which answers every document of the user's config with
//!   its values in clear. They go into [`ReadServer`] and nowhere else, and nothing here logs: a source
//!   scan holds this file to that (`agent/mcp_servers_tests.rs`).
//! - [`entry`]: one server a desktop gave this server, for Writer's own config file, its values as
//!   `{env:NAME}`.
//!
//! What is not copied: a server's folder (`cwd`, a path of this machine), its timeouts and its `pool`,
//! `codemode` and `identity`.

use super::config::{is_own_document, merge};
use crate::agent::mcp_servers::{
    GivenServer, Marks, McpOauth, McpServerDef, McpTransport, ReadServer, SecretRef,
};
use crate::cli::mcp::SERVER_NAME;
use serde_json::{json, Map, Value};
use std::path::Path;

pub const MARKS: Marks = &["{env:", "{file:"];
/// `Mcp.Protocol` of the contract: with any other word OpenCode refuses the whole config.
const PROTOCOLS: [&str; 3] = ["legacy", "auto", "2026-07-28"];

/// The servers of the documents of `reply`, a later one over an earlier one as OpenCode reads them,
/// less Writer's own document (the one at `own`).
pub fn definitions(reply: &Value, own: &Path) -> Vec<ReadServer> {
    let docs = reply.get("data").unwrap_or(reply).as_array();
    let mut servers = json!({});
    for doc in docs.into_iter().flatten() {
        if !is_own_document(doc, own) {
            let of_doc = &doc["info"]["mcp"]["servers"];
            if of_doc.is_object() {
                merge(&mut servers, of_doc.clone());
            }
        }
    }
    let servers = servers.as_object().into_iter().flatten();
    servers
        .filter(|(name, _)| *name != SERVER_NAME)
        .map(|(name, entry)| definition(name, entry))
        .collect()
}

fn definition(name: &str, entry: &Value) -> ReadServer {
    let transport = match entry["type"].as_str() {
        Some("local") => McpTransport::Stdio,
        _ => McpTransport::Http,
    };
    let mut server = ReadServer::new(McpServerDef::named(name, transport), MARKS);
    server.def.enabled = entry["disabled"] != true;
    match read(&mut server, entry) {
        Ok(()) => server,
        Err(why) => ReadServer::refused(name, transport, why),
    }
}

fn read(server: &mut ReadServer, entry: &Value) -> Result<(), String> {
    let pairs = |key: &str| entry[key].as_object().into_iter().flatten();
    server.def.protocol = match entry["protocol"].as_str() {
        Some(other) if !PROTOCOLS.contains(&other) => {
            return Err("its protocol is not known".into())
        }
        protocol => protocol.map(String::from),
    };
    if server.def.transport == McpTransport::Stdio {
        let command = entry["command"].as_array().into_iter().flatten();
        let mut command = command.filter_map(|part| part.as_str().map(String::from));
        server.def.command = Some(command.next().ok_or("it has no command")?);
        server.add_args(&command.collect::<Vec<_>>(), true)?;
        for (name, value) in pairs("environment") {
            server.add(SecretRef::env(name)?, value.as_str());
        }
        return server.check();
    }
    server.add_url(entry["url"].as_str().ok_or("it has no address")?)?;
    for (name, value) in pairs("headers") {
        server.add(SecretRef::header(name)?, value.as_str());
    }
    let oauth = &entry["oauth"];
    if oauth.is_object() || *oauth == false {
        let text = |key: &str| oauth[key].as_str().map(String::from);
        server.def.oauth = Some(McpOauth {
            off: *oauth == false,
            client_id: text("client_id"),
            scope: text("scope"),
            callback_port: oauth["callback_port"]
                .as_u64()
                .and_then(|p| p.try_into().ok()),
            redirect_uri: text("redirect_uri"),
            metadata_url: text("auth_server_metadata_url"),
        });
        if oauth["client_secret"].is_string() {
            server.add(SecretRef::client_secret(), oauth["client_secret"].as_str());
        }
    }
    server.check()
}

fn reference(var: &str) -> String {
    format!("{{env:{var}}}")
}

/// Can `value` stand where `{env:NAME}` is? It arrives as it is, a quote and a backslash too
/// (`fixtures/global-c16-mcp-references.json`); nobody tried a line break or another control character.
pub fn takes_value(value: &str) -> bool {
    !value.chars().any(char::is_control)
}

/// A server that is on, as `mcp.servers.<name>` takes it.
pub fn entry(server: &GivenServer) -> Value {
    let mut entry = entry_of(server);
    let protocol = server.def.protocol.as_deref();
    if let Some(protocol) = protocol.filter(|p| PROTOCOLS.contains(p)) {
        entry["protocol"] = json!(protocol);
    }
    entry
}

fn entry_of(server: &GivenServer) -> Value {
    if server.def.transport == McpTransport::Stdio {
        let command = server.def.command.clone().into_iter();
        return json!({
            "type": "local",
            "command": command.chain(server.args(reference)).collect::<Vec<_>>(),
            "environment": server.env(reference),
        });
    }
    let mut entry = json!({
        "type": "remote",
        "url": server.url(reference),
        "headers": server.headers(reference),
    });
    let options = server.def.oauth.clone().unwrap_or_default();
    if options.off {
        entry["oauth"] = json!(false);
        return entry;
    }
    let oauth: Map<String, Value> = [
        ("client_id", options.client_id.map(Value::from)),
        (
            "client_secret",
            server.client_secret(reference).map(Value::from),
        ),
        ("scope", options.scope.map(Value::from)),
        ("callback_port", options.callback_port.map(Value::from)),
        ("redirect_uri", options.redirect_uri.map(Value::from)),
        (
            "auth_server_metadata_url",
            options.metadata_url.map(Value::from),
        ),
    ]
    .into_iter()
    .filter_map(|(key, value)| Some((key.to_string(), value?)))
    .collect();
    if !oauth.is_empty() {
        entry["oauth"] = Value::Object(oauth);
    }
    entry
}

#[cfg(test)]
#[path = "mcp_servers_tests.rs"]
mod tests;
