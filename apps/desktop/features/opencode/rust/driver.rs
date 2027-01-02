//! What the agent asks of OpenCode through the `agent.backends` point: the [`Backend`] value
//! ([`backend`]) and its [`BackendOps`] ([`Driver`]): how a chat connects, how the program is
//! found, the title call and what is done when a chat is deleted. The pure pieces (the adapter,
//! the policy, the transport) are the siblings; this is the glue to the app's servers.

use super::adapter::{self, OpencodeAdapter};
use super::client::{ApiError, Client, SHORT};
use super::config;
use super::models::OpencodeModel;
use super::modes::{Disabled, ModePolicy};
use super::opencode_api::{self as api, CreateSessionBody, GenerateBody, Location, ModelRef};
use super::server::{version_ok, OpencodeServer};
use super::servers::{delete_session, Servers, PROGRAM};
use super::transport::{agents_when_loaded, OpencodeTransport, Policy};
use crate::agent::backend::{
    AgentModel, Backend, BackendOps, ForgetCtx, HelperCtx, ModelsCtx, ModelsFailure, SettingKeys,
    VersionPolicy,
};
use crate::agent::binary::{self, AgentBinaryInfo};
use crate::agent::config_sync::McpProbe;
use crate::agent::events::{McpServerStatus, McpState};
use crate::agent::mcp_auth::{Begun, Failure, NotBegun, SignInAsk};
use crate::agent::mcp_menu::SwitchSpec;
use crate::agent::mcp_servers::ReadServer;
use crate::agent::model_cache;
use crate::agent::title::{sanitize_title, TitleAsker, TitleFailure};
use crate::agent::transport::{Transport, TransportInit};
use crate::features::host_list;
use crate::features::scope::Spawner;
use crate::features::Feature as _;
use parking_lot::Mutex;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

/// The id of the backend: the chat note's `writer-chat-backend`, the settings' namespace.
pub const ID: &str = "opencode";
/// The setting with the slugs of the models switched off in Settings.
const DISABLED_MODELS_SETTING: &str = "agent.opencode.disabled-models";
/// How long the list of MCP servers may take.
const MCP_LIST_WAIT: Duration = Duration::from_secs(20);
/// How long a title call may take, in all (a session made, asked and deleted).
const TITLE_WAIT: Duration = Duration::from_secs(45);
/// The most time the candidates of one title may take together.
const TITLE_TOTAL: Duration = Duration::from_secs(75);

/// The waits of the title calls: production values by default, shorter ones only for a test that
/// needs a wait to run out.
#[derive(Clone, Copy)]
pub struct TitleWaits {
    /// [`TITLE_WAIT`].
    pub call: Duration,
    /// [`TITLE_TOTAL`].
    pub total: Duration,
}

impl Default for TitleWaits {
    fn default() -> Self {
        Self {
            call: TITLE_WAIT,
            total: TITLE_TOTAL,
        }
    }
}

pub struct Driver {
    servers: Arc<Servers>,
    title_waits: TitleWaits,
}

impl Driver {
    /// The policy with the user's switches (models and providers off, read at each use) for the
    /// window `label`: the one rule of a chat's start and of a title call.
    fn switch_policy(&self, label: &str) -> ModePolicy {
        let listed = |setting: &'static str| -> Disabled {
            let (host, window) = (Arc::clone(self.servers.host()), label.to_string());
            Arc::new(move || host_list(&*host, &window, setting))
        };
        let disabled = listed(DISABLED_MODELS_SETTING);
        let providers_off = listed(config::PROVIDERS_OFF_SETTING);
        ModePolicy::new(adapter::table())
            .on_host(self.servers.kind())
            .with_disabled(disabled)
            .with_providers_off(providers_off)
    }
}

/// The backend value the feature answers `agent.backends` with.
pub fn backend(servers: Arc<Servers>) -> Arc<Backend> {
    backend_with(servers, TitleWaits::default())
}

