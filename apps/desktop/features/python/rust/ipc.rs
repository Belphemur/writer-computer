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
    boxed, finish_later, identity, late_run_note, Adapted, Approval, BoxFuture, Call, CardAnswer,
    CardWaiter, CommandDescriptor, ErrorCode, IpcCommand, IpcError, LateRun, LateWhy, Rpc,
    RunApproval, ToolBinding, VaultRule, Waited, CARD_COMMAND_TIMEOUT, CARD_HELD_TEXT,
};
use crate::pysandbox::app_run;
use crate::pysandbox::secrets::{self as engine, Approver, Denied, RunCall, SecretPairs};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;

/// Runs an online call (it names secrets or not) and answers `{ "ok": bool, "text": report }`.
pub const RUN_ONLINE: &str = "python:run_online";

pub const LIST: &str = "python:list_secrets";
pub const ASK: &str = "python:ask_user_for_secret";

/// The arguments of the tool `run_python` that its socket command forwards: what
/// the app recomputes a plugin call's digest from.
const RUN_KEYS: &[&str] = &["code", "dependencies", "files", "timeout", "secrets"];

/// The request argument that says whether the run has the network (`true`/`false`). Without it a
/// call runs online, as it always has (an online run is what reaches the app), except a run of
/// folders of the home folder with no secret (ADR 2026-12-04): that one is offline unless it says
/// `online`. Never part of the digest a plugin call is bound to; the card says what the run has.
#[cfg(test)]
pub(super) const ONLINE: &str = "online";

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListSecretsArgs {}

#[derive(Debug, Serialize, Deserialize)]
pub struct SecretName {
    pub name: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ListSecretsReply {
    pub secrets: Vec<SecretName>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AskArgs {
    #[serde(default)]
    pub secrets: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub hint: Option<String>,
    #[serde(default)]
    pub update: Option<bool>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct AskReply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ok: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunOnlineArgs {
    pub code: String,
    #[serde(default)]
    pub dependencies: Option<String>,
    #[serde(default)]
    pub files: Option<String>,
    #[serde(default)]
    pub timeout: Option<String>,
    #[serde(default)]
    pub secrets: Option<String>,
    #[serde(default)]
    pub skills_only: Option<bool>,
    #[serde(default)]
    pub online: Option<bool>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct RunOnlineReply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ok: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub found: Option<bool>,
}

pub struct RunOnlineRpc;
pub struct ListSecretsRpc;
pub struct AskUserForSecretRpc;

impl Rpc for RunOnlineRpc {
    type Args = RunOnlineArgs;
    type Reply = RunOnlineReply;

    fn name(&self) -> &'static str {
        RUN_ONLINE
    }

    fn call(
        &self,
        call: Call,
        args: RunOnlineArgs,
    ) -> BoxFuture<'static, Result<RunOnlineReply, IpcError>> {
        boxed(async move { run_online(call, args).await })
    }
}

impl Rpc for ListSecretsRpc {
    type Args = ListSecretsArgs;
    type Reply = ListSecretsReply;

    fn name(&self) -> &'static str {
        LIST
    }

    fn call(
        &self,
        call: Call,
        args: ListSecretsArgs,
    ) -> BoxFuture<'static, Result<ListSecretsReply, IpcError>> {
        boxed(async move { list(call, args).await })
    }
}

impl Rpc for AskUserForSecretRpc {
    type Args = AskArgs;
    type Reply = AskReply;

    fn name(&self) -> &'static str {
        ASK
    }

    fn call(&self, call: Call, args: AskArgs) -> BoxFuture<'static, Result<AskReply, IpcError>> {
        boxed(async move { ask(call, args).await })
    }
}

static RUN_ONLINE_RPC: Adapted<RunOnlineRpc> = Adapted::new(
    RunOnlineRpc,
    CommandDescriptor {
        vault: VaultRule::MustBeOpen,
        timeout: app_run::RUN_WAIT,
        feature: Some("python"),
        tools: &[ToolBinding {
            tool: "run_python",
            selector: None,
            keys: RUN_KEYS,
            normalize: run_text,
            canonical: None,
        }],
    },
);

static LIST_RPC: Adapted<ListSecretsRpc> = Adapted::new(
    ListSecretsRpc,
    CommandDescriptor {
        vault: VaultRule::MustBeOpen,
        timeout: crate::ipc::protocol::DEFAULT_COMMAND_TIMEOUT,
        feature: Some("python"),
        tools: &[ToolBinding {
            tool: "list_secrets",
            selector: None,
            keys: &[],
            normalize: identity,
            canonical: None,
        }],
    },
);

