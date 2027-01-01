//! `writer mcp`: the command registry served as MCP tools (ADR 2026-11-19, spec
//! `SPECs/writer-cli-spec.md` "MCP server"). Hand-written JSON-RPC 2.0 for the subset a client
//! needs: `initialize`, `notifications/initialized`, `tools/list`, `tools/call`, `ping`. No SDK, no
//! second implementation: the tools are derived from [`registry::commands`] and a call runs
//! [`execute_invocation`], the same validation, feature gate and handler as the command line.
//!
//! One handler ([`handle`]), two transports (ADR 2026-12-15): [`serve`], newline-delimited over
//! stdio (`writer mcp`, for OpenCode and agents Writer does not start), and [`handle_in_band`], one
//! message a backend carried on a chat's own channel (Claude's `mcp_message`), run inside the app.
//!
//! Privacy: nothing here logs arguments or results; a rejected message is logged by size only.

use super::args::{Args, Invocation};
use super::registry::{self, CommandSpec};
use super::{execute_invocation, feature_off, CliError, Ctx, Env, EXIT_OK};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::io::{BufRead, Write};
use std::path::Path;

/// The server's name in the client's config. How a tool is named to the model is the backend
/// adapter's business (`agent::mcp_wiring::ToolsAdapter`), never decided here.
pub const SERVER_NAME: &str = "writer";
/// Commands that are not tools: meta commands, the server itself, the one that rewrites the
/// agent's own skill files, the one that prints where Writer keeps its skill bundle and the vault's
/// one-time timestamp migration (the owner's, ADR 2026-12-18 section 8).
const EXCLUDED: &[&str] = &[
    "help",
    "version",
    "mcp",
    "tool",
    "skills:sync",
    "skills:bundle",
    "timestamps:migrate",
    "shell_gate",
    "codemode_gate",
];
/// The `native=` value that leaves the chat-bound tools out of the server (OpenCode serves them as
/// its plugin's tools, `writer tool`).
pub const NATIVE_CHAT_BOUND: &str = "chat-bound";
/// The variable that says the backend serves the chat-bound tools itself (set by Writer in the
/// server's environment for OpenCode; the server's arguments are the same for every backend).
pub const NATIVE_ENV: &str = "WRITER_MCP_NATIVE";
/// The largest message the loop accepts, in bytes (a tool call carrying a whole note fits).
pub const MAX_MESSAGE_BYTES: usize = 4 * 1024 * 1024;
/// The most bytes of a tool's text one result carries; the rest is cut with a note.
pub(crate) const MAX_RESULT_BYTES: usize = 200 * 1024;
/// Protocol revisions the server speaks, newest first; a client's request is answered with the
/// same revision when listed, else the newest.
const PROTOCOLS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

/// The tool name of a command: `:` is not allowed in every client, so it becomes `_`
/// (`graph:backlinks` -> `graph_backlinks`).
pub fn tool_name(spec: &CommandSpec) -> String {
    tool_name_of(spec.name)
}

/// [`tool_name`] from a command's name, for text that names a tool (the agent's system prompt).
pub fn tool_name_of(command: &str) -> String {
    command.replace(':', "_")
}

/// A tool of the server as the registry defines it, with no backend's naming or format in it
/// (ADR 2026-11-19 "Hand Writer's MCP server to every agent backend through its adapter").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolSpec {
    /// The server's name of the tool ([`tool_name`]); a backend prefixes it its own way.
    pub name: String,
    /// The tool changes the vault, so a call asks first.
    pub writes: bool,
    /// The tool is destructive or reaches the network (`CommandSpec::destructive`, `open_world`):
    /// a backend that answers Writer's own writes itself still asks first.
    pub needs_card: bool,
    /// The arguments that make one call ask (`CommandSpec::asks_when`).
    pub asks_when: &'static [&'static str],
    /// The app shows the card and writes only on approval (`CommandSpec::approves_in_app`): the
    /// backend lets the call through in every mode.
    pub approves_in_app: bool,
    /// What the call is (`CommandSpec::row`): a read or a search may run without a prompt
    /// (`agent::tool_table::is_writer_read_tool`).
    pub kind: registry::Kind,
}

impl ToolSpec {
    /// Does the BACKEND ask for a call with these arguments, though the tool does not always
    /// (`asks_when`)? It does when the call sets one of them (`registry::value_is_set`, the same
    /// predicate as `CommandSpec::asked_by`) or when its arguments are not known (`None` or not an
    /// object: fail closed). Never for a
    /// tool the app approves itself (`approves_in_app`): the app asks, whatever the backend does.
    pub fn backend_asks(&self, args: Option<&Value>) -> bool {
        if self.asks_when.is_empty() || self.approves_in_app {
            return false;
        }
        args.is_none_or(|a| registry::asks_in(self.asks_when, a))
    }
}

impl From<&CommandSpec> for ToolSpec {
    fn from(spec: &CommandSpec) -> Self {
        ToolSpec {
            name: tool_name(spec),
            writes: spec.writes,
            needs_card: spec.destructive || spec.open_world,
            asks_when: spec.asks_when,
            approves_in_app: spec.approves_in_app,
            kind: spec.row().kind,
        }
    }
}

/// The tool a command is served as, for text that names tools (the agent's prompts).
pub fn tool_of(command: &str) -> ToolSpec {
    registry::find(command)
        .map(ToolSpec::from)
        .unwrap_or_else(|| ToolSpec {
            name: tool_name_of(command),
            writes: false,
            needs_card: false,
            asks_when: &[],
            approves_in_app: false,
            kind: registry::Kind::Other,
        })
}

/// Is this command served as a tool at all (feature switches aside)?
pub fn is_tool(spec: &CommandSpec) -> bool {
    !EXCLUDED.contains(&spec.name)
}

/// Is this a tool of the version history? What one changes is a version of its own (a restore, a
/// merge, a sync), never the turn's.
fn makes_its_own_version(spec: &CommandSpec) -> bool {
    spec.in_host.is_some()
}

/// Does the tool `name` of a server process the backend starts ([`super::AgentCall`]) change the
/// vault there, where the app only sees the files change? Not a chat-bound one: the app does that.
pub fn writes_out_of_the_app(name: &str) -> bool {
    registry::commands().any(|c| {
        tool_name(c) == name
            && is_tool(c)
            && c.writes
            && !c.chat_bound()
            && !makes_its_own_version(c)
    })
}

/// The commands served as tools right now: the registry minus [`EXCLUDED`] and minus the commands
/// of a feature whose switch is off.
pub fn tool_specs(env: &Env) -> Vec<&'static CommandSpec> {
    // a server whose backend serves the chat-bound tools itself leaves them out
    let native = env.is_backends_server();
    registry::commands()
        .filter(|c| is_tool(c) && feature_off(c, env).is_none() && !(native && c.chat_bound()))
        .collect()
}

/// The tools a plugin of the backend serves in place of the server (`CommandSpec::chat_bound`),
/// the ones in force: what OpenCode's `writer-tools` plugin is generated from.
pub fn chat_bound_tool_specs(env: &Env) -> Vec<&'static CommandSpec> {
    registry::commands()
        .filter(|c| is_tool(c) && c.chat_bound() && feature_off(c, env).is_none())
        .collect()
}

/// Every tool the server can serve, read and write, from the registry (feature switches aside,
/// like [`is_tool`]): the one list a backend adapter derives its names and rules from.
pub fn tools() -> Vec<ToolSpec> {
    registry::commands()
        .filter(|c| is_tool(c))
        .map(ToolSpec::from)
        .collect()
}

/// The writes whose approval is the app's own card, as reads (`writes: false`) so an adapter's
/// `read_rules` lists them for the main agent only: a read-only role never gets them. (A read the
/// app approves, like `run_python`, is in every `read_rules` already.)
pub fn app_approved_tools() -> Vec<ToolSpec> {
    registry::commands()
        .filter(|c| is_tool(c) && c.approves_in_app && c.writes)
        .map(|c| ToolSpec {
            writes: false,
            ..ToolSpec::from(c)
        })
        .collect()
}

fn string_property(desc: &str) -> Value {
    json!({ "type": "string", "description": desc })
}

/// The description of a tool in this environment: its summary and, when the command has one, the
/// sentence that says what is true here (`CommandSpec::note`). What the MCP server lists and the
/// OpenCode plugin declares, so both say the same.
pub fn description(spec: &CommandSpec, env: &Env) -> String {
    match spec.note {
        Some(note) => format!("{}. {}", spec.summary.trim_end_matches('.'), note(env)),
        None => spec.summary.to_string(),
    }
}

/// The JSON Schema of a tool's arguments (the `inputSchema` the server lists), for a plugin that
/// declares the tool to its own host: one definition for the server and the plugin. One string
/// property per parameter, a boolean per flag, `format` an enum of the formats the command lists.
pub fn input_schema(spec: &CommandSpec, env: &Env) -> Value {
    let mut properties = Map::new();
    let mut required = Vec::new();
    for p in spec.params_in(env) {
        let mut prop = string_property(p.text());
        if p.name == "format" && !spec.formats.is_empty() {
            prop["enum"] = json!(spec.formats);
        }
        properties.insert(p.name.to_string(), prop);
        if p.required {
            required.push(p.name);
        }
    }
    for (flag, desc) in spec.flags {
        let mut prop = json!({ "type": "boolean", "description": desc });
        if spec.mcp_default_flags.contains(flag) {
            prop["default"] = json!(true);
        }
        properties.insert((*flag).to_string(), prop);
    }
    let mut schema = json!({
        "type": "object",
        "properties": properties,
        "additionalProperties": false,
    });
    if !required.is_empty() {
        schema["required"] = json!(required);
    }
    schema
}