/// [`backend`] whose title calls wait `title_waits`.
pub fn backend_with(servers: Arc<Servers>, title_waits: TitleWaits) -> Arc<Backend> {
    Arc::new(Backend::new(
        ID,
        &OpencodeAdapter,
        Arc::new(Driver {
            servers,
            title_waits,
        }),
    ))
}

/// An OpenCode session id: `ses_` and letters or digits (the shape of the fixtures and of the
/// ids the server hands out). Checked before it reaches a URL.
pub fn session_id_ok(id: &str) -> bool {
    id.strip_prefix("ses_")
        .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_alphanumeric()))
}

/// The rows of the server as the agent knows a model, less the ones it has off.
fn agent_models(rows: &[OpencodeModel]) -> Vec<AgentModel> {
    let on = rows.iter().filter(|m| m.available).cloned();
    on.map(|m| AgentModel {
        id: m.id,
        resolves_to: None,
        label: m.name,
        description: Some(m.provider),
        supports_effort: m.reasoning,
        effort_levels: m.variants,
        images: m.image,
        pdfs: m.pdf,
    })
    .collect()
}

/// The models of the window's server for the pane and Settings, kept as the last known list on the
/// way: a send checks a chat's files against that one (`files::refuse_unreadable`).
pub fn models_kept(
    servers: &Servers,
    label: &str,
    root: &Path,
) -> Result<Vec<OpencodeModel>, String> {
    let rows = servers.models(label, root)?;
    model_cache::keep(servers.app_data(), ID, &agent_models(&rows));
    Ok(rows)
}