static ASK_RPC: Adapted<AskUserForSecretRpc> = Adapted::new(
    AskUserForSecretRpc,
    CommandDescriptor {
        vault: VaultRule::MustBeOpen,
        timeout: CARD_COMMAND_TIMEOUT,
        feature: Some("python"),
        tools: &[ToolBinding {
            tool: "ask_user_for_secret",
            selector: None,
            keys: &["secrets", "name", "reason", "hint", "update"],
            normalize: ask_text,
            canonical: Some(ask_canonical),
        }],
    },
);

pub static COMMANDS: &[IpcCommand] = &[
    IpcCommand {
        endpoint: &RUN_ONLINE_RPC,
    },
    IpcCommand {
        endpoint: &LIST_RPC,
    },
    IpcCommand { endpoint: &ASK_RPC },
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

/// The ask canonicalized for its plugin digest (the binding's canonical form): the two
/// forms a caller may use (the secrets list, or name+reason+hint, each with or without the
/// `update` flag) are one call, so both digest sides parse the asks (the one parser,
/// asks::parse) and digest the validated list; an unparseable form falls back to its fields
/// (already normalized by [`ask_text`]), on both sides alike.
fn ask_canonical(texts: &std::collections::BTreeMap<String, String>) -> Value {
    let get = |key: &str| texts.get(key).map(String::as_str);
    let update = match get("update").map(str::trim) {
        None | Some("false") => Some(false),
        Some("true") => Some(true),
        Some(_) => None,
    };
    let parsed = update.and_then(|update| {
        super::asks::parse(
            get("secrets"),
            get("name"),
            get("reason"),
            get("hint"),
            update,
        )
        .ok()
    });
    match parsed {
        Some(asks) => serde_json::from_str(&super::asks::to_json(&asks))
            .unwrap_or_else(|_| Value::Object(Default::default())),
        None => Value::Object(
            texts
                .iter()
                .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                .collect(),
        ),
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
async fn list(call: Call, _: ListSecretsArgs) -> Result<ListSecretsReply, IpcError> {
    let project = call.chat()?.project().to_string_lossy().into_owned();
    let host = call.host.clone();
    let secrets = tokio::task::spawn_blocking(move || {
        let store = host.secrets().ok_or_else(|| "no store".to_string())?;
        Ok::<_, String>(
            store
                .names_granted_in(&engine::CONSUMER, Some(project.as_str()))?
                .into_iter()
                .map(|name| SecretName { name })
                .collect::<Vec<_>>(),
        )
    })
    .await
    .map_err(|_| IpcError::new(ErrorCode::Internal, "the lookup did not finish"))?
    .map_err(store_error)?;
    Ok(ListSecretsReply { secrets })
}

/// `chat` and `secrets` (a JSON list), or `name`, `reason`, `hint` for one, with `update` for the
/// single form or as the default of the list. A secret the agent may already use in this chat's
/// project is answered at once, with no card: asking for it again would prompt for a grant the
/// project already has (ADR 2026-12-13, point 3) — unless the ask is an explicit update request
/// (`update: true`), which opens the card to replace its value (dated note on that ADR). An
/// update request for a name the agent is not granted here is an ordinary ask (missing: Save…;
/// stored but not granted: Replace…/Grant; the user decides whether to grant it). The rest open
/// one card in that chat, one row per secret, and wait for the user to close it (ADR 2026-12-02,
/// addendum D8): the answer names the secrets that were updated or added and the ones that were
/// not. Past the wait's bound it answers `{ "asked": [...] }` alone: the card stays, and the agent
/// hears the answer with its next message.
async fn ask(call: Call, args: AskArgs) -> Result<AskReply, IpcError> {
    let chat = call.chat()?;
    let asks = super::asks::parse(
        args.secrets.as_deref(),
        args.name.as_deref(),
        args.reason.as_deref(),
        args.hint.as_deref(),
        args.update.unwrap_or(false),
    )
    .map_err(IpcError::invalid_args)?;
    let host = call.host.clone();
    let project = chat.project().to_string_lossy().into_owned();
    let (stored, granted) = tokio::task::spawn_blocking(move || {
        let store = host.secrets().ok_or_else(|| "no store".to_string())?;
        Ok::<_, String>((
            store.list_ids()?,
            store.names_granted_in(&engine::CONSUMER, Some(project.as_str()))?,
        ))
    })
    .await
    .map_err(|_| IpcError::new(ErrorCode::Internal, "the lookup did not finish"))?
    .map_err(store_error)?;
    let names: Vec<String> = asks.iter().map(|a| a.name.clone()).collect();
    // already granted to the agent in this project: no card for an ordinary ask, ever; an
    // explicit update request is not short-circuited (ADR 2026-12-13 dated note)
    let mut already: Vec<String> = Vec::new();
    let asks: Vec<_> = asks
        .into_iter()
        .filter(|a| {
            if !a.update && granted.contains(&a.name) {
                already.push(a.name.clone());
                false
            } else {
                true
            }
        })
        .collect();
    if !already.is_empty() {
        log::info!(
            "python: {} secret(s) asked for were already granted in this project",
            already.len()
        );
    }
    let already_text = if already.is_empty() {
        String::new()
    } else {
        format!(
            "{} already granted to the agent in this project. ",
            crate::agent::card_note::quoted(&already)
        )
    };
    if asks.is_empty() {
        return Ok(AskReply {
            asked: Some(names),
            answer: Some(already_text),
            ok: Some(true),
        });
    }
    let rows: Vec<SecretRow> = asks
        .into_iter()
        .map(|a| {
            // an update request only updates what the agent is already granted in this project;
            // any other name is asked as a normal request (add, or grant/replace the user allows)
            let granted_here = granted.contains(&a.name) && stored.contains(&a.name);
            SecretRow {
                exists: stored.contains(&a.name),
                update: a.update && granted_here,
                name: a.name,
                reason: a.reason,
                hint: a.hint,
            }
        })
        .collect();
    // what the card asks for: the pending answer names only these, never the already-granted
    let pending: Vec<String> = rows.iter().map(|r| r.name.clone()).collect();
    let waiter = chat
        .ask_secrets(&rows)
        .map_err(|m| IpcError::new(ErrorCode::NotFound, m))?;
    Ok(match waiter.wait(chat.card_wait()).await {
        Waited::Answered(CardAnswer::Said { text, ok }) => AskReply {
            asked: Some(names),
            answer: Some(format!("{already_text}{text}")),
            ok: Some(ok),
        },
        // a request card has no approval: its close is always a line
        Waited::Answered(CardAnswer::Approved) | Waited::StillWaiting => AskReply {
            asked: Some(pending),
            answer: None,
            ok: None,
        },
    })
}

/// The wait a pass of the engine left behind: the approver found a card open for the call and put
/// the waiter here, answering the engine "waiting" so nothing was read and nothing ran.
pub(super) type Parked = Arc<std::sync::Mutex<Option<CardWaiter>>>;

/// What the run asks of the app, over the chat that asked: the grants, Writer's own approval, then
/// the Keychain values and the read-time rules, in that order.
pub(super) struct AppApprover {
    pub(super) host: Arc<dyn crate::ipc::Host>,
    pub(super) chat: Arc<dyn crate::ipc::ChatHandle>,
    pub(super) route: crate::ipc::ToolRoute,
    /// The tool call's id when the route carries it (OpenCode's plugin).
    pub(super) tool_call: Option<String>,
    pub(super) parked: Parked,
    /// The call owns the approval it waited for (its second pass, or its continuation).
    pub(super) owner: bool,
    /// What the card's answer made read-only, kept for the run to apply ([`Approver::read_only`]).
    pub(super) read_only: std::sync::Mutex<Vec<String>>,
    /// The folders that had sockets allowed when the user approved ([`Approver::sockets`]).
    pub(super) sockets: std::sync::Mutex<Vec<String>>,
    /// The run would not finish inside the time its call has left: a grant with no card is
    /// handed to [`Self::carried`] and the pass ends, so the run goes on after the call
    /// (`run_online`'s late path) instead of being cut by the route.
    pub(super) defer: bool,
    /// A grant one pass took and the next pass runs on, without asking again (it was not spent
    /// twice: a ticket is taken once).
    pub(super) carried: Carried,
}

/// The grant a deferred pass took, for the pass that runs it: for the call it was taken for (its
/// digest), never for another the files changed it into between the passes.
#[derive(Default)]
pub(super) struct CarriedGrant {
    pub(super) digest: String,
    pub(super) read_only: Vec<String>,
    pub(super) sockets: Vec<String>,
}

pub(super) type Carried = Arc<std::sync::Mutex<Option<CarriedGrant>>>;

/// What a first pass answers when it deferred its granted run to the late path.
const DEFERRED: &str = "deferred to after the call";

impl Approver for AppApprover {
    fn read_only(&self) -> Vec<String> {
        self.read_only
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    fn sockets(&self) -> Vec<String> {
        self.sockets
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    fn before_vault_writes(&self, paths: &[String]) -> Vec<String> {
        self.chat.note_vault_writes(paths)
    }

    fn records_changes(&self) -> bool {
        true
    }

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
        let carried = self
            .carried
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        let approval = match carried {
            Some(g) if g.digest == call.digest => Ok(Approval::Granted {
                read_only: g.read_only,
                sockets: g.sockets,
            }),
            // no grant, or one for another call: asked as any call is
            _ => self.chat.approve_run(&RunApproval {
                names: call.names,
                folders: call.folders,
                online: call.online,
                digest: call.digest,
                input,
                route: self.route,
                tool_call: self.tool_call.clone(),
                owner: self.owner,
                info: call.info,
            }),
        };
        if let (true, Ok(Approval::Granted { read_only, sockets })) = (self.defer, &approval) {
            *self.carried.lock().unwrap_or_else(|p| p.into_inner()) = Some(CarriedGrant {
                digest: call.digest.to_string(),
                read_only: read_only.clone(),
                sockets: sockets.clone(),
            });
            return Err(Denied::Refused(DEFERRED.into()));
        }
        if let Ok(Approval::Granted { read_only, sockets }) = &approval {
            *self.read_only.lock().unwrap_or_else(|p| p.into_inner()) = read_only.clone();
            *self.sockets.lock().unwrap_or_else(|p| p.into_inner()) = sockets.clone();
        }
        match approval {
            // grants and the read-time rules once more with the values (`app_run::values`, shared
            // with the skills' runs)
            Ok(Approval::Granted { .. }) if call.names.is_empty() => Ok(SecretPairs::default()),
            Ok(Approval::Granted { .. }) => app_run::values(
                self.host.as_ref(),
                &self.chat.project(),
                call.names,
                "run_python",
            ),
            // a call that waited holds the approval and runs it: this one is told so
            Ok(Approval::Held) => Err(Denied::Refused(CARD_HELD_TEXT.into())),
            Ok(Approval::Waiting(waiter)) => {
                // the engine stops here; the async side waits (`run_online`), on no thread
                *self.parked.lock().unwrap_or_else(|p| p.into_inner()) = Some(waiter);
                Err(Denied::Waiting)
            }
            Err(why) if why == crate::ipc::NO_CARDS_TEXT => Err(Denied::Refused(why)),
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
async fn run_online(call: Call, args: RunOnlineArgs) -> Result<RunOnlineReply, IpcError> {
    let vault = call.vault()?.root.clone();
    let code = args.code;
    if code.trim().is_empty() {
        return Err(IpcError::invalid_args("code= is empty"));
    }
    let skills_only = args.skills_only.unwrap_or(false);
    // no secret is fine: an online run is the app's to approve with or without one
    let names = engine::parse_names(args.secrets.as_deref().unwrap_or(""))
        .map_err(IpcError::invalid_args)?;
    let timeout = crate::pysandbox::parse_timeout("timeout=", args.timeout.as_deref())
        .map_err(IpcError::invalid_args)?;
    let crate::ipc::Routed {
        chat,
        route,
        tool_call,
    } = call.chat_routed()?;
    let budget = crate::ipc::Budget::start(chat.tool_limit(route));
    // vault files and folders of the home folder, told apart and checked again here: the CLI's
    // check is not trusted. Read with what only the app knows: the home folder (an absolute path
    // in it is its `~/` form) and the folder where this chat's agent saved its tool results, the
    // one denied folder its script reads, read-only, with no card
    let home = crate::pysandbox::app_run::home_of(call.host.as_ref());
    let agent_results = home.as_deref().and_then(|h| chat.agent_results(h));
    let reading = crate::pysandbox::grants::Reading::new(home.as_deref(), agent_results.as_deref())
        .in_vault(&vault);
    let (files, grants) =
        crate::pysandbox::grants::split_files_with(args.files.as_deref().unwrap_or(""), &reading)
            .map_err(IpcError::invalid_args)?;
    // where a script has a copy-on-write vault, a vault ` rw` line is a no-op (ADR 2026-12-11): it
    // is in no card, ticket or key, and the answer says it was ignored
    let had_folders = !grants.is_empty();
    let layered = {
        let (host, vault) = (call.host.clone(), vault.clone());
        tokio::task::spawn_blocking(move || {
            crate::pysandbox::app_run::layered(host.as_ref(), &vault)
        })
        .await
        .map_err(|_| IpcError::new(ErrorCode::Internal, "the lookup did not finish"))?
    };
    let (grants, ignored_vault_lines) = crate::pysandbox::grants::drop_vault_lines(grants, layered);
    let network = match args.online {
        None => !had_folders || !names.is_empty(),
        Some(online) => online,
    };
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
        folders: crate::pysandbox::grants::texts(&grants),
        secrets: names.clone(),
    };
    if let Some(a) = ask_skill_script(ask).await? {
        return Ok(RunOnlineReply {
            ok: Some(a.ok),
            text: Some(app_run::answer_text(&a.text)),
            found: Some(true),
        });
    }
    if skills_only {
        return Ok(RunOnlineReply {
            found: Some(false),
            ..Default::default()
        });
    }
    // the chat's saved tool results are the run's fixed read-only reach (decided 2026-12-16): a
    // line that names them asks nothing and is no grant (a skill's script above got it as named,
    // and its rules refuse it)
    let (grants, reach_named) = reading.outside_reach(grants);
    let request = crate::pysandbox::Request {
        staged_skill: Vec::new(),
        staged_entry: None,
        skill_view: None,
        code,
        dependencies: args.dependencies.unwrap_or_default(),
        files,
        args: Vec::new(),
        staged_digest: None,
        approved_folders: None,
        approved_sockets: None,
        allowed: Default::default(),
        grants,
        timeout,
        secrets: names,
        ignored_vault_lines,
        agent_results,
        reach_named,
        // the chat's temp folder, from the chat that asked (ADR 2026-12-17)
        chat_tmp: chat.temp_root(),
        staged_root: None,
        timeout_raise: None,
    };
    let count = request.secrets.len();
    let deadline = tokio::time::Instant::now() + chat.card_wait();
    // a run that would not finish inside the time this call has left goes on after it, with or
    // without a card first (a shell command is cut at its limit, and the run with it)
    let too_long = !budget.covers(run_worst_case(&request));
    let carried: Carried = Carried::default();
    let pass = {
        let (host, vault, request, chat, tool_call) = (
            call.host.clone(),
            vault.clone(),
            request.clone(),
            chat.clone(),
            tool_call.clone(),
        );
        let carried = Arc::clone(&carried);
        move |owner: bool, defer: bool| {
            run_pass(
                host.clone(),
                vault.clone(),
                request.clone(),
                network,
                chat.clone(),
                route,
                tool_call.clone(),
                owner,
                defer,
                Arc::clone(&carried),
            )
        }
    };
    if too_long && !asks_the_user(network, &request) {
        // nothing to ask: the whole run goes on after the call
        finish_later(&chat, None, || {}, {
            let pass = pass.clone();
            move || late_text(move || pass(false, false))
        });
        return Ok(answer(true, &LateWhy::TooLong.answer()));
    }
    // held from the user's approval to the answer: a caller that goes away in between leaves a run
    // that cannot be stopped and an output that has nowhere to go, and the chat is told once
    let mut late: Option<LateRun> = None;
    let outcome: Result<RunOnlineReply, IpcError> = async {
        // two passes at most: the first may park on the card, the second runs what was approved. A
        // second park (the files changed between the passes, so it is another call) is not waited for
        for attempt in 0..2 {
            let (result, waiter) = pass(attempt == 1, attempt == 0 && too_long).await;
            // granted with no card, but too long for this call: it runs after it, on that grant
            if matches!(&result, Err(e) if e.message == DEFERRED) {
                finish_later(&chat, None, || {}, {
                    let pass = pass.clone();
                    move || late_text(move || pass(false, false))
                });
                return Ok(answer(true, &LateWhy::TooLong.answer()));
            }
            // a call that waited holds this approval and runs it: this one is told so
            if matches!(&result, Err(e) if e.message == CARD_HELD_TEXT) {
                return Ok(answer(true, CARD_HELD_TEXT));
            }
            let (Err(e), Some(waiter), 0) = (&result, waiter, attempt) else {
                let report = result?;
                log::info!("python run with secrets finished: count={count}");
                return Ok(answer(report.succeeded(), &report.render()));
            };
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            match waiter.wait_keeping(left).await {
                Ok(CardAnswer::Approved) => {
                    // the ticket is minted; a run that would not finish inside the shell's limit
                    // goes on after this call and the agent hears its output
                    if !budget.covers(run_worst_case(&request)) {
                        finish_later(&chat, None, || {}, {
                            let pass = pass.clone();
                            move || late_text(move || pass(true, false))
                        });
                        return Ok(answer(true, &LateWhy::ApprovedTooLong.answer()));
                    }
                    late = Some(LateRun::for_chat(&chat));
                    continue;
                }
                Ok(CardAnswer::Said { text, ok }) => return Ok(answer(ok, &text)),
                // the card stays and the call is over: the user's later approval runs the script
                // and the agent hears the output (writer-cards: the answer is the result)
                Err(waiter) => {
                    let card = waiter.card().map(str::to_string);
                    finish_later(
                        &chat,
                        Some((waiter, crate::ipc::LATE_WAIT)),
                        {
                            // the run card has no lifetime of its own: it closes with the expiry note
                            let chat = chat.clone();
                            move || {
                                if let Some(card) = card {
                                    chat.expire_run_card(&card);
                                }
                            }
                        },
                        {
                            let pass = pass.clone();
                            move || late_text(move || pass(true, false))
                        },
                    );
                    return Err(IpcError::new(ErrorCode::Unavailable, e.message.clone()));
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

/// One pass of the run over the chat's card: the report (or the park) and the waiter a card the
/// run opened left behind.
#[allow(clippy::too_many_arguments)]
async fn run_pass(
    host: Arc<dyn crate::ipc::Host>,
    vault: PathBuf,
    request: crate::pysandbox::Request,
    network: bool,
    chat: Arc<dyn crate::ipc::ChatHandle>,
    route: crate::ipc::ToolRoute,
    tool_call: Option<String>,
    owner: bool,
    defer: bool,
    carried: Carried,
) -> (
    Result<crate::pysandbox::Report, IpcError>,
    Option<CardWaiter>,
) {
    let parked: Parked = Parked::default();
    // only what leaves the vault's protection asks (ADR 2026-12-11): the network, a secret, a folder
    // of the home folder (or, on the fallback, a vault write); an offline run in the vault alone
    // is the app's run with no card, so its changes reach the chat's Changes record
    let ask = asks_the_user(network, &request);
    // the run is the app's own (`app_run`): owned by the Python feature's scope, the same refusals
    // as the tool, and the approver asks the chat's card
    let result = app_run::run_in_app(
        &host,
        app_run::AppRun {
            vault,
            request,
            network,
            ask,
            approver: Some(Box::new(AppApprover {
                host: host.clone(),
                chat: Arc::clone(&chat),
                route,
                tool_call,
                owner,
                parked: Arc::clone(&parked),
                read_only: Default::default(),
                sockets: Default::default(),
                defer,
                carried,
            })),
            chat: Some(chat),
        },
    )
    .await;
    let waiter = parked.lock().unwrap_or_else(|p| p.into_inner()).take();
    (result, waiter)
}

/// Whether the run asks the user before it goes: what leaves the vault's protection asks (ADR
/// 2026-12-11): the network, a secret, a folder of the home folder. One rule for the call that
/// decides whether it goes after the call and for the pass that opens the card.
fn asks_the_user(network: bool, request: &crate::pysandbox::Request) -> bool {
    network || !request.secrets.is_empty() || !request.grants.is_empty()
}

/// What the agent hears of a run that went on after its call answered (the user's late approval,
/// a grant, or none needed): the pass again (the ticket, if any, is in place), and its output.
async fn late_text<F, Fut>(pass: F) -> Option<String>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<
            Output = (
                Result<crate::pysandbox::Report, IpcError>,
                Option<CardWaiter>,
            ),
        > + Send,
{
    // the pass is the caller's: one that owns the approval it waited for, or one on a carried grant
    let (ran, _) = pass().await;
    late_run_note(
        "run_python",
        ran.map(|report| (report.succeeded(), report.render())),
    )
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

/// The typed answer of a run: the scrubbed report, capped once (`app_run::answer_text`).
pub(super) fn answer(ok: bool, text: &str) -> RunOnlineReply {
    RunOnlineReply {
        ok: Some(ok),
        text: Some(app_run::answer_text(text)),
        found: None,
    }
}

/// The longest `request` can take once it starts (`app_run::worst_case`): its timeout, and the
/// install when it would install anything, a `dependencies` argument or inline PEP 723
/// requirements alike (`app_run::may_install`, the one rule).
pub(crate) fn run_worst_case(request: &crate::pysandbox::Request) -> std::time::Duration {
    app_run::worst_case(
        request.timeout,
        app_run::may_install(&request.code, &request.dependencies),
    )
}
