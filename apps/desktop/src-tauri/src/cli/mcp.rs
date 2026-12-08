//! `writer mcp`: the command registry served as MCP tools over stdio (ADR 2026-11-19, spec
//! `SPECs/writer-cli-spec.md` "MCP server"). Hand-written JSON-RPC 2.0, newline-delimited, for the
//! subset a client needs: `initialize`, `notifications/initialized`, `tools/list`, `tools/call`,
//! `ping`. No SDK, no second implementation: the tools are derived from [`registry::commands`]
//! and a call runs [`execute_invocation`], the same validation, feature gate and handler as the
//! command line.
//!
//! Privacy: nothing here logs arguments or results; a rejected message is logged by size only.

use super::args::{Args, Invocation};
use super::registry::{self, CommandSpec};
use super::{execute_invocation, feature_off, CliError, Ctx, Env, EXIT_OK};
use serde_json::{json, Map, Value};
use std::io::{BufRead, Write};
use std::path::Path;

/// The server's name in the client's config. How a tool is named to the model is the backend
/// adapter's business (`agent::mcp_wiring::ToolsAdapter`), never decided here.
pub const SERVER_NAME: &str = "writer";
/// Commands that are not tools: meta commands, the server itself, the one that rewrites the
/// agent's own skill files and the one that prints where Writer keeps its skill bundle.
const EXCLUDED: &[&str] = &[
    "help",
    "version",
    "mcp",
    "tool",
    "skills:sync",
    "skills:bundle",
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
const MAX_RESULT_BYTES: usize = 200 * 1024;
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
        })
}

/// Is this command served as a tool at all (feature switches aside)?
pub fn is_tool(spec: &CommandSpec) -> bool {
    !EXCLUDED.contains(&spec.name)
}

/// The commands served as tools right now: the registry minus [`EXCLUDED`] and minus the commands
/// of a feature whose switch is off.
pub fn tool_specs(env: &Env) -> Vec<&'static CommandSpec> {
    // a server whose backend serves the chat-bound tools itself leaves them out
    let native = env.mcp.get().is_some_and(|m| m.native_chat_bound);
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
pub fn input_schema(spec: &CommandSpec) -> Value {
    let mut properties = Map::new();
    let mut required = Vec::new();
    for p in spec.params {
        let mut prop = string_property(p.desc);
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
    let schema = input_schema(spec);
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
    let inv = match invocation_for(spec, vault, arguments) {
        Ok(inv) => inv,
        Err(e) => return error(format!("{}: {e}", spec.name)),
    };
    let out = execute_invocation(&inv, cwd, env);
    if out.code != EXIT_OK {
        let text = out.stderr.trim().trim_start_matches("writer: ").to_string();
        return error(capped(if text.is_empty() { out.stdout } else { text }));
    }
    let mut content = vec![text_content(capped(out.stdout))];
    if !out.stderr.trim().is_empty() {
        content.push(text_content(capped(out.stderr)));
    }
    json!({ "content": content, "isError": false })
}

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
        "tools/list" => Ok(json!({
            "tools": tool_specs(env).into_iter().map(|s| tool_json(s, env)).collect::<Vec<_>>()
        })),
        "tools/call" => tools_call(params, cwd, env, vault),
        m if m.starts_with("notifications/") => return None,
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
    guidance_text_of(&crate::features::registry::<tauri::Wry>(), env)
}

fn guidance_text_of(
    features: &[&'static dyn crate::features::Feature<tauri::Wry>],
    env: &Env,
) -> Option<String> {
    let dir = env.data_dir().ok()?;
    crate::features::guidance::collect(features, &dir, &mcp_finder()).text()
}

/// Looks a program up over this process's own PATH (and the well-known install folders), never
/// the user's login shell: nothing here can start one, whatever the process-wide caches hold.
pub(crate) fn mcp_finder() -> impl Fn(&str) -> Option<std::path::PathBuf> {
    mcp_finder_over(
        &crate::plugin_env::app_path(),
        crate::plugin_env::home_dir().as_deref(),
    )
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
        "serverInfo": { "name": SERVER_NAME, "version": crate::writer_cli::VERSION },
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
    let spec = tool_specs(env)
        .into_iter()
        .find(|c| tool_name(c) == name)
        .ok_or_else(|| (INVALID_PARAMS, format!("unknown tool: {name}")))?;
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
    let spec = chat_bound_tool_specs(ctx.env)
        .into_iter()
        .find(|c| tool_name(c) == name)
        .ok_or_else(|| CliError::fail(format!("{name} is not a tool of the agent's plugin")))?;
    let arguments = match args.get("arguments").map(serde_json::from_str::<Value>) {
        None => Map::new(),
        Some(Ok(Value::Object(m))) => m,
        Some(_) => return Err(CliError::Usage("arguments must be a JSON object".into())),
    };
    // the app recomputes what this call is from the request itself (D6): it sends only the id
    let _ = ctx
        .env
        .mcp
        .set(super::AgentCall::from_process(Some(session.to_string())).with_call(call));
    let vault = ctx.root()?.to_string_lossy().into_owned();
    let result = call_result(spec, &arguments, ctx.cwd(), ctx.env, &vault);
    let text = result["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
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
            f
        }

        fn write(&self, rel: &str, content: &str) {
            let p = self.vault.path().join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, content).unwrap();
        }

        fn env(&self) -> Env {
            Env {
                app_data_dir: Some(self.data.path().to_path_buf()),
                clipboard: Box::new(crate::cli::SystemClipboard),
                utc_offset_minutes: 0,
                launcher: Box::new(crate::writer_cli::SystemLauncher),
                launch_wait: std::time::Duration::ZERO,
                read_stdin: || Ok(String::new()),
                mcp: std::sync::OnceLock::new(),
            }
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

    impl crate::features::Feature<tauri::Wry> for Voice {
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
        use std::os::unix::fs::PermissionsExt;
        let on_path = TempDir::new().unwrap();
        let elsewhere = TempDir::new().unwrap();
        for dir in [&on_path, &elsewhere] {
            let tool = dir.path().join("writer-fake-tool");
            std::fs::write(&tool, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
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
                .params
                .iter()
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
                .params
                .iter()
                .filter(|p| p.required)
                .map(|p| p.name)
                .collect();
            assert_eq!(required, want_required, "{}", spec.name);
            for p in spec.params {
                assert_eq!(props[p.name]["type"], "string");
                assert_eq!(props[p.name]["description"], p.desc);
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
        assert!(hidden.trim().is_empty(), "{hidden}");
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