impl BackendOps for Driver {
    fn label(&self) -> &'static str {
        static NAME: LazyLock<String> = LazyLock::new(|| {
            let manifest = super::Opencode.manifest();
            manifest.expect("the manifest is valid").name
        });
        &NAME
    }

    fn setting_keys(&self) -> &'static SettingKeys {
        config::setting_keys()
    }

    fn find(&self, spawner: &Spawner, override_path: Option<&str>) -> Option<PathBuf> {
        binary::find_with(spawner, &PROGRAM, override_path)
    }

    fn detect(
        &self,
        spawner: &Spawner,
        override_path: Option<&str>,
        _injected: &[(String, String)],
    ) -> AgentBinaryInfo {
        detect(spawner, override_path)
    }

    /// The managed skills are installed in `.claude/skills` and `.agents/skills` alike; Writer's
    /// config lists `.claude/skills` for OpenCode (`skills`), so what is installed there is loaded
    /// (`.agents/skills` reaches a chat through its user skills, ADR 2026-12-02).
    fn skills_installed(&self, root: &Path) -> bool {
        crate::managed_skills::claude_skills_installed(root)
    }

    fn version_policy(&self, found: Option<&str>) -> VersionPolicy {
        version_policy_for(found)
    }

    fn session_id_ok(&self, id: &str) -> bool {
        session_id_ok(id)
    }

    /// The MCP switches (ADR 2026-11-24): `agent.opencode.enabled-mcp-servers`, off unless listed.
    /// They are in force at once: Writer's config file renders them as policies and placeholders
    /// and the server reads it again (`mcp_apply`).
    fn mcp_switches(&self) -> Option<SwitchSpec> {
        Some(config::MCP_SWITCHES)
    }

    /// What the server reports (`GET /api/mcp`, the one mapper of `SessionStarted`) together with
    /// the names it found in the user's config: a server held off by the deny-all policies is not
    /// listed by the server, so it is a `disabled` row. What the server listed is kept as known,
    /// so it can be switched (a built-in server too).
    fn mcp_list(
        &self,
        ctx: &HelperCtx<'_>,
        _probe: &dyn McpProbe,
    ) -> Result<Vec<McpServerStatus>, String> {
        let server = self.servers.ensure_up(ctx.label, ctx.root)?;
        let client = server.connection().ok_or("OpenCode is not running")?.client;
        let mut rows = server
            .io()
            .call(
                async move { client.get(&api::MCP, &[]).await },
                MCP_LIST_WAIT,
            )
            .ok_or("OpenCode did not answer")?
            .map(api::mcp_statuses)
            .map_err(|_| "OpenCode could not list its MCP servers".to_string())?;
        server.learn_mcp(rows.iter().map(|s| s.name.clone()));
        let held_off: Vec<McpServerStatus> = server
            .mcp_known()
            .into_iter()
            .filter(|n| !rows.iter().any(|s| &s.name == n))
            .map(|name| McpServerStatus {
                name,
                status: McpState::Disabled,
                in_process: false,
            })
            .collect();
        rows.extend(held_off);
        Ok(rows)
    }

    fn mcp_definitions(
        &self,
        ctx: &HelperCtx<'_>,
        _probe: &dyn McpProbe,
    ) -> Result<Vec<ReadServer>, String> {
        let server = self.servers.ensure_up(ctx.label, ctx.root)?;
        server.mcp_definitions()
    }

    fn mcp_can_check(&self) -> bool {
        true
    }

    fn mcp_auth_start(&self, ctx: &HelperCtx<'_>, ask: &SignInAsk<'_>) -> Result<Begun, NotBegun> {
        let server = self.servers.ensure_up(ctx.label, ctx.root);
        // nothing is lost by it, begun or not
        Ok(super::mcp_signin::start(
            server.map_err(|_| Failure::NoAnswer)?,
            ask,
        )?)
    }

    fn mcp_replaced(&self, label: &str) {
        self.servers.mcp_replaced(label);
    }

    /// A switch changed: the config is rendered again and read again when no turn runs.
    fn mcp_apply(&self, ctx: &HelperCtx<'_>) -> Result<(), String> {
        self.servers.reapply(ctx.label)
    }

    fn connect(&self, init: TransportInit) -> Result<Arc<dyn Transport>, String> {
        let server = self.servers.server(&init.label, &init.root)?;
        let policy = self.switch_policy(&init.label).for_vault(init.root.clone());
        Ok(Arc::new(OpencodeTransport::new(
            init,
            server,
            Arc::new(policy),
        )))
    }

    /// The server's models less the ones it has off. The list belongs to the server of a vault, so
    /// with none open there is no answer.
    fn models(&self, ctx: &ModelsCtx<'_>) -> Result<Vec<AgentModel>, ModelsFailure> {
        let failed = |why: &str| {
            log::warn!(target: "opencode", "opencode: no model list: {why}");
            ModelsFailure::Failed
        };
        let (label, root) = ctx.vault.ok_or_else(|| failed("no vault is open"))?;
        let rows = self.servers.models(label, root).map_err(|e| failed(&e))?;
        Ok(agent_models(&rows))
    }

    /// Its server swaps a file the model does not read for a note to the model.
    fn models_say_what_they_read(&self) -> bool {
        true
    }

    /// The rule of a chat's start.
    fn refuse_model(&self, label: &str, id: &str) -> Option<String> {
        match ModelRef::parse(id) {
            Some(model) => self.switch_policy(label).refuse_model(&model),
            None => Some(format!("{id} is not a model of OpenCode")),
        }
    }

    fn titler<'a>(&self, ctx: &HelperCtx<'a>) -> Option<Box<dyn TitleAsker + 'a>> {
        // up already for a chat that is open; started (and its config written) for one that is not
        let server = self
            .servers
            .ensure_up(ctx.label, ctx.root)
            .inspect_err(
                |e| log::warn!(target: "opencode", "opencode: no title call (no server): {e}"),
            )
            .ok()?;
        // a title session that could not be deleted is kept to be deleted at the next start
        let (servers, root) = (Arc::clone(&self.servers), ctx.root.to_path_buf());
        let leaked: Leaked = Arc::new(move |id| servers.record(&root, id));
        // the models and providers the user switched off are never asked, by the rule a chat's
        // own start uses
        let policy = self.switch_policy(ctx.label);
        let off: Off = Arc::new(move |m| policy.refuse_model(m).is_some());
        Some(titler_for(
            server,
            ctx.cwd.to_path_buf(),
            leaked,
            off,
            self.title_waits,
        ))
    }

    /// Deleted now when the server is up, else kept and deleted when one starts: nothing is started
    /// just to delete.
    fn forget(&self, ctx: &ForgetCtx<'_>) {
        if session_id_ok(ctx.session_id) {
            self.servers.forget(ctx.label, ctx.root, ctx.session_id);
        }
    }
}

