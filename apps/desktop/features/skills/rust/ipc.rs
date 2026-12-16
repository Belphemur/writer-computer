//! The skill tools over the CLI-to-app socket (ADR 2026-12-02 Addendum): `skills:write` for
//! `skill_create` / `skill_update` and `skills:run` for `skill_run`. The `writer mcp` process
//! forwards the call here and the app decides (`write.rs`): it writes, runs or records a review
//! the user answers on a card in the chat. The backend's permission mode is never consulted; a
//! call that carries no approval does nothing.
//!
//! One skill write carries at most `skills_store::MAX_WRITE_CALL_BYTES` of text (ADR
//! 2026-12-12-stage-a-skills-scripts-folder-in-the-sandbox-and-align-the-skill-write-limit),
//! enforced in the store's plan path on every route; the socket carries more than that a
//! request, so the refusal the agent sees is the store's, naming the remedy.

use super::outcome::Outcome;
use super::outcome::Status;
use super::review;
use super::run_allow::Allowances;
use super::secrets::{self, AgentSecrets};
use super::write::{self, Approved, Env, RunArgs, RunDecision, Write};
use crate::ipc::{
    boxed, identity, BoxFuture, Call, CardAnswer, ChatHandle, IpcCommand, IpcError, ToolBinding,
    VaultRule, CARD_COMMAND_TIMEOUT,
};
use crate::pysandbox::app_run;
use crate::pysandbox::secrets::{Approver, Denied, RunCall, SecretPairs};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

/// What the handlers know of the running app that a socket call does not carry: set when the
/// feature starts (`install`), read by every call.
pub(crate) struct App {
    pub data_dir: Option<PathBuf>,
    pub secrets: Arc<dyn AgentSecrets>,
    pub allow: Arc<dyn Allowances>,
}

static APP: RwLock<Option<Arc<App>>> = RwLock::new(None);

/// Wires the handlers to the running app. In a test, [`tests::wire_for_tests`] may have set
/// `TEST_APP`, which `app()` reads before this: a test that needs the handlers to work wires it
/// first, and what `install` stores (a mock app's store, which panics when asked) is then never
/// read.
pub(crate) fn install(app: App) {
    *APP.write().unwrap_or_else(|p| p.into_inner()) = Some(Arc::new(app));
}

fn app() -> Option<Arc<App>> {
    #[cfg(test)]
    if let Some(mine) = tests::TEST_APP.get() {
        return Some(mine.clone());
    }
    APP.read().unwrap_or_else(|p| p.into_inner()).clone()
}

/// The app these handlers are wired to, or why they cannot be: read once by the call, on its own
/// thread, and handed down.
fn running() -> Result<Arc<App>, IpcError> {
    app().ok_or_else(|| {
        IpcError::new(
            crate::ipc::ErrorCode::Unavailable,
            "the Skills feature is not running",
        )
    })
}

const fn command(
    name: &'static str,
    timeout: Duration,
    tools: &'static [ToolBinding],
    run: crate::ipc::registry::Handler,
) -> IpcCommand {
    IpcCommand {
        name,
        vault: VaultRule::MustBeOpen,
        timeout,
        feature: Some(super::ID),
        tools,
        run,
    }
}

pub static COMMANDS: &[IpcCommand] = &[
    command(
        "skills:write",
        // a review is waited for (ADR 2026-12-02, addendum D8), then the write is quick
        CARD_COMMAND_TIMEOUT,
        // two tools share it: the request's `tool` argument says which
        &[
            ToolBinding {
                tool: "skill_create",
                selector: Some("skill_create"),
                keys: super::cli::WRITE_KEYS,
                normalize: identity,
                canonical: None,
            },
            ToolBinding {
                tool: "skill_update",
                selector: Some("skill_update"),
                keys: super::cli::WRITE_KEYS,
                normalize: identity,
                canonical: None,
            },
        ],
        write_handler,
    ),
    // a run lasts as long as `python:run_online` does: the one wait, `app_run::RUN_WAIT`
    command(
        "skills:run",
        app_run::RUN_WAIT,
        &[ToolBinding {
            tool: "skill_run",
            selector: None,
            keys: super::cli::RUN_KEYS,
            normalize: identity,
            canonical: None,
        }],
        run_handler,
    ),
];

/// The work reads and writes files, so it runs off the async threads.
async fn off_thread<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, IpcError> + Send + 'static,
) -> Result<T, IpcError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| IpcError::new(crate::ipc::ErrorCode::Internal, "the skill call failed"))?
}

fn write_handler(call: Call) -> BoxFuture<'static, Result<Value, IpcError>> {
    boxed(write_waiting(call))
}

fn run_handler(call: Call) -> BoxFuture<'static, Result<Value, IpcError>> {
    boxed(run(call))
}

fn refused(e: String) -> IpcError {
    IpcError::invalid_args(e)
}

#[allow(clippy::too_many_arguments)] // the run's flat context, one line each
fn with_env<T>(
    app: &App,
    layer: crate::pysandbox::Layer,
    chat: &str,
    project: &Path,
    handle: &dyn ChatHandle,
    owner: bool,
    f: impl FnOnce(&Env<'_>) -> T,
) -> Result<T, IpcError> {
    let auto = app
        .data_dir
        .as_deref()
        .and_then(|d| crate::config::read_global_string(d, "agent.skills.auto-create"))
        .is_some_and(|v| v.trim() == "automatic");
    let home = crate::plugin_env::home_dir();
    let env = Env {
        data_dir: app.data_dir.as_deref(),
        home: home.as_deref(),
        secrets: app.secrets.as_ref(),
        allow: app.allow.as_ref(),
        reviews: review::global(),
        chat,
        project,
        prompt: &|| handle.count_secret_prompt(),
        chat_run: &|key| handle.skill_chat_allowance(key),
        owner,
        auto,
        layered: layer != crate::pysandbox::Layer::Mounts,
        data_writes: layer.writes_skill_data(),
        now: Instant::now(),
    };
    Ok(f(&env))
}

fn args_of(call: &Call, allowed: &[&str]) -> Result<Map<String, Value>, IpcError> {
    call.only_args(allowed)?;
    Ok(call.args.clone())
}

/// How a wait on a review card came out.
pub(super) enum Reviewed {
    /// Approved: the ticket is in place, the call goes again and does it.
    Approved,
    /// The call's own answer (a denial, a stop, the chat's end).
    Said { text: String, ok: bool },
    /// The user has not answered within the bound, or answered before the call looked: the first
    /// outcome (waiting) stands and the agent hears the answer as a note.
    Pending(crate::ipc::CardWaiter),
}

/// Waits on the review card `review_id` of this chat for at most [`CARD_WAIT`], on no thread. The
/// card's answer reaches the waiter through the one path that answers cards (the chat's
/// `review_closed`); the pane is told which card the running call waits on, so it is pinned
/// while the call has no result.
async fn wait_for_review(
    handle: &Arc<dyn ChatHandle>,
    root: &Path,
    review_id: &str,
    command: &str,
    tool_call: Option<String>,
) -> Reviewed {
    let chat = handle.id();
    wait_on_card(
        handle,
        review_id,
        command,
        tool_call,
        || {
            review::global()
                .get(review_id, root, Some(&chat), Instant::now())
                .is_ok()
        },
        None,
    )
    .await
}

/// [`wait_for_review`] with the look at the review store as a parameter. The wait is registered
/// first, then the card is looked at; an answer that lands in between is already in the waiter, so
/// it is taken here (a zero wait reads it) and never lost. `cap`: a shorter bound than the chat's
/// [`crate::ipc::CARD_WAIT`] (a card asked late in a call, "Keep these changes?").
pub(super) async fn wait_on_card(
    handle: &Arc<dyn ChatHandle>,
    review_id: &str,
    command: &str,
    tool_call: Option<String>,
    still_open: impl FnOnce() -> bool,
    cap: Option<Duration>,
) -> Reviewed {
    let waiter = handle.wait_card(review_id, command, tool_call);
    let limit = if still_open() {
        cap.map_or(handle.card_wait(), |c| c.min(handle.card_wait()))
    } else {
        // answered before the wait was registered (the answer went out as a note), or in between
        // (it is in the waiter): either way nothing is left to wait for
        Duration::ZERO
    };
    // the waiter that outlives the bound is handed back still registered: the call's continuation
    // (`finish_later`) holds it, so the card is never without a waiter between the two
    match waiter.wait_keeping(limit).await {
        Ok(CardAnswer::Approved) => Reviewed::Approved,
        Ok(CardAnswer::Said { text, ok }) => Reviewed::Said { text, ok },
        Err(waiter) => Reviewed::Pending(waiter),
    }
}

/// The review a first answer is waiting on, if it is one.
fn review_of(outcome: &Outcome) -> Option<&str> {
    (outcome.status == Status::Review)
        .then_some(outcome.review_id.as_deref())
        .flatten()
}

/// `skills:write`: written, or a review the call WAITS on (ADR 2026-12-02, addendum D8): approved
/// during the wait, the write happens in this same call and its outcome is the answer.
async fn write_waiting(call: Call) -> Result<Value, IpcError> {
    // resolved once: a plugin call is spent by the check
    let crate::ipc::Routed {
        chat: handle,
        tool_call,
        ..
    } = call.chat_routed()?;
    let root = call.vault()?.root.clone();
    let call = Arc::new(call);
    let pass = |owner: bool| {
        let (call, handle) = (Arc::clone(&call), Arc::clone(&handle));
        off_thread(move || write(&call, &handle, owner))
    };
    let first = match pass(false).await {
        // a call that waited holds this approval and writes it: this one is told so
        Err(e) if e.message == crate::ipc::CARD_HELD_TEXT => return Ok(said(true, &e.message)),
        other => other?,
    };
    let Some(id) = review_of(&first).map(str::to_string) else {
        return Ok(json!({ "outcome": first }));
    };
    match wait_for_review(&handle, &root, &id, &first.tool, tool_call).await {
        Reviewed::Approved => {
            let outcome = pass(true).await?;
            // the files changed after the card (the digest holds what they were): the approval
            // does not cover this, Writer opened a new review, and the agent is told so, never
            // left on a second silent wait or told it was written
            if review_of(&outcome).is_some() {
                return Ok(said(false, CHANGED_SINCE_TEXT));
            }
            Ok(json!({ "outcome": outcome }))
        }
        Reviewed::Said { text, ok } => Ok(said(ok, &text)),
        Reviewed::Pending(waiter) => {
            // the call answers "still waiting"; the user's later answer writes the skill and the
            // agent hears the written skill (writer-cards: the answer is the result)
            let (tool, name) = (first.tool.clone(), first.name.clone());
            let (call, handle_for_write) = (Arc::clone(&call), Arc::clone(&handle));
            crate::ipc::finish_later(
                &handle,
                Some((waiter, review::PENDING_TTL)),
                || {},
                move || async move {
                    let wrote = off_thread(move || write(&call, &handle_for_write, true)).await;
                    late_write_text(&tool, &name, wrote)
                },
            );
            Ok(json!({ "outcome": first }))
        }
    }
}

/// What the agent hears when the skill's files changed on disk between the card and the write.
pub(crate) const CHANGED_SINCE_TEXT: &str = "Not written: the skill's files changed since the user approved. Writer asked again in a new review. Don't retry; wait for the user's answer.";

/// A call's answer that is a line, not an outcome (`Reply::Said`).
fn said(ok: bool, text: &str) -> Value {
    json!({ "said": { "ok": ok, "text": text } })
}

/// What a write call may carry: the CLI's one list, with the chat and the tool.
fn write_arg_names() -> Vec<&'static str> {
    [&["chat", "tool"][..], super::cli::WRITE_KEYS].concat()
}

