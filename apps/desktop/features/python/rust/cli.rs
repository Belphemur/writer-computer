//! `writer run_python`: the one tool, written once. The MCP server serves every registry command
//! as a tool (`cli::mcp`), so this command is `run_python` for every agent backend; run by hand it
//! is the same sandboxed run. `run_python` is declared as a read: an offline run leaves the network and
//! the home folder out of reach and changes the vault only through a copy-on-write copy whose changes
//! are applied and undoable (ADR 2026-12-11), so it needs no permission prompt in any mode.
//! Tagged with the feature, so the CLI's one gate answers "turned off" while
//! `features.python.enabled` is false and the tool is not listed.
//!
//! One tool, whatever the network: `online=true` (or `secrets=...`, which implies it) asks for it
//! for one call (ADR 2026-11-30, addendum 2026-12-03). The setting `agent.python.network` and the
//! OS decide, the tool is always listed and its description says which, and a call that asks for
//! the network while it is not available is refused with one clear line before anything runs. The
//! permission follows the call (`CommandSpec::asks_when`): offline reads, online asks every call.
//!
//! This is the glue (parameters, settings, environment); the run is `crate::pysandbox`.

use crate::cli::args::Args;
use crate::cli::registry::{
    cmd, p, pvs, row, CommandSpec, Kind, Show, NO_FLAGS, NO_FORMATS, NO_PARAMS,
};
use crate::cli::{CliError, Ctx, Env};
use crate::ipc::client::ClientError;
use crate::ipc::ErrorCode;
use crate::pysandbox::{self, Request, Settings};
use std::path::Path;

const FEATURE: Option<&str> = Some("python");

type Param = crate::cli::registry::ParamSpec;

const CODE: Param = crate::cli::registry::CODE;
const DEPENDENCIES: Param = Param {
    show: Some(Show::List),
    ..p(
        "dependencies",
        "packages, one per line, installed with uv before the run (numpy>=1.26); needs uv",
    )
};
const FILES: Param = Param { show: Some(Show::List), ..p("files", concat!("folders of the user's home folder the script needs, one per line (the vault is not listed: the script starts at the VAULT ROOT, whatever folder your shell is in, and sees all of it as a private copy: open(\"Notes/x.csv\"), vault-relative like your own tools' paths, never ../; when Writer's agent runs it, every change it makes is applied to the vault after it ends by itself, up to 200 files or 50 MiB, with no approval, and shows in the Changes card with Undo; run from a plain terminal it sees the vault and applies nothing; hidden, secret and protected entries are invisible and never written). A line that starts with ~/ names a folder or one file of the user's home folder OUTSIDE the vault (~/.aws, ~/.aws/config); a vault file is never ~/. Ask for the narrowest path, read-only unless the tool must write (~/.aws/sso/cache rw). A tool result saved to a file for this chat is readable at the path you were given, read-only (if it is not readable, the answer says why). A vault ` rw` line is ignored, and the answer says so. Where the machine has no copy-on-write layer the answer says that instead: the script then still starts at the vault root but sees only the vault files and folders named here, read-only, and writes only paths named with ` rw` on a card. The script's temp folder (tempfile, $TMPDIR) is never a grant: in a Writer chat it is the chat's own (", crate::pysandbox::chat_tmp::temp_sentence!(), "), else private to the run. Writer shows a home folder on a card and the user approves every such run, or for this chat. Keys, tokens and passwords are secrets, not files: name them in secrets=")) };
const TIMEOUT: Param = crate::cli::registry::TIMEOUT;
/// Implies `online`: an offline script has no network to use a key on.
const SECRETS: Param = Param {
    show: Some(Show::SecretName),
    ..p(
    "secrets",
    concat!(
        "names of secrets the user stored in Writer and granted to the agent, one per line (JIRA_TOKEN). ",
        crate::never_sees!(),
        " Writer puts the value in this run's environment (os.environ[\"JIRA_TOKEN\"]) and replaces it with [JIRA_TOKEN] in the output. Use list_secrets for the names. The call asks the user and waits for the answer: approved, it runs in that same call. If it says it is still waiting, do not call again: Writer runs it when they approve and tells you in a message"
    ),
)
};