/// The title call on `server`, run in the chat's own directory `cwd`.
pub(super) fn titler_for<'a>(
    server: Arc<OpencodeServer>,
    cwd: PathBuf,
    leaked: Leaked,
    off: Off,
    waits: TitleWaits,
) -> Box<dyn TitleAsker + 'a> {
    Box::new(Asker {
        server,
        cwd,
        leaked,
        off,
        waits,
        started: Instant::now(),
    })
}

/// Whether a model is switched off (itself or its provider): never asked for a title.
pub(super) type Off = Arc<dyn Fn(&ModelRef) -> bool + Send + Sync>;

/// Told the id of a title session that is still there after the call (it could not be deleted, or
/// the call was cut short by the server stopping).
pub(super) type Leaked = Arc<dyn Fn(&str) + Send + Sync>;

/// The title call: a throwaway session on Writer's title agent and the model asked for (the cheap
/// tier, so the cost of a title is the cheap model's, never the chat's), one `generate`, then the
/// session is deleted. OpenCode's own title agent stays switched off in Writer's config (A5).
struct Asker {
    server: Arc<OpencodeServer>,
    cwd: PathBuf,
    leaked: Leaked,
    off: Off,
    waits: TitleWaits,
    /// When the title was first asked: the overall cap [`TITLE_TOTAL`] counts from here.
    started: Instant,
}

/// The models a title call tries: the cheap tier's when it is a `provider/model`, then the
/// chat's own when it differs. [`Asker::candidates`] adds the server's default model after them.
pub fn title_candidates(setting: Option<&str>, chat_model: Option<&str>) -> Vec<Option<String>> {
    let usable = |m: Option<&str>| {
        m.map(str::trim)
            .and_then(ModelRef::parse)
            .map(|r| ModelRef { variant: None, ..r })
            .map(|r| r.slug())
    };
    let cheap = usable(setting);
    let chat = usable(chat_model).filter(|c| Some(c) != cheap.as_ref());
    [cheap, chat].into_iter().flatten().map(Some).collect()
}

/// How a failed request counts for the title. Only the provider's own failure is `Provider`: a
/// `ServiceUnavailableError` (the contract's answer of `generate` when the model cannot run) or a
/// 5xx with no tag; anything else (a session or location not found, a bad request, a refusal) is
/// `Other`. NOT captured: the server's answer to a usage limit on `generate` (the capture is a
/// 503 `ServiceUnavailableError`, `fixtures/title-agent.json`; a 429 or another tag is not seen).
fn failure_of(e: &ApiError) -> TitleFailure {
    match e {
        ApiError::Status { status, tag }
            if tag == "ServiceUnavailableError" || (tag.is_empty() && *status >= 500) =>
        {
            TitleFailure::Provider
        }
        _ => TitleFailure::Other,
    }
}

/// What is left of the title's budget for one call, `None` when the cap is spent.
fn budget_left(waits: TitleWaits, started: Instant, now: Instant) -> Option<Duration> {
    waits
        .total
        .checked_sub(now.saturating_duration_since(started))
        .filter(|d| !d.is_zero())
        .map(|d| d.min(waits.call))
}