fn write(call: &Call, handle: &Arc<dyn ChatHandle>, owner: bool) -> Result<Outcome, IpcError> {
    let args = args_of(call, &write_arg_names())?;
    let tool = args
        .get("tool")
        .and_then(Value::as_str)
        .ok_or_else(|| IpcError::invalid_args("tool is required"))?
        .to_string();
    let w = Write::parse(&tool, &args).map_err(refused)?;
    let root = call.vault()?.root.clone();
    // the chat the call comes from: a ticket is spent only there
    let chat = handle.id();
    let project = handle.project();
    let app = running()?;
    let layer = crate::pysandbox::app_run::layer(call.host.as_ref(), &root);
    with_env(
        &app,
        layer,
        &chat,
        &project,
        handle.as_ref(),
        owner,
        |env| write::handle_write(env, &root, w),
    )?
    .map_err(refused)
}

/// A skill's approved script runs HERE, in the app (the Python engine of `pysandbox::app_run`,
/// the run owned by the Python feature's scope, the answer scrubbed and capped), with the skill's
/// own `metadata.writer-secrets` and never names the agent gave. The skill's card is the user's
/// approval of this exact run (script, arguments, files, secrets, network), so the secrets' values
/// are only looked up (`app_run::values`: granted to Agent, the read-time rules, the Keychain).
///
/// A script that is not approved opens a review the call WAITS on (ADR 2026-12-02, addendum D8):
/// approved during the wait, the run happens in this same call and its report is the answer.
async fn run(call: Call) -> Result<Value, IpcError> {
    call.only_args(&["chat", "skill", "script", "args", "place", "files"])?;
    let run = RunArgs::parse(&call.args).map_err(refused)?;
    let root = call.vault()?.root.clone();
    let host = call.host.clone();
    // resolved once: a plugin call is spent by the check
    let crate::ipc::Routed {
        chat: handle,
        route,
        tool_call,
    } = call.chat_routed()?;
    run_checked(&host, root, handle, route, tool_call, run).await
}

/// `skill_run` for a chat the socket already resolved: what `skills:run` does after it has read
/// its request, and what a `run_python` call that is a skill's script goes through
/// (`script.rs`), so the two are one path: the same card, "Always allow" bound to the skill's
/// hash (the shell route's too, ADR 2026-12-09), its own secrets only and its own network, and the same wait
/// on the card (approved during it, the run happens here and its report is the answer).
pub(crate) async fn run_checked(
    host: &Arc<dyn crate::ipc::Host>,
    root: PathBuf,
    handle: Arc<dyn crate::ipc::ChatHandle>,
    route: crate::ipc::ToolRoute,
    tool_call: Option<String>,
    run: RunArgs,
) -> Result<Value, IpcError> {
    let app = running()?;
    // the project the run is in: a secret limited to other projects is refused here
    let project = handle.project();
    let decide = |owner: bool| {
        decide_run(
            Arc::clone(host),
            Arc::clone(&app),
            root.clone(),
            project.clone(),
            run.clone(),
            Arc::clone(&handle),
            owner,
        )
    };
    let budget = crate::ipc::Budget::start(handle.tool_limit(route));
    // held from the start of the approved run to its answer: a caller that goes away in between
    // leaves a run that cannot be stopped and an output that has nowhere to go, and the chat is
    // told once
    let mut late: Option<crate::ipc::LateRun> = None;
    let outcome: Result<Value, IpcError> = async {
        let mut decided = match decide(false).await {
            // a call that waited holds this approval and runs it: this one is told so
            Err(e) if e.message == crate::ipc::CARD_HELD_TEXT => {
                return Ok(said(true, &e.message))
            }
            other => other?,
        };
        let via_card = matches!(decided, RunDecision::Review(_));
        if let RunDecision::Review(outcome) = &decided {
            if let Some(id) = review_of(outcome).map(str::to_string) {
                match wait_for_review(&handle, &root, &id, &outcome.tool, tool_call.clone()).await {
                    Reviewed::Approved => {
                        // the ticket is minted; a run that would not finish inside the shell's
                        // limit goes on after this call, and the agent hears its output
                        match decide(true).await? {
                            RunDecision::Approved(approved) => {
                                if !leaves_room(
                                    budget.left(),
                                    false,
                                    app_run::may_install(&approved.code, ""),
                                ) {
                                    let skill = run.skill.clone();
                                    let (host, root, project) =
                                        (host.clone(), root.clone(), project.clone());
                                    let chat = Arc::clone(&handle);
                                    crate::ipc::finish_later(
                                        &handle,
                                        None,
                                        || {},
                                        move || async move {
                                            let ran = execute(
                                                &host,
                                                root,
                                                project,
                                                *approved,
                                                Some(chat),
                                                None,
                                            )
                                            .await;
                                            late_ran_text(&skill, ran)
                                        },
                                    );
                                    return Ok(said(
                                        true,
                                        "The user approved this run. It would not finish inside the time this call has left, so it runs now in Writer and you get its output in a message: do not call again.",
                                    ));
                                }
                                decided = RunDecision::Approved(approved);
                            }
                            other => decided = other,
                        }
                    }
                    Reviewed::Said { text, ok } => return Ok(said(ok, &text)),
                    Reviewed::Pending(waiter) => {
                        // the user's later approval runs the script and the agent hears the
                        // output (writer-cards: the answer is the result)
                        let (host, root, project, run) =
                            (host.clone(), root.clone(), project.clone(), run.clone());
                        let (app, chat) = (Arc::clone(&app), Arc::clone(&handle));
                        crate::ipc::finish_later(
                            &handle,
                            Some((waiter, review::PENDING_TTL)),
                || {},
                            move || late_run_text(host, app, root, project, run, chat, true),
                        );
                    }
                }
            }
        }
        match decided {
            RunDecision::Review(o) => Ok(json!({ "outcome": *o })),
            RunDecision::Approved(approved) => {
                // a run approved with no card that may ask "Keep these changes?" needs room for
                // that card too: without it, it runs after this call and the agent hears it
                if !via_card
                    && !leaves_room(
                        budget.left(),
                        may_ask_keep(&approved),
                        app_run::may_install(&approved.code, ""),
                    )
                {
                    let (host, root, project, run) =
                        (host.clone(), root.clone(), project.clone(), run.clone());
                    let (app, chat) = (Arc::clone(&app), Arc::clone(&handle));
                    crate::ipc::finish_later(&handle, None, || {}, move || {
                        late_run_text(host, app, root, project, run, chat, false)
                    });
                    return Ok(said(
                        true,
                        "This run would not leave time in this call to ask the user about its data changes, so it runs now in Writer and you get its output in a message: do not call again.",
                    ));
                }
                // from here the run is going on: a caller that ends now loses its output
                late = Some(crate::ipc::LateRun::for_chat(&handle));
                execute(
                    host,
                    root.clone(),
                    project.clone(),
                    *approved,
                    Some(handle.clone()),
                    budget.left().map(|left| Instant::now() + left),
                )
                .await
            }
        }
    }
    .await;
    if let Some(guard) = late.take() {
        guard.disarm();
    }
    outcome
}

