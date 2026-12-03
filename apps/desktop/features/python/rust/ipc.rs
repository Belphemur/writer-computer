//! What `writer mcp` asks the running app for, over the CLI-to-app socket (ADR 2026-12-02 and its
//! second addendum, ADR 2026-11-30 addendum 2026-12-03): an online run, with secrets or without,
//! runs HERE, in the app, and only its scrubbed
//! report goes back. The app checks the grants, stages the files, computes the call's digest itself
//! over what it staged, asks the user (a Writer card, whatever the backend's permission mode),
//! reads the Keychain and runs the sandbox. No command of this socket returns a secret value to
//! its caller, whoever holds the socket's token: the values exist only inside the run. Logs and
//! errors carry names and counts, never a value.

use crate::agent::api::{SkillScriptAnswer, SkillScriptAsk, SKILL_SCRIPT};
use crate::ipc::{
    boxed, identity, Call, ErrorCode, IpcCommand, IpcError, RunApproval, ToolBinding, VaultRule,
};
use crate::pysandbox::app_run;
use crate::pysandbox::secrets::{self as engine, Approver, Denied, RunCall, SecretPairs};
use serde_json::{json, Value};
use std::sync::Arc;

/// Runs an online call (it names secrets or not) and answers `{ "ok": bool, "text": report }`.
pub const RUN_ONLINE: &str = "python:run_online";

pub const LIST: &str = "python:list_secrets";
pub const ASK: &str = "python:ask_user_for_secret";

/// The arguments of the tool `run_python` that its socket command forwards: what
/// the app recomputes a plugin call's digest from.
const RUN_KEYS: &[&str] = &["code", "dependencies", "files", "timeout", "secrets"];

/// The request argument that makes the call only a question to the point: is it a skill's script?
/// The app answers `{ "found": true, "ok", "text" }` (the result the agent reads) or
/// `{ "found": false }`, and in neither case runs the code as plain Python. How an agent's offline
/// call, which runs in the `writer` process, asks before it runs; it sends the arguments of
/// [`RUN_KEYS`] and the chat, so the plugin route's digest and one-use call are this command's.
pub(super) const SKILLS_ONLY: &str = "skills_only";

pub static COMMANDS: &[IpcCommand] = &[
    IpcCommand {
        feature: Some("python"),
        timeout: app_run::RUN_WAIT,
        tools: &[ToolBinding {
            tool: "run_python",
            selector: None,
            keys: RUN_KEYS,
            normalize: run_text,
        }],
        ..IpcCommand::core(RUN_ONLINE, VaultRule::MustBeOpen, |c| boxed(run_online(c)))
    },
    IpcCommand {
        feature: Some("python"),
        tools: &[ToolBinding {
            tool: "list_secrets",
            selector: None,
            keys: &[],
            normalize: identity,
        }],
        ..IpcCommand::core(LIST, VaultRule::MustBeOpen, |c| boxed(list(c)))
    },
    IpcCommand {
        feature: Some("python"),
        tools: &[ToolBinding {
            tool: "ask_user_for_secret",
            selector: None,
            keys: &["name", "reason", "hint"],
            normalize: ask_text,
        }],
        ..IpcCommand::core(ASK, VaultRule::MustBeOpen, |c| boxed(ask(c)))
    },
];

/// What the online run does to its arguments before using them: the secret names are split, put in
/// order and de-duplicated (the CLI hands the app the parsed set), so the model's text and the
/// request compare alike.
fn run_text(key: &str, text: String) -> String {
    if key != "secrets" {
        return text;
    }
    let mut names = crate::secret_consumers::split_names(&text);
    names.sort();
    names.dedup();
    names.join("\n")
}

/// The CLI trims the name it asks the user for.
fn ask_text(key: &str, text: String) -> String {
    if key == "name" {
        text.trim().to_string()
    } else {
        text
    }
}

/// Longest reason and hint a card shows: they are the agent's words, read by the user.
const MAX_REASON: usize = 400;
const MAX_HINT: usize = 200;