impl Asker {
    /// The server's own default model for this folder, as `provider/model`; `None` when it has
    /// none or cannot say.
    fn default_model(&self) -> Option<String> {
        let conn = self.server.connection()?;
        let client = conn.client.clone();
        let dir = self.cwd.to_string_lossy().into_owned();
        let reply = self
            .server
            .io()
            .call(
                async move {
                    client
                        .request(
                            &api::MODEL_DEFAULT,
                            &[],
                            &[("location[directory]", dir.as_str())],
                            None,
                            SHORT,
                        )
                        .await
                },
                SHORT,
            )?
            .inspect_err(|e| {
                log::debug!(target: "opencode", "opencode: no default model for the title: {e}");
            })
            .ok()?;
        Some(api::default_model_ref(&reply)?.slug())
    }
}

impl TitleAsker for Asker {
    fn candidates(&self, setting: Option<&str>, chat_model: Option<&str>) -> Vec<Option<String>> {
        let mut named = title_candidates(setting, chat_model);
        // the server's default, last: asked by its name so it goes through the same off check
        if let Some(default) = self.default_model() {
            if !named.contains(&Some(default.clone())) {
                named.push(Some(default));
            }
        }
        named
            .into_iter()
            .filter(|m| {
                let off = m
                    .as_deref()
                    .and_then(ModelRef::parse)
                    .is_some_and(|r| (self.off)(&r));
                if off {
                    log::debug!(target: "opencode", "opencode: a title model is switched off, skipped");
                }
                !off
            })
            .collect()
    }

    fn ask(
        &self,
        model: Option<&str>,
        _system: &str,
        prompt: &str,
    ) -> Result<String, TitleFailure> {
        let Some(budget) = budget_left(self.waits, self.started, Instant::now()) else {
            log::debug!(target: "opencode", "opencode: title call skipped (the time for titles is spent)");
            return Err(TitleFailure::Other);
        };
        let reply = self.ask_raw(config::TITLE_WRITER_AGENT, model, prompt, budget)?;
        sanitize_title(&reply).ok_or_else(|| {
            // never the text itself: only that nothing usable was left of the reply
            log::debug!(target: "opencode", "opencode: title reply held nothing usable");
            TitleFailure::Rejected
        })
    }

    /// The same throwaway session for a longer answer (the branch summary), on Writer's handoff
    /// agent: its system prompt is the handoff one (config), so only the prompt goes, and `timeout`
    /// (the shared text wait, or what is left of the caller's deadline) is the call's budget. The
    /// reply is checked by the caller, which falls back to the replay of the note when it is not a
    /// summary.
    fn ask_text(
        &self,
        model: Option<&str>,
        _system: &str,
        prompt: &str,
        timeout: Duration,
    ) -> Result<String, TitleFailure> {
        let text = self.ask_raw(config::HANDOFF_WRITER_AGENT, model, prompt, timeout)?;
        let text = text.trim();
        if text.is_empty() {
            return Err(TitleFailure::Rejected);
        }
        Ok(text.to_string())
    }
}

impl Asker {
    /// One call on Writer's `agent` (the title or the handoff agent), within `budget`: the model's
    /// reply, untouched.
    fn ask_raw(
        &self,
        agent: &'static str,
        model: Option<&str>,
        prompt: &str,
        budget: Duration,
    ) -> Result<String, TitleFailure> {
        let model =
            ModelRef::parse(model.ok_or(TitleFailure::NoModel)?).ok_or(TitleFailure::NoModel)?;
        let Some(conn) = self.server.connection() else {
            log::debug!(target: "opencode", "opencode: title call skipped (the server is not running)");
            return Err(TitleFailure::Other);
        };
        let client = conn.client.clone();
        // the system prompt is the agent's own (Writer's config), so only the prompt goes
        let (directory, text) = (self.cwd.to_string_lossy().into_owned(), prompt.to_string());
        let open = Arc::new(Mutex::new(None));
        let title = self
            .server
            .io()
            .call(
                generate(
                    client,
                    Arc::clone(&self.server),
                    OneShot {
                        directory,
                        agent,
                        model,
                        prompt: text,
                    },
                    Arc::clone(&open),
                    tokio::time::Instant::now() + budget,
                ),
                // the call ends itself at its deadline, then deletes its session: this is only
                // the backstop, so two candidates never overlap
                budget + SHORT * 2,
            )
            .unwrap_or(Err(TitleFailure::Other));
        // the runtime may have stopped under the call (the window closed): the session is still
        // there, so it is kept to be deleted at the next start
        if let Some(id) = open.lock().take() {
            (self.leaked)(&id);
        }
        title
    }
}

