//! What `writer mcp` asks the running app for, over the CLI-to-app socket (ADR 2026-12-02 and its
//! second addendum): an online run that uses secrets runs HERE, in the app, and only its scrubbed
//! report goes back. The app checks the grants, stages the files, computes the call's digest itself
//! over what it staged, asks the user (a Writer card, whatever the backend's permission mode),
//! reads the Keychain and runs the sandbox. No command of this socket returns a secret value to
//! its caller, whoever holds the socket's token: the values exist only inside the run. Logs and
//! errors carry names and counts, never a value.

use crate::ipc::{boxed, Call, ErrorCode, IpcCommand, IpcError, RunApproval, VaultRule};
use crate::pysandbox::secrets::{self as engine, Approver, Denied, RunCall, SecretPairs};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

/// Runs an online call that names secrets and answers `{ "ok": bool, "text": report }`.
pub const RUN_ONLINE: &str = "python:run_online";

pub const LIST: &str = "python:list_secrets";
pub const ASK: &str = "python:ask_user_for_secret";

/// A run waits for its install (180 s) and its script (300 s at most), and the call returns the
/// moment the user has not answered, so the wait is the run's own.
const RUN_WAIT: Duration = Duration::from_secs(600);

pub static COMMANDS: &[IpcCommand] = &[
    IpcCommand {
        feature: Some("python"),
        timeout: RUN_WAIT,
        ..IpcCommand::core(RUN_ONLINE, VaultRule::MustBeOpen, |c| boxed(run_online(c)))
    },
    IpcCommand {
        feature: Some("python"),
        ..IpcCommand::core(LIST, VaultRule::MustBeOpen, |c| boxed(list(c)))
    },
    IpcCommand {
        feature: Some("python"),
        ..IpcCommand::core(ASK, VaultRule::MustBeOpen, |c| boxed(ask(c)))
    },
];

/// Longest reason and hint a card shows: they are the agent's words, read by the user.
const MAX_REASON: usize = 400;
const MAX_HINT: usize = 200;

/// The chat a request is for, or why it cannot be told. With a `chat` (Claude: one server per chat)
/// it is that chat; without one (OpenCode: one server for every chat of the vault) it is the one chat
/// of the request's vault whose turn is running, and none or several is refused ("can't tell which
/// chat asked"). Either way the chat must have a live agent and belong to the request's vault: a
/// chat id from another vault, or from a session that ended, is refused before anything else is
/// looked at.
fn chat(call: &Call) -> Result<Arc<dyn crate::ipc::ChatHandle>, IpcError> {
    let vault = call.vault()?.root.clone();
    let chat = match call.str_arg("chat")?.filter(|c| !c.is_empty()) {
        Some(id) => call
            .host
            .chat(id)
            .ok_or_else(|| IpcError::new(ErrorCode::NotFound, "this chat has no running agent"))?,
        None => call
            .host
            .route_chat(&vault)
            .map_err(|m| IpcError::new(ErrorCode::Unavailable, m))?,
    };
    if chat.root() != vault {
        return Err(IpcError::new(
            ErrorCode::NotFound,
            "this chat belongs to another vault",
        ));
    }
    Ok(chat)
}