/// Characters that change how text reads without showing: zero-width spaces and joiners, the
/// left-to-right and right-to-left marks, the embeddings and overrides, the isolates and the byte
/// order mark. An agent's words on a card must read as they are written (a bidi override can make
/// one address look like another).
fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

fn plain(text: &str, max: usize) -> String {
    text.chars()
        .filter(|c| (!c.is_control() || *c == '\n') && !is_invisible(*c))
        .take(max)
        .collect::<String>()
        .trim()
        .to_string()
}

fn store_error(_: String) -> IpcError {
    IpcError::new(
        ErrorCode::Unavailable,
        "Writer could not read its secrets from the system keychain",
    )
}

/// `chat` or `session`. The names the agent may use in this chat's project. Names only, never a
/// value. A tool of the agent: the chat is always told (a chat or a session that is not live, or a
/// key that is not the chat's, is refused), never guessed from a running turn.
async fn list(call: Call) -> Result<Value, IpcError> {
    call.only_args(&["chat"])?;
    let project = call.chat()?.project().to_string_lossy().into_owned();
    let host = call.host.clone();
    let rows = tokio::task::spawn_blocking(move || {
        let store = host.secrets().ok_or_else(|| "no store".to_string())?;
        Ok::<_, String>(
            store
                .names_granted_in(&engine::CONSUMER, Some(project.as_str()))?
                .into_iter()
                .map(|name| json!({ "name": name }))
                .collect::<Vec<_>>(),
        )
    })
    .await
    .map_err(|_| IpcError::new(ErrorCode::Internal, "the lookup did not finish"))?
    .map_err(store_error)?;
    Ok(json!({ "secrets": rows }))
}

/// `chat`, `name`, `reason`, `hint`. Opens the card in that chat and returns at once: the user
/// answers in their own time and the agent hears it with its next message.
async fn ask(call: Call) -> Result<Value, IpcError> {
    call.only_args(&["chat", "name", "reason", "hint"])?;
    let chat = call.chat()?;
    let name = call.require_str("name")?.to_string();
    if !crate::secret_consumers::is_env_name(&name) {
        return Err(IpcError::invalid_args(
            "name is like JIRA_TOKEN: capitals, digits and underscores, starting with a letter",
        ));
    }
    let reason = plain(call.require_str("reason")?, MAX_REASON);
    if reason.is_empty() {
        return Err(IpcError::invalid_args(
            "reason is required: one or two sentences the user reads, saying what the script does with it",
        ));
    }
    let hint = call
        .str_arg("hint")?
        .map(|h| plain(h, MAX_HINT))
        .filter(|h| !h.is_empty());
    let host = call.host.clone();
    let exists = {
        let name = name.clone();
        tokio::task::spawn_blocking(move || {
            let store = host.secrets().ok_or_else(|| "no store".to_string())?;
            Ok::<_, String>(store.list_ids()?.contains(&name))
        })
        .await
        .map_err(|_| IpcError::new(ErrorCode::Internal, "the lookup did not finish"))?
        .map_err(store_error)?
    };
    chat.ask_secret(&name, &reason, hint.as_deref(), exists)
        .map_err(|m| IpcError::new(ErrorCode::NotFound, m))?;
    Ok(json!({ "asked": name }))
}

/// What the run asks of the app, over the chat that asked: grants, the read-time rules, Writer's own
/// approval, then the Keychain value, in that order.
struct AppApprover {
    host: Arc<dyn crate::ipc::Host>,
    chat: Arc<dyn crate::ipc::ChatHandle>,
    route: crate::ipc::ToolRoute,
}

impl Approver for AppApprover {
    fn approve(&self, call: &RunCall) -> Result<SecretPairs, Denied> {
        // grants, the read-time rules and the Keychain read (`app_run::values`, shared with the
        // skills' runs), then Writer's own approval of this exact call on the chat's card
        let values = if call.names.is_empty() {
            SecretPairs::default()
        } else {
            app_run::values(
                self.host.as_ref(),
                &self.chat.project(),
                call.names,
                "run_python",
            )?
        };
        let input = json!({
            "code": call.code,
            "dependencies": call.requirements.join("\n"),
            "files": call.files.join("\n"),
            "timeout": call.timeout_secs,
            "secrets": call.names.join("\n"),
        });
        match self.chat.approve_run(&RunApproval {
            names: call.names,
            digest: call.digest,
            input,
            route: self.route,
        }) {
            Ok(true) => Ok(values),
            Ok(false) => Err(Denied::Waiting),
            Err(_) => Err(app_run::unavailable("run_python")),
        }
    }
}