const PARAMS: &[Param] = &[CODE, DEPENDENCIES, FILES, TIMEOUT, SECRETS];

/// The flag that asks for the network for one call.
const ONLINE: &str = "online";
const FLAGS: &[(&str, &str)] = &[(
    ONLINE,
    "give the script the network, for HTTP and downloads; asks the user every call; refused while the network is off (the description says)",
)];

/// One tool over one engine. A read, so an offline run asks nothing in any mode; the arguments that
/// ask for the network (`asks_when`) make a call ask every time, answered by its input, never by
/// the tool's name.
pub static COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        feature: FEATURE,
        secret_param: Some("secrets"),
        asks_when: &[ONLINE, "secrets"],
        approves_in_app: true,
        note: Some(network_note),
        row: row(Kind::Execute, "Ran Python", "Running Python").titled(&[]).counted("script", "scripts").reports(),
        ..cmd!(
            "run_python",
            "Python",
            "Run a Python script in a sandbox and return its exit code, stdout and stderr: starts at the vault root with a private copy of the whole vault and, when Writer's agent runs it, applies its changes after it ends, no network unless online is set. Prefer it to shell commands for calculations and data work, and to curl for HTTP",
            PARAMS,
            FLAGS,
            NO_FORMATS,
            None,
            reads,
            run_python
        )
    },
    // Tools only `writer mcp` serves, and only while the Python sandbox can run: a shell cannot
    // call them (`agent_only`), and they open nothing but a card in the chat that owns the server.
    CommandSpec {
        feature: FEATURE,
        agent_only: true,
        gate: Some(sandbox_gate),
        row: row(Kind::Other, "Listed secrets", "Listing secrets"),
        ..cmd!(
            "list_secrets",
            "Python",
            concat!("List the names of the secrets the user stored in Writer and granted to the agent, the ones you may use in this project. ", crate::never_sees!(), " (secrets=NAME)"),
            NO_PARAMS,
            NO_FLAGS,
            NO_FORMATS,
            None,
            reads,
            list_secrets
        )
    },
    CommandSpec {
        feature: FEATURE,
        agent_only: true,
        gate: Some(sandbox_gate),
        shell_forms: &[&["name", "reason"], &["secrets"]],
        row: row(Kind::Other, "Asked for secret", "Asking for secret").titled(&["name"]).counted("secret request", "secret requests"),
        ..cmd!(
            "ask_user_for_secret",
            "Python",
            concat!("Asks the user to store secrets in Writer: one card, one row per secret. Ask for every secret a task needs in ONE call (an API key and an app key from the same service, for example), at most 5; one is name and reason, several are secrets, a JSON list. ", crate::never_sees!(), " An ordinary request for a secret the agent is already granted in this project is answered at once with no card. To replace the value of one the agent already uses (an expired or wrong token, for example after a 401), mark it as an update (`update: true` on the item, or the `update` flag for one): the card offers Replace… and the answer says which were updated and which were not. Use an update only when a run shows the credential is wrong or expired, never on every run. Waits for the user's answer, up to about 100 seconds, and returns it: which secrets were updated or added and which were not. If it comes back with no answer yet, stop and wait: you are told with their next message. Never ask for a value in chat, and never read key files"),
            ASK_PARAMS,
            ASK_FLAGS,
            NO_FORMATS,
            None,
            reads,
            ask_user_for_secret
        )
    },
];

/// What every tool that names a secret tells the model, said the same way each time
/// (`crate::never_sees!`, also in the descriptions above and pinned in the skill by a test).
const NEVER_SEES: &str = crate::never_sees!();