/// The MCP tool definition of a command.
fn tool_json(spec: &CommandSpec, env: &Env) -> Value {
    let schema = input_schema(spec, env);
    let mut annotations = json!({ "readOnlyHint": !spec.writes, "openWorldHint": spec.open_world });
    if spec.writes {
        annotations["destructiveHint"] = json!(true);
    }
    json!({
        "name": tool_name(spec),
        "description": description(spec, env),
        "inputSchema": schema,
        "annotations": annotations,
    })
}

/// A JSON scalar as the text a `key=value` parameter holds.
fn scalar_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// The invocation a `tools/call` stands for: no grammar involved (a value is taken as it is, with
/// no `\n` unescaping and no quote stripping), the schema's own checks left to `validate`.
fn invocation_for(
    spec: &CommandSpec,
    vault: &str,
    arguments: &Map<String, Value>,
) -> Result<Invocation, String> {
    let mut inv = Invocation {
        vault: Some(vault.to_string()),
        command: spec.name.to_string(),
        flags: spec
            .mcp_default_flags
            .iter()
            .map(|f| f.to_string())
            .collect(),
        ..Invocation::default()
    };
    for (key, value) in arguments {
        if spec.flags.iter().any(|(f, _)| f == key) {
            match value {
                Value::Bool(true) if !inv.flags.contains(key) => inv.flags.push(key.clone()),
                Value::Bool(true) | Value::Null => {}
                Value::Bool(false) => inv.flags.retain(|f| f != key),
                _ => return Err(format!("{key} is a flag: give true or false")),
            }
        } else if value.is_null() {
            continue;
        } else {
            let text = scalar_text(value).ok_or_else(|| format!("{key} must be a string"))?;
            inv.params.push((key.clone(), text));
        }
    }
    Ok(inv)
}

/// `text` cut to [`MAX_RESULT_BYTES`] at a character boundary, with a note when it was cut.
fn capped(text: String) -> String {
    if text.len() <= MAX_RESULT_BYTES {
        return text;
    }
    let mut end = MAX_RESULT_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n[output cut at {MAX_RESULT_BYTES} bytes; narrow the query]\n",
        &text[..end]
    )
}

fn text_content(text: String) -> Value {
    json!({ "type": "text", "text": text })
}

/// A part of the result that is not text, as MCP names it: an `image` content block, or an
/// embedded `resource` with its bytes as a `blob` (both base64, the protocol's own way to carry
/// bytes). Only this route can: the route that returns a string (OpenCode's plugin tool, `run_tool`)
/// shows the handler's text, which says what the part was.
fn media_content(media: &super::Media) -> Value {
    match media {
        super::Media::Image { mime, base64 } => {
            json!({ "type": "image", "data": base64, "mimeType": mime })
        }
        super::Media::Resource { uri, mime, base64 } => json!({
            "type": "resource",
            "resource": { "uri": uri, "mimeType": mime, "blob": base64 },
        }),
    }
}

/// What `tools/call` answers: the handler's stdout as text, or an `isError` result with its error
/// line. A rejected argument is an `isError` result too (the model reads it and retries).
fn call_result(
    spec: &CommandSpec,
    arguments: &Map<String, Value>,
    cwd: &Path,
    env: &Env,
    vault: &str,
) -> Value {
    let error = |text: String| json!({ "content": [text_content(text)], "isError": true });
    if let Some(cmd) = spec.in_host.filter(|_| env.outside_the_host()) {
        let ctx = Ctx::new(env, cwd, Some(vault.to_string()));
        let call = InHost {
            tool: tool_name(spec),
            arguments: Value::Object(arguments.clone()),
        };
        return match super::cmd_app::call_app_typed(&ctx, cmd, Some(Path::new(vault)), call) {
            Ok(InHostReply { text, failed }) => {
                json!({ "content": [text_content(text)], "isError": failed })
            }
            Err(e) => error(format!("{}: {}", spec.name, e.text())),
        };
    }
    let inv = match invocation_for(spec, vault, arguments) {
        Ok(inv) => inv,
        Err(e) => return error(format!("{}: {e}", spec.name)),
    };
    let run = || execute_invocation(&inv, cwd, env);
    let out = if makes_its_own_version(spec) {
        run()
    } else {
        let app = std::sync::Arc::clone(&env.app);
        let tell = move |rels: &[String]| app.about_to_write(rels);
        crate::vault_writes::reported(Path::new(vault), tell, run)
    };
    if out.code != EXIT_OK {
        let text = out.stderr.trim().trim_start_matches("writer: ").to_string();
        return error(capped(if text.is_empty() { out.stdout } else { text }));
    }
    let mut content = vec![text_content(capped(out.stdout))];
    if !out.stderr.trim().is_empty() {
        content.push(text_content(capped(out.stderr)));
    }
    content.extend(out.media.iter().map(media_content));
    json!({ "content": content, "isError": false })
}

/// One call of a tool only the host can run (`CommandSpec::in_host`), as a `writer mcp` of its agents
/// sends it over the host's socket.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InHost {
    pub tool: String,
    pub arguments: Value,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct InHostReply {
    pub text: String,
    pub failed: bool,
}

/// The host's half: runs `call` as a tool served in the app, when it is one of those of the socket
/// command `cmd`. Nothing else is run by this way.
pub fn run_in_host(cmd: &str, call: InHost, root: &Path, env: &Env) -> InHostReply {
    let of_cmd = |c: &&CommandSpec| tool_name(c) == call.tool && c.in_host == Some(cmd);
    if !registry::commands().any(|c| of_cmd(&c)) {
        return InHostReply {
            text: format!("unknown tool: {}", call.tool),
            failed: true,
        };
    }
    let params = json!({ "name": call.tool, "arguments": call.arguments });
    let message = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params });
    let reply = handle_in_band(&message, root, env, &root.to_string_lossy()).unwrap_or_default();
    match reply["error"]["message"].as_str() {
        Some(why) => InHostReply {
            text: why.to_string(),
            failed: true,
        },
        None => InHostReply {
            text: result_text(&reply["result"]),
            failed: reply["result"]["isError"] != false,
        },
    }
}

/// The text of a `tools/call` result, for a route that carries only text.
fn result_text(result: &Value) -> String {
    let parts = result["content"].as_array().into_iter().flatten();
    parts
        .filter_map(|c| c["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The in-band transport: one message the backend carried for the server on the chat's own channel,
/// and the reply, or `None` for a notification. The same [`handle`] as [`serve`], with an `Env`
/// built for the chat (`Env::for_chat`). The handler runs inside the app here, so a panic is caught
/// and answered as a tool error that names nothing of the call, and the app goes on.
pub fn handle_in_band(message: &Value, cwd: &Path, env: &Env, vault: &str) -> Option<Value> {
    contained(
        message,
        env,
        || handle(message, cwd, env, vault),
        || feature_of(message, env),
    )
}

/// [`handle_in_band`]'s containment: `run` answers the message; when it panics, the call is
/// answered with [`CONTAINED`] and reported against `feature` (the command's feature). The lookup
/// of the feature is contained too: it reads the same tool list and gates that may have panicked,
/// and a second panic on the tool thread would leave the CLI with no answer (`None` then).
fn contained(
    message: &Value,
    env: &Env,
    run: impl FnOnce() -> Option<Value>,
    feature: impl FnOnce() -> Option<&'static str>,
) -> Option<Value> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)) {
        Ok(reply) => reply,
        Err(_) => {
            // the method only: never the arguments, the tool's text or a path
            tracing::warn!(target: "cli", "mcp: a tool failed inside the app (contained)");
            let feature =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(feature)).unwrap_or(None);
            // the feature-failure accounting, against the feature of the command that ran
            env.app.command_panicked(feature);
            let id = message.get("id").cloned()?;
            Some(json!({ "jsonrpc": "2.0", "id": id, "result": {
                "content": [text_content(CONTAINED.to_string())], "isError": true } }))
        }
    }
}

/// The feature of the command a `tools/call` names, found as the call finds it (`None`: core, or
/// no such tool).
fn feature_of(message: &Value, env: &Env) -> Option<&'static str> {
    let name = message.pointer("/params/name").and_then(Value::as_str)?;
    tool_spec(env, name).and_then(|c| c.feature)
}

/// The tool served under `name`: the one lookup of a call.
fn tool_spec(env: &Env, name: &str) -> Option<&'static CommandSpec> {
    tool_specs(env).into_iter().find(|c| tool_name(c) == name)
}

/// Why no tool `name` is served although a command makes one: its gate's reason ([`feature_off`]),
/// the one the shell command answers. `None` for a name that is no tool at all.
fn gated(env: &Env, name: &str) -> Option<String> {
    registry::commands()
        .filter(|c| is_tool(c) && tool_name(c) == name)
        .find_map(|c| feature_off(c, env))
}

/// Is `message` a notification ([`handle`] answers none, and runs nothing for it)?
pub fn is_notification(message: &Value) -> bool {
    message
        .get("method")
        .and_then(Value::as_str)
        .is_some_and(|m| m.starts_with("notifications/"))
}

