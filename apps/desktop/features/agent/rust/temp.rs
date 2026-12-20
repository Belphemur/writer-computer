//! The chat's temp storage as three tools of the agent (ADR 2026-12-18 "Give the agent its chat's
//! temp storage through Writer's own tools, never as a path"): `temp_list`, `temp_read` and
//! `temp_write`, declared once here and served on every backend by the registry (the in-process
//! server for Claude, the plugin for OpenCode, the `writer` command for a shell). The chat is the
//! caller, never an argument: the app resolves the storage of the chat the call runs as
//! (`ChatHandle::temp_root`) and `pysandbox::chat_tmp_files` does the rest, so a chat cannot name
//! another chat's storage at all. No card in any mode: it is Writer's own scratch space for this
//! chat. Nothing here logs a path, a name or content.
//!
//! The agent feature owns them: the storage lives and dies with the chat's session (the Session
//! makes it for every chat), so the tools are served while `agent` is live, whatever features nest
//! under it: no feature of the agent names `python` or `skills` here.

use crate::cli::args::Args;
use crate::cli::cmd_app::call_app;
use crate::cli::registry::{cmd, p, pvs, req, row, CommandSpec, Kind, NO_FLAGS, NO_FORMATS};
use crate::cli::{CliError, Ctx, Media};
use crate::ipc::{
    boxed, identity, Adapted, BoxFuture, Call, CommandDescriptor, ErrorCode, IpcCommand, IpcError,
    Origin, Rpc, ToolBinding, VaultRule,
};
use crate::pysandbox::chat_tmp_files::{self as files, Read};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;

const FEATURE: Option<&str> = Some("agent");

/// The socket command all three tools end in; the request's `tool` argument says which.
pub const TEMP: &str = "agent:temp";

const LIST: &str = "temp_list";
const READ: &str = "temp_read";
const WRITE: &str = "temp_write";

type Param = crate::cli::registry::ParamSpec;

const PATH_HELP: &str = "relative to the temp storage, like out/a.csv (a leading $TMPDIR/ is dropped); never an absolute path or ..";
const LIST_PARAMS: &[Param] = &[p(
    "path",
    "a folder of the storage, relative to it (default: its top)",
)];
const READ_PARAMS: &[Param] = &[
    req("path", PATH_HELP),
    p(
        "offset",
        "text only: the byte to start at (default 0); a page starts at a character boundary",
    ),
    p(
        "limit",
        "text only: the most bytes of a page (default 65536, most 196608); the answer says the file's size and the next offset",
    ),
];
const WRITE_PARAMS: &[Param] = &[
    req("path", PATH_HELP),
    pvs("text", "the file's text, taken as written (or give base64)"),
    p(
        "base64",
        "the file's bytes in base64, for a file that is not text (or give text)",
    ),
];

/// The arguments each tool forwards to the app: what a plugin call is bound to (`ToolBinding`).
const LIST_KEYS: &[&str] = &["path"];
const READ_KEYS: &[&str] = &["path", "offset", "limit"];
const WRITE_KEYS: &[&str] = &["path", "text", "base64"];

pub const TEMP_LIST: CommandSpec = CommandSpec {
    feature: FEATURE,
    agent_only: true,
    row: row(Kind::Search, "Listed temp files", "Listing temp files")
        .titled(&["path"])
        .counted("temp listing", "temp listings"),
    ..cmd!(
        LIST,
        "Agent",
        "List this chat's temp storage, the `$TMPDIR` of run_python and skill_run: the names, kinds, sizes and times of one folder, and how much of the 2 GiB the storage uses. It is deleted when the chat closes. No approval.",
        LIST_PARAMS,
        NO_FLAGS,
        NO_FORMATS,
        None,
        reads,
        temp_list
    )
};

pub const TEMP_READ: CommandSpec = CommandSpec {
    feature: FEATURE,
    agent_only: true,
    row: row(Kind::Read, "Read temp file", "Reading temp file")
        .titled(&["path"])
        .counted("temp file", "temp files"),
    ..cmd!(
        READ,
        "Agent",
        "Read a file of this chat's temp storage (the `$TMPDIR` of run_python and skill_run) as it is: text in pages of 64 KiB, or up to 192 KiB with limit (offset and limit are bytes; the answer says the file's size and where the next page starts), an image as an image up to 3.75 MiB (5 MiB as base64, the most a model takes), any other file as a resource up to 5 MiB. No approval.",
        READ_PARAMS,
        NO_FLAGS,
        NO_FORMATS,
        None,
        reads,
        temp_read
    )
};

pub const TEMP_WRITE: CommandSpec = CommandSpec {
    feature: FEATURE,
    agent_only: true,
    // a write for read-only roles and Plan mode, like the skill writes, but no backend card
    // and no app card either: the chat's own scratch space
    approves_in_app: true,
    row: row(Kind::Other, "Wrote temp file", "Writing temp file")
        .titled(&["path"])
        .counted("temp file", "temp files"),
    ..cmd!(
        WRITE,
        "Agent",
        "Write a file in this chat's temp storage (the `$TMPDIR` of run_python and skill_run): text, or base64 for bytes, up to 5 MiB (about 1 MiB of text or 700 KiB of base64 where the call goes over the socket, as a shell or a plugin does: the request line is the bound); created or replaced, parent folders made. It is deleted when the chat closes: anything to keep goes into the vault. No approval.",
        WRITE_PARAMS,
        NO_FLAGS,
        NO_FORMATS,
        None,
        writes,
        temp_write
    )
};