const ASK_PARAMS: &[Param] = &[
    Param { show: Some(Show::Json), ..pvs("secrets", "JSON list of the secrets to ask for, at most 5: [{\"name\":\"DD_API_KEY\",\"reason\":\"what the script does with it\",\"hint\":\"where the user gets it\"}]. Name capitals, digits and underscores, starting with a letter, like JIRA_TOKEN; the hint is optional. Add \"update\": true to an item to ask to replace the value of a secret the agent is already granted in this project (only when a run shows it expired or wrong, for example a 401). Use it, or name and reason for one") },

    Param { show: Some(Show::SecretName), ..p("name", "one secret's name, like JIRA_TOKEN (instead of secrets)") },
    p("reason", "one or two sentences the user reads: what the script does with it (with name)"),
    p("hint", "where the user gets it, such as Atlassian > Account settings > API tokens (with name)"),
];

/// The `update` flag of `ask_user_for_secret`: mark the single-secret form (or every item of a
/// `secrets` list that does not carry its own `"update": true`) as a request to replace the stored
/// value of a secret the agent is already granted in this project.
const ASK_FLAGS: &[(&str, &str)] = &[(
    "update",
    "ask to replace the stored value of a secret the agent is already granted in this project instead of adding one; use only when a run shows the credential is wrong or expired (for example a 401), never every run",
)];

/// The secrets tools are served while the Python sandbox can run: the same test as the agent's
/// guidance, with the call's lookup (`mcp::mcp_finder`): in the `writer` process its own PATH (no
/// login shell is started); inside the app the app's lookup, which reads the login PATH it cached
/// when it started the chat and may run the login shell when nothing is cached.
fn sandbox_gate(env: &Env) -> Option<String> {
    let live = env
        .data_dir()
        .is_ok_and(|dir| super::guidance::live(&dir, &crate::cli::mcp::mcp_finder(env)));
    (!live).then(|| "the Python sandbox is not available, so there are no secrets tools".into())
}

fn to_app<R: serde::de::DeserializeOwned, A: serde::Serialize>(
    ctx: &Ctx,
    command: &str,
    args: A,
) -> Result<R, CliError> {
    match crate::cli::cmd_app::call_app_typed(ctx, command, Some(ctx.root()?), args) {
        Err(CliError::NotRunning) => Err(CliError::fail("Writer is not running")),
        other => other,
    }
}

fn list_secrets(ctx: &Ctx, _: &Args, _: &CommandSpec) -> Result<String, CliError> {
    let reply: super::ipc::ListSecretsReply =
        to_app(ctx, super::ipc::LIST, super::ipc::ListSecretsArgs {})?;
    if reply.secrets.is_empty() {
        return Ok(format!(
            "No secret is granted to the agent. {NEVER_SEES} Use ask_user_for_secret to ask the user to add one\n"
        ));
    }
    let mut out = format!("{NEVER_SEES}\n");
    for r in reply.secrets {
        out.push_str(&format!("{}\n", r.name));
    }
    Ok(out)
}

fn ask_user_for_secret(ctx: &Ctx, args: &Args, _: &CommandSpec) -> Result<String, CliError> {
    // checked here before the app is asked, and again by the app: one parser (`asks.rs`)
    let asks = super::asks::parse(
        args.get("secrets"),
        args.get("name"),
        args.get("reason"),
        args.get("hint"),
        args.flag("update"),
    )
    .map_err(CliError::Usage)?;
    // the validated asks compactly: the plugin digest canonicalizes both ask forms at the
    // binding (ipc call_digest), so this request digests as the model's call either way
    let call = super::ipc::AskArgs {
        secrets: Some(super::asks::to_json(&asks)),
        name: None,
        reason: None,
        hint: None,
        update: None,
    };
    let reply: super::ipc::AskReply = to_app(ctx, super::ipc::ASK, call)?;
    // the app waited for the user: their answer is the result (a stop or the chat's end is a
    // failed call, a line the agent reads)
    if let Some(text) = reply.answer {
        return if reply.ok == Some(false) {
            Err(CliError::fail(text))
        } else {
            Ok(format!("{text}\n"))
        };
    }
    // the app's pending names: a mixed request's already-granted secrets were never asked
    // for, so the wait is not about them (falling back to the full list only if it sent none)
    let from_reply = reply.asked.unwrap_or_default();
    let names: Vec<&str> = if from_reply.is_empty() {
        asks.iter().map(|a| a.name.as_str()).collect()
    } else {
        from_reply.iter().map(String::as_str).collect()
    };
    // neutral wording: the app decides what the card asks (an update request for a name the
    // agent is not granted here becomes an ordinary add/grant ask)
    Ok(format!(
        "Asked the user about {}; they have not answered yet. Stop and wait: you are told with their next message.\n",
        crate::agent::card_note::quoted(&names)
    ))
}