/// One step of the server's handshake, as a request and Writer's reply show it (ADR 2026-12-15,
/// "Decided with the maintainer": the fact that Writer answered both is what makes its tools
/// available in a chat).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandshakeStep {
    /// `initialize`, answered with a result.
    Initialized,
    /// `tools/list`, answered with a result: the names it listed.
    Listed(Vec<String>),
}

/// What `request` and its `reply` were of the handshake; `None` for any other message, or an
/// answer that is an error.
pub fn handshake_step(request: &Value, reply: Option<&Value>) -> Option<HandshakeStep> {
    let result = reply?.get("result")?;
    match request.get("method").and_then(Value::as_str)? {
        "initialize" => Some(HandshakeStep::Initialized),
        "tools/list" => Some(HandshakeStep::Listed(
            result
                .get("tools")?
                .as_array()?
                .iter()
                .filter_map(|t| t.get("name").and_then(Value::as_str).map(str::to_string))
                .collect(),
        )),
        _ => None,
    }
}

/// What goes back to the backend for one message of Writer's in-process server, from the
/// handler's `reply` (`Err` when no handler ran: no thread for it).
#[derive(Debug, Clone, PartialEq)]
pub enum InBandAnswer {
    /// The JSON-RPC reply (`None`: the empty answer of a notification).
    Reply(Option<Value>),
    /// A control error: the call was not run.
    Refuse,
    /// Nothing at all (ADR 2026-12-15, the lead's decision on review F2): Writer's own `initialize`
    /// is answered with its result or not at all, never an error or a refusal, because the CLI
    /// then offers another server named `writer` in Writer's place, with Writer's read rules
    /// (`fixtures/k-k03d-unregistered-writer.json`). Unanswered, the CLI offers none of the name
    /// (`k-k03c-foreign-writer.json`) and the route settles as "no handshake".
    Silent,
}

/// [`InBandAnswer`] for `request` and its handler's outcome. A `tools/call` and the rest are owed
/// an answer, errors included; only the `initialize` is withheld when it is not a result.
pub fn in_band_answer(request: &Value, reply: Result<Option<Value>, ()>) -> InBandAnswer {
    let initialize = request.get("method").and_then(Value::as_str) == Some("initialize");
    match reply {
        Ok(Some(r)) if initialize && r.get("result").is_none() => InBandAnswer::Silent,
        Ok(None) | Err(()) if initialize => InBandAnswer::Silent,
        Ok(r) => InBandAnswer::Reply(r),
        Err(()) => InBandAnswer::Refuse,
    }
}

/// What a call whose handler failed inside the app answers.
pub const CONTAINED: &str = "the tool failed inside Writer; try again";

/// One JSON-RPC reply, or `None` for a notification (which gets none).
fn handle(message: &Value, cwd: &Path, env: &Env, vault: &str) -> Option<Value> {
    let id = message.get("id").cloned();
    let Some(method) = message.get("method").and_then(Value::as_str) else {
        // A response from the client (the server sends no requests) or junk: nothing to answer.
        return id.map(|id| error_reply(id, INVALID_REQUEST, "expected a request"));
    };
    let params = message.get("params");
    let result = match method {
        "initialize" => Ok(initialize_result(params, guidance_text(env))),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(super::registry::one_list(|| {
            json!({
                "tools": tool_specs(env).into_iter().map(|s| tool_json(s, env)).collect::<Vec<_>>()
            })
        })),
        "tools/call" => tools_call(params, cwd, env, vault),
        _ if is_notification(message) => return None,
        _ => Err((METHOD_NOT_FOUND, format!("method not found: {method}"))),
    };
    let id = id?; // a request without an id is a notification: no reply, not even an error
    Some(match result {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err((code, message)) => error_reply(id, code, &message),
    })
}

/// What the features that are on tell every agent about their tools, joined; `None` when none has
/// anything to say (ADR 2026-12-01). Programs are looked up on this process's own PATH (already the
/// agent's child environment): answering `initialize` must not start the user's login shell.
fn guidance_text(env: &Env) -> Option<String> {
    guidance_text_of(crate::features::registry(), env)
}

fn guidance_text_of(
    features: &[&'static dyn crate::features::Feature],
    env: &Env,
) -> Option<String> {
    let dir = env.data_dir().ok()?;
    crate::features::guidance::collect(features, &dir, &mcp_finder(env)).text()
}

/// How a tool looks a program up. In the `writer` process: over this process's own PATH (already
/// the agent's child environment) and the well-known install folders, never the user's login
/// shell. Inside the app: the app's one lookup (`plugin_env::which`, the login PATH it cached when
/// it started the chat), the same the chat's prompt and the app's runs use (ADR 2026-12-15).
pub(crate) fn mcp_finder(env: &Env) -> Box<crate::features::guidance::Finder<'static>> {
    if env.in_app() {
        return Box::new(|name| crate::plugin_env::which(name).ok().flatten());
    }
    Box::new(mcp_finder_over(
        &crate::plugin_env::app_path(),
        crate::plugin_env::home_dir().as_deref(),
    ))
}

fn mcp_finder_over(path: &str, home: Option<&Path>) -> impl Fn(&str) -> Option<std::path::PathBuf> {
    let dirs = crate::plugin_env::search_dirs("", path, home);
    move |name| crate::plugin_env::which_in(name, &dirs).ok().flatten()
}

/// The `initialize` answer; `instructions` is the server's usage guidance, which any MCP client
/// may show its model.
fn initialize_result(params: Option<&Value>, instructions: Option<String>) -> Value {
    let asked = params
        .and_then(|p| p.get("protocolVersion"))
        .and_then(Value::as_str);
    let version = PROTOCOLS
        .iter()
        .find(|v| Some(**v) == asked)
        .unwrap_or(&PROTOCOLS[0]);
    let mut result = json!({
        "protocolVersion": version,
        "capabilities": { "tools": { "listChanged": false } },
        "serverInfo": { "name": SERVER_NAME, "version": crate::version::build_version() },
    });
    if let Some(text) = instructions {
        result["instructions"] = json!(text);
    }
    result
}

fn tools_call(
    params: Option<&Value>,
    cwd: &Path,
    env: &Env,
    vault: &str,
) -> Result<Value, (i64, String)> {
    let name = params
        .and_then(|p| p.get("name"))
        .and_then(Value::as_str)
        .ok_or((INVALID_PARAMS, "tools/call needs a tool name".to_string()))?;
    let spec = tool_spec(env, name).ok_or_else(|| {
        let why = gated(env, name).unwrap_or_else(|| format!("unknown tool: {name}"));
        (INVALID_PARAMS, why)
    })?;
    let empty = Map::new();
    let arguments = match params.and_then(|p| p.get("arguments")) {
        None | Some(Value::Null) => &empty,
        Some(Value::Object(m)) => m,
        Some(_) => return Err((INVALID_PARAMS, "arguments must be an object".to_string())),
    };
    Ok(call_result(spec, arguments, cwd, env, vault))
}

fn error_reply(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// One line of the input.
#[derive(Debug, PartialEq)]
enum Line {
    Text(Vec<u8>),
    /// Longer than the cap: the rest of the line was read and dropped.
    TooLong(usize),
    Eof,
}

/// Read up to the next newline without ever holding more than `max` bytes of it.
fn read_line(reader: &mut impl BufRead, max: usize) -> std::io::Result<Line> {
    let mut buf = Vec::new();
    let mut total = 0usize;
    loop {
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            return Ok(if total == 0 {
                Line::Eof
            } else if total > max {
                Line::TooLong(total)
            } else {
                Line::Text(buf)
            });
        }
        let (take, found) = match chunk.iter().position(|b| *b == b'\n') {
            Some(i) => (i + 1, true),
            None => (chunk.len(), false),
        };
        let body = &chunk[..if found { take - 1 } else { take }];
        total += body.len();
        if total <= max {
            buf.extend_from_slice(body);
        }
        reader.consume(take);
        if found {
            return Ok(if total > max {
                Line::TooLong(total)
            } else {
                Line::Text(buf)
            });
        }
    }
}

fn send(out: &mut impl Write, value: &Value) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(value).map_err(std::io::Error::other)?;
    line.push(b'\n');
    out.write_all(&line)?;
    out.flush()
}

/// The server loop: one message per line in, one reply per request out, until the input ends.
/// A line that is too long, not UTF-8 or not JSON is answered with a JSON-RPC error (id `null`)
/// and the loop goes on; only an I/O error on the pipes ends it.
pub fn serve(
    input: &mut impl BufRead,
    output: &mut impl Write,
    cwd: &Path,
    env: &Env,
    vault: &str,
    max_bytes: usize,
) -> std::io::Result<()> {
    loop {
        let bytes = match read_line(input, max_bytes)? {
            Line::Eof => return Ok(()),
            Line::TooLong(n) => {
                tracing::warn!(target: "cli", bytes = n, "mcp: message over the size cap dropped");
                let reply = error_reply(
                    Value::Null,
                    INVALID_REQUEST,
                    &format!("message larger than {max_bytes} bytes"),
                );
                send(output, &reply)?;
                continue;
            }
            Line::Text(b) => b,
        };
        if bytes.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let parsed = std::str::from_utf8(&bytes)
            .map_err(|e| e.to_string())
            .and_then(|t| serde_json::from_str::<Value>(t).map_err(|e| e.to_string()));
        let reply = match parsed {
            Err(_) => {
                tracing::warn!(target: "cli", bytes = bytes.len(), "mcp: malformed message dropped");
                Some(error_reply(Value::Null, PARSE_ERROR, "invalid JSON"))
            }
            Ok(Value::Object(m)) => handle(&Value::Object(m), cwd, env, vault),
            Ok(_) => Some(error_reply(
                Value::Null,
                INVALID_REQUEST,
                "expected one JSON object per line (batches are not supported)",
            )),
        };
        if let Some(reply) = reply {
            send(output, &reply)?;
        }
    }
}