fn temp_list(ctx: &Ctx, args: &Args, _: &CommandSpec) -> Result<String, CliError> {
    ask(ctx, args, LIST, LIST_KEYS)
}

fn temp_read(ctx: &Ctx, args: &Args, _: &CommandSpec) -> Result<String, CliError> {
    ask(ctx, args, READ, READ_KEYS)
}

fn temp_write(ctx: &Ctx, args: &Args, _: &CommandSpec) -> Result<String, CliError> {
    ask(ctx, args, WRITE, WRITE_KEYS)
}

/// The tool's arguments to the app, the chat from the call (never from an argument), and the
/// answer as the tool's result: its text, and the image or bytes beside it where the route carries
/// them (`Ctx::push_media`).
fn ask(ctx: &Ctx, args: &Args, tool: &str, keys: &[&str]) -> Result<String, CliError> {
    let get = |key: &str| {
        keys.contains(&key)
            .then(|| args.get(key).map(str::to_string))
            .flatten()
    };
    let call = TempArgs {
        tool: tool.to_string(),
        path: get("path"),
        offset: get("offset"),
        limit: get("limit"),
        text: get("text"),
        base64: get("base64"),
    };
    let answer = match call_app(ctx, TEMP, Some(ctx.root()?), call) {
        Err(CliError::NotRunning) => return Err(CliError::fail("Writer is not running")),
        other => other?,
    };
    let text = answer["text"].as_str().unwrap_or_default().to_string();
    if answer["ok"] != json!(true) {
        return Err(CliError::fail(text));
    }
    for part in answer["media"].as_array().into_iter().flatten() {
        let field = |k: &str| part[k].as_str().unwrap_or_default().to_string();
        ctx.push_media(match part["kind"].as_str() {
            Some("image") => Media::Image {
                mime: field("mime"),
                base64: field("base64"),
            },
            _ => Media::Resource {
                uri: field("uri"),
                mime: field("mime"),
                base64: field("base64"),
            },
        });
    }
    Ok(text)
}

// ---- the app's side: the socket command ----------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TempArgs {
    pub tool: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub offset: Option<String>,
    #[serde(default)]
    pub limit: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub base64: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TempMedia {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TempReply {
    pub ok: bool,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<Vec<TempMedia>>,
}

pub struct AgentTempRpc;

impl Rpc for AgentTempRpc {
    type Args = TempArgs;
    type Reply = TempReply;

    fn name(&self) -> &'static str {
        TEMP
    }

    fn call(&self, call: Call, args: TempArgs) -> BoxFuture<'static, Result<TempReply, IpcError>> {
        boxed(async move {
            let value = temp(call, args).await?;
            serde_json::from_value(value)
                .map_err(|_| IpcError::new(ErrorCode::Internal, "could not encode the answer"))
        })
    }
}

static TEMP_RPC: Adapted<AgentTempRpc> = Adapted::new(
    AgentTempRpc,
    CommandDescriptor {
        vault: VaultRule::MustBeOpen,
        // a read or write of up to 5 MiB and one look at the storage's size
        timeout: Duration::from_secs(30),
        feature: Some("agent"),
        tools: &[
            binding(LIST, LIST_KEYS),
            binding(READ, READ_KEYS),
            binding(WRITE, WRITE_KEYS),
        ],
    },
);

pub static IPC: &[IpcCommand] = &[IpcCommand {
    endpoint: &TEMP_RPC,
}];

const fn binding(tool: &'static str, keys: &'static [&'static str]) -> ToolBinding {
    ToolBinding {
        tool,
        selector: Some(tool),
        keys,
        normalize: identity,
        canonical: None,
    }
}

/// An answer that is the tool's own refusal: one line, the call failed.
fn refused(text: impl Into<String>) -> Value {
    json!({ "ok": false, "text": text.into() })
}

/// The tool call as the chat it runs as: never an argument. A call that runs as no chat (no live
/// chat, a key that is not a chat's) is refused by [`Call::chat`] in one line.
async fn temp(call: Call, args: TempArgs) -> Result<Value, IpcError> {
    let chat = call.chat()?;
    let tool = args.tool;
    let Some(root) = chat.temp_root() else {
        return Ok(refused(files::NO_CHAT));
    };
    // an image and bytes ride the in-process route only: the socket's line is 1 MiB
    let carries_media = matches!(call.origin, Origin::InApp(_));
    let path = args.path.unwrap_or_default();
    let number = |key: &str, value: Option<String>| -> Result<Option<u64>, IpcError> {
        value
            .map(|t| {
                t.trim()
                    .parse::<u64>()
                    .map_err(|_| IpcError::invalid_args(format!("{key} must be a whole number")))
            })
            .transpose()
    };
    let offset = number("offset", args.offset)?;
    let limit = number("limit", args.limit)?;
    let text = args.text;
    let base64 = args.base64;
    let work = move || -> Value {
        match tool.as_str() {
            LIST => match files::list(&root, &path) {
                Ok(listing) => json!({ "ok": true, "text": render_list(&listing) }),
                Err(e) => refused(e),
            },
            READ => match files::read(&root, &path, offset, limit) {
                Ok(read) => render_read(&path, read, carries_media),
                Err(e) => refused(e),
            },
            WRITE => match bytes_to_write(text.as_deref(), base64.as_deref())
                .and_then(|bytes| files::write(&root, &path, &bytes))
            {
                Ok(done) => json!({ "ok": true, "text": render_written(&path, done) }),
                Err(e) => refused(e),
            },
            _ => refused("not a tool of the temp storage"),
        }
    };
    // a socket command's handler, which every one in `ipc` and the features does with tokio's own
    // `spawn_blocking` (`commands::blocking` is the Tauri commands' way and answers an `AppError`)
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| IpcError::new(ErrorCode::Internal, "the temp storage call failed"))
}