/// `code`, `dependencies`, `files`, `timeout`, `secrets`, `chat`. Runs the call in the app and
/// answers `{ "ok", "text" }`: the scrubbed report, never a value. Without Writer's approval of
/// this exact call (the project's "Always allow" for a run that names no secret, or a one-shot
/// ticket for exactly this script, requirements, secrets and file contents) it opens a card in the chat and answers at
/// once with [`engine::WAITING`]: nothing was read and nothing ran.
async fn run_online(call: Call) -> Result<Value, IpcError> {
    call.only_args(&[RUN_KEYS, &["chat", SKILLS_ONLY]].concat())?;
    let vault = call.vault()?.root.clone();
    let code = call.require_str("code")?.to_string();
    if code.trim().is_empty() {
        return Err(IpcError::invalid_args("code= is empty"));
    }
    let skills_only = call.bool_arg(SKILLS_ONLY)?;
    // no secret is fine: an online run is the app's to approve with or without one
    let names = engine::parse_names(call.str_arg("secrets")?.unwrap_or(""))
        .map_err(IpcError::invalid_args)?;
    let timeout = crate::pysandbox::parse_timeout(call.str_arg("timeout")?)
        .map_err(IpcError::invalid_args)?;
    let (chat, route) = call.chat_routed()?;
    let files = call
        .str_arg("files")?
        .map(crate::pysandbox::file_list)
        .unwrap_or_default();
    // a skill's script is `skill_run`'s, whatever route the call came by
    if let Some(a) =
        ask_skill_script(&call.host, &vault, &chat, route, &code, &files, &names).await?
    {
        let mut line = answer(a.ok, &a.text);
        line["found"] = json!(true);
        return Ok(line);
    }
    if skills_only {
        return Ok(json!({ "found": false }));
    }
    let request = crate::pysandbox::Request {
        code,
        dependencies: call.str_arg("dependencies")?.unwrap_or("").to_string(),
        files,
        args: Vec::new(),
        staged_digest: None,
        timeout,
        secrets: names,
    };
    let count = request.secrets.len();
    // the run is the app's own (`app_run`): owned by the Python feature's scope, the same
    // refusals as the tool, and the approver asks the chat's card
    let report = app_run::run_in_app(
        &call.host,
        app_run::AppRun {
            vault,
            request,
            network: true,
            ask: true,
            approver: Some(Box::new(AppApprover {
                host: call.host.clone(),
                chat,
                route,
            })),
        },
    )
    .await?;
    log::info!("python run with secrets finished: count={count}");
    Ok(answer(report.succeeded(), &report.render()))
}

/// Asks the point whether the call is a skill's script; `None` when nothing answers (the Skills
/// feature is off, or the call is not one) and the call runs as asked. The question may include
/// the skill's whole run, so it is asked off the async threads.
async fn ask_skill_script(
    host: &Arc<dyn crate::ipc::Host>,
    vault: &std::path::Path,
    chat: &Arc<dyn crate::ipc::ChatHandle>,
    route: crate::ipc::ToolRoute,
    code: &str,
    files: &[String],
    names: &[String],
) -> Result<Option<SkillScriptAnswer>, IpcError> {
    let Some(points) = host.points() else {
        return Ok(None);
    };
    let ask = SkillScriptAsk {
        host: host.clone(),
        root: vault.to_path_buf(),
        chat: chat.clone(),
        route,
        code: code.to_string(),
        files: files.to_vec(),
        secrets: names.to_vec(),
    };
    tokio::task::spawn_blocking(move || points.ask(&SKILL_SCRIPT, &ask))
        .await
        .map_err(|_| IpcError::new(ErrorCode::Internal, "the check did not finish"))
}

pub(super) use app_run::answer;