fn plain(text: &str, max: usize) -> String {
    text.chars()
        .filter(|c| !c.is_control() || *c == '\n')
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

/// `chat`. The names the agent may use, each with whether the user already approved it for this
/// chat's project. Names and a flag, never a value.
async fn list(call: Call) -> Result<Value, IpcError> {
    call.only_args(&["chat"])?;
    // no chat to tell (a shared server with none or several turns running): the names, none marked
    let named = call.str_arg("chat")?.is_some_and(|c| !c.is_empty());
    let project = match chat(&call) {
        Ok(c) => Some(c.project().to_string_lossy().into_owned()),
        Err(e) if named => return Err(e),
        Err(_) => None,
    };
    let host = call.host.clone();
    let rows = tokio::task::spawn_blocking(move || {
        let store = host.secrets().ok_or_else(|| "no store".to_string())?;
        let mut rows = Vec::new();
        for name in store.names_granted(engine::CONSUMER.id)? {
            let approved = match &project {
                Some(p) => store.approved(p, std::slice::from_ref(&name))?,
                None => false,
            };
            rows.push(json!({ "name": name, "approved": approved }));
        }
        Ok::<_, String>(rows)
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
    let chat = chat(&call)?;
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

/// The refusal text of names the agent may not use: they are unknown or not granted to the Agent.
pub fn refusal(refused: &[String]) -> String {
    format!(
        "run_python_online was not run: {} {} not a secret granted to the agent. The user adds a secret and turns on Agent for it in Settings > Secrets; call list_secrets for the names available",
        refused.join(", "),
        if refused.len() == 1 { "is" } else { "are" }
    )
}

/// What the run asks of the app, over the chat that asked: grants, the read-time rules, Writer's own
/// approval, then the Keychain value, in that order.
struct AppApprover {
    host: Arc<dyn crate::ipc::Host>,
    chat: Arc<dyn crate::ipc::ChatHandle>,
}

impl Approver for AppApprover {
    fn approve(&self, call: &RunCall) -> Result<SecretPairs, Denied> {
        let unavailable = || {
            Denied::Unavailable(
                "run_python_online was not run: Writer could not read its secrets from the system keychain or the chat is gone".into(),
            )
        };
        let store = self.host.secrets().ok_or_else(unavailable)?;
        let lookup = store
            .values_for(engine::CONSUMER.id, call.names)
            .map_err(|_| unavailable())?;
        if !lookup.refused.is_empty() {
            return Err(Denied::Refused(refusal(&lookup.refused)));
        }
        // the rules again at read time: a value that changed since it was granted, or a name the
        // sandbox sets itself, is never handed over
        let unusable: Vec<String> = lookup
            .values
            .0
            .iter()
            .filter(|(name, value)| engine::check_agent_secret(name, value).is_err())
            .map(|(name, _)| name.clone())
            .collect();
        if !unusable.is_empty() {
            return Err(Denied::Refused(format!(
                "run_python_online was not run: {} no longer meet{} the agent's rules for a secret (a name like JIRA_TOKEN that the sandbox does not set itself, and a value of at least {} bytes); the user can fix it in Settings > Secrets",
                unusable.join(", "),
                if unusable.len() == 1 { "s" } else { "" },
                crate::secret_consumers::rules().agent_min_value_bytes
            )));
        }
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
        }) {
            Ok(true) => {}
            Ok(false) => return Err(Denied::Waiting),
            Err(_) => return Err(unavailable()),
        }
        Ok(SecretPairs(
            lookup
                .values
                .0
                .iter()
                .map(|(n, v)| (n.clone(), v.clone()))
                .collect(),
        ))
    }
}

/// The engine this call runs on: the host's own when it gives one (a test's fake), else this
/// machine's.
fn engine_of(call: &Call) -> Result<Arc<crate::pysandbox::Engine>, IpcError> {
    if let Some(e) = call.host.python_engine() {
        return Ok(e);
    }
    let dir = call
        .host
        .data_dir()
        .ok_or_else(|| IpcError::new(ErrorCode::Unavailable, "Writer has no data folder here"))?;
    crate::pysandbox::Engine::system(dir)
        .map(Arc::new)
        .map_err(|e| IpcError::new(ErrorCode::Unavailable, e.to_string()))
}

/// `code`, `dependencies`, `files`, `timeout`, `secrets`, `chat`. Runs the call in the app and
/// answers `{ "ok", "text" }`: the scrubbed report, never a value. Without Writer's approval of
/// this exact call (the project's "Always allow" for every name, or a one-shot ticket for exactly
/// this script, requirements, secrets and file contents) it opens a card in the chat and answers at
/// once with [`engine::WAITING`]: nothing was read and nothing ran.
async fn run_online(call: Call) -> Result<Value, IpcError> {
    call.only_args(&[
        "code",
        "dependencies",
        "files",
        "timeout",
        "secrets",
        "chat",
    ])?;
    let vault = call.vault()?.root.clone();
    let code = call.require_str("code")?.to_string();
    if code.trim().is_empty() {
        return Err(IpcError::invalid_args("code= is empty"));
    }
    let names =
        engine::parse_names(call.require_str("secrets")?).map_err(IpcError::invalid_args)?;
    if names.is_empty() {
        return Err(IpcError::invalid_args("secrets= names no secret"));
    }
    let timeout = crate::pysandbox::parse_timeout(call.str_arg("timeout")?)
        .map_err(IpcError::invalid_args)?;
    let chat = chat(&call)?;
    let engine = engine_of(&call)?;
    // the run's processes belong to the Python feature's scope: a run nobody owns is refused
    let spawner = call.host.python_spawner().ok_or_else(|| {
        IpcError::new(ErrorCode::Unavailable, "the Python feature is not running")
    })?;
    // the same refusal the tool's listing and the CLI give: not on Linux, not while the setting is off
    if let Some(why) = super::cli::online_refusal(engine.os, engine.settings.network) {
        return Err(IpcError::new(ErrorCode::Unavailable, why));
    }
    let request = crate::pysandbox::Request {
        code,
        dependencies: call.str_arg("dependencies")?.unwrap_or("").to_string(),
        files: call
            .str_arg("files")?
            .map(crate::pysandbox::file_list)
            .unwrap_or_default(),
        timeout,
        secrets: names,
    };
    let approver = AppApprover {
        host: call.host.clone(),
        chat,
    };
    let count = request.secrets.len();
    let report = tokio::task::spawn_blocking(move || {
        engine.run(vault, &request, true, Some(&approver), &spawner)
    })
    .await
    .map_err(|_| IpcError::new(ErrorCode::Internal, "the run did not finish"))?
    .map_err(|e| match e {
        crate::pysandbox::Error::Denied(Denied::Refused(m)) => IpcError::invalid_args(m),
        other => IpcError::new(ErrorCode::Unavailable, other.to_string()),
    })?;
    log::info!("python run with secrets finished: count={count}");
    Ok(answer(report.succeeded(), &report.render()))
}

/// The largest answer line the socket carries is 64 KiB (`protocol::MAX_MESSAGE_BYTES`); the
/// run's text is capped well under it, after scrubbing, so a run that happened is never reported
/// as "too large" once its approval was spent.
const MAX_TEXT: usize = 40 * 1024;
/// What the whole answer line may reach once JSON has escaped the text.
const MAX_LINE: usize = 56 * 1024;

pub(super) fn answer(ok: bool, text: &str) -> Value {
    let mut budget = MAX_TEXT;
    loop {
        let value = json!({ "ok": ok, "text": cap_ends(text, budget) });
        if value.to_string().len() <= MAX_LINE || budget <= 1024 {
            return value;
        }
        // escapes (`\n`, `\u00XX`) can make a text several times longer: try a smaller one
        budget /= 2;
    }
}

/// `text` cut to about `max` bytes in the middle, both ends kept the way `Keep::Ends` keeps a
/// stream, with a visible marker for what was left out.
fn cap_ends(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let half = max / 2;
    let mut head = half;
    while !text.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = text.len() - half;
    while !text.is_char_boundary(tail) {
        tail += 1;
    }
    format!(
        "{}\n[... {} bytes cut ...]\n{}",
        &text[..head],
        tail - head,
        &text[tail..]
    )
}