/// What a write puts in the file: `text` as it is, or the bytes `base64` says; exactly one.
fn bytes_to_write(text: Option<&str>, base64: Option<&str>) -> Result<Vec<u8>, String> {
    match (text, base64) {
        (Some(_), Some(_)) => Err("give text or base64, not both".into()),
        (None, None) => Err("give text, or base64 for bytes".into()),
        (Some(text), None) => Ok(text.as_bytes().to_vec()),
        (None, Some(b64)) => {
            let clean: String = b64.split_whitespace().collect();
            base64::engine::general_purpose::STANDARD
                .decode(clean)
                .map_err(|_| "base64 is not valid".into())
        }
    }
}

fn render_written(path: &str, done: files::Written) -> String {
    format!(
        "{} {} ({} bytes)",
        if done.replaced { "replaced" } else { "wrote" },
        files::relative(path).unwrap_or_default(),
        done.size
    )
}

/// A name for a model to read on a line: a control character (a newline would forge a line) is
/// shown as `?`.
fn plain(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

/// Room kept after the rows for the summary lines (the omitted count and the storage's use).
const LIST_TAIL_BYTES: usize = 1024;

/// One row per entry, then the summary. A row is added only while it and the summary still fit in
/// the tool's result (`MAX_RESULT_BYTES`, past which the route cuts the tail off and the summary
/// with it), and every entry not shown, cut by this or by the listing's own bound, is counted.
fn render_list(listing: &files::Listing) -> String {
    let room = crate::cli::mcp::MAX_RESULT_BYTES - LIST_TAIL_BYTES;
    let mut out = String::new();
    let mut shown = 0;
    for item in &listing.items {
        let time = crate::bases::datetime::iso_string(item.modified.saturating_mul(1000), true);
        let row = format!(
            "{}\t{}\t{time}Z\t{}{}\n",
            item.kind.word(),
            item.size,
            plain(&item.name),
            if item.kind == files::Kind::Folder {
                "/"
            } else {
                ""
            }
        );
        if out.len() + row.len() > room {
            break;
        }
        out.push_str(&row);
        shown += 1;
    }
    if listing.items.is_empty() {
        out.push_str("(empty)\n");
    }
    let more = listing.more + (listing.items.len() - shown);
    if more > 0 {
        out.push_str(&format!(
            "[{more} more entries not shown{}]\n",
            if listing.unread { " (at least)" } else { "" }
        ));
    } else if listing.unread {
        out.push_str("[this folder could not be listed in full]\n");
    }
    if let Some(used) = listing.used {
        out.push_str(&format!(
            "[the storage uses {}{} of {} bytes]\n",
            if used.complete { "" } else { "at least " },
            used.bytes,
            listing.cap
        ));
    }
    out
}

/// A file as the tool's answer: its text, or a line about it with the image or bytes beside it
/// where the route carries them (`media`), else a line that says they are not shown.
fn render_read(path: &str, read: Read, carries_media: bool) -> Value {
    let name = files::relative(path).unwrap_or_default();
    match read {
        Read::Text(page) => {
            let mut text = page.text;
            if page.offset > 0 || page.next.is_some() {
                let end = page.end;
                if !text.ends_with('\n') {
                    text.push('\n');
                }
                text.push_str(&match page.next {
                    Some(next) => format!(
                        "[bytes {}-{end} of {}; the next page starts at offset {next}]\n",
                        page.offset, page.total
                    ),
                    None => format!(
                        "[bytes {}-{end} of {}; the end of the file]\n",
                        page.offset, page.total
                    ),
                });
            }
            json!({ "ok": true, "text": text })
        }
        Read::Image { mime, bytes } | Read::Binary { mime, bytes } if !carries_media => json!({
            "ok": true,
            "text": format!(
                "{name}: {mime}, {} bytes: this route carries text only, so the file is not shown; a run_python script can read it from $TMPDIR and print what you need",
                bytes.len()
            ),
        }),
        Read::Image { mime, bytes } => json!({
            "ok": true,
            "text": format!("{name}: {mime}, {} bytes", bytes.len()),
            "media": [{ "kind": "image", "mime": mime, "base64": encode(&bytes) }],
        }),
        Read::Binary { mime, bytes } => json!({
            "ok": true,
            "text": format!("{name}: {mime}, {} bytes, as a resource", bytes.len()),
            "media": [{
                "kind": "resource",
                "uri": resource_uri(&name),
                "mime": mime,
                "base64": encode(&bytes),
            }],
        }),
    }
}

fn encode(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// A name for the resource: the storage-relative path as a URI, never a real path (percent-encoded
/// by the one encoder of the sandbox's secrets, `/` kept).
fn resource_uri(name: &str) -> String {
    format!(
        "temp:///{}",
        crate::pysandbox::secrets::percent(name.as_bytes(), true, false, true)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::Env;
    use crate::ipc::registry::Vault;
    use crate::ipc::{
        Approval, BoxFuture, ChatHandle, Host, InAppCaller, Registry, RunApproval, SecretRow,
    };
    use crate::pysandbox::chat_tmp::{ChatTemp, TMPDIR_NAME};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[test]
    fn the_three_tools_are_agent_only_and_the_registry_says_what_each_is() {
        let all = [TEMP_LIST, TEMP_READ, TEMP_WRITE];
        let by = |n: &str| all.iter().find(|c| c.name == n).unwrap();
        for c in &all {
            assert_eq!(c.feature, Some("agent"), "{}", c.name);
            assert!(
                c.agent_only,
                "{}: a tool of a chat, not a shell command",
                c.name
            );
            assert!(
                c.asks_when.is_empty() && !c.destructive,
                "{}: no card",
                c.name
            );
            // served while `agent` is live, whatever nests under it: no gate names a feature
            assert!(c.gate.is_none(), "{}", c.name);
        }
        // reads for every role; the write is the app's own (no backend card) and a write for
        // read-only roles and Plan, like the skill writes
        for n in [LIST, READ] {
            assert!(!by(n).writes && !by(n).approves_in_app, "{n}");
        }
        assert!(by(WRITE).writes && by(WRITE).approves_in_app);
        // no argument names a chat, a root or a folder of the machine
        for c in &all {
            for param in c.params {
                assert!(
                    !["chat", "chat_id", "root", "dir", "folder"].contains(&param.name),
                    "{}: {}",
                    c.name,
                    param.name
                );
            }
        }
        // each tool forwards exactly its own parameters, and is bound once to the one command
        for (name, keys) in [(LIST, LIST_KEYS), (READ, READ_KEYS), (WRITE, WRITE_KEYS)] {
            let declared: Vec<&str> = by(name).params.iter().map(|p| p.name).collect();
            assert_eq!(declared, keys, "{name}");
        }
        assert_eq!(IPC.len(), 1);
        assert_eq!(IPC[0].name(), TEMP);
        assert_eq!(IPC[0].tools.len(), 3);
    }

    /// The mode by role table, from the registry's own predicates (no per-tool branch anywhere):
    /// every role and mode lists and reads with no card; the main agent writes with no card; a
    /// read-only role and Plan never get the write (nothing asks, it is simply not offered).
    #[test]
    fn no_mode_asks_for_the_tools_and_only_the_write_is_held_back_from_read_only_roles_and_plan() {
        use crate::agent::tool_table::is_plan_tool;
        use crate::cli::mcp::{app_approved_tools, tools};
        let spec = |n: &str| tools().into_iter().find(|t| t.name == n).unwrap();
        // the backends allow a tool without a prompt by `read_rules` over `tools()` (every role)
        // and over `app_approved_tools()` (the main agent only)
        let every_role: Vec<String> = tools()
            .iter()
            .filter(|t| !t.writes)
            .map(|t| t.name.clone())
            .collect();
        let main_agent: Vec<String> = app_approved_tools()
            .iter()
            .map(|t| t.name.clone())
            .collect();
        for n in [LIST, READ] {
            assert!(every_role.contains(&n.to_string()), "{n}: read-only roles");
            assert!(is_plan_tool(&spec(n)), "{n}: Plan");
        }
        assert!(!every_role.contains(&WRITE.to_string()));
        assert!(
            main_agent.contains(&WRITE.to_string()),
            "the main agent writes unasked"
        );
        assert!(!is_plan_tool(&spec(WRITE)), "Plan does not offer the write");
        // and no tool asks: `backend_asks` is false whatever the arguments
        for n in [LIST, READ, WRITE] {
            assert!(
                !spec(n).backend_asks(Some(&json!({"path": "a", "text": "b"}))),
                "{n}"
            );
        }
    }

    #[test]
    fn one_page_of_text_and_its_lines_fit_the_result_a_route_keeps() {
        // checked when it compiles: a page must not be cut a second time by the tool result's cap
        const { assert!(files::MAX_TEXT_BYTES + 1024 <= crate::cli::mcp::MAX_RESULT_BYTES) };
        assert!(READ_PARAMS[2]
            .desc
            .contains(&files::MAX_TEXT_BYTES.to_string()));
    }

    #[test]
    fn a_page_prints_the_byte_where_it_ends_not_the_length_of_its_text() {
        // a byte that is not UTF-8 becomes a 3-byte replacement character in the text: the range
        // is the file's, taken from the page's own `end`
        let page = files::Page {
            text: "a\u{fffd}b".into(),
            offset: 10,
            end: 13,
            total: 100,
            next: Some(13),
        };
        assert_eq!(page.text.len(), 5);
        let said = render_read("a", Read::Text(page), true);
        assert!(said["text"]
            .as_str()
            .unwrap()
            .contains("[bytes 10-13 of 100;"));
    }

    /// Each limit a tool's text names is the constant that enforces it, in the unit the text uses.
    #[test]
    fn every_limit_named_in_the_three_descriptions_is_the_constant_that_enforces_it() {
        use crate::pysandbox::chat_tmp::CAP_BYTES;
        let help = |c: &CommandSpec| c.summary.to_string();
        let kib = |n: usize| format!("{} KiB", n >> 10);
        let mib = |n: u64| format!("{} MiB", n >> 20);
        let (list, read, write) = (help(&TEMP_LIST), help(&TEMP_READ), help(&TEMP_WRITE));
        assert!(list.contains(&format!("{} GiB", CAP_BYTES >> 30)), "{list}");
        assert!(read.contains(&kib(files::DEFAULT_TEXT_BYTES)), "{read}");
        assert!(read.contains(&kib(files::MAX_TEXT_BYTES)), "{read}");
        assert!(read.contains(&mib(files::MAX_BINARY_BYTES)), "{read}");
        // 3.75 MiB: what makes 5 MiB as base64
        let image = files::MAX_IMAGE_BYTES;
        assert_eq!(image * 4 / 3, files::MAX_BINARY_BYTES);
        assert!(
            read.contains(&format!("{} MiB", image as f64 / (1u64 << 20) as f64)),
            "{read}"
        );
        assert!(write.contains(&mib(files::MAX_BINARY_BYTES)), "{write}");
        let limit = READ_PARAMS[2].desc;
        assert!(limit.contains(&format!("default {}", files::DEFAULT_TEXT_BYTES)));
        assert!(limit.contains(&format!("most {}", files::MAX_TEXT_BYTES)));
    }

    #[test]
    fn a_resource_uri_names_the_relative_path_only() {
        assert_eq!(resource_uri("out/a b.bin"), "temp:///out/a%20b.bin");
        assert!(!resource_uri("x").contains(TMPDIR_NAME));
    }

    #[test]
    fn a_write_takes_text_or_base64_and_one_of_them() {
        assert_eq!(bytes_to_write(Some("é"), None).unwrap(), "é".as_bytes());
        assert_eq!(bytes_to_write(None, Some("AAEC\n")).unwrap(), [0, 1, 2]);
        assert!(bytes_to_write(Some("a"), Some("AA==")).is_err());
        assert!(bytes_to_write(None, None).is_err());
        assert!(bytes_to_write(None, Some("not base64!")).is_err());
    }

    #[test]
    fn a_page_says_where_the_next_one_starts_and_a_route_that_cannot_carry_a_file_says_what_it_is()
    {
        let page = |next| files::Page {
            text: "abc".into(),
            offset: 10,
            end: 13,
            total: 100,
            next,
        };
        let said = render_read("$TMPDIR/a.txt", Read::Text(page(Some(13))), true);
        assert!(said["text"]
            .as_str()
            .unwrap()
            .contains("next page starts at offset 13"));
        let said = render_read("a.txt", Read::Text(page(None)), true);
        assert!(said["text"]
            .as_str()
            .unwrap()
            .contains("the end of the file"));
        // a whole small file is given as it is, with no line of ours
        let whole = files::Page {
            text: "x\n".into(),
            offset: 0,
            end: 2,
            total: 2,
            next: None,
        };
        assert_eq!(render_read("a", Read::Text(whole), true)["text"], "x\n");
        let image = Read::Image {
            mime: "image/png".into(),
            bytes: vec![1, 2, 3],
        };
        let carried = render_read("p.png", image.clone(), true);
        assert_eq!(carried["media"][0]["kind"], "image");
        assert_eq!(carried["media"][0]["base64"], "AQID");
        let degraded = render_read("p.png", image, false);
        assert!(degraded["media"].is_null());
        let line = degraded["text"].as_str().unwrap();
        assert!(
            line.contains("image/png") && line.contains("3 bytes"),
            "{line}"
        );
        let blob = render_read(
            "d.bin",
            Read::Binary {
                mime: "application/pdf".into(),
                bytes: vec![0],
            },
            true,
        );
        assert_eq!(blob["media"][0]["kind"], "resource");
        assert_eq!(blob["media"][0]["uri"], "temp:///d.bin");
    }

    #[test]
    fn a_listing_reads_one_entry_a_line_and_a_name_cannot_forge_a_line() {
        let listing = files::Listing {
            items: vec![
                files::Item {
                    name: "a\nfile\t1".into(),
                    kind: files::Kind::File,
                    size: 7,
                    modified: 1_700_000_000,
                },
                files::Item {
                    name: "out".into(),
                    kind: files::Kind::Folder,
                    size: 64,
                    modified: 1_700_000_000,
                },
            ],
            more: 3,
            unread: false,
            used: Some(crate::pysandbox::chat_tmp::Used {
                bytes: 4096,
                complete: true,
            }),
            cap: 2 << 30,
        };
        let text = render_list(&listing);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "file\t7\t2023-11-14T22:13:20Z\ta?file?1");
        assert_eq!(lines[1], "folder\t64\t2023-11-14T22:13:20Z\tout/");
        assert_eq!(lines[2], "[3 more entries not shown]");
        assert_eq!(lines[3], "[the storage uses 4096 of 2147483648 bytes]");
        assert_eq!(
            render_list(&files::Listing {
                items: vec![],
                more: 0,
                unread: false,
                used: None,
                cap: 1
            }),
            "(empty)\n"
        );
    }

    /// A folder of a thousand long names cannot pass the tool's result cap, which would cut the
    /// tail and the summary off: rows stop in time, the summary stays, every unshown entry counts.
    #[test]
    fn a_listing_of_long_names_stays_within_the_result_cap_and_counts_what_it_leaves_out() {
        let items: Vec<files::Item> = (0..files::MAX_LISTED)
            .map(|i| files::Item {
                name: format!("{i:04}{}", "n".repeat(250)),
                kind: files::Kind::File,
                size: 1,
                modified: 1_700_000_000,
            })
            .collect();
        let listing = files::Listing {
            items,
            more: 7,
            unread: false,
            used: Some(crate::pysandbox::chat_tmp::Used {
                bytes: 4096,
                complete: true,
            }),
            cap: 2 << 30,
        };
        let text = render_list(&listing);
        assert!(
            text.len() <= crate::cli::mcp::MAX_RESULT_BYTES,
            "{}",
            text.len()
        );
        let rows = text.lines().filter(|l| l.starts_with("file\t")).count();
        assert!(rows > 500 && rows < files::MAX_LISTED, "{rows}");
        let last: Vec<&str> = text.lines().rev().take(2).collect();
        assert_eq!(last[0], "[the storage uses 4096 of 2147483648 bytes]");
        let omitted = files::MAX_LISTED - rows + 7;
        assert_eq!(last[1], format!("[{omitted} more entries not shown]"));
    }

    // ---- the app's side, as the in-process route calls it --------------------------------------

    /// A chat of a vault, with the storage `temp` (or none) and a count of the cards it was asked
    /// to open: every one of them is a failure here.
    struct FakeChat {
        id: &'static str,
        root: PathBuf,
        temp: Option<crate::pysandbox::chat_tmp::TempRoot>,
        cards: AtomicUsize,
    }

    impl ChatHandle for FakeChat {
        fn id(&self) -> String {
            self.id.into()
        }
        fn project(&self) -> PathBuf {
            self.root.clone()
        }
        fn root(&self) -> PathBuf {
            self.root.clone()
        }
        fn temp_root(&self) -> Option<crate::pysandbox::chat_tmp::TempRoot> {
            self.temp.clone()
        }
        fn approve_run(&self, _: &RunApproval) -> Result<Approval, String> {
            self.cards.fetch_add(1, Ordering::SeqCst);
            Err("a card".into())
        }
        fn ask_secrets(&self, _: &[SecretRow]) -> Result<crate::ipc::CardWaiter, String> {
            self.cards.fetch_add(1, Ordering::SeqCst);
            Err("a card".into())
        }
        fn wait_card(&self, _: &str, _: &str, _: Option<String>) -> crate::ipc::CardWaiter {
            self.cards.fetch_add(1, Ordering::SeqCst);
            crate::ipc::CardWaiter::answered(crate::ipc::CardAnswer::Approved)
        }
        fn count_secret_prompt(&self) -> Result<(), String> {
            self.cards.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    struct FakeHost {
        vault: PathBuf,
        chats: Vec<Arc<FakeChat>>,
        live: Vec<&'static str>,
    }

    impl Host for FakeHost {
        fn app_version(&self) -> String {
            "test".into()
        }
        fn open_vaults(&self) -> Vec<PathBuf> {
            vec![self.vault.clone()]
        }
        fn feature_live(&self, id: &str) -> bool {
            self.live.contains(&id)
        }
        fn command_panicked(&self, _: Option<&'static str>) {}
        fn open_vault_window<'a>(
            &'a self,
            _: &'a Path,
            _: bool,
        ) -> BoxFuture<'a, Result<(), crate::ipc::IpcError>> {
            Box::pin(async { Ok(()) })
        }
        fn ask_window<'a>(
            &'a self,
            _: &'a Path,
            _: &'a str,
            _: Value,
        ) -> BoxFuture<'a, Result<Value, crate::ipc::IpcError>> {
            Box::pin(async { Err(IpcError::new(ErrorCode::Internal, "no window")) })
        }
        fn chat(&self, id: &str) -> Option<Arc<dyn ChatHandle>> {
            self.chats
                .iter()
                .find(|c| c.id == id)
                .map(|c| Arc::clone(c) as Arc<dyn ChatHandle>)
        }
    }

    /// Two chats of one vault with their own storage, one of no storage, and the app's in-process
    /// route to the tools (the dispatcher and the call's `Env`, as the agent's tools are served).
    struct Rig {
        _data: tempfile::TempDir,
        _vault: tempfile::TempDir,
        vault: PathBuf,
        data: PathBuf,
        host: Arc<FakeHost>,
        rt: tokio::runtime::Runtime,
        temps: Vec<ChatTemp>,
    }

    impl Rig {
        fn new(live: &[&'static str]) -> Rig {
            let (data, vault) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let (data_dir, vault_dir) = (
                data.path().canonicalize().unwrap(),
                vault.path().canonicalize().unwrap(),
            );
            let temps = vec![
                ChatTemp::make(&data_dir).unwrap(),
                ChatTemp::make(&data_dir).unwrap(),
            ];
            let chat = |id, temp: Option<&ChatTemp>| {
                Arc::new(FakeChat {
                    id,
                    root: vault_dir.clone(),
                    temp: temp.map(|t| t.root().clone()),
                    cards: AtomicUsize::new(0),
                })
            };
            let host = Arc::new(FakeHost {
                vault: vault_dir.clone(),
                chats: vec![
                    chat("chat-a", Some(&temps[0])),
                    chat("chat-b", Some(&temps[1])),
                    chat("chat-none", None),
                ],
                live: live.to_vec(),
            });
            Rig {
                _data: data,
                _vault: vault,
                vault: vault_dir,
                data: data_dir,
                host,
                rt: tokio::runtime::Builder::new_multi_thread()
                    .enable_all()
                    .worker_threads(1)
                    .build()
                    .unwrap(),
                temps,
            }
        }

        fn env(&self, chat: &str) -> Env {
            let link = crate::ipc::server::DirectLink {
                dispatcher: Arc::new(crate::ipc::server::Dispatcher::new(
                    Registry::new(IPC.iter()),
                    self.host.clone(),
                )),
                runtime: self.rt.handle().clone(),
                caller: InAppCaller {
                    chat: chat.into(),
                    tool_call: None,
                },
                alive: Arc::new(|| true),
            };
            Env::for_chat(
                self.data.clone(),
                chat,
                crate::features::scope::Spawner::detached(),
                Arc::new(link),
            )
        }

        /// A `tools/call` as the chat's in-process server answers it: the whole `result`.
        fn call(&self, chat: &str, tool: &str, arguments: Value) -> Value {
            let message = json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": tool, "arguments": arguments }
            });
            let reply = crate::cli::mcp::handle_in_band(
                &message,
                &self.vault,
                &self.env(chat),
                self.vault.to_str().unwrap(),
            )
            .expect("a request is answered");
            reply["result"].clone()
        }

        fn cards(&self) -> usize {
            self.host
                .chats
                .iter()
                .map(|c| c.cards.load(Ordering::SeqCst))
                .sum()
        }
    }

    fn said(result: &Value) -> String {
        result["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    }

    #[test]
    fn a_chat_writes_lists_and_reads_its_storage_and_no_card_is_ever_raised() {
        let rig = Rig::new(&["agent", "python", "skills"]);
        let wrote = rig.call(
            "chat-a",
            "temp_write",
            json!({"path": "out/a.csv", "text": "x,y\n1,2\n"}),
        );
        assert_eq!(wrote["isError"], false, "{wrote}");
        assert_eq!(said(&wrote), "wrote out/a.csv (8 bytes)");
        // the file is where a run's `$TMPDIR` is
        assert_eq!(
            std::fs::read_to_string(rig.temps[0].path().join("out/a.csv")).unwrap(),
            "x,y\n1,2\n"
        );
        let listed = rig.call("chat-a", "temp_list", json!({}));
        assert!(said(&listed).contains("folder\t"), "{}", said(&listed));
        assert!(said(&listed).contains("out/"));
        let read = rig.call("chat-a", "temp_read", json!({"path": "$TMPDIR/out/a.csv"}));
        assert_eq!(
            (read["isError"].clone(), said(&read)),
            (json!(false), "x,y\n1,2\n".to_string())
        );
        // an image comes as an image block, bytes as a resource with a blob, beside a line
        let png = [
            &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a][..],
            &[3u8; 16],
        ]
        .concat();
        let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
        rig.call(
            "chat-a",
            "temp_write",
            json!({"path": "p.png", "base64": b64(&png)}),
        );
        let image = rig.call("chat-a", "temp_read", json!({"path": "p.png"}));
        assert_eq!(image["content"][1]["type"], "image");
        assert_eq!(image["content"][1]["mimeType"], "image/png");
        assert_eq!(image["content"][1]["data"], b64(&png));
        let blob_bytes = [0u8, 1, 2, 255];
        rig.call(
            "chat-a",
            "temp_write",
            json!({"path": "d.bin", "base64": b64(&blob_bytes)}),
        );
        let blob = rig.call("chat-a", "temp_read", json!({"path": "d.bin"}));
        assert_eq!(blob["content"][1]["type"], "resource");
        assert_eq!(blob["content"][1]["resource"]["blob"], b64(&blob_bytes));
        assert_eq!(
            blob["content"][1]["resource"]["mimeType"],
            "application/octet-stream"
        );
        // one line of refusal, the call failed
        let bad = rig.call("chat-a", "temp_read", json!({"path": "../x"}));
        assert_eq!(bad["isError"], true);
        assert!(
            !said(&bad).contains('\n') || said(&bad).trim_end().lines().count() == 1,
            "{}",
            said(&bad)
        );
        // none of it raised a card, whatever the backend's mode
        assert_eq!(rig.cards(), 0);
    }

    #[test]
    fn a_call_as_chat_a_cannot_list_read_or_write_chat_bs_storage_and_no_argument_can_name_it() {
        let rig = Rig::new(&["agent", "python", "skills"]);
        rig.call(
            "chat-b",
            "temp_write",
            json!({"path": "theirs.txt", "text": "B's"}),
        );
        rig.call(
            "chat-a",
            "temp_write",
            json!({"path": "mine.txt", "text": "A's"}),
        );
        // chat A sees its own only
        let listed = said(&rig.call("chat-a", "temp_list", json!({})));
        assert!(
            listed.contains("mine.txt") && !listed.contains("theirs.txt"),
            "{listed}"
        );
        // B's file by name, B's real path, a climb to it: none reads
        let read = |path: &str| rig.call("chat-a", "temp_read", json!({ "path": path }));
        assert_eq!(read("theirs.txt")["isError"], true);
        let theirs = rig.temps[1].path().join("theirs.txt");
        assert_eq!(read(theirs.to_str().unwrap())["isError"], true);
        let climb = format!(
            "../{}/theirs.txt",
            rig.temps[1].path().file_name().unwrap().to_string_lossy()
        );
        assert_eq!(read(&climb)["isError"], true);
        // a write by A never lands in B's storage
        rig.call(
            "chat-a",
            "temp_write",
            json!({"path": climb, "text": "overwritten"}),
        );
        rig.call(
            "chat-a",
            "temp_write",
            json!({"path": theirs.to_str().unwrap(), "text": "overwritten"}),
        );
        assert_eq!(std::fs::read_to_string(&theirs).unwrap(), "B's");
        assert!(!rig.temps[1].path().join("mine.txt").exists());
        // and no argument names a chat or a root: the registry has none, the app refuses one
        for extra in ["chat", "chat_id", "root", "dir"] {
            let r = rig.call("chat-a", "temp_list", json!({ extra: "chat-b" }));
            assert_eq!(r["isError"], true, "{extra}: {r}");
        }
        // and a call that names another chat among its arguments is still the chat whose channel
        // carried it (the in-process route has no argument to trust)
        let raw = rig
            .rt
            .block_on(async {
                let call = crate::ipc::Call {
                    host: rig.host.clone(),
                    vault: Some(Vault {
                        root: rig.vault.clone(),
                        open: true,
                    }),
                    routing: crate::ipc::protocol::Routing {
                        chat: Some("chat-b".into()),
                        ..Default::default()
                    },
                    args: crate::ipc::protocol::to_wire(&json!({"tool": "temp_list"})).unwrap(),
                    command: IPC[0].endpoint,
                    origin: Origin::InApp(InAppCaller {
                        chat: "chat-a".into(),
                        tool_call: None,
                    }),
                };
                temp(
                    call,
                    TempArgs {
                        tool: LIST.into(),
                        path: None,
                        offset: None,
                        limit: None,
                        text: None,
                        base64: None,
                    },
                )
                .await
            })
            .unwrap();
        let listed = raw["text"].as_str().unwrap();
        assert!(
            listed.contains("mine.txt") && !listed.contains("theirs.txt"),
            "{listed}"
        );
        assert_eq!(rig.cards(), 0);
    }

    #[test]
    fn a_call_that_runs_as_no_chat_or_a_chat_with_no_storage_is_refused_in_one_line() {
        let rig = Rig::new(&["agent", "python", "skills"]);
        let none = rig.call("chat-none", "temp_list", json!({}));
        assert_eq!(none["isError"], true);
        assert_eq!(said(&none), files::NO_CHAT);
        // a chat that is not live is no chat
        let ghost = rig.call("chat-ghost", "temp_read", json!({"path": "a"}));
        assert_eq!(ghost["isError"], true);
        assert!(
            said(&ghost).contains("no running agent"),
            "{}",
            said(&ghost)
        );
        assert!(!said(&ghost).contains('\n'));
        // a terminal: the registry says it is a tool of a chat
        let spec = [TEMP_LIST, TEMP_READ, TEMP_WRITE];
        assert!(spec.iter().all(|c| c.agent_only));
    }

    #[test]
    fn the_tools_are_served_while_the_agent_is_live_with_no_other_feature() {
        // the storage is made for every chat, so no feature nested under the agent gates it
        let rig = Rig::new(&["agent"]);
        let r = rig.call("chat-a", "temp_list", json!({}));
        assert_eq!(r["isError"], false, "{r}");
        let r = rig.call("chat-a", "temp_write", json!({"path": "a", "text": "x"}));
        assert_eq!(r["isError"], false, "{r}");
    }

    #[test]
    fn the_tools_are_in_the_tool_list_of_the_chats_server_with_their_descriptions() {
        let rig = Rig::new(&["agent", "python", "skills"]);
        let reply = crate::cli::mcp::handle_in_band(
            &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
            &rig.vault,
            &rig.env("chat-a"),
            rig.vault.to_str().unwrap(),
        )
        .unwrap();
        let tools = reply["result"]["tools"].as_array().unwrap().clone();
        for name in [LIST, READ, WRITE] {
            let t = tools
                .iter()
                .find(|t| t["name"] == name)
                .unwrap_or_else(|| panic!("{name}"));
            assert!(t["description"].as_str().unwrap().contains("$TMPDIR"));
            let props = t["inputSchema"]["properties"].as_object().unwrap();
            assert!(props
                .keys()
                .all(|k| ["path", "offset", "limit", "text", "base64"].contains(&k.as_str())));
        }
    }
}