/// `writer tool name=<tool> session=<id> call=<id> arguments=-`: one call of a tool of the agent, with the
/// arguments as a JSON object (on standard input), for a backend's plugin that serves the tool
/// itself (OpenCode: its context names the session, the app maps it to the chat). The same
/// validation, feature gate and handler as the server's `tools/call`; the output is the tool's
/// text, a failure is the tool's error line and a failing exit.
pub fn run_tool(ctx: &Ctx, args: &Args, _: &CommandSpec) -> Result<String, CliError> {
    // the session is required: a call that names none cannot be tied to a chat (the app refuses it
    // too, there is no "the chat whose turn is running")
    let session = args.require("session")?;
    if session.is_empty() {
        return Err(CliError::Usage("session must not be empty".into()));
    }
    // the id of the tool call the plugin is running: the app serves this one only while its own
    // event stream shows it running (a shell, which has no such call, has none to give)
    let call = args.require("call")?;
    if call.is_empty() {
        return Err(CliError::Usage("call must not be empty".into()));
    }
    let name = args.require("name")?;
    // the app recomputes what this call is from the request itself (D6): it sends only the id
    let _ = ctx
        .env
        .mcp
        .set(super::AgentCall::from_process(Some(session.to_string())).with_call(call));
    let spec = chat_bound_tool_specs(ctx.env)
        .into_iter()
        .find(|c| tool_name(c) == name)
        .ok_or_else(|| {
            CliError::fail(
                gated(ctx.env, name)
                    .unwrap_or_else(|| format!("{name} is not a tool of the agent's plugin")),
            )
        })?;
    let arguments = match args.get("arguments").map(serde_json::from_str::<Value>) {
        None => Map::new(),
        Some(Ok(Value::Object(m))) => m,
        Some(_) => return Err(CliError::Usage("arguments must be a JSON object".into())),
    };
    let vault = ctx.root()?.to_string_lossy().into_owned();
    let result = call_result(spec, &arguments, ctx.cwd(), ctx.env, &vault);
    let text = result_text(&result);
    if result["isError"] == true {
        Err(CliError::fail(text))
    } else {
        Ok(text)
    }
}