pub(super) use crate::pysandbox::app_run::online_refusal;

/// Why a call that asks for the network is refused here, `None` when it may have it: the setting
/// `agent.python.network`, and what the sandbox can do (`pysandbox::mode`).
fn network_refusal(env: &Env) -> Option<String> {
    let on = env.data_dir().is_ok_and(|dir| settings(&dir).network);
    online_refusal(on, pysandbox::mode)
}

/// The sentence the tool's description ends with: whether `online` works now.
fn network_note(env: &Env) -> String {
    match network_refusal(env) {
        None => "The network is available: online=true asks the user every call, because a script that can read listed files (and this chat's saved tool results) and reach the network can send them out. secrets implies it".into(),
        Some(why) => why,
    }
}

/// `agent.python.*` from the global config file in `data_dir` (the CLI reads it like the other
/// features' settings; the app writes it).
pub(super) fn settings(data_dir: &Path) -> Settings {
    pysandbox::settings_from_config(data_dir)
}

fn run_python(ctx: &Ctx, args: &Args, spec: &CommandSpec) -> Result<String, CliError> {
    let code = args.require("code")?;
    if code.trim().is_empty() {
        return Err(CliError::Usage("code= is empty".into()));
    }
    let names = secret_names(args, spec)?;
    // the arguments that ask for the network (`asks_when`: `online`, `secrets`)
    let online = spec.asked_by(args);
    // validated here too, so a bad value fails before the app is asked
    let timeout =
        pysandbox::parse_timeout("timeout=", args.get("timeout")).map_err(CliError::Usage)?;
    // asked for while the network is not available: nothing runs and nothing is asked
    if online {
        if let Some(why) = network_refusal(ctx.env) {
            return Err(CliError::fail(why));
        }
    }
    // vault files and folders of the home folder share `files=`: the shape and the rules of the
    // folders are checked here too, so a refused one fails before the app is asked. A chat's call
    // goes to the app with a refused line all the same: only the app knows the chat's saved tool
    // results (`grants::Reading`) and answers with the same rules
    let reading = pysandbox::grants::Reading::new(crate::plugin_env::home_dir().as_deref(), None)
        .in_vault(&ctx.root()?.canonicalize()?);
    let (vault_files, grants) =
        match pysandbox::grants::split_files_with(args.get("files").unwrap_or(""), &reading) {
            Ok(parsed) => parsed,
            Err(why) if ctx.env.in_app() || writer_bound(ctx) => {
                // with no app to ask, the refusal of the rules is the answer
                return from_app(send_run(ctx, args, &names, online)?, true)?
                    .ok_or(CliError::Usage(why));
            }
            Err(why) => return Err(CliError::Usage(why)),
        };
    // inside the app (a tool Writer serves in-process, ADR 2026-12-15) every run is the app's: it
    // runs it in the feature's scope, with its own lookup and layer, a skill's script included;
    // nothing starts here
    if ctx.env.in_app() {
        return run_in_app(ctx, args, &names, online);
    }
    // nor in an agent's shell on a server: this process is in the agents' confinement, where the
    // sandbox of a script may not start, and the server is there to run it
    if crate::settings_snapshot::host().is_some() {
        return run_in_app(ctx, args, &names, online);
    }
    // where a script has a copy-on-write vault, a vault ` rw` line is a no-op (ADR 2026-12-11)
    let engine = pysandbox::Engine::system(ctx.env.data_dir()?, None)
        .map_err(|e| CliError::fail(e.to_string()))?;
    let layer = engine.layer_for(&ctx.root()?.canonicalize()?);
    let (grants, ignored_vault_lines) =
        pysandbox::grants::drop_vault_lines(grants, layer != pysandbox::Layer::Mounts);
    // what leaves the vault's protection (the network, a folder outside the vault, a secret) is
    // approved by the app, which runs it (a card, a ticket or the project's "Always allow", the
    // native dialog), for anyone: this process never grants it by itself, so an agent that cleared
    // its chat variables gains nothing (`cli::mod`, `AgentCall::from_vars`). A plain terminal keeps
    // the offline vault-only run, which applies nothing
    let agent = ctx.env.mcp.get().is_some();
    if !names.is_empty() || online || !grants.is_empty() {
        return run_in_app(ctx, args, &names, online);
    }
    // a call of an agent that is a skill's script is `skill_run`'s, on every route (ADR
    // 2026-12-02, addendum 2026-12-03); the app decides, here nothing is known of skills
    if agent {
        // a Writer chat's run goes to the app in one call, with no card: the app looks for a skill's
        // script first, so a plugin call's one-use registration is spent once (ADR 2026-12-11),
        // what the run changes reaches the chat's Changes record and Undo, and only the app hands
        // the run the chat's saved tool results (decided 2026-12-16), with or without a
        // copy-on-write vault. A tool server no Writer chat started (`writer mcp` on its own), no
        // app, or a call too large for the app's socket is looked at and run here instead, and
        // applies nothing
        if writer_bound(ctx) {
            if let Some(text) = from_app(send_run(ctx, args, &[], online)?, true)? {
                return Ok(text);
            }
        }
        // a call of an agent that is a skill's script is `skill_run`'s, on every route (ADR
        // 2026-12-02, addendum 2026-12-03); the app decides, here nothing is known of skills
        if let Some((ok, text)) = ask_skill_script(ctx, args)? {
            return render(ok, text);
        }
    }
    let request = Request {
        staged_skill: Vec::new(),
        staged_entry: None,
        skill_view: None,
        code: code.to_string(),
        dependencies: args.get("dependencies").unwrap_or("").to_string(),
        files: vault_files,
        args: Vec::new(),
        staged_digest: None,
        approved_folders: None,
        approved_sockets: None,
        allowed: Default::default(),
        grants,
        timeout,
        secrets: Vec::new(),
        ignored_vault_lines,
        agent_results: None,
        reach_named: false,
        // a run of no chat: its temp is its own
        chat_tmp: None,
        staged_root: None,
        timeout_raise: None,
    };
    // the network only for a call that asked for it, and only past the refusal above
    let report = engine
        .run(
            ctx.root()?.canonicalize()?,
            &request,
            online,
            None,
            false,
            &crate::features::scope::Spawner::detached(),
        )
        .map_err(|e| CliError::fail(e.to_string()))?;
    render(report.succeeded(), report.render())
}