/// What one throwaway call asks: the folder, Writer's agent to run as (title or handoff), the
/// model and the prompt.
struct OneShot {
    directory: String,
    agent: &'static str,
    model: ModelRef,
    prompt: String,
}

/// Waits for the call's agent to be in force, makes the session on it, asks, deletes it (whatever
/// the answer was), all before `deadline`.
async fn generate(
    client: Client,
    server: Arc<OpencodeServer>,
    call: OneShot,
    open: Arc<Mutex<Option<String>>>,
    deadline: tokio::time::Instant,
) -> Result<String, TitleFailure> {
    let OneShot {
        directory,
        agent,
        model,
        prompt,
    } = call;
    // a server that has just started lists only its own agents for a moment
    match agents_when_loaded(&client, Some(agent), deadline).await {
        Ok(Some(_)) => {}
        Ok(None) => {
            log::debug!(target: "opencode", "opencode: the one-shot agent never came in force");
            return Err(TitleFailure::Other);
        }
        Err(e) => {
            log::debug!(target: "opencode", "opencode: agent list for the title failed: {e}");
            return Err(failure_of(&e));
        }
    }
    let body = CreateSessionBody {
        location: Location { directory },
        model: Some(model),
        // not the chat's `writer` agent: no persona, no tools, just the agent's own prompt
        agent: Some(agent.to_string()),
        // nothing to run in a one-shot call: every tool is denied, whatever the agent's own rules
        permissions: Some(vec![config::rule("*", "deny")]),
        ..Default::default()
    };
    // the create is bound by the deadline too: nothing is made when nothing is left
    let left = |at: tokio::time::Instant| {
        Some(at.saturating_duration_since(tokio::time::Instant::now())).filter(|d| !d.is_zero())
    };
    let Some(create_wait) = left(deadline).map(|d| d.min(SHORT)) else {
        log::debug!(target: "opencode", "opencode: no time left to make the title session");
        return Err(TitleFailure::Other);
    };
    let made = client
        .send(&api::SESSION_CREATE, &[], &body, create_wait)
        .await
        .inspect_err(|e| log::debug!(target: "opencode", "opencode: title session not made: {e}"))
        .map_err(|e| failure_of(&e))?;
    let Some(id) = made["data"]["id"].as_str().map(str::to_string) else {
        log::debug!(target: "opencode", "opencode: title session answer had no id");
        return Err(TitleFailure::Other);
    };
    // not a chat's turn: it must not hold a reload, nor count as a running turn
    server.untrack(&id);
    *open.lock() = Some(id.clone());
    // the request is cut at the deadline (the future is dropped), so the delete below always runs
    let generate_wait = left(deadline).unwrap_or(Duration::from_millis(1));
    let reply = client
        .send(
            &api::GENERATE,
            &[("sessionID", &id)],
            &GenerateBody { prompt },
            generate_wait,
        )
        .await;
    // whatever the answer was, the session goes; one that is not deleted is the caller's to keep
    if delete_session(&client, &id).await {
        *open.lock() = None;
    }
    let reply = reply
        .inspect_err(|e| log::debug!(target: "opencode", "opencode: title generate failed: {e}"))
        .map_err(|e| failure_of(&e))?;
    reply["data"]["text"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| {
            log::debug!(target: "opencode", "opencode: title generate answered without text");
            TitleFailure::Rejected
        })
}