/// `writer mcp`: serve this vault on stdin and stdout until the client closes the pipe.
pub fn run(ctx: &Ctx, _: &Args, _: &CommandSpec) -> Result<String, CliError> {
    // the chat this server belongs to and its key: given by Writer's wiring in the environment
    // (`WRITER_CHAT`, `WRITER_CHAT_KEY`), never by a tool call; and the vault by `WRITER_VAULT`
    let _ = ctx.env.mcp.set(super::AgentCall::from_process(None));
    // Fail at start, with the usual message, when there is no vault to serve.
    let vault = ctx.root()?.to_string_lossy().into_owned();
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    serve(
        &mut stdin.lock(),
        &mut stdout.lock(),
        ctx.cwd(),
        ctx.env,
        &vault,
        MAX_MESSAGE_BYTES,
    )?;
    Ok(String::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::HostKind;
    use std::io::Cursor;
    use tempfile::TempDir;

    struct Fixture {
        vault: TempDir,
        data: TempDir,
    }

    impl Fixture {
        fn new() -> Fixture {
            let f = Fixture {
                vault: TempDir::new().unwrap(),
                data: TempDir::new().unwrap(),
            };
            f.write("Home.md", "# Home\nSee [[Beta]].\n");
            f.write(
                "Beta.md",
                "---\nstatus: done\n---\n# Beta\nbeta body with the word Needle\n",
            );
            f.write(".obsidian/app.json", "{}");
            // the bytes are compared: this vault does not keep the two keys
            crate::vault_ops::keep_off_for_test(f.vault.path());
            f
        }

        fn write(&self, rel: &str, content: &str) {
            let p = self.vault.path().join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, content).unwrap();
        }

        fn env(&self) -> Env {
            Env::for_tests(Some(self.data.path().to_path_buf()))
        }

        /// Feed raw input to the loop and parse each reply line.
        fn exchange(&self, input: &[u8], max: usize) -> Vec<Value> {
            let env = self.env();
            let vault = self.vault.path().canonicalize().unwrap();
            let mut out = Vec::new();
            serve(
                &mut Cursor::new(input.to_vec()),
                &mut out,
                self.vault.path(),
                &env,
                &vault.to_string_lossy(),
                max,
            )
            .unwrap();
            String::from_utf8(out)
                .unwrap()
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect()
        }

        fn rpc(&self, messages: &[Value]) -> Vec<Value> {
            let text: String = messages.iter().map(|m| format!("{m}\n")).collect();
            self.exchange(text.as_bytes(), MAX_MESSAGE_BYTES)
        }

        fn request(&self, method: &str, params: Value) -> Value {
            let mut r =
                self.rpc(&[json!({"jsonrpc":"2.0","id":1,"method":method,"params":params})]);
            assert_eq!(r.len(), 1);
            r.remove(0)
        }

        fn call(&self, tool: &str, arguments: Value) -> Value {
            let r = self.request("tools/call", json!({"name": tool, "arguments": arguments}));
            assert!(r.get("error").is_none(), "{r}");
            r["result"].clone()
        }
    }

    fn text_of(result: &Value) -> String {
        result["content"][0]["text"].as_str().unwrap().to_string()
    }

    /// What runs in the host is the version history's own: another command there would drop out of the
    /// turn's changes, and needs a fact of its own.
    #[test]
    fn only_the_history_tools_make_their_own_version() {
        for c in registry::commands().filter(|c| makes_its_own_version(c)) {
            assert_eq!(c.feature, Some("git"), "{}", c.name);
        }
        assert!(writes_out_of_the_app("create") && writes_out_of_the_app("base_create"));
        for not in ["read", "git_restore", "skill_create", "run_python", "Write"] {
            assert!(!writes_out_of_the_app(not), "{not}");
        }
    }

    /// ADR 2026-12-16: the shell route prints the text the tool returns (one handler), so the
    /// pane's readers of a result (a run's sections, a marker line) serve both routes. A run's
    /// timing differs from one run to the next (the first one may install): the status line's
    /// parenthesised timing is left out.
    #[test]
    fn a_run_reads_the_same_by_tool_and_by_shell() {
        let f = Fixture::new();
        let env = f.env();
        let vault = f.vault.path().canonicalize().unwrap();
        let steady = |text: &str| -> String {
            let (first, rest) = text.split_once('\n').unwrap_or((text, ""));
            let first = first.split(" (").next().unwrap_or(first);
            format!("{first}\n{rest}").trim().to_string()
        };
        let tool = f.call("run_python", json!({"code": "print('hello')"}));
        let argv: Vec<String> = [
            format!("vault={}", vault.display()),
            "run_python".into(),
            "code=print('hello')".into(),
        ]
        .into();
        let shell = execute_invocation(&super::super::args::parse(&argv).unwrap(), &vault, &env);
        if shell.code == EXIT_OK {
            assert_eq!(tool["isError"], false);
            assert_eq!(steady(&text_of(&tool)), steady(&shell.stdout));
        } else {
            // a machine with no sandbox: the refusal is the same text too
            assert_eq!(tool["isError"], true);
            assert_eq!(
                text_of(&tool),
                shell.stderr.trim().trim_start_matches("writer: ")
            );
        }
    }

    /// ADR 2026-12-15: a tool that reads the index runs inside the app beside the app's own open
    /// index of the same vault (a second connection, as the `writer` process was): two calls at
    /// once both answer.
    #[test]
    fn in_app_searches_run_beside_the_apps_open_index() {
        let f = Fixture::new();
        let vault = f.vault.path().canonicalize().unwrap();
        let apps_index = crate::index::Index::open_for_cli(&vault, Some(f.data.path()))
            .expect("the app's index");
        let chat = "5328964b-5fe4-4e06-8843-5cf92bdc9e7c";
        let call = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":"search","arguments":{"query":"Needle"}}});
        let replies: Vec<Value> = std::thread::scope(|s| {
            let runs: Vec<_> = (0..2)
                .map(|_| {
                    s.spawn(|| {
                        let env = Env::for_chat(
                            f.data.path().to_path_buf(),
                            chat,
                            crate::features::scope::Spawner::detached(),
                            std::sync::Arc::new(crate::cli::SocketLink),
                        );
                        handle_in_band(&call, f.vault.path(), &env, &vault.to_string_lossy())
                            .unwrap()
                    })
                })
                .collect();
            runs.into_iter().map(|r| r.join().unwrap()).collect()
        });
        for reply in replies {
            assert_eq!(reply["result"]["isError"], false, "{reply}");
            assert!(text_of(&reply["result"]).contains("Beta"), "{reply}");
        }
        drop(apps_index);
    }

    /// Review F6: when the lookup of the panicking command's feature panics too (it reads the same
    /// tool list and gates), the call is still answered with the contained error, reported as core.
    /// The handshake is read from Writer's own replies: an answered `initialize`, then an answered
    /// `tools/list` with the names it gave; an error, a call or a notification is no step.
    #[test]
    fn the_handshake_steps_are_read_from_writers_own_replies() {
        let dir = tempfile::tempdir().unwrap();
        let env = Env::for_tests(Some(dir.path().to_path_buf()));
        let ask = |m: Value| (handle(&m, dir.path(), &env, "/v"), m);
        let (init, req) = ask(
            json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}),
        );
        assert_eq!(
            handshake_step(&req, init.as_ref()),
            Some(HandshakeStep::Initialized)
        );
        let (list, req) = ask(json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}));
        let Some(HandshakeStep::Listed(names)) = handshake_step(&req, list.as_ref()) else {
            panic!("a listed step");
        };
        let want: Vec<String> = tool_specs(&env)
            .into_iter()
            .map(|t| tool_json(t, &env)["name"].as_str().unwrap().to_string())
            .collect();
        assert!(!names.is_empty());
        assert_eq!(names, want, "the names the list gave, in order");
        let error = json!({"jsonrpc":"2.0","id":1,"error":{"code":-32600,"message":"no"}});
        assert_eq!(handshake_step(&req, Some(&error)), None);
        assert_eq!(handshake_step(&req, None), None);
        let (_, note) = ask(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        assert_eq!(handshake_step(&note, None), None);
        let call = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"status"}});
        assert_eq!(handshake_step(&call, Some(&json!({"result":{}}))), None);
    }

    /// Review F2 (decided by the lead): Writer's `initialize` is answered with its result or not at
    /// all; a failed handler (a contained panic's error) or no thread for it leaves it unanswered.
    /// Every other request is still owed its answer, an error or a refusal included.
    #[test]
    fn writers_initialize_is_answered_with_its_result_or_not_at_all() {
        let init = json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{}});
        let call = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"status"}});
        let ok = json!({"jsonrpc":"2.0","id":0,"result":{}});
        let err = json!({"jsonrpc":"2.0","id":0,"error":{"code":-32603,"message":CONTAINED}});
        assert_eq!(
            in_band_answer(&init, Ok(Some(ok.clone()))),
            InBandAnswer::Reply(Some(ok.clone()))
        );
        assert_eq!(
            in_band_answer(&init, Ok(Some(err.clone()))),
            InBandAnswer::Silent
        );
        assert_eq!(in_band_answer(&init, Ok(None)), InBandAnswer::Silent);
        assert_eq!(in_band_answer(&init, Err(())), InBandAnswer::Silent);
        assert_eq!(
            in_band_answer(&call, Ok(Some(err.clone()))),
            InBandAnswer::Reply(Some(err))
        );
        assert_eq!(in_band_answer(&call, Err(())), InBandAnswer::Refuse);
    }

    #[test]
    fn a_panic_in_the_feature_lookup_still_answers_the_contained_error() {
        #[derive(Default)]
        struct Records(std::sync::Mutex<Vec<Option<&'static str>>>);
        impl crate::cli::AppLink for Records {
            fn call(
                &self,
                _: &Env,
                _: &str,
                _: Option<&Path>,
                _: crate::ipc::protocol::Routing,
                _: rmpv::Value,
            ) -> Result<rmpv::Value, crate::ipc::client::ClientError> {
                Err(crate::ipc::client::ClientError::NotRunning)
            }
            fn command_panicked(&self, feature: Option<&'static str>) {
                self.0.lock().unwrap().push(feature);
            }
        }
        let data = TempDir::new().unwrap();
        let link = std::sync::Arc::new(Records::default());
        let env = Env::for_chat(
            data.path().to_path_buf(),
            "5328964b-5fe4-4e06-8843-5cf92bdc9e7c",
            crate::features::scope::Spawner::refusing(),
            link.clone(),
        );
        let call = json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"x"}});
        let reply = contained(
            &call,
            &env,
            || panic!("the tool's gate fails"),
            || panic!("and so does the lookup"),
        )
        .expect("an answer");
        assert_eq!(reply["id"], 9);
        assert_eq!(reply["result"]["isError"], true);
        assert_eq!(text_of(&reply["result"]), CONTAINED);
        assert_eq!(*link.0.lock().unwrap(), [None]);
    }

    /// ADR 2026-12-15: a tool's environment inside the app says so, starts what it runs on the
    /// chat's scope, and never starts the app again.
    #[test]
    fn an_in_app_tool_knows_it_runs_inside_the_app_and_never_starts_it() {
        let data = TempDir::new().unwrap();
        let chat = "5328964b-5fe4-4e06-8843-5cf92bdc9e7c";
        let env = Env::for_chat(
            data.path().to_path_buf(),
            chat,
            crate::features::scope::Spawner::detached(),
            std::sync::Arc::new(crate::cli::SocketLink),
        );
        assert!(env.in_app());
        assert!(env.launcher.launch(None).is_err());
        assert!(!Env::system().in_app());
    }

    /// The tools of the commands a window draws for (`cmd_render::needs_window`).
    const WINDOW_TOOLS: [&str; 4] = [
        "chart_preview",
        "chart_export",
        "excalidraw_preview",
        "excalidraw_export",
    ];

    /// Spec 2.2: on a headless host a feature the host does not run serves nothing, by any route:
    /// no tool in the list (in-band and stdio), the call and the shell command refused and never
    /// run. Its switch is on throughout. On the desktop every one of them stays.
    #[test]
    fn a_host_serves_no_command_and_no_tool_of_a_feature_it_does_not_run() {
        use crate::features::{registry, Feature};
        let f = Fixture::new();
        let vault = f.vault.path().canonicalize().unwrap();
        let vault = vault.to_string_lossy();
        let all: Vec<_> = registry().iter().map(|x| x.manifest().unwrap()).collect();
        let runs = |id: &str| {
            let m = all.iter().find(|m| m.id == id).unwrap();
            HostKind::Host.runs_feature(m, &all)
        };
        let shell = |host| Env { host, ..f.env() };
        let in_band = |host| Env {
            host,
            ..Env::for_chat(
                f.data.path().to_path_buf(),
                "5328964b-5fe4-4e06-8843-5cf92bdc9e7c",
                crate::features::scope::Spawner::detached(),
                std::sync::Arc::new(crate::cli::SocketLink),
            )
        };
        let listed = |env: &Env| -> Vec<String> {
            let list = json!({"jsonrpc":"2.0","id":1,"method":"tools/list"});
            let reply = handle(&list, f.vault.path(), env, &vault).unwrap();
            let tools = reply["result"]["tools"].as_array().unwrap().clone();
            tools
                .iter()
                .map(|t| t["name"].as_str().unwrap().to_string())
                .collect()
        };
        let desktop = listed(&in_band(HostKind::Desktop));
        let host = listed(&in_band(HostKind::Host));
        // the version history is in the host's own folder, out of reach of the agent's shell
        let in_shell = |n: &&String| !n.starts_with("git_");
        assert_eq!(
            host.iter().filter(in_shell).cloned().collect::<Vec<_>>(),
            listed(&shell(HostKind::Host)),
            "one gate, both routes"
        );
        assert!(host.iter().any(|n| n == "git_log"));
        // the tools the desktop lists and the host must not, by name
        let not_here: Vec<_> = registry()
            .iter()
            .flat_map(|x: &&'static dyn Feature| x.cli_commands())
            .filter(|c| c.feature.is_some_and(|id| !runs(id)))
            .collect();
        let gone: Vec<String> = not_here.iter().map(|c| tool_name(c)).collect();
        assert!(!host.iter().any(|n| gone.contains(n)), "{host:?}");
        // nor the ones that need a window, of the features it does run
        let kept: Vec<_> = desktop
            .iter()
            .filter(|n| !gone.contains(n) && !WINDOW_TOOLS.contains(&n.as_str()))
            .collect();
        assert_eq!(
            desktop
                .iter()
                .filter(|n| WINDOW_TOOLS.contains(&n.as_str()))
                .count(),
            WINDOW_TOOLS.len(),
            "the desktop serves them"
        );
        assert_eq!(
            host.iter().collect::<Vec<_>>(),
            kept,
            "and nothing else went"
        );
        for name in [
            "read",
            "search",
            "base_query",
            "dql",
            "chart_data",
            "excalidraw_read",
            "task_add",
            "lint",
            "check",
            "icon_set",
            "temp_read",
            "skill_list",
            "run_python",
        ] {
            assert!(host.iter().any(|n| n == name), "{name} is in {host:?}");
        }
        for spec in registry().iter().flat_map(|x| x.cli_commands()) {
            assert_eq!(
                feature_off(spec, &shell(HostKind::Host)).is_some(),
                spec.feature.is_some_and(|id| !runs(id) || id == "git")
                    || WINDOW_TOOLS.contains(&tool_name(spec).as_str())
                    // a tool this machine cannot serve at all (no sandbox) is not there either
                    || feature_off(spec, &shell(HostKind::Desktop)).is_some(),
                "{}",
                spec.name
            );
        }
        for spec in not_here {
            let why = format!(
                "{}: the {} feature does not run on a Writer server",
                spec.name,
                spec.feature.unwrap()
            );
            let call = json!({"jsonrpc":"2.0","id":2,"method":"tools/call",
                "params":{"name":tool_name(spec),"arguments":{}}});
            let reply =
                handle_in_band(&call, f.vault.path(), &in_band(HostKind::Host), &vault).unwrap();
            assert_eq!(reply["error"], json!({"code":INVALID_PARAMS,"message":why}));
            let out = crate::cli::execute(
                &[format!("vault={vault}"), spec.name.into()],
                f.vault.path(),
                &shell(HostKind::Host),
            );
            assert_eq!(out.code, crate::cli::EXIT_FAIL);
            assert!(out.stderr.contains(&why), "{}", out.stderr);
        }
        // today no such feature has a command, so the rule is shown on a made-up one of `graph`
        assert!(!runs("graph"));
        let window_only = crate::cli::registry::CommandSpec {
            feature: Some("graph"),
            ..*crate::cli::registry::find("read").unwrap()
        };
        let why = feature_off(&window_only, &shell(HostKind::Host));
        assert_eq!(
            why.as_deref(),
            Some("read: the graph feature does not run on a Writer server")
        );
        assert_eq!(feature_off(&window_only, &shell(HostKind::Desktop)), None);
        // the process itself knows what it is: an environment built from nothing follows it
        let _host = crate::features::HostGuard::host();
        assert_eq!(Env::system().host, HostKind::Host);
        assert_eq!(
            listed(&Env::for_tests(Some(f.data.path().to_path_buf()))),
            listed(&shell(HostKind::Host))
        );
    }

    /// ADR 2026-12-15: the in-band transport is the same handler as the stdio one. For one chat's
    /// environment, every answer is the stdio server's; a notification gets none.
    #[test]
    fn the_in_band_transport_answers_what_the_stdio_server_answers() {
        let f = Fixture::new();
        let chat = "5328964b-5fe4-4e06-8843-5cf92bdc9e7c";
        let env = Env::for_chat(
            f.data.path().to_path_buf(),
            chat,
            crate::features::scope::Spawner::detached(),
            std::sync::Arc::new(crate::cli::SocketLink),
        );
        assert_eq!(env.mcp.get().and_then(|m| m.chat.as_deref()), Some(chat));
        assert!(env.mcp.get().unwrap().key.is_none(), "no key in-process");
        let vault = f.vault.path().canonicalize().unwrap();
        let vault = vault.to_string_lossy();
        let messages = [
            json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}),
            json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"search","arguments":{"query":"Needle"}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"nope"}),
        ];
        let text: String = messages.iter().map(|m| format!("{m}\n")).collect();
        let mut out = Vec::new();
        serve(
            &mut Cursor::new(text.into_bytes()),
            &mut out,
            f.vault.path(),
            &env,
            &vault,
            MAX_MESSAGE_BYTES,
        )
        .unwrap();
        let stdio: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let in_band: Vec<Value> = messages
            .iter()
            .map(|m| handle_in_band(m, f.vault.path(), &env, &vault).unwrap())
            .collect();
        assert_eq!(in_band, stdio);
        assert!(!in_band[1]["result"]["tools"].as_array().unwrap().is_empty());
        let note = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
        assert_eq!(handle_in_band(&note, f.vault.path(), &env, &vault), None);
    }

    #[test]
    fn initialize_answers_with_the_client_revision_or_the_newest() {
        let f = Fixture::new();
        let r = f.request("initialize", json!({"protocolVersion":"2024-11-05"}));
        assert_eq!(r["result"]["protocolVersion"], "2024-11-05");
        assert_eq!(r["result"]["serverInfo"]["name"], "writer");
        assert_eq!(r["result"]["capabilities"]["tools"]["listChanged"], false);
        let r = f.request("initialize", json!({"protocolVersion":"1999-01-01"}));
        assert_eq!(r["result"]["protocolVersion"], PROTOCOLS[0]);
        let r = f.request("initialize", Value::Null);
        assert_eq!(r["result"]["protocolVersion"], PROTOCOLS[0]);
        assert_eq!(r["jsonrpc"], "2.0");
    }

    /// A feature with a known guidance text.
    struct Voice;

    impl crate::features::Feature for Voice {
        fn manifest_source(&self) -> &'static str {
            r#"{"id":"mcp-voice","name":"x","version":"1.0.0","description":"x","enabledByDefault":true,
                "memory":{"level":"low","note":"x"},"activation":["onStartup"]}"#
        }
        fn agent_guidance(
            &self,
            _: &Path,
            find: &crate::features::guidance::Finder<'_>,
        ) -> Option<crate::features::guidance::Guidance> {
            // the lookup it is handed is the process's own PATH: `sh` is on every machine
            assert!(find("sh").is_some());
            Some(crate::features::guidance::Guidance {
                instructions: vec!["Use the tool.".into()],
                shell_denied: vec![],
                ..Default::default()
            })
        }
    }

    /// The features' guidance, joined, is the server's `instructions` (a known text from a fake
    /// contribution, not this machine's); no text, no key.
    #[test]
    fn initialize_carries_the_features_guidance_as_instructions() {
        let f = Fixture::new();
        let text = guidance_text_of(&[&Voice], &f.env());
        assert_eq!(text.as_deref(), Some("Use the tool."));
        let with = initialize_result(None, text);
        assert_eq!(with["instructions"], "Use the tool.");
        assert!(initialize_result(None, None).get("instructions").is_none());
        assert_eq!(guidance_text_of(&[], &f.env()), None);
    }

    /// The server's lookup sees only the PATH it is given (plus the fixed install folders): a
    /// program in a folder of it is found, one outside is not, and no login PATH is consulted, so
    /// answering `initialize` never starts the user's login shell.
    #[cfg(unix)]
    #[test]
    fn the_servers_finder_looks_only_over_the_given_path() {
        let on_path = TempDir::new().unwrap();
        let elsewhere = TempDir::new().unwrap();
        for dir in [&on_path, &elsewhere] {
            let tool = dir.path().join("writer-fake-tool");
            crate::test_script::write_program(&tool, "#!/bin/sh\n");
        }
        let find = mcp_finder_over(&on_path.path().to_string_lossy(), None);
        assert_eq!(
            find("writer-fake-tool"),
            Some(on_path.path().join("writer-fake-tool"))
        );
        assert_eq!(find("writer-no-such-tool"), None);
        let none = mcp_finder_over("", None);
        assert_eq!(none("writer-fake-tool"), None);
    }

    #[test]
    fn ping_and_notifications() {
        let f = Fixture::new();
        let replies = f.rpc(&[
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","id":"a","method":"ping"}),
            json!({"jsonrpc":"2.0","method":"ping"}),
        ]);
        // the notification and the id-less request get no reply; the id is echoed as it came
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0]["id"], "a");
        assert_eq!(replies[0]["result"], json!({}));
    }

    #[test]
    fn tools_list_is_the_registry_minus_the_excluded_commands() {
        let f = Fixture::new();
        let r = f.request("tools/list", Value::Null);
        let tools = r["result"]["tools"].as_array().unwrap();
        let listed: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        let expected: Vec<String> = registry::commands()
            .filter(|c| !EXCLUDED.contains(&c.name) && feature_off(c, &f.env()).is_none())
            .map(tool_name)
            .collect();
        assert_eq!(listed, expected);
        // one Python tool, always listed whatever the network setting says (its description does)
        assert!(!listed.contains(&"run_python_online"));
        for name in EXCLUDED {
            assert!(registry::find(name).is_some(), "{name} is not a command");
            assert!(!listed.contains(&name.replace(':', "_").as_str()));
        }
        assert!(listed.contains(&"search") && listed.contains(&"graph_backlinks"));
    }

    #[test]
    fn every_tool_schema_follows_its_command_spec() {
        let f = Fixture::new();
        let env = f.env();
        for spec in tool_specs(&env) {
            let t = tool_json(spec, &env);
            let props = t["inputSchema"]["properties"].as_object().unwrap();
            let mut keys: Vec<&str> = props.keys().map(String::as_str).collect();
            keys.sort();
            let mut want: Vec<&str> = spec
                .params_in(&env)
                .map(|p| p.name)
                .chain(spec.flags.iter().map(|(n, _)| *n))
                .collect();
            want.sort();
            let before = want.len();
            want.dedup();
            assert_eq!(
                before,
                want.len(),
                "{}: a flag shares a parameter's name",
                spec.name
            );
            assert_eq!(keys, want, "{}", spec.name);
            let required: Vec<&str> = t["inputSchema"]
                .get("required")
                .map(|r| {
                    r.as_array()
                        .unwrap()
                        .iter()
                        .map(|x| x.as_str().unwrap())
                        .collect()
                })
                .unwrap_or_default();
            let want_required: Vec<&str> = spec
                .params_in(&env)
                .filter(|p| p.required)
                .map(|p| p.name)
                .collect();
            assert_eq!(required, want_required, "{}", spec.name);
            for p in spec.params_in(&env) {
                assert_eq!(props[p.name]["type"], "string");
                assert_eq!(props[p.name]["description"], p.text());
                if p.name == "format" && !spec.formats.is_empty() {
                    assert_eq!(props[p.name]["enum"], json!(spec.formats), "{}", spec.name);
                }
            }
            for (flag, _) in spec.flags {
                assert_eq!(props[*flag]["type"], "boolean", "{}", spec.name);
                assert_eq!(
                    props[*flag].get("default").is_some(),
                    spec.mcp_default_flags.contains(flag),
                    "{}: {flag}",
                    spec.name
                );
            }
            for d in spec.mcp_default_flags {
                assert!(
                    spec.flags.iter().any(|(f, _)| f == d),
                    "{}: default flag {d} is not a flag",
                    spec.name
                );
            }
            assert_eq!(t["description"], description(spec, &env));
            assert_eq!(
                t["annotations"]["readOnlyHint"], !spec.writes,
                "{}",
                spec.name
            );
            assert_eq!(t["inputSchema"]["additionalProperties"], false);
        }
    }

    /// One predicate for "this call sets an asking argument", read through the MCP route's JSON
    /// (`ToolSpec::backend_asks`) and the shell's arguments (`CommandSpec::asked_by`): blank,
    /// `false` and null are not set.
    #[test]
    fn the_asking_predicate_reads_the_same_through_json_and_the_shell() {
        use crate::cli::args::Args;
        const ASKS: &[&str] = &["online", "secrets", "overwrite"];
        let tool = ToolSpec {
            name: "t".into(),
            writes: true,
            needs_card: false,
            asks_when: ASKS,
            approves_in_app: false,
            kind: registry::Kind::Edit,
        };
        let vectors: [(Value, bool); 8] = [
            (json!({"online": false}), false),
            (json!({"online": null}), false),
            (json!({"secrets": ""}), false),
            (json!({"secrets": "  \n"}), false),
            (json!({"secrets": "A"}), true),
            (json!({"overwrite": true}), true),
            (json!({"code": "x"}), false),
            (json!({}), false),
        ];
        for (args, asks) in &vectors {
            assert_eq!(tool.backend_asks(Some(args)), *asks, "{args}");
            // the shell's Args for the same call: a true flag, a text parameter, the rest absent
            let mut params: Vec<(&str, &str)> = Vec::new();
            let mut flags: Vec<&str> = Vec::new();
            for (k, v) in args.as_object().unwrap() {
                match v {
                    Value::Bool(true) => flags.push(k),
                    Value::String(s) => params.push((k, s)),
                    _ => {}
                }
            }
            let shell = Args::new(params, flags);
            assert_eq!(registry::asks_in(ASKS, &shell.as_json()), *asks, "{args}");
        }
        // fail closed on arguments nobody understood, and the app's own tools never ask the backend
        assert!(tool.backend_asks(None) && tool.backend_asks(Some(&json!("x"))));
        let app = ToolSpec {
            approves_in_app: true,
            ..tool
        };
        assert!(!app.backend_asks(None));
    }

    #[test]
    fn tool_names_are_unique_and_valid_for_a_client() {
        let mut seen = std::collections::HashSet::new();
        for c in registry::commands().filter(|c| is_tool(c)) {
            let n = tool_name(c);
            assert!(
                !n.is_empty()
                    && n.len() + "mcp__writer__".len() <= 64
                    && n.chars()
                        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-'),
                "{n}"
            );
            assert!(seen.insert(n.clone()), "two commands make the tool {n}");
        }
    }

    #[test]
    fn a_json_parameter_is_taken_as_written_and_stdin_is_not_offered() {
        let f = Fixture::new();
        // the model's own JSON, `\n` inside a string included, reaches the parser untouched
        let spec = r#"{"nodes":[{"id":"a","text":"one\ntwo"}]}"#;
        let r = f.call("excalidraw_create", json!({"path": "M", "spec": spec}));
        assert_ne!(r["isError"], json!(true), "{r}");
        let text = std::fs::read_to_string(f.vault.path().join("M.excalidraw")).unwrap();
        assert!(text.contains("one\\ntwo"), "{text}");
        // a vault file works; standard input is the protocol, so `-` is refused
        f.write("S.json", spec);
        let r = f.call("excalidraw_create", json!({"path": "N", "spec": "@S.json"}));
        assert_ne!(r["isError"], json!(true), "{r}");
        let r = f.call("excalidraw_create", json!({"path": "O", "spec": "-"}));
        assert_eq!(r["isError"], json!(true), "{r}");
        assert!(text_of(&r).contains("standard input"), "{}", text_of(&r));
        assert!(!f.vault.path().join("O.excalidraw").exists());
    }

    #[test]
    fn writes_mark_the_commands_that_change_the_vault() {
        const WRITES: &[&str] = &[
            "create",
            "append",
            "prepend",
            "move",
            "rename",
            "title",
            "delete",
            "property:set",
            "property:remove",
            "task",
            "base:create",
            "task:add",
            "task:done",
            "task:edit",
            "excalidraw:create",
            "excalidraw:add",
            "excalidraw:update",
            "excalidraw:export",
            "excalidraw:preview",
            "icon:set",
            "icon:remove",
            "lint:fix",
            "project:archive",
            "project:unarchive",
            "open",
            "reveal",
            "skills:sync",
        ];
        // Pinned for the commands this names (a pruned one is simply absent); a new command only
        // has to say `reads` or `writes` in its `cmd!`, which the compiler enforces.
        for name in WRITES {
            if let Some(c) = registry::find(name) {
                assert!(c.writes, "{name} changes things but says `reads`");
            }
        }
        for name in [
            "search",
            "search:context",
            "files",
            "read",
            "outline",
            "tasks",
            "graph:backlinks",
            "graph:neighbors",
            "properties",
            "property:read",
            "tags",
            "base:query",
            "dql",
            "lint",
            "status",
            "active",
        ] {
            if let Some(c) = registry::find(name) {
                assert!(!c.writes, "{name} only reads but says `writes`");
            }
        }
        let all = tools();
        let read = |n: &str| all.iter().find(|t| t.name == n).map(|t| !t.writes);
        assert_eq!(read("search"), Some(true));
        assert_eq!(read("create"), Some(false));
        assert_eq!(read("mcp"), None);
        let f = Fixture::new();
        let tools = f.request("tools/list", Value::Null)["result"]["tools"].clone();
        let by = |n: &str| {
            tools
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["name"] == n)
                .unwrap()
                .clone()
        };
        assert_eq!(by("create")["annotations"]["readOnlyHint"], false);
        assert_eq!(by("create")["annotations"]["destructiveHint"], true);
        assert_eq!(
            by("property_remove")["annotations"]["destructiveHint"],
            true
        );
        assert_eq!(by("search")["annotations"]["readOnlyHint"], true);
        assert!(by("search")["annotations"].get("destructiveHint").is_none());
    }

    #[test]
    fn a_tool_call_runs_the_command_and_returns_its_output() {
        let f = Fixture::new();
        let r = f.call("search", json!({"query": "Needle"}));
        assert_eq!(r["isError"], false);
        assert!(text_of(&r).contains("Beta"), "{r}");
        let r = f.call("files", json!({"total": true}));
        assert_eq!(text_of(&r).trim(), "2");
        let r = f.call("files", json!({"total": false, "ext": "md"}));
        assert!(text_of(&r).contains("Home.md"));
        // a number is taken as its text; the vault is the server's, never an argument
        let r = f.call("files", json!({"ext": "md", "folder": null}));
        assert_eq!(r["isError"], false);
    }

    #[test]
    fn search_tools_score_by_default_and_the_schema_says_so() {
        let f = Fixture::new();
        f.write("Note.md", "zebra\n");
        for tool in ["search", "search_context"] {
            let listed = f.request("tools/list", json!({}));
            let t = listed["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["name"] == tool)
                .unwrap()
                .clone();
            assert_eq!(t["inputSchema"]["properties"]["score"]["type"], "boolean");
            assert_eq!(t["inputSchema"]["properties"]["score"]["default"], true);
            assert!(t["inputSchema"]["properties"]["case"]
                .get("default")
                .is_none());
        }
        let on = text_of(&f.call("search", json!({"query": "zebra"})));
        assert!(on.contains("1.00") && on.contains("text"), "{on}");
        let ctx = text_of(&f.call("search_context", json!({"query": "zebra"})));
        assert!(ctx.starts_with("1.00 text Note.md:1: zebra"), "{ctx}");
        let off = text_of(&f.call("search", json!({"query": "zebra", "score": false})));
        assert_eq!(off, "Note.md\n");
        let off = text_of(&f.call("search_context", json!({"query": "zebra", "score": false})));
        assert_eq!(off, "Note.md:1: zebra\n");
    }

    /// The tool schema an agent reads carries the whole query language and every argument's
    /// meaning: it is generated from the registry text the CLI help prints (the contract test
    /// `the_query_language_is_documented_the_same_everywhere` pins the rest).
    #[test]
    fn the_search_tools_schema_carries_the_query_language_and_each_arguments_meaning() {
        let f = Fixture::new();
        let listed = f.request("tools/list", json!({}));
        let tools = listed["result"]["tools"].as_array().unwrap();
        for name in ["search", "search_context"] {
            let t = tools.iter().find(|t| t["name"] == name).unwrap();
            let props = &t["inputSchema"]["properties"];
            assert_eq!(
                props["query"]["description"],
                crate::index::query_help(),
                "{name}"
            );
            for key in crate::index::filter_keys() {
                assert!(props["query"]["description"]
                    .as_str()
                    .unwrap()
                    .contains(key));
            }
            let w = props["where"]["description"].as_str().unwrap();
            assert!(w.contains("Bases") && w.contains("writer functions"), "{w}");
            assert!(props["path"]["description"]
                .as_str()
                .unwrap()
                .contains("ANDed"));
            assert!(props["limit"]["description"]
                .as_str()
                .unwrap()
                .contains("default"));
            assert!(props["format"]["description"]
                .as_str()
                .unwrap()
                .contains("json"));
            assert!(props["case"]["description"]
                .as_str()
                .unwrap()
                .contains("exact"));
            assert!(props["score"]["description"]
                .as_str()
                .unwrap()
                .contains("0 to 1"));
            let required = t["inputSchema"]["required"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            assert!(
                !required.iter().any(|r| r == "query"),
                "{name}: query is optional when where is given"
            );
        }
        assert!(tools.iter().any(|t| t["name"] == "functions"));
    }

    #[test]
    fn archived_is_a_boolean_on_the_four_listing_and_search_tools_and_brings_the_archive_back() {
        let f = Fixture::new();
        f.write("Archive/Projects/Shelf/Shelved.md", "okapi\n");
        let listed = f.request("tools/list", json!({}));
        let tools = listed["result"]["tools"].as_array().unwrap();
        for tool in ["files", "folders", "search", "search_context"] {
            let t = tools.iter().find(|t| t["name"] == tool).unwrap();
            let prop = &t["inputSchema"]["properties"]["archived"];
            assert_eq!(prop["type"], "boolean", "{tool}");
            assert!(prop["description"].as_str().unwrap().contains("archive"));
        }
        let hidden = text_of(&f.call("search", json!({"query": "okapi", "score": false})));
        assert!(hidden.trim().starts_with("No matches"), "{hidden}");
        let shown = text_of(&f.call(
            "search",
            json!({"query": "okapi", "score": false, "archived": true}),
        ));
        assert_eq!(shown, "Archive/Projects/Shelf/Shelved.md\n");
        let files = text_of(&f.call("files", json!({"archived": true})));
        assert!(files.contains("Shelved.md"), "{files}");
        let files = text_of(&f.call("files", json!({"archived": false})));
        assert!(!files.contains("Shelved.md"), "{files}");
    }

    #[test]
    fn values_are_taken_as_they_are_not_as_command_line_text() {
        let f = Fixture::new();
        let r = f.call(
            "create",
            json!({"name": "Fresh", "content": "a\nb \\n \"q\" c=d"}),
        );
        assert_eq!(r["isError"], false, "{r}");
        let text = std::fs::read_to_string(f.vault.path().join("Fresh.md")).unwrap();
        assert!(text.starts_with("a\nb \\n \"q\" c=d"), "{text:?}");
    }

    #[test]
    fn a_failing_command_is_an_error_result_with_its_message() {
        let f = Fixture::new();
        let r = f.call("read", json!({"file": "Nothing Here"}));
        assert_eq!(r["isError"], true);
        let t = text_of(&r);
        assert!(
            t.contains("file not found") && !t.starts_with("writer:"),
            "{t}"
        );
        // bad arguments are results the model can read and fix, not protocol errors
        for args in [
            json!({"nope": "1"}),
            json!({"file": ["a"]}),
            json!({"file": "Home", "inline": "yes"}),
            json!({"vault": "/elsewhere"}),
            json!({}),
        ] {
            let tool = if args.get("inline").is_some() {
                "append"
            } else {
                "read"
            };
            let r = f.call(tool, args.clone());
            assert_eq!(r["isError"], true, "{args}");
        }
    }

    #[test]
    fn unknown_tools_methods_and_params_are_json_rpc_errors() {
        let f = Fixture::new();
        let r = f.request("tools/call", json!({"name": "help"}));
        assert_eq!(r["error"]["code"], INVALID_PARAMS);
        let r = f.request("tools/call", json!({"name": "mcp"}));
        assert_eq!(r["error"]["code"], INVALID_PARAMS);
        let r = f.request("tools/call", json!({"name": "no_such_tool"}));
        assert_eq!(r["error"]["code"], INVALID_PARAMS);
        let r = f.request("tools/call", json!({}));
        assert_eq!(r["error"]["code"], INVALID_PARAMS);
        let r = f.request("tools/call", json!({"name": "search", "arguments": "x"}));
        assert_eq!(r["error"]["code"], INVALID_PARAMS);
        let r = f.request("resources/list", Value::Null);
        assert_eq!(r["error"]["code"], METHOD_NOT_FOUND);
        assert_eq!(r["id"], 1);
    }

    #[test]
    fn malformed_input_gets_an_error_and_the_loop_goes_on() {
        let f = Fixture::new();
        let ping = br#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#;
        let mut input = Vec::new();
        input.extend_from_slice(b"{not json\n");
        input.extend_from_slice(b"\n   \n");
        input.extend_from_slice(b"[1,2]\n");
        input.extend_from_slice(b"\"text\"\n");
        input.extend_from_slice(&[0xff, 0xfe, b'\n']);
        input.extend_from_slice(br#"{"jsonrpc":"2.0","id":9,"result":{}}"#);
        input.push(b'\n');
        input.extend_from_slice(ping); // no trailing newline: still answered
        let replies = f.exchange(&input, MAX_MESSAGE_BYTES);
        let codes: Vec<_> = replies
            .iter()
            .map(|r| r["error"]["code"].as_i64())
            .collect();
        assert_eq!(
            codes,
            [
                Some(PARSE_ERROR),
                Some(INVALID_REQUEST),
                Some(INVALID_REQUEST),
                Some(PARSE_ERROR),
                Some(INVALID_REQUEST),
                None
            ]
        );
        assert_eq!(replies[0]["id"], Value::Null);
        assert_eq!(replies[5]["id"], 7);
        assert_eq!(replies[5]["result"], json!({}));
    }

    #[test]
    fn a_message_over_the_cap_is_dropped_whole_and_the_next_one_is_served() {
        let f = Fixture::new();
        let big = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\",\"params\":{{\"pad\":\"{}\"}}}}\n",
            "x".repeat(500)
        );
        let ok = "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n";
        let replies = f.exchange(format!("{big}{ok}{big}").as_bytes(), 100);
        assert_eq!(replies.len(), 3);
        assert_eq!(replies[0]["error"]["code"], INVALID_REQUEST);
        assert!(replies[0]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("100"));
        assert_eq!(replies[1]["id"], 2);
        assert_eq!(
            replies[2]["error"]["code"], INVALID_REQUEST,
            "an unterminated big tail too"
        );
    }

    #[test]
    fn read_line_never_buffers_more_than_the_cap() {
        let mut r = Cursor::new(b"abc\nabcdefghij\nlast".to_vec());
        assert_eq!(read_line(&mut r, 5).unwrap(), Line::Text(b"abc".to_vec()));
        assert_eq!(read_line(&mut r, 5).unwrap(), Line::TooLong(10));
        assert_eq!(read_line(&mut r, 5).unwrap(), Line::Text(b"last".to_vec()));
        assert_eq!(read_line(&mut r, 5).unwrap(), Line::Eof);
        // a line of exactly the cap fits
        let mut r = Cursor::new(b"12345\n".to_vec());
        assert_eq!(read_line(&mut r, 5).unwrap(), Line::Text(b"12345".to_vec()));
    }

    #[test]
    fn a_tool_result_is_cut_at_the_cap_on_a_character_boundary() {
        let text = "é".repeat(MAX_RESULT_BYTES);
        let cut = capped(text);
        assert!(cut.len() < MAX_RESULT_BYTES + 100);
        assert!(cut.ends_with("narrow the query]\n"));
        assert_eq!(capped("short".into()), "short");
    }

    #[test]
    fn a_feature_that_is_off_hides_its_tools_and_refuses_the_call() {
        let f = Fixture::new();
        f.write("tasks.base", "views:\n  - type: table\n    name: All\n");
        let names = |f: &Fixture| -> Vec<String> {
            f.request("tools/list", Value::Null)["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["name"].as_str().unwrap().to_string())
                .collect()
        };
        assert!(names(&f).contains(&"base_query".to_string()));
        std::fs::write(
            f.data.path().join("config"),
            "features.bases.enabled = false\n",
        )
        .unwrap();
        let after = names(&f);
        assert!(!after.contains(&"base_query".to_string()));
        assert!(!after.contains(&"bases".to_string()));
        assert!(after.contains(&"search".to_string()));
        let r = f.request(
            "tools/call",
            json!({"name": "base_query", "arguments": {"file": "tasks"}}),
        );
        assert_eq!(r["error"]["code"], INVALID_PARAMS);
    }

    /// ADR 2026-12-02: Python is nested under the agent, so no `run_python` tool is served while
    /// the agent is off, whatever Python's own switch says, and it comes back with the agent.
    #[test]
    fn a_nested_feature_serves_no_tools_while_its_parent_is_off() {
        let f = Fixture::new();
        let names = |f: &Fixture| -> Vec<String> {
            f.request("tools/list", Value::Null)["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["name"].as_str().unwrap().to_string())
                .collect()
        };
        assert!(names(&f).contains(&"run_python".to_string()));
        std::fs::write(
            f.data.path().join("config"),
            "features.agent.enabled = false\n",
        )
        .unwrap();
        let off = names(&f);
        assert!(!off.contains(&"run_python".to_string()));
        assert!(off.contains(&"search".to_string()));
        std::fs::write(
            f.data.path().join("config"),
            "features.agent.enabled = true\nfeatures.python.enabled = false\n",
        )
        .unwrap();
        assert!(!names(&f).contains(&"run_python".to_string()));
    }

    #[test]
    fn the_mcp_command_refuses_to_start_without_a_vault() {
        let f = Fixture::new();
        let env = f.env();
        let out = crate::cli::execute(
            &["vault=/no/such/folder".to_string(), "mcp".to_string()],
            f.vault.path(),
            &env,
        );
        assert_ne!(out.code, EXIT_OK);
        assert!(out.stdout.is_empty(), "stdout is for the protocol only");
        assert!(out.stderr.contains("cannot open vault"), "{}", out.stderr);
    }
}