/// A failed script is a failed tool call: the whole report is the error text.
fn render(ok: bool, text: String) -> Result<String, CliError> {
    if ok {
        Ok(text)
    } else {
        Err(CliError::fail(text))
    }
}

/// The secret names an online call asks for (empty for any other call), checked here before the
/// app is asked anything.
fn secret_names(args: &Args, spec: &CommandSpec) -> Result<Vec<String>, CliError> {
    match spec.secret_param {
        Some(param) => crate::pysandbox::secrets::parse_names(args.get(param).unwrap_or(""))
            .map_err(CliError::Usage),
        None => Ok(Vec::new()),
    }
}

/// The call as the app takes it (`python:run_online`, to run it or only to look): the
/// script, dependencies, files, timeout and secret names, for the chat that asked.
fn app_call(args: &Args, names: &[String], online: bool) -> super::ipc::RunOnlineArgs {
    super::ipc::RunOnlineArgs {
        code: args.get("code").unwrap_or("").to_string(),
        dependencies: args.get("dependencies").map(str::to_string),
        files: args.get("files").map(str::to_string),
        timeout: args.get("timeout").map(str::to_string),
        secrets: (!names.is_empty()).then(|| names.join("\n")),
        skills_only: None,
        // what the call asked for, said outright (`ONLINE`; not part of the digest a plugin call
        // is bound to): a run of folders without it is offline, one without folders online
        online: Some(online),
    }
}