/// How long a skill's run may take: the one timeout its request is given and its room is judged on.
const SKILL_RUN_TIMEOUT: Duration = Duration::from_secs(crate::pysandbox::DEFAULT_TIMEOUT_SECS);

/// Can an approved run go inside what its call has `left` (`None`: no limit): the run's worst
/// case, with the install allowance when its script may install dependencies (`has_deps`), plus
/// the floor of a "Keep these changes?" card when it may ask one (`may_ask`).
fn leaves_room(left: Option<Duration>, may_ask: bool, has_deps: bool) -> bool {
    let need = app_run::worst_case(SKILL_RUN_TIMEOUT, has_deps)
        + if may_ask {
            super::keep::KEEP_FLOOR
        } else {
            Duration::ZERO
        };
    left.is_none_or(|l| l >= need)
}

/// May this run ask "Keep these changes?": a vault or project skill whose approval holds no yes.
fn may_ask_keep(approved: &Approved) -> bool {
    approved.skill_view.is_some() && !approved.data_writes
}

/// The skill's check for a run, off the async threads: approved (a ticket or an allowance
/// covers it) or a review to open.
#[allow(clippy::too_many_arguments)] // the run's flat context, one line each
async fn decide_run(
    host: Arc<dyn crate::ipc::Host>,
    app: Arc<App>,
    root: PathBuf,
    project: PathBuf,
    run: RunArgs,
    handle: Arc<dyn ChatHandle>,
    owner: bool,
) -> Result<RunDecision, IpcError> {
    off_thread(move || {
        let layer = crate::pysandbox::app_run::layer(host.as_ref(), &root);
        with_env(
            &app,
            layer,
            &handle.id(),
            &project,
            handle.as_ref(),
            owner,
            |env| write::handle_run(env, &root, run),
        )?
        .map_err(refused)
    })
    .await
}

/// A run the user approved after its call answered "still waiting" (or with no time left in
/// it): decided again (the ticket is in place), run, and what the agent hears: the output.
async fn late_run_text(
    host: Arc<dyn crate::ipc::Host>,
    app: Arc<App>,
    root: PathBuf,
    project: PathBuf,
    run: RunArgs,
    handle: Arc<dyn ChatHandle>,
    // the call waited on a card and spends its ticket; `false`: a run its remembered approval
    // covers, decided again as any call is (no card forced)
    owner: bool,
) -> String {
    let skill = run.skill.clone();
    let ran = match decide_run(host.clone(), app, root.clone(), project.clone(), run, handle.clone(), owner).await {
        // nobody waits on this call: the card waits its own bound
        Ok(RunDecision::Approved(approved)) => {
            execute(&host, root, project, *approved, Some(handle), None).await
        }
        Ok(RunDecision::Review(_)) => {
            return format!(
                "The user approved the run of `{skill}` but it changed and needs a new review: call skill_run again."
            )
        }
        Err(e) => Err(e),
    };
    late_ran_text(&skill, ran)
}

/// What the agent hears about a late run of `skill`, wherever it was decided.
fn late_ran_text(skill: &str, ran: Result<Value, IpcError>) -> String {
    match ran.map(|v| reply_of(&v)) {
        Ok(Ok(reply)) => {
            let (ok, text) = reply.rendered();
            format!(
                "The user approved the run of `{skill}`; it {}. Output:\n{}",
                if ok { "succeeded" } else { "failed" },
                app_run::capped(&text)
            )
        }
        Ok(Err(_)) => {
            format!("The run of `{skill}` finished in a shape this version does not know.")
        }
        Err(e) => format!(
            "The user approved the run of `{skill}` but it did not run: {}",
            e.message
        ),
    }
}

/// What the agent hears when the user approved a skill write after its call had answered "still
/// waiting": the written skill, or why it was not written.
fn late_write_text(tool: &str, name: &str, wrote: Result<Outcome, IpcError>) -> String {
    match wrote {
        Ok(o) if o.status == Status::Written => {
            format!("The user approved {tool} of `{name}`. {}", o.sentence(None))
        }
        Ok(_) => format!(
            "The user approved {tool} of `{name}` but it was not written: the skill's files changed since the user approved. Writer asked again in a new review; wait for the user's answer."
        ),
        Err(e) => format!(
            "The user approved {tool} of `{name}` but it was not written: {}",
            e.message
        ),
    }
}

/// The run of an approved skill script (see [`run`]).
async fn execute(
    host: &Arc<dyn crate::ipc::Host>,
    root: PathBuf,
    project: PathBuf,
    approved: Approved,
    chat: Option<Arc<dyn crate::ipc::ChatHandle>>,
    deadline: Option<Instant>,
) -> Result<Value, IpcError> {
    let data = super::keep::DataAsk::of(&approved, &root, deadline);
    let request = crate::pysandbox::Request {
        // the whole staged skill folder from the one read (ADR 2026-12-12-..., addendum
        // 2026-12-15): the entry executes itself, so sibling imports resolve in the sandbox and
        // the skill's data is beside it, also at its vault path
        staged_skill: approved.staged_skill.clone(),
        staged_entry: (!approved.staged_skill.is_empty()).then(|| approved.staged_entry.clone()),
        skill_view: approved.skill_view.clone(),
        code: approved.code.clone(),
        dependencies: String::new(),
        files: approved.files.clone(),
        // the folders as the card resolved them: the run resolves them again and goes on only
        // when they are the same real folders
        // (the whole-vault row is the card's fact, not a grant: the run adds it again itself)
        grants: approved
            .folders
            .iter()
            .filter(|f| !crate::pysandbox::grants::is_whole_vault(f))
            .map(crate::pysandbox::grants::Folder::line)
            .collect(),
        approved_folders: Some(crate::pysandbox::grants::keys(&approved.folders)),
        approved_sockets: Some(approved.sockets.clone()),
        allowed: Default::default(),
        args: approved.args.clone(),
        staged_digest: Some(approved.staged.clone()),
        timeout: SKILL_RUN_TIMEOUT,
        secrets: approved.secrets.clone(),
        // the skill's vault lines that were ignored, only to say so in the answer
        ignored_vault_lines: approved.ignored_vault_lines.clone(),
        // a skill declares its folders; the chat's saved tool results are `run_python`'s only
        agent_results: None,
    };
    // an approver for secrets (their values) and for the vault's changes (the chat's Changes
    // record): always, where a script has a copy-on-write vault (ADR 2026-12-11), else only for a
    // run that was approved to write the vault
    let writes = crate::pysandbox::app_run::layered(host.as_ref(), &root)
        || approved.folders.iter().any(|f| {
            crate::pysandbox::grants::root_of(&f.folder) == crate::pysandbox::grants::Root::Vault
                && f.mode == crate::pysandbox::grants::Mode::ReadWrite
        });
    let approver: Option<Box<dyn Approver + Send>> =
        (!approved.secrets.is_empty() || writes).then(|| {
            Box::new(SkillApprover {
                host: host.clone(),
                project,
                chat,
                data,
                rt: tokio::runtime::Handle::current(),
            }) as Box<dyn Approver + Send>
        });
    let report = app_run::run_in_app(
        host,
        app_run::AppRun {
            vault: root,
            request,
            network: approved.online,
            approver,
            ask: false,
        },
    )
    .await?;
    // what the call itself left out (a `files=` entry, files of the skill's folder): said after
    // the run's own notes
    let mut report = report;
    report.notes.extend(approved.notes.iter().cloned());
    log::info!(
        "skill run finished: secrets={}, folders={}, online={}",
        approved.secrets.len(),
        approved.folders.len(),
        approved.online
    );
    let mut line = app_run::answer(report.succeeded(), &report.render());
    line["outcome"] = json!(Outcome {
        status: Status::Ran,
        ..approved.outcome
    });
    Ok(json!({ "ran": line }))
}

