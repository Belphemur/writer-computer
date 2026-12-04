//! What `writer mcp` asks the running app for, over the CLI-to-app socket (ADR 2026-12-02 and its
//! second addendum, ADR 2026-11-30 addendum 2026-12-03): an online run, with secrets or without,
//! runs HERE, in the app, and only its scrubbed
//! report goes back. The app checks the grants, stages the files, computes the call's digest itself
//! over what it staged, asks the user (a Writer card, whatever the backend's permission mode),
//! reads the Keychain and runs the sandbox. No command of this socket returns a secret value to
//! its caller, whoever holds the socket's token: the values exist only inside the run. Logs and
//! errors carry names and counts, never a value.

use crate::agent::api::{SkillScriptAnswer, SkillScriptAsk, SkillScriptReply, SKILL_SCRIPT};
use crate::ipc::SecretRow;
use crate::ipc::{
    boxed, identity, Approval, Call, CardAnswer, CardWaiter, ErrorCode, IpcCommand, IpcError,
    LateRun, RunApproval, ToolBinding, VaultRule, Waited, CARD_COMMAND_TIMEOUT,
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
        // the user's answer, then a line: the wait and some room
        timeout: CARD_COMMAND_TIMEOUT,
        tools: &[ToolBinding {
            tool: "ask_user_for_secret",
            selector: None,
            keys: &["secrets", "name", "reason", "hint"],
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

/// The CLI trims the name it asks the user for, and a list of them is read as the one JSON it is.
fn ask_text(key: &str, text: String) -> String {
    if key == "name" {
        text.trim().to_string()
    } else {
        text
    }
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

/// `chat` and `secrets` (a JSON list), or `name`, `reason`, `hint` for one. Opens one card in that
/// chat, one row per secret, and waits for the user to close it (ADR 2026-12-02, addendum D8): the
/// answer names the secrets that were added and the ones that were not. Past the wait's bound it
/// answers `{ "asked": [...] }` alone: the card stays, and the agent hears the answer with its
/// next message.
async fn ask(call: Call) -> Result<Value, IpcError> {
    call.only_args(&["chat", "secrets", "name", "reason", "hint"])?;
    let chat = call.chat()?;
    let asks = super::asks::parse(
        call.str_arg("secrets")?,
        call.str_arg("name")?,
        call.str_arg("reason")?,
        call.str_arg("hint")?,
    )
    .map_err(IpcError::invalid_args)?;
    let host = call.host.clone();
    let stored = tokio::task::spawn_blocking(move || {
        let store = host.secrets().ok_or_else(|| "no store".to_string())?;
        store.list_ids()
    })
    .await
    .map_err(|_| IpcError::new(ErrorCode::Internal, "the lookup did not finish"))?
    .map_err(store_error)?;
    let names: Vec<String> = asks.iter().map(|a| a.name.clone()).collect();
    let rows: Vec<SecretRow> = asks
        .into_iter()
        .map(|a| SecretRow {
            exists: stored.contains(&a.name),
            name: a.name,
            reason: a.reason,
            hint: a.hint,
        })
        .collect();
    let waiter = chat
        .ask_secrets(&rows)
        .map_err(|m| IpcError::new(ErrorCode::NotFound, m))?;
    Ok(match waiter.wait(chat.card_wait()).await {
        Waited::Answered(CardAnswer::Said { text, ok }) => {
            json!({ "asked": names, "answer": text, "ok": ok })
        }
        // a request card has no approval: its close is always a line
        Waited::Answered(CardAnswer::Approved) | Waited::StillWaiting => json!({ "asked": names }),
    })
}

/// The wait a pass of the engine left behind: the approver found a card open for the call and put
/// the waiter here, answering the engine "waiting" so nothing was read and nothing ran.
type Parked = Arc<std::sync::Mutex<Option<CardWaiter>>>;

/// What the run asks of the app, over the chat that asked: the grants, Writer's own approval, then
/// the Keychain values and the read-time rules, in that order.
struct AppApprover {
    host: Arc<dyn crate::ipc::Host>,
    chat: Arc<dyn crate::ipc::ChatHandle>,
    route: crate::ipc::ToolRoute,
    /// The tool call's id when the route carries it (OpenCode's plugin).
    tool_call: Option<String>,
    parked: Parked,
}

impl Approver for AppApprover {
    fn approve(&self, call: &RunCall) -> Result<SecretPairs, Denied> {
        // the grants first, reading no value: a run that can never go gets no card. Then Writer's
        // own approval of this exact call on the chat's card; the values are read only once it
        // is granted, so a denied or waiting run never reads one
        if !call.names.is_empty() {
            app_run::check_granted(
                self.host.as_ref(),
                &self.chat.project(),
                call.names,
                "run_python",
            )?;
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
            route: self.route,
            tool_call: self.tool_call.clone(),
        }) {
            // grants and the read-time rules once more with the values (`app_run::values`, shared
            // with the skills' runs)
            Ok(Approval::Granted) if call.names.is_empty() => Ok(SecretPairs::default()),
            Ok(Approval::Granted) => app_run::values(
                self.host.as_ref(),
                &self.chat.project(),
                call.names,
                "run_python",
            ),
            Ok(Approval::Waiting(waiter)) => {
                // the engine stops here; the async side waits (`run_online`), on no thread
                *self.parked.lock().unwrap_or_else(|p| p.into_inner()) = Some(waiter);
                Err(Denied::Waiting)
            }
            Err(_) => Err(app_run::unavailable("run_python")),
        }
    }
}

/// `code`, `dependencies`, `files`, `timeout`, `secrets`, `chat`. Runs the call in the app and
/// answers `{ "ok", "text" }`: the scrubbed report, never a value. Without Writer's approval of
/// this exact call (an allowance of the chat, or a one-shot ticket for exactly this script,
/// requirements, secrets and file contents) it opens a card in the chat and WAITS for the user
/// (ADR 2026-12-02, addendum D8): approved, the run happens in this same call and its report is
/// the answer; denied, stopped or ended, the answer says so. Past the wait's bound it answers
/// [`engine::WAITING`] (nothing was read, nothing ran) and the card stays; the agent then hears
/// the answer as a note.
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
    let tool_call = call.tool_call_id()?;
    let budget = crate::ipc::Budget::start(chat.tool_limit(route));
    let files = call
        .str_arg("files")?
        .map(crate::pysandbox::file_list)
        .unwrap_or_default();
    // a skill's script is `skill_run`'s, whatever route the call came by; its card is waited on
    // here, on the async side, like this tool's own
    let ask = SkillScriptAsk {
        host: call.host.clone(),
        root: vault.clone(),
        chat: chat.clone(),
        route,
        tool_call: tool_call.clone(),
        code: code.clone(),
        files: files.clone(),
        secrets: names.clone(),
    };
    if let Some(a) = ask_skill_script(ask).await? {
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
    let deadline = tokio::time::Instant::now() + chat.card_wait();
    // held from the user's approval to the answer: a caller that goes away in between leaves a run
    // that cannot be stopped and an output that has nowhere to go, and the chat is told once
    let mut late: Option<LateRun> = None;
    let outcome: Result<Value, IpcError> = async {
        // two passes at most: the first may park on the card, the second runs what was approved. A
        // second park (the files changed between the passes, so it is another call) is not waited for
        for pass in 0..2 {
            let parked: Parked = Parked::default();
            // the run is the app's own (`app_run`): owned by the Python feature's scope, the same
            // refusals as the tool, and the approver asks the chat's card
            let result = app_run::run_in_app(
                &call.host,
                app_run::AppRun {
                    vault: vault.clone(),
                    request: request.clone(),
                    network: true,
                    ask: true,
                    approver: Some(Box::new(AppApprover {
                        host: call.host.clone(),
                        chat: chat.clone(),
                        route,
                        tool_call: tool_call.clone(),
                        parked: Arc::clone(&parked),
                    })),
                },
            )
            .await;
            let waiter = parked.lock().unwrap_or_else(|p| p.into_inner()).take();
            let (Err(e), Some(waiter), 0) = (&result, waiter, pass) else {
                let report = result?;
                log::info!("python run with secrets finished: count={count}");
                return Ok(answer(report.succeeded(), &report.render()));
            };
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            match waiter.wait(left).await {
                Waited::Answered(CardAnswer::Approved) => {
                    // the ticket is minted; a run that would not finish inside the shell's limit is
                    // left for the agent's next call, which it takes
                    let deps = !request.dependencies.trim().is_empty();
                    if !budget.covers(app_run::worst_case(request.timeout, deps)) {
                        return Ok(answer(true, &app_run::approved_call_again("run_python")));
                    }
                    late = Some(LateRun::for_chat(&chat));
                    continue;
                }
                Waited::Answered(CardAnswer::Said { text, ok }) => return Ok(answer(ok, &text)),
                // the card stays: today's answer, and the note when the user answers later
                Waited::StillWaiting => {
                    return Err(IpcError::new(ErrorCode::Unavailable, e.message.clone()))
                }
            }
        }
        unreachable!("the second pass returns")
    }
    .await;
    if let Some(guard) = late.take() {
        guard.disarm();
    }
    outcome
}

/// Asks the point whether the call is a skill's script; `None` when nothing answers (the Skills
/// feature is off, or the call is not one) and the call runs as asked. The question reads the skill
/// folders, so it is asked off the async threads; what waits (the skill's card, its run) is awaited
/// here.
async fn ask_skill_script(ask: SkillScriptAsk) -> Result<Option<SkillScriptAnswer>, IpcError> {
    let Some(points) = ask.host.points() else {
        return Ok(None);
    };
    let reply = tokio::task::spawn_blocking(move || points.ask(&SKILL_SCRIPT, &ask))
        .await
        .map_err(|_| IpcError::new(ErrorCode::Internal, "the check did not finish"))?;
    Ok(match reply {
        None => None,
        Some(SkillScriptReply::Done(a)) => Some(a),
        // the card and the run wait here, on no thread
        Some(SkillScriptReply::Then(rest)) => Some(rest().await),
    })
}

pub(super) use app_run::answer;