/// Asks the app whether the call is a skill's script (it asks the Skills feature, which this side
/// never names): `Some((ok, text))` is the result to give back, nothing ran here; `None` runs the
/// call as asked. No app is not looked at. A call too large for the socket (by the error's code)
/// is asked again as the literals the app reads a reference from ([`LITERALS_MAX`]), so a
/// reference in a large script is still refused; its same text is not (the whole script is the
/// text).
fn ask_skill_script(ctx: &Ctx, args: &Args) -> Result<Option<(bool, String)>, CliError> {
    let root = ctx.root()?;
    let routing = crate::cli::cmd_app::with_agent_call(ctx);
    look_for_skill_script(
        app_call(args, &[], false),
        &routing,
        args.get("code").unwrap_or(""),
        |call, routing| {
            crate::cli::cmd_app::send_routed_typed(
                ctx,
                super::ipc::RUN_ONLINE,
                Some(root),
                routing,
                &call,
            )
        },
    )
}

/// Does the routing carry a plugin session and call (`writer tool`, OpenCode's plugin)?
fn is_plugin_call(routing: &crate::ipc::protocol::Routing) -> bool {
    routing.session.is_some() && routing.call.is_some()
}

/// The most bytes of literals a large call is reduced to (well under the socket frame limit).
const LITERALS_MAX: usize = 32 * 1024;

/// [`ask_skill_script`] over `send`, the one request of a call to the app.
pub(super) fn look_for_skill_script(
    mut call: super::ipc::RunOnlineArgs,
    routing: &crate::ipc::protocol::Routing,
    code: &str,
    send: impl Fn(
        super::ipc::RunOnlineArgs,
        &crate::ipc::protocol::Routing,
    ) -> Result<super::ipc::RunOnlineReply, ClientError>,
) -> Result<Option<(bool, String)>, CliError> {
    use crate::cli::cmd_app::map_error;
    let too_large = |e: &ClientError| matches!(e, ClientError::Remote(r) if r.code == ErrorCode::TooLarge.as_str());
    call.skills_only = Some(true);
    match send(call.clone(), routing) {
        Ok(a) => Ok(found_of(&a)),
        Err(ClientError::NotRunning) => Ok(None),
        // a plugin call (a session and its call id) is bound to the digest of what it sent: a
        // reduced request would be refused as another call, so the run goes on unlooked-at (a gap
        // of the OpenCode route for a call over the socket's size, named in the spec)
        Err(e) if too_large(&e) && is_plugin_call(routing) => {
            let _ = e;
            Ok(None)
        }
        Err(e) if too_large(&e) => {
            call.code = crate::agent::api::literals_of_call(code, LITERALS_MAX);
            match send(call, routing) {
                Ok(a) => Ok(found_of(&a)),
                Err(ClientError::NotRunning) => Ok(None),
                Err(e) if too_large(&e) => Ok(None),
                Err(e) => Err(map_error(e)),
            }
        }
        Err(e) => Err(map_error(e)),
    }
}

/// The result an answer of the app carries when it found a skill's script (`{ "found": true, "ok",
/// "text" }`), `None` for any other answer.
pub(super) fn found_of(answer: &super::ipc::RunOnlineReply) -> Option<(bool, String)> {
    if answer.found != Some(true) {
        return None;
    }
    Some((
        answer.ok == Some(true),
        answer.text.clone().unwrap_or_default(),
    ))
}

/// Is the process an agent Writer started for a chat (or a backend's session of one)? A tool server
/// that nothing in Writer started has the agent's shape but no chat to record changes in.
fn writer_bound(ctx: &Ctx) -> bool {
    ctx.env
        .mcp
        .get()
        .is_some_and(|a| a.chat.is_some() || a.session.is_some())
}