/// What a run of a skill asks for its secrets: only their values. The approval was the skill's
/// card; `skill_run` is the tool the messages name.
struct SkillApprover {
    host: Arc<dyn crate::ipc::Host>,
    /// The chat's project: where a secret limited to some projects may be used.
    project: PathBuf,
    /// The chat that asked: it keeps the pre-images of the vault files the run writes.
    chat: Option<Arc<dyn crate::ipc::ChatHandle>>,
    /// What "Keep these changes?" needs, and whether the run's approval already holds the yes.
    data: super::keep::DataAsk,
    /// The runtime the call runs on: the run itself is on a blocking thread, which waits here on
    /// the card's answer.
    rt: tokio::runtime::Handle,
}

impl Approver for SkillApprover {
    fn approve(&self, call: &RunCall) -> Result<SecretPairs, Denied> {
        if call.names.is_empty() {
            return Ok(SecretPairs::default());
        }
        app_run::values(self.host.as_ref(), &self.project, call.names, "skill_run")
    }

    fn before_vault_writes(&self, paths: &[String]) -> Vec<String> {
        self.chat
            .as_ref()
            .map(|chat| chat.note_vault_writes(paths))
            .unwrap_or_default()
    }

    fn records_changes(&self) -> bool {
        self.chat.is_some()
    }

    fn keep_skill_data(
        &self,
        changes: &[crate::pysandbox::secrets::DataChange],
    ) -> crate::pysandbox::secrets::KeepData {
        if self.data.granted {
            return crate::pysandbox::secrets::KeepData::Kept;
        }
        let Some(chat) = &self.chat else {
            return crate::pysandbox::secrets::KeepData::Discarded(
                crate::pysandbox::secrets::NOBODY_TO_ASK.into(),
            );
        };
        self.rt
            .block_on(super::keep::ask(chat, &self.data, changes))
    }
}

/// What the CLI half reads back.
pub(crate) enum Reply {
    Outcome(Box<Outcome>),
    /// The call's answer is a line: a denial, a stop, the chat's end (the wait of ADR 2026-12-02,
    /// addendum D8). `ok` false is a failed call.
    Said {
        ok: bool,
        text: String,
    },
    /// A run that happened: the scrubbed report and whether the script succeeded.
    Ran {
        outcome: Box<Outcome>,
        ok: bool,
        text: String,
    },
}

impl Reply {
    /// What the agent reads, and whether the call succeeded: a run that failed is a failed tool
    /// call whose text is the whole report. The one rendering of `skill_run`'s answer, for the
    /// tool and for a `run_python` call it takes over.
    pub(crate) fn rendered(&self) -> (bool, String) {
        match self {
            Reply::Outcome(o) => (true, o.render(None)),
            Reply::Said { ok, text } => (*ok, text.clone()),
            Reply::Ran { outcome, ok, text } if *ok => (true, outcome.render(Some(text))),
            Reply::Ran { text, .. } => (false, text.clone()),
        }
    }
}

pub(crate) fn reply_of(v: &Value) -> Result<Reply, String> {
    if let Some(said) = v.get("said") {
        if let (Some(ok), Some(text)) = (
            said.get("ok").and_then(Value::as_bool),
            said.get("text").and_then(Value::as_str),
        ) {
            return Ok(Reply::Said {
                ok,
                text: text.to_string(),
            });
        }
    }
    if let Some(r) = v.get("ran") {
        let unknown = || "Writer answered a run in a shape this version does not know".to_string();
        let outcome = serde_json::from_value(r.get("outcome").cloned().ok_or_else(unknown)?)
            .map_err(|_| unknown())?;
        return Ok(Reply::Ran {
            outcome: Box::new(outcome),
            ok: r.get("ok").and_then(Value::as_bool).ok_or_else(unknown)?,
            text: r
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(unknown)?
                .to_string(),
        });
    }
    v.get("outcome")
        .and_then(|o| serde_json::from_value(o.clone()).ok())
        .map(|o| Reply::Outcome(Box::new(o)))
        .ok_or_else(|| "Writer answered in a shape this version does not know".into())
}