/// The OpenCode version rule for a found version (`contract/VERSION` is the minimum; a newer
/// minor is accepted, a newer major refused) and the refusal text the user reads. One source for
/// the desktop status, a chat's start and the host `host.info` rows.
pub fn version_policy_for(found: Option<&str>) -> VersionPolicy {
    let min = api::MIN_VERSION.to_string();
    let supported = found.map(version_ok);
    let version_issue = found
        .and_then(super::server::version_issue)
        .map(super::server::VersionIssue::wording);
    VersionPolicy {
        supported,
        min_version: Some(min),
        version_issue,
    }
}

/// The program as found and probed, with the version rule filled in: the one detection, for a
/// chat's start and for Settings. OpenCode needs no injected credential (its login lives in its
/// own data dir); its `--version` probe never receives another backend's environment.
pub fn detect(spawner: &Spawner, override_path: Option<&str>) -> AgentBinaryInfo {
    let mut info = binary::detect_program(spawner, &PROGRAM, override_path, false, &[]);
    let policy = version_policy_for(info.version.as_deref());
    info.supported = policy.supported;
    info.min_version = policy.min_version;
    info
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(status: u16, tag: &str) -> ApiError {
        ApiError::Status {
            status,
            tag: tag.into(),
        }
    }

    #[test]
    fn only_the_providers_own_failure_is_a_provider_failure() {
        for (e, want) in [
            (
                status(503, "ServiceUnavailableError"),
                TitleFailure::Provider,
            ),
            (status(500, ""), TitleFailure::Provider),
            (status(404, "SessionNotFoundError"), TitleFailure::Other),
            (status(404, "LocationNotFoundError"), TitleFailure::Other),
            (status(400, "InvalidRequestError"), TitleFailure::Other),
            (status(401, "UnauthorizedError"), TitleFailure::Other),
            (status(502, "ProviderRequestError"), TitleFailure::Other),
            (ApiError::Timeout, TitleFailure::Other),
            (ApiError::Transport("x".into()), TitleFailure::Other),
        ] {
            assert_eq!(failure_of(&e), want, "{e}");
        }
    }

    #[test]
    fn version_policy_for_reports_the_rule_and_the_refusal_wording() {
        use super::super::server::VersionIssue;
        let min = api::MIN_VERSION;
        let ok = version_policy_for(Some(min));
        assert_eq!(ok.supported, Some(true));
        assert_eq!(ok.min_version.as_deref(), Some(min));
        assert_eq!(ok.version_issue, None);
        let old = version_policy_for(Some("1.0.0"));
        assert_eq!(old.supported, Some(false));
        assert_eq!(old.min_version.as_deref(), Some(min));
        assert_eq!(
            old.version_issue.as_deref(),
            Some(format!("Not supported: update to {min} or newer").as_str())
        );
        assert_eq!(
            old.version_issue
                .as_deref()
                .and_then(VersionIssue::from_wording),
            Some(VersionIssue::TooOld)
        );
        let major = version_policy_for(Some("99.0.0"));
        assert_eq!(major.supported, Some(false));
        assert_eq!(major.version_issue.as_deref(), Some("Not supported yet"));
        assert_eq!(
            major
                .version_issue
                .as_deref()
                .and_then(VersionIssue::from_wording),
            Some(VersionIssue::NewerMajor)
        );
        let unknown = version_policy_for(None);
        assert_eq!(unknown.supported, None);
        assert_eq!(unknown.min_version.as_deref(), Some(min));
        assert_eq!(unknown.version_issue, None);
    }

    #[test]
    fn the_budget_of_a_call_is_what_is_left_and_ends_at_the_cap() {
        let t0 = Instant::now();
        let w = TitleWaits::default();
        assert_eq!(budget_left(w, t0, t0), Some(TITLE_WAIT));
        assert_eq!(
            budget_left(w, t0, t0 + TITLE_TOTAL - TITLE_WAIT / 2),
            Some(TITLE_WAIT / 2)
        );
        assert_eq!(budget_left(w, t0, t0 + TITLE_TOTAL), None);
    }
}