/// The call sent to the app (`python:run_online`), to run it or only to look.
fn send_run(
    ctx: &Ctx,
    args: &Args,
    names: &[String],
    online: bool,
) -> Result<Result<super::ipc::RunOnlineReply, ClientError>, CliError> {
    let call = app_call(args, names, online);
    Ok(crate::cli::cmd_app::send_typed(
        ctx,
        super::ipc::RUN_ONLINE,
        Some(ctx.root()?),
        &call,
    ))
}

const NOT_RUNNING: &str = "run_python was not run: run it from Writer: network, home folders and secrets need the app's approval, and the Writer app is not running";
fn too_large() -> String {
    format!(
        "run_python was not run: the script is larger than the {} KiB one call to the Writer app can carry; keep the script small and read bigger data from a vault file",
        crate::ipc::protocol::MAX_MESSAGE_BYTES / 1024
    )
}

/// What the app's answer to a run comes to: its report (a failed script is a failed call), or, when
/// `here` (an offline call that asks for nothing, so it can run where it is), `None` for an app that
/// is not running or a call too large for its socket. A call that needs the app is told why it did
/// not run, so nothing runs without the approval or the record it needs.
pub(super) fn from_app(
    sent: Result<super::ipc::RunOnlineReply, ClientError>,
    here: bool,
) -> Result<Option<String>, CliError> {
    match sent {
        Ok(answer) => {
            let text = answer.text.unwrap_or_default();
            render(answer.ok == Some(true), text).map(Some)
        }
        Err(ClientError::NotRunning) if here => Ok(None),
        Err(ClientError::NotRunning) => Err(CliError::fail(NOT_RUNNING)),
        Err(ClientError::Remote(r)) if r.code == ErrorCode::TooLarge.as_str() => {
            if here {
                Ok(None)
            } else {
                Err(CliError::fail(too_large()))
            }
        }
        Err(e) => Err(crate::cli::cmd_app::map_error(e)),
    }
}

/// An online call of an agent runs in the running Writer app, never here: this process cannot read
/// the Keychain and is never handed a value. It sends the call (script, dependencies, files, timeout,
/// secret names) and gets back the scrubbed report. The app grants, shows the user what will run,
/// reads the Keychain and runs the sandbox; without the user's approval of this exact call it
/// answers at once that it is waiting, and nothing runs.
fn run_in_app(ctx: &Ctx, args: &Args, names: &[String], online: bool) -> Result<String, CliError> {
    from_app(send_run(ctx, args, names, online)?, false).map(Option::unwrap_or_default)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::protocol;
    use std::path::Path;

    struct AskLink;

    impl crate::cli::AppLink for AskLink {
        fn call(
            &self,
            _: &Env,
            cmd: &str,
            _: Option<&Path>,
            _: protocol::Routing,
            _: rmpv::Value,
        ) -> Result<rmpv::Value, ClientError> {
            assert_eq!(cmd, super::super::ipc::ASK);
            Ok(protocol::to_wire(&super::super::ipc::AskReply {
                asked: Some(vec!["JIRA_TOKEN".into()]),
                answer: None,
                ok: None,
            })
            .unwrap())
        }
    }

    /// `ask_user_for_secret` decodes the app's typed `AskReply` and reads its fields directly.
    #[test]
    fn the_ask_cli_decodes_its_typed_reply() {
        let data = tempfile::tempdir().unwrap();
        let vault = tempfile::tempdir().unwrap();
        let env = Env {
            app: std::sync::Arc::new(AskLink),
            ..Env::for_tests(Some(data.path().to_path_buf()))
        };
        let ctx = Ctx::new(&env, vault.path(), None);
        let args = Args::new(
            vec![("name", "JIRA_TOKEN"), ("reason", "to call the API")],
            vec![],
        );
        let spec = crate::cli::registry::find("ask_user_for_secret").unwrap();
        let out = ask_user_for_secret(&ctx, &args, spec).unwrap();
        assert!(
            out.contains("JIRA_TOKEN") && out.contains("not answered yet"),
            "{out}"
        );
    }
}