/// The store the app wires for the secrets seam; one place for `start` and the commands.
pub(crate) fn secrets_for<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Arc<dyn AgentSecrets> {
    secrets::of(app)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The app the handlers are wired to in tests that need them to work: one process-wide value,
    /// set once (`wire_for_tests`) and read before the real one, which every test that starts the
    /// feature replaces with a store of its own mock app.
    pub(super) static TEST_APP: std::sync::OnceLock<Arc<App>> = std::sync::OnceLock::new();

    /// Wires the handlers to `app`, unless a test already did (the first wiring stays).
    pub(crate) fn wire_for_tests(app: App) {
        TEST_APP.get_or_init(|| Arc::new(app));
    }

    #[test]
    fn the_commands_are_named_for_the_feature_and_need_an_open_vault() {
        for c in COMMANDS {
            assert!(c.name.starts_with("skills:"), "{}", c.name);
            assert_eq!(c.feature, Some("skills"));
            assert_eq!(c.vault, VaultRule::MustBeOpen);
        }
    }

    #[test]
    fn a_reply_is_an_outcome_or_a_run_that_happened() {
        let o = json!({"status":"review","tool":"skill_create","name":"x","place":"vault","reviewId":"r"});
        assert!(matches!(
            reply_of(&json!({ "outcome": o })).unwrap(),
            Reply::Outcome(_)
        ));
        assert!(reply_of(&json!({})).is_err());
        // the line of a wait that ended without a write or a run (a denial, a stop)
        match reply_of(&said(false, "denied")).unwrap() {
            Reply::Said { ok, text } => assert!(!ok && text == "denied"),
            _ => panic!("a line"),
        }
        assert!(reply_of(&json!({"said": {"ok": true}})).is_err());
        assert!(reply_of(&json!({"ran": {"ok": true}})).is_err());
        let ran = json!({"ran": {"ok": false, "text": "boom", "outcome": {"status":"ran","tool":"skill_run","name":"x","place":"vault"}}});
        match reply_of(&ran).unwrap() {
            Reply::Ran { ok, text, .. } => assert!(!ok && text == "boom"),
            Reply::Outcome(_) | Reply::Said { .. } => panic!("a run"),
        }
    }

    // ---- a review the call waits on (ADR 2026-12-02, addendum D8) ---------------------------

    mod waits {
        use super::*;
        use crate::ipc::{CardWaiter, Host, ToolRoute};
        use crate::plugin_secrets::{MemoryBackend, PluginSecrets};
        use std::sync::Mutex;

        const KEY: &str = "wait-test-key-0123456789";

        #[derive(Default)]
        struct WaitChat {
            vault: PathBuf,
            waited: Mutex<Vec<String>>,
            signals: Mutex<Vec<crate::ipc::card_wait::CardSignal>>,
            limit_ms: Mutex<u64>,
            /// What the agent heard as the outcome of a call that had answered "still waiting".
            late: Mutex<Vec<String>>,
        }

        impl ChatHandle for WaitChat {
            fn id(&self) -> String {
                "chat-w".into()
            }
            fn project(&self) -> PathBuf {
                self.vault.clone()
            }
            fn root(&self) -> PathBuf {
                self.vault.clone()
            }
            fn approve_run(
                &self,
                _: &crate::ipc::RunApproval,
            ) -> Result<crate::ipc::Approval, String> {
                unreachable!("a skill call never asks the run approval")
            }
            fn ask_secrets(&self, _: &[crate::ipc::SecretRow]) -> Result<CardWaiter, String> {
                unreachable!("a skill call never opens a request card")
            }
            fn wait_card(&self, card: &str, _: &str, _: Option<String>) -> CardWaiter {
                self.waited.lock().unwrap().push(card.to_string());
                let (tx, w) = CardWaiter::new(Box::new(|| {}));
                self.signals.lock().unwrap().push(tx);
                w
            }
            fn card_wait(&self) -> Duration {
                Duration::from_millis(*self.limit_ms.lock().unwrap())
            }
            fn note_late(&self, text: String) {
                self.late.lock().unwrap().push(text);
            }
            fn count_secret_prompt(&self) -> Result<(), String> {
                Ok(())
            }
            fn route_of_key(&self, key: &str) -> Option<ToolRoute> {
                (key == KEY).then_some(ToolRoute::Agent)
            }
            fn backend_pid(&self) -> Option<u32> {
                Some(crate::ipc::peer::testkit::BACKEND_PID)
            }
        }

        struct WaitHost {
            vault: PathBuf,
            chat: Arc<WaitChat>,
        }

        impl Host for WaitHost {
            fn app_version(&self) -> String {
                "test".into()
            }
            fn open_vaults(&self) -> Vec<PathBuf> {
                vec![self.vault.clone()]
            }
            fn feature_live(&self, _: &str) -> bool {
                true
            }
            fn command_panicked(&self, _: Option<&'static str>) {}
            fn open_vault_window<'a>(
                &'a self,
                _: &'a std::path::Path,
                _: bool,
            ) -> BoxFuture<'a, Result<(), IpcError>> {
                Box::pin(async { Ok(()) })
            }
            fn ask_window<'a>(
                &'a self,
                _: &'a std::path::Path,
                _: &'a str,
                _: Value,
            ) -> BoxFuture<'a, Result<Value, IpcError>> {
                Box::pin(async { Err(IpcError::new(crate::ipc::ErrorCode::Internal, "no window")) })
            }
            fn chat(&self, id: &str) -> Option<Arc<dyn ChatHandle>> {
                (id == "chat-w").then(|| Arc::clone(&self.chat) as Arc<dyn ChatHandle>)
            }
        }

        fn fixture(limit_ms: u64) -> (tempfile::TempDir, Arc<WaitHost>) {
            install(App {
                data_dir: None,
                secrets: Arc::new(crate::features::skills::secrets::fake::Recording::default()),
                allow: Arc::new(PluginSecrets::new(Box::new(MemoryBackend::default()))),
            });
            let dir = tempfile::tempdir().unwrap();
            let vault = dir.path().canonicalize().unwrap();
            let chat = Arc::new(WaitChat {
                vault: vault.clone(),
                limit_ms: Mutex::new(limit_ms),
                ..WaitChat::default()
            });
            (dir, Arc::new(WaitHost { vault, chat }))
        }

        /// An answer that lands after the wait was registered and before the look at the review is
        /// in the waiter: it is taken, never lost (and never both a result and a note).
        #[test]
        fn an_answer_between_the_wait_and_the_look_is_taken() {
            let (_dir, h) = fixture(30_000);
            let handle: Arc<dyn ChatHandle> = h.chat.clone();
            let chat = h.chat.clone();
            let got = tauri::async_runtime::block_on(wait_on_card(
                &handle,
                "r1",
                "skill_update",
                None,
                || {
                    // the user approves between the two; the review is no longer open
                    chat.signals
                        .lock()
                        .unwrap()
                        .pop()
                        .expect("the wait is registered before the look")
                        .send(CardAnswer::Approved)
                        .unwrap();
                    false
                },
                None,
            ));
            assert!(matches!(got, Reviewed::Approved));
            // answered before the wait was registered (the answer was a note): nothing to wait for,
            // and the call does not sit out the bound
            let started = Instant::now();
            let got = tauri::async_runtime::block_on(wait_on_card(
                &handle,
                "r2",
                "skill_update",
                None,
                || false,
                None,
            ));
            assert!(matches!(got, Reviewed::Pending(_)));
            assert!(started.elapsed() < Duration::from_secs(5));
        }

        fn create(
            h: &Arc<WaitHost>,
            name: &str,
        ) -> std::thread::JoinHandle<Result<Value, IpcError>> {
            write_call(
                h,
                json!({
                    "chat": "chat-w", crate::ipc::CHAT_KEY_ARG: KEY, "tool": "skill_create",
                    "name": name, "description": "Use when testing the wait.", "body": "# Demo\n"
                }),
            )
        }

        fn write_call(
            h: &Arc<WaitHost>,
            args: Value,
        ) -> std::thread::JoinHandle<Result<Value, IpcError>> {
            let cmd = COMMANDS.iter().find(|c| c.name == "skills:write").unwrap();
            let call = Call {
                host: h.clone(),
                vault: Some(crate::ipc::registry::Vault {
                    root: h.vault.clone(),
                    open: true,
                }),
                args: args.as_object().unwrap().clone(),
                command: cmd,
                origin: crate::ipc::peer::testkit::agent_peer().into(),
            };
            std::thread::spawn(move || tauri::async_runtime::block_on((cmd.run)(call)))
        }

        fn waiting_id(h: &WaitHost) -> String {
            let start = Instant::now();
            loop {
                if let Some(id) = h.chat.waited.lock().unwrap().first() {
                    return id.clone();
                }
                assert!(start.elapsed().as_secs() < 20, "the call did not wait");
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        fn answer(h: &WaitHost, id: &str, allow: bool, to_call: CardAnswer) {
            review::global()
                .answer(
                    id,
                    &h.vault,
                    Some("chat-w".into()),
                    allow,
                    false,
                    Instant::now(),
                    &[],
                )
                .unwrap();
            // a wait that ended (the call answered "still waiting") has no receiver left
            for tx in h.chat.signals.lock().unwrap().drain(..) {
                let _ = tx.send(to_call.clone());
            }
        }

        /// Waits until the agent has heard `n` late outcomes.
        fn until_told(h: &WaitHost, n: usize) -> Vec<String> {
            let start = Instant::now();
            loop {
                let told = h.chat.late.lock().unwrap().clone();
                if told.len() >= n {
                    return told;
                }
                assert!(start.elapsed().as_secs() < 20, "the agent was not told");
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        // ---- "Keep these changes?", asked in the run's own call ------------------------------

        /// A run that may ask needs the card's floor on top of its own worst case: with less left
        /// it takes the late path (it runs after the call, the agent hears it).
        #[test]
        fn a_run_that_may_ask_to_keep_its_data_needs_room_for_the_card() {
            let run = app_run::worst_case(SKILL_RUN_TIMEOUT, false);
            let floor = crate::features::skills::keep::KEEP_FLOOR;
            assert!(leaves_room(None, true, false));
            assert!(leaves_room(Some(run), false, false));
            assert!(!leaves_room(Some(run), true, false));
            assert!(leaves_room(Some(run + floor), true, false));
            assert!(!leaves_room(
                Some(run + floor - Duration::from_millis(1)),
                true,
                false
            ));
            // the shell route's whole budget leaves room at the start
            let shell = crate::ipc::Budget::start(Some(crate::ipc::card_wait::SHELL_TOOL_LIMIT));
            assert!(leaves_room(shell.left(), true, false));
        }

        #[test]
        fn a_script_with_inline_dependencies_needs_the_install_allowance() {
            let inline = "# /// script\n# dependencies = [\"requests\"]\n# ///\nprint(1)\n";
            assert!(app_run::may_install(inline, ""));
            assert!(!app_run::may_install("print(1)\n", ""));
            // an unreadable inline block fails the run before any install: none is counted
            assert!(!app_run::may_install(
                "# /// script\n# dependencies = [\n# ///\nprint(1)\n",
                ""
            ));
            let install = crate::pysandbox::Limits::default().install_timeout;
            let run = app_run::worst_case(SKILL_RUN_TIMEOUT, false);
            assert_eq!(app_run::worst_case(SKILL_RUN_TIMEOUT, true), run + install);
            assert!(leaves_room(Some(run + install), false, true));
            assert!(!leaves_room(
                Some(run + install - Duration::from_millis(1)),
                false,
                true
            ));
            // without dependencies the same time is enough
            assert!(leaves_room(Some(run), false, false));
        }

        fn keep_ask(h: &WaitHost, granted: bool) -> crate::features::skills::keep::DataAsk {
            crate::features::skills::keep::DataAsk {
                granted,
                root: h.vault.clone(),
                name: "s".into(),
                place: "vault".into(),
                folder: ".agents/skills/s".into(),
                keep: None,
                nonce: "n1".into(),
                deadline: None,
            }
        }

        fn keep_in_thread(
            h: &Arc<WaitHost>,
            ask: crate::features::skills::keep::DataAsk,
        ) -> std::thread::JoinHandle<crate::pysandbox::secrets::KeepData> {
            let handle: Arc<dyn ChatHandle> = h.chat.clone();
            std::thread::spawn(move || {
                let changes = [crate::pysandbox::secrets::DataChange {
                    path: ".agents/skills/s/references/t.md".into(),
                    kind: crate::pysandbox::writeback::Kind::Modified,
                    size: 3,
                }];
                tauri::async_runtime::block_on(crate::features::skills::keep::ask(
                    &handle, &ask, &changes,
                ))
            })
        }

        #[test]
        fn keep_these_changes_waits_in_the_call_and_its_answer_is_the_result() {
            use crate::pysandbox::secrets::KeepData;
            // held by the run's approval: kept, no card
            let (_d, h) = fixture(30_000);
            assert_eq!(
                keep_in_thread(&h, keep_ask(&h, true)).join().unwrap(),
                KeepData::Kept
            );
            assert!(h.chat.waited.lock().unwrap().is_empty());
            // a yes: kept, its ticket spent
            let call = keep_in_thread(&h, keep_ask(&h, false));
            let id = waiting_id(&h);
            assert_eq!(
                review::global()
                    .get(&id, &h.vault, Some("chat-w"), Instant::now())
                    .unwrap()
                    .kind,
                "keep"
            );
            answer(&h, &id, true, CardAnswer::Approved);
            assert_eq!(call.join().unwrap(), KeepData::Kept);
            // a no: not kept, and why
            h.chat.waited.lock().unwrap().clear();
            let call = keep_in_thread(&h, keep_ask(&h, false));
            let id = waiting_id(&h);
            answer(
                &h,
                &id,
                false,
                CardAnswer::Said {
                    text: "Refused by the user.".into(),
                    ok: false,
                },
            );
            assert_eq!(
                call.join().unwrap(),
                KeepData::Discarded(crate::features::skills::keep::SAID_NO.into())
            );
            // the chat ended while it waited
            h.chat.waited.lock().unwrap().clear();
            let call = keep_in_thread(&h, keep_ask(&h, false));
            waiting_id(&h);
            for tx in h.chat.signals.lock().unwrap().drain(..) {
                let _ = tx.send(CardAnswer::Said {
                    text: crate::ipc::CHAT_ENDED_TEXT.into(),
                    ok: false,
                });
            }
            assert_eq!(
                call.join().unwrap(),
                KeepData::Discarded(crate::features::skills::keep::CHAT_ENDED.into())
            );
        }

        /// A Keep recorded in the instant before a Stop released the wait: the run still keeps
        /// nothing, and its text does not claim the stop came before an answer.
        #[test]
        fn a_stop_after_a_keep_answer_says_the_turn_was_stopped_not_before_an_answer() {
            use crate::pysandbox::secrets::KeepData;
            let (_d, h) = fixture(30_000);
            let call = keep_in_thread(&h, keep_ask(&h, false));
            let id = waiting_id(&h);
            answer(
                &h,
                &id,
                true,
                CardAnswer::Said {
                    text: crate::ipc::STOPPED_TEXT.into(),
                    ok: false,
                },
            );
            assert_eq!(
                call.join().unwrap(),
                KeepData::Discarded(crate::features::skills::keep::STOPPED_AFTER_ANSWER.into())
            );
        }

        /// A Stop releases the keep card's wait: the run keeps nothing, says the turn was stopped,
        /// and the card is taken back, so a Keep pressed later finds it settled, sets no flag and
        /// queues no note.
        #[test]
        fn a_stop_takes_the_keep_card_back_and_a_later_keep_changes_nothing() {
            use crate::features::skills::run_allow::{self, Allowances, Approving, Origin};
            use crate::pysandbox::secrets::KeepData;
            let (_d, h) = fixture(30_000);
            let store = PluginSecrets::new(Box::new(MemoryBackend::default()));
            let mut grant = run_allow::trust_grant(
                &h.vault,
                ".agents/skills/s",
                &crate::skills_run::Manifest::default(),
            );
            grant.run.hash = "h1".into();
            store.allow(&grant).unwrap();
            let ask = crate::features::skills::keep::DataAsk {
                keep: Some(Approving {
                    run: grant.run.clone(),
                    origin: Origin::Project,
                }),
                ..keep_ask(&h, false)
            };
            let call = keep_in_thread(&h, ask);
            let id = waiting_id(&h);
            for tx in h.chat.signals.lock().unwrap().drain(..) {
                let _ = tx.send(CardAnswer::Said {
                    text: crate::ipc::STOPPED_TEXT.into(),
                    ok: false,
                });
            }
            assert_eq!(
                call.join().unwrap(),
                KeepData::Discarded(crate::features::skills::keep::STOPPED.into())
            );
            assert_eq!(
                review::global().get(&id, &h.vault, Some("chat-w"), Instant::now()),
                Err(review::ReviewError::NotKept)
            );
            struct Yes;
            impl crate::secret_confirm::Confirm for Yes {
                fn confirm(&self, _: &str, _: &str) -> bool {
                    true
                }
            }
            let late = crate::features::skills::core::answer_review(
                review::global(),
                &Yes,
                &store,
                &h.vault,
                &crate::features::skills::core::ReviewAnswer {
                    id: id.clone(),
                    chat: Some("chat-w".into()),
                    allow: true,
                    always: true,
                    for_chat: false,
                    read_only: vec![],
                    offline: false,
                },
                Instant::now(),
            );
            assert!(late.is_err(), "settled: nothing to answer, no note");
            assert!(
                !store.runs().unwrap()[&grant.key].data_writes,
                "no flag set"
            );
        }

        #[test]
        fn keep_these_changes_unanswered_in_time_is_taken_back_and_not_kept() {
            use crate::pysandbox::secrets::KeepData;
            // the chat's bound
            let (_d, h) = fixture(50);
            let got = keep_in_thread(&h, keep_ask(&h, false)).join().unwrap();
            assert_eq!(
                got,
                KeepData::Discarded(crate::features::skills::keep::NO_ANSWER.into())
            );
            let id = h.chat.waited.lock().unwrap()[0].clone();
            assert_eq!(
                review::global().get(&id, &h.vault, Some("chat-w"), Instant::now()),
                Err(review::ReviewError::NotKept),
                "a late answer finds the card settled: not kept, no answer in time"
            );
            // the call's own deadline, shorter than the chat's bound
            let (_d, h) = fixture(30_000);
            let started = Instant::now();
            let ask = crate::features::skills::keep::DataAsk {
                deadline: Some(Instant::now() + Duration::from_millis(50)),
                ..keep_ask(&h, false)
            };
            assert_eq!(
                keep_in_thread(&h, ask).join().unwrap(),
                KeepData::Discarded(crate::features::skills::keep::NO_ANSWER.into())
            );
            assert!(started.elapsed() < Duration::from_secs(5));
        }

        #[test]
        fn a_review_approved_during_the_wait_writes_in_the_same_call() {
            let (_d, h) = fixture(30_000);
            let call = create(&h, "wait-ok");
            let id = waiting_id(&h);
            assert!(
                !h.vault.join(".agents/skills/wait-ok/SKILL.md").exists(),
                "nothing is written before the answer"
            );
            answer(&h, &id, true, CardAnswer::Approved);
            let v = call.join().unwrap().unwrap();
            let Reply::Outcome(o) = reply_of(&v).unwrap() else {
                panic!("an outcome");
            };
            assert_eq!(o.status, Status::Written, "{v}");
            assert!(h.vault.join(".agents/skills/wait-ok/SKILL.md").is_file());
        }

        /// The files changed on disk between the card and the approved pass: nothing is written,
        /// the agent is told Writer asked again (never "written", never a silent second wait).
        #[test]
        fn an_approved_update_whose_files_changed_since_is_told_so_and_writes_nothing() {
            let (_d, h) = fixture(30_000);
            let dir = h.vault.join(".agents/skills/wait-up");
            std::fs::create_dir_all(dir.join("scripts")).unwrap();
            std::fs::write(
                dir.join("SKILL.md"),
                "---\nname: wait-up\ndescription: Use when testing the wait.\n---\n\nbody\n",
            )
            .unwrap();
            std::fs::write(dir.join("scripts/run.py"), "print('old')\n").unwrap();
            let call = write_call(
                &h,
                json!({
                    "chat": "chat-w", crate::ipc::CHAT_KEY_ARG: KEY, "tool": "skill_update",
                    "name": "wait-up", "files": "{\"scripts/run.py\": \"print('new')\\n\"}"
                }),
            );
            let id = waiting_id(&h);
            std::fs::write(dir.join("scripts/run.py"), "print('other')\n").unwrap();
            answer(&h, &id, true, CardAnswer::Approved);
            let v = call.join().unwrap().unwrap();
            let Reply::Said { ok, text } = reply_of(&v).unwrap() else {
                panic!("a line: {v}");
            };
            assert!(!ok && text == CHANGED_SINCE_TEXT);
            assert_eq!(
                std::fs::read_to_string(dir.join("scripts/run.py")).unwrap(),
                "print('other')\n"
            );
        }

        #[test]
        fn the_write_handler_accepts_every_key_the_cli_forwards() {
            let names = write_arg_names();
            for k in crate::features::skills::cli::WRITE_KEYS {
                assert!(names.contains(k), "{k}");
            }
            assert!(names.contains(&"network") && names.contains(&"chat"));
        }

        fn network_create(
            h: &Arc<WaitHost>,
            name: &str,
        ) -> std::thread::JoinHandle<Result<Value, IpcError>> {
            write_call(
                h,
                json!({
                    "chat": "chat-w", crate::ipc::CHAT_KEY_ARG: KEY, "tool": "skill_create",
                    "name": name, "description": "Use when testing the network.", "body": "# Demo\n",
                    "network": "online"
                }),
            )
        }

        fn answer_network(h: &WaitHost, id: &str, offline: bool) {
            review::global()
                .answer_with(
                    id,
                    &h.vault,
                    Some("chat-w".into()),
                    true,
                    false,
                    Instant::now(),
                    &[],
                    &[],
                    offline,
                )
                .unwrap();
            for tx in h.chat.signals.lock().unwrap().drain(..) {
                let _ = tx.send(CardAnswer::Approved);
            }
        }

        #[test]
        fn a_skill_asking_for_the_network_waits_and_is_written_online_or_without_it_as_the_user_chose(
        ) {
            for (name, offline) in [("net-on", false), ("net-off", true)] {
                let (_d, h) = fixture(30_000);
                let call = network_create(&h, name);
                let id = waiting_id(&h);
                let md = h.vault.join(format!(".agents/skills/{name}/SKILL.md"));
                assert!(!md.exists(), "nothing is written before the answer");
                answer_network(&h, &id, offline);
                call.join().unwrap().unwrap();
                let text = std::fs::read_to_string(&md).unwrap();
                assert_eq!(
                    text.contains("\"writer-network\": \"online\""),
                    !offline,
                    "{text}"
                );
            }
        }

        #[test]
        fn a_denied_review_answers_with_the_line_and_writes_nothing() {
            let (_d, h) = fixture(30_000);
            let call = create(&h, "wait-no");
            let id = waiting_id(&h);
            let line = "The user denied skill_create of `wait-no`; don't retry it, ask them what they want instead.";
            answer(
                &h,
                &id,
                false,
                CardAnswer::Said {
                    text: line.into(),
                    ok: false,
                },
            );
            let v = call.join().unwrap().unwrap();
            let Reply::Said { ok, text } = reply_of(&v).unwrap() else {
                panic!("a line");
            };
            assert!(!ok && text == line);
            assert!(!h.vault.join(".agents/skills/wait-no").exists());
        }

        /// Past the bound the answer is the first outcome ("waiting"), the review stays open and
        /// the call's own waiter is kept by its continuation (to write when the user answers).
        #[test]
        fn past_the_bound_the_call_answers_with_the_review_and_it_stays_open() {
            let (_d, h) = fixture(30);
            let v = create(&h, "wait-late").join().unwrap().unwrap();
            let Reply::Outcome(o) = reply_of(&v).unwrap() else {
                panic!("an outcome");
            };
            assert_eq!(o.status, Status::Review);
            let (_, text) = Reply::Outcome(o.clone()).rendered();
            assert!(text.contains("Do not call it again"), "{text}");
            let id = o.review_id.expect("a review id");
            // one registration: the call's own waiter is handed to its continuation, never
            // registered again
            assert_eq!(
                h.chat.waited.lock().unwrap().as_slice(),
                std::slice::from_ref(&id)
            );
            assert!(review::global()
                .get(&id, &h.vault, Some("chat-w"), Instant::now())
                .is_ok());
        }

        /// writer-cards: a skill approved after the wait is still written, once, and the agent
        /// hears the written skill (never "call it again").
        #[test]
        fn a_review_approved_after_the_wait_writes_the_skill_once_and_tells_the_agent() {
            let (_d, h) = fixture(30);
            let v = create(&h, "wait-later").join().unwrap().unwrap();
            let Reply::Outcome(o) = reply_of(&v).unwrap() else {
                panic!("an outcome");
            };
            let id = o.review_id.expect("a review id");
            let skill = h.vault.join(".agents/skills/wait-later/SKILL.md");
            assert!(!skill.exists(), "nothing is written before the answer");
            answer(&h, &id, true, CardAnswer::Approved);
            let told = until_told(&h, 1);
            assert!(
                told[0].contains("Created skill wait-later") && told[0].contains("approved"),
                "{told:?}"
            );
            assert!(!told[0].contains("call it again"), "{told:?}");
            assert!(skill.is_file());
            std::thread::sleep(Duration::from_millis(100));
            assert_eq!(
                h.chat.late.lock().unwrap().len(),
                1,
                "written and told once"
            );
        }

        /// A refusal after the wait is told as the refusal and nothing is written.
        #[test]
        fn a_review_denied_after_the_wait_is_told_and_writes_nothing() {
            let (_d, h) = fixture(30);
            let v = create(&h, "wait-later-no").join().unwrap().unwrap();
            let Reply::Outcome(o) = reply_of(&v).unwrap() else {
                panic!("an outcome");
            };
            let line = "The user denied skill_create of `wait-later-no`; don't retry it, ask them what they want instead.";
            answer(
                &h,
                &o.review_id.expect("a review id"),
                false,
                CardAnswer::Said {
                    text: line.into(),
                    ok: false,
                },
            );
            assert_eq!(until_told(&h, 1), [line]);
            assert!(!h.vault.join(".agents/skills/wait-later-no").exists());
        }

        /// The approval a waiting call took is its own: a retry between the answer and the
        /// continuation is told so (no write, no second card), then the continuation writes once
        /// and the agent hears it once.
        #[test]
        fn a_retry_between_the_answer_and_the_continuation_gives_one_write_and_one_note() {
            let (_d, h) = fixture(30);
            let v = create(&h, "wait-held").join().unwrap().unwrap();
            let Reply::Outcome(o) = reply_of(&v).unwrap() else {
                panic!("an outcome");
            };
            let id = o.review_id.expect("a review id");
            // the user approves: the ticket is minted (held for the waiting call) and the
            // continuation has not yet been signalled
            review::global()
                .answer(
                    &id,
                    &h.vault,
                    Some("chat-w".into()),
                    true,
                    false,
                    Instant::now(),
                    &[],
                )
                .unwrap();
            let retry = create(&h, "wait-held").join().unwrap().unwrap();
            let Reply::Said { ok, text } = reply_of(&retry).unwrap() else {
                panic!("a line, not a review");
            };
            assert!(ok && text == crate::ipc::CARD_HELD_TEXT, "{text}");
            assert!(!h.vault.join(".agents/skills/wait-held/SKILL.md").exists());
            assert_eq!(h.chat.waited.lock().unwrap().len(), 1, "no second card");
            // the continuation takes the answer: one write, one note
            for tx in h.chat.signals.lock().unwrap().drain(..) {
                let _ = tx.send(CardAnswer::Approved);
            }
            let told = until_told(&h, 1);
            assert!(told[0].contains("Created skill wait-held"), "{told:?}");
            std::thread::sleep(Duration::from_millis(100));
            assert_eq!(h.chat.late.lock().unwrap().len(), 1);
            // the answer path releases a ticket nobody took: the agent's own retry spends it
            let v = create(&h, "wait-released").join().unwrap().unwrap();
            let Reply::Outcome(o) = reply_of(&v).unwrap() else {
                panic!("an outcome");
            };
            let id = o.review_id.expect("a review id");
            review::global()
                .answer(
                    &id,
                    &h.vault,
                    Some("chat-w".into()),
                    true,
                    false,
                    Instant::now(),
                    &[],
                )
                .unwrap();
            review::global().release(&id);
            let again = create(&h, "wait-released").join().unwrap().unwrap();
            let Reply::Outcome(o) = reply_of(&again).unwrap() else {
                panic!("an outcome");
            };
            assert_eq!(o.status, Status::Written);
        }

        /// A review nobody answers: the continuation tells the agent it expired and writes nothing.
        #[test]
        fn a_review_that_expires_unanswered_is_told_and_writes_nothing() {
            let (_d, h) = fixture(30);
            let handle: Arc<dyn ChatHandle> = h.chat.clone();
            let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let r = Arc::clone(&ran);
            let waiter = handle.wait_card("r-expire", "skill_update", None);
            tauri::async_runtime::block_on(async {
                crate::ipc::finish_later(
                    &handle,
                    Some((waiter, Duration::from_millis(30))),
                    || {},
                    move || async move {
                        r.store(true, std::sync::atomic::Ordering::SeqCst);
                        String::new()
                    },
                );
            });
            assert_eq!(until_told(&h, 1), [crate::ipc::CARD_EXPIRED_TEXT]);
            assert!(!ran.load(std::sync::atomic::Ordering::SeqCst));
        }

        /// The agent repeating the call while its card is open opens no second card.
        #[test]
        fn the_same_call_again_while_the_card_is_open_is_the_same_card() {
            let (_d, h) = fixture(30);
            let first = create(&h, "wait-twice").join().unwrap().unwrap();
            let second = create(&h, "wait-twice").join().unwrap().unwrap();
            let id = |v: &Value| match reply_of(v).unwrap() {
                Reply::Outcome(o) => o.review_id,
                _ => None,
            };
            assert!(id(&first).is_some());
            assert_eq!(id(&first), id(&second));
        }
    }

    // ---- a skill's run in the app, with the sentinel ----------------------------------------

    pub(crate) mod run_in_app {
        use super::*;
        use crate::ipc::{BoxFuture, Host};
        use crate::plugin_secrets::PluginSecrets;
        use crate::pysandbox::testkit::{fake_engine, Keychain};
        use crate::pysandbox::Engine;
        use std::path::Path;

        const SENTINEL: &str = "sentinel-Zq93-VALUE";

        pub(crate) struct SkillHost {
            _dir: tempfile::TempDir,
            pub(crate) vault: PathBuf,
            store: PluginSecrets,
            engine: Arc<Engine>,
            scope: Option<crate::features::scope::FeatureScope>,
        }

        impl Host for SkillHost {
            fn app_version(&self) -> String {
                "test".into()
            }
            fn open_vaults(&self) -> Vec<PathBuf> {
                vec![self.vault.clone()]
            }
            fn feature_live(&self, _: &str) -> bool {
                true
            }
            fn command_panicked(&self, _: Option<&'static str>) {}
            fn open_vault_window<'a>(
                &'a self,
                _: &'a Path,
                _: bool,
            ) -> BoxFuture<'a, Result<(), IpcError>> {
                Box::pin(async { Ok(()) })
            }
            fn ask_window<'a>(
                &'a self,
                _: &'a Path,
                _: &'a str,
                _: Value,
            ) -> BoxFuture<'a, Result<Value, IpcError>> {
                Box::pin(async { Err(IpcError::new(crate::ipc::ErrorCode::Internal, "no window")) })
            }
            fn secrets(&self) -> Option<&PluginSecrets> {
                Some(&self.store)
            }
            fn data_dir(&self) -> Option<PathBuf> {
                Some(self.engine.data_dir.clone())
            }
            fn python_engine(&self) -> Option<Arc<Engine>> {
                Some(self.engine.clone())
            }
            fn python_spawner(&self) -> Option<crate::features::scope::Spawner> {
                self.scope.as_ref().map(|s| s.spawner())
            }
        }

        pub(crate) fn host(network: bool, running: bool) -> Arc<SkillHost> {
            let dir = tempfile::tempdir().unwrap();
            let vault = dir.path().join("vault");
            std::fs::create_dir_all(&vault).unwrap();
            let store = PluginSecrets::new(Box::new(Keychain::default()));
            store.user_set("JIRA_TOKEN", SENTINEL).unwrap();
            store
                .set_access("JIRA_TOKEN", &crate::pysandbox::secrets::CONSUMER, true)
                .unwrap();
            store.user_set("UNGRANTED_KEY", "another-87654321").unwrap();
            let engine = fake_engine(dir.path(), network);
            Arc::new(SkillHost {
                vault: vault.canonicalize().unwrap(),
                store,
                engine,
                scope: running.then(|| crate::features::scope::FeatureScope::new("python", None)),
                _dir: dir,
            })
        }

        fn approved(code: &str, secrets: &[&str], online: bool) -> Approved {
            Approved {
                outcome: Outcome {
                    status: Status::Review,
                    tool: "skill_run".into(),
                    name: "jira-sprint".into(),
                    place: "vault".into(),
                    folder: Some(".agents/skills/jira-sprint".into()),
                    files: vec!["scripts/run.py".into()],
                    secrets: secrets.iter().map(|s| s.to_string()).collect(),
                    hints: vec![],
                    reads: vec![],
                    review_id: None,
                    update: false,
                },
                sockets: vec![],
                code: code.into(),
                staged_skill: Vec::new(),
                staged_entry: String::new(),
                skill_view: None,
                notes: Vec::new(),
                args: vec![],
                files: vec![],
                staged: String::new(),
                secrets: secrets.iter().map(|s| s.to_string()).collect(),
                folders: Vec::new(),
                online,
                ignored_vault_lines: Vec::new(),
                data_writes: false,
                keep: None,
            }
        }

        /// The digest the card approved for these files, as `handle_run` computes it.
        fn digest_of(h: &SkillHost, files: &[String]) -> String {
            crate::pysandbox::inputs_digest(&h.vault, files).unwrap()
        }

        fn go(h: &Arc<SkillHost>, mut a: Approved) -> Result<Value, IpcError> {
            if a.staged.is_empty() {
                a.staged = digest_of(h, &a.files);
            }
            let host: Arc<dyn Host> = h.clone();
            let root = h.vault.clone();
            tauri::async_runtime::block_on(execute(
                &host,
                root,
                PathBuf::from("/vault"),
                a,
                None,
                None,
            ))
        }

        #[test]
        fn the_approved_arguments_reach_the_script() {
            let h = host(false, true);
            let mut a = approved("echo \"argv: $*\"", &[], false);
            a.args = vec![
                "--start".into(),
                "2026-10".into(),
                "--end".into(),
                "a b".into(),
            ];
            let v = go(&h, a).unwrap();
            let Reply::Ran { ok, text, .. } = reply_of(&v).unwrap() else {
                panic!("a run");
            };
            assert!(
                ok && text.contains("argv: --start 2026-10 --end a b"),
                "{text}"
            );
        }

        #[test]
        fn an_offline_skill_runs_in_the_app_and_answers_a_ran_outcome() {
            let h = host(false, true);
            let v = go(&h, approved("echo hello", &[], false)).unwrap();
            let Reply::Ran { outcome, ok, text } = reply_of(&v).unwrap() else {
                panic!("a run");
            };
            assert!(ok && text.contains("hello"), "{text}");
            assert_eq!(outcome.status, Status::Ran);
            assert_eq!(
                outcome.folder.as_deref(),
                Some(".agents/skills/jira-sprint")
            );
        }

        #[test]
        fn a_run_longer_than_the_writes_wait_answers_ran_because_it_waits_like_the_online_tool() {
            let run = COMMANDS.iter().find(|c| c.name == "skills:run").unwrap();
            let write = COMMANDS.iter().find(|c| c.name == "skills:write").unwrap();
            assert_eq!(run.timeout, app_run::RUN_WAIT);
            assert!(run.timeout > write.timeout);
            // the one wait of every command that runs a script
            let online = crate::features::python::ipc::COMMANDS
                .iter()
                .find(|c| c.name == crate::features::python::ipc::RUN_ONLINE)
                .unwrap();
            assert_eq!(online.timeout, run.timeout);
            // a run of 11 s, past the 10 s of a write, under the wait the server applies
            let h = host(false, true);
            let host: Arc<dyn Host> = h.clone();
            let root = h.vault.clone();
            let v = tauri::async_runtime::block_on(async {
                tokio::time::timeout(
                    run.timeout,
                    execute(
                        &host,
                        root,
                        PathBuf::from("/vault"),
                        {
                            let mut a = approved("sleep 11; echo late", &[], false);
                            a.staged = digest_of(&h, &[]);
                            a
                        },
                        None,
                        None,
                    ),
                )
                .await
            })
            .expect("not cut off")
            .unwrap();
            let Reply::Ran { ok, text, .. } = reply_of(&v).unwrap() else {
                panic!("a run");
            };
            assert!(ok && text.contains("late"), "{text}");
        }

        #[test]
        fn a_run_goes_on_only_with_the_files_that_were_approved() {
            let h = host(false, true);
            std::fs::write(h.vault.join("data.txt"), "approved").unwrap();
            let mut a = approved("cat data.txt", &[], false);
            a.files = vec!["data.txt".into()];
            a.staged = digest_of(&h, &a.files);
            // the same bytes: it runs on them
            let v = go(&h, a.clone()).unwrap();
            assert!(v.to_string().contains("approved"), "{v}");
            // the file changed between the card and the run: nothing executes
            std::fs::write(h.vault.join("data.txt"), "changed").unwrap();
            std::fs::write(h.vault.join("extra.txt"), "new").unwrap();
            a.files.push("extra.txt".into());
            let e = go(&h, a).unwrap_err();
            assert!(
                e.message.contains("changed after they were approved"),
                "{}",
                e.message
            );
        }

        #[test]
        fn the_skills_own_secret_is_in_the_run_and_never_in_the_answer() {
            let h = host(true, true);
            let v = go(
                &h,
                approved("echo \"token=$JIRA_TOKEN\"", &["JIRA_TOKEN"], true),
            )
            .unwrap();
            let line = v.to_string();
            assert!(!line.contains(SENTINEL), "the value never leaves the run");
            assert!(
                line.contains("[JIRA_TOKEN]"),
                "scrubbed to its name: {line}"
            );
        }

        /// ADR 2026-12-11: the vault ` rw` lines a skill still declares are ignored, and the answer of
        /// its run says so (they travel with the approval, never as a grant).
        #[test]
        fn the_answer_of_a_skill_run_says_which_vault_lines_were_ignored() {
            let h = host(false, true);
            let mut a = approved("echo hello", &[], false);
            a.ignored_vault_lines = vec!["Reports/ rw".into()];
            let v = go(&h, a).unwrap();
            let Reply::Ran { ok, text, .. } = reply_of(&v).unwrap() else {
                panic!("a run");
            };
            assert!(ok, "{text}");
            assert!(text.contains("`Reports/ rw` was ignored"), "{text}");
            // none declared, none said
            let v = go(&h, approved("echo hello", &[], false)).unwrap();
            let Reply::Ran { text, .. } = reply_of(&v).unwrap() else {
                panic!("a run");
            };
            assert!(!text.contains("was ignored"), "{text}");
        }

        #[test]
        fn a_secret_not_granted_to_agent_refuses_the_run_by_name() {
            let h = host(true, true);
            let e = go(&h, approved("echo run", &["UNGRANTED_KEY"], true)).unwrap_err();
            assert!(e.message.contains("UNGRANTED_KEY") && e.message.contains("skill_run"));
            assert!(!e.message.contains("another-87654321"));
        }

        #[test]
        fn an_online_skill_follows_the_python_settings_and_a_stopped_feature_runs_nothing() {
            // the network setting is off: the same refusal the online tool gives
            let e = go(&host(false, true), approved("echo x", &[], true)).unwrap_err();
            assert!(e.message.contains("online"), "{}", e.message);
            // and it names the setting the user turns on
            assert!(e.message.contains("Settings > Agent"), "{}", e.message);
            // the Python feature is not running: nothing runs unowned
            let e = go(&host(true, false), approved("echo x", &[], false)).unwrap_err();
            assert!(e.message.contains("Python feature is not running"));
        }
    }
}
