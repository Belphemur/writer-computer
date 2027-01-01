//! A Python run the app itself makes for a socket call (ADR 2026-12-02 and its second addendum):
//! the engine, the Python feature's scope as the owner of the run's processes, the network gate,
//! and the one place secret values are looked up for a run ([`values`]: grants, the read-time
//! rules, the Keychain). `python:run_online` (a call that names secrets, approved on a
//! `SecretRunCard`) and `skills:run` (a skill's script, approved on the skill's card) both run
//! here, so a run is built, owned, capped and scrubbed one way. No value leaves this module but
//! inside the run: the answer is the scrubbed, capped report ([`answer_text`]).

use super::secrets::{self as engine, Approver, Denied, SecretPairs};
use super::{Engine, Report, Request};
use crate::ipc::{ErrorCode, Host, IpcError};
use std::path::PathBuf;
use std::sync::Arc;

/// How long a socket call that runs a script waits for it: the wait for the user's answer
/// (`CARD_WAIT`, ADR 2026-12-02 addendum D8) the call may have spent first, its install
/// ([`super::INSTALL_TIMEOUT`]) and its script (at most [`super::MAX_TIMEOUT_SECS`]), then a second
/// card's wait a skill's run may ask after it ("Keep these changes?", capped at `CARD_WAIT`) and
/// [`RUN_WAIT_ROOM`] for the answer. The one constant for `python:run_online` and `skills:run`; the
/// socket's server, the CLI's client and the in-app link all wait this (`IpcCommand::timeout`).
pub const RUN_WAIT: std::time::Duration = std::time::Duration::from_secs(
    2 * crate::ipc::CARD_WAIT.as_secs()
        + super::INSTALL_TIMEOUT.as_secs()
        + super::MAX_TIMEOUT_SECS
        + RUN_WAIT_ROOM.as_secs(),
);

/// What [`RUN_WAIT`] leaves past its parts: staging, the copy-back and the answer.
const RUN_WAIT_ROOM: std::time::Duration = std::time::Duration::from_secs(20);

/// The longest a run can take once it starts: its script's timeout and, with dependencies, the
/// install before it. What a call that waited on a card checks against its route's remaining time
/// (`ipc::Budget`) before it runs inline.
pub fn worst_case(timeout: std::time::Duration, has_dependencies: bool) -> std::time::Duration {
    let install = if has_dependencies {
        super::Limits::default().install_timeout
    } else {
        std::time::Duration::ZERO
    };
    timeout + install
}

/// Would this run install anything: `dependencies` (a `run_python` call's argument, empty for a
/// skill run) or PEP 723 inline requirements in `code`, merged as the run merges them
/// (`deps::merge`)? The one rule for every route. What cannot be read installs nothing: the run
/// fails on it before any install.
pub fn may_install(code: &str, dependencies: &str) -> bool {
    super::deps::merge(code, dependencies).is_ok_and(|deps| !deps.is_empty())
}

/// Why a run cannot have the network, or `None` when it can: not while the person has not turned
/// it on, nor where the sandbox runs offline only ([`super::mode`]). The refusal of a call that asks for it
/// (`online=true`, `secrets`; ADR 2026-11-30 addendum 2026-12-03), and what decides the agent's
/// guidance about HTTP.
pub fn online_refusal(network_on: bool) -> Option<String> {
    online_unavailable(network_on).map(|why| match why {
        OnlineUnavailable::SettingOff => {
            "Network is off for Python: turn it on in Settings > Agent > Python, or run without online=true.".into()
        }
        OnlineUnavailable::Sandbox(why) => format!(
            "Python runs offline only here ({why}): run without online=true."
        ),
    })
}

/// Why online runs are not available: the one decision, rendered by [`online_refusal`] (a call's
/// error) and [`online_blocked_note`] (a card's line).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OnlineUnavailable {
    /// `agent.python.network` is off.
    SettingOff,
    /// The sandbox runs offline only, and why.
    Sandbox(String),
}

pub fn online_unavailable(network_on: bool) -> Option<OnlineUnavailable> {
    unavailable_in(network_on, super::mode)
}

/// With no sandbox at all the run itself says so.
fn unavailable_in(
    network_on: bool,
    mode: impl FnOnce() -> super::Mode,
) -> Option<OnlineUnavailable> {
    if !network_on {
        return Some(OnlineUnavailable::SettingOff);
    }
    match mode() {
        super::Mode::OfflineOnly(why) => Some(OnlineUnavailable::Sandbox(why)),
        super::Mode::Online | super::Mode::Nothing(_) => None,
    }
}

/// The line a skill's card says when the skill uses the network and online runs are not available.
pub fn online_blocked_note(network_on: bool) -> Option<String> {
    online_unavailable(network_on).map(|why| match why {
        OnlineUnavailable::SettingOff => "Online runs are off in Settings > Agent".to_string(),
        OnlineUnavailable::Sandbox(why) => format!("Online runs are not available here: {why}"),
    })
}

/// The refusal text of names the agent may not use: they are unknown or not granted to the Agent.
pub fn refusal(refused: &[String], tool: &str) -> String {
    format!(
        "{tool} was not run: {} {} not a secret granted to the agent for this project. The user adds a secret and turns on Agent for it in Settings > Secrets, or saves it from a card in this chat; call list_secrets for the names available",
        refused.join(", "),
        if refused.len() == 1 { "is" } else { "are" }
    )
}

/// The answer when the store or the chat cannot be reached: nothing else is tried.
pub fn unavailable(tool: &str) -> Denied {
    Denied::Unavailable(format!(
        "{tool} was not run: Writer could not read its secrets from the system keychain or the chat is gone"
    ))
}

/// The half of [`values`] that needs no value: every name must be granted to the Agent for the
/// run's `project` and meet the agent's name rule (`check_agent_secret_name`). Checked before the user is asked, so a run that can never go is refused
/// without a card; the values are read after the approval ([`values`]). Loads the store's document
/// on first use, as any read of it does.
pub fn check_granted(
    host: &dyn Host,
    project: &std::path::Path,
    names: &[String],
    tool: &str,
) -> Result<(), Denied> {
    let store = host.secrets().ok_or_else(|| unavailable(tool))?;
    let refused = store
        .refused_for(&engine::CONSUMER, Some(&project.to_string_lossy()), names)
        .map_err(|_| unavailable(tool))?;
    if !refused.is_empty() {
        return Err(Denied::Refused(refusal(&refused, tool)));
    }
    let unusable: Vec<String> = names
        .iter()
        .filter(|n| engine::check_agent_secret_name(n).is_err())
        .cloned()
        .collect();
    if unusable.is_empty() {
        Ok(())
    } else {
        Err(Denied::Refused(rules_refusal(&unusable, tool)))
    }
}

/// The refusal of names (or values) that no longer meet the agent's rules.
fn rules_refusal(unusable: &[String], tool: &str) -> String {
    format!(
        "{tool} was not run: {} no longer meet{} the agent's rules for a secret (a name like JIRA_TOKEN that the sandbox does not set itself, and a value of at least {} bytes); the user can fix it in Settings > Secrets",
        unusable.join(", "),
        if unusable.len() == 1 { "s" } else { "" },
        crate::secret_consumers::rules().agent_min_value_bytes
    )
}

/// The values of `names` for a run: each must be granted to the Agent, and meet the rules again at
/// read time (a value that changed since it was granted, or a name the sandbox sets itself, is
/// never handed over). A secret the user granted to Agent for some projects only is refused in any
/// other: `project` is the run's own (the chat's). Reads the Keychain: blocking code only. The one
/// lookup both callers use; the approval that comes before it is theirs.
pub fn values(
    host: &dyn Host,
    project: &std::path::Path,
    names: &[String],
    tool: &str,
) -> Result<SecretPairs, Denied> {
    let store = host.secrets().ok_or_else(|| unavailable(tool))?;
    let project = project.to_string_lossy();
    let lookup = store
        .values_for(&engine::CONSUMER, Some(&project), names)
        .map_err(|_| unavailable(tool))?;
    if !lookup.refused.is_empty() {
        return Err(Denied::Refused(refusal(&lookup.refused, tool)));
    }
    let unusable: Vec<String> = lookup
        .values
        .0
        .iter()
        .filter(|(name, value)| engine::check_agent_secret(name, value).is_err())
        .map(|(name, _)| name.clone())
        .collect();
    if !unusable.is_empty() {
        return Err(Denied::Refused(rules_refusal(&unusable, tool)));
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

/// The engine this call runs on: the host's own when it gives one (a test's fake), else this
/// machine's.
pub fn engine_of(host: &dyn Host) -> Result<Arc<Engine>, IpcError> {
    if let Some(e) = host.python_engine() {
        return Ok(e);
    }
    let dir = host
        .data_dir()
        .ok_or_else(|| IpcError::new(ErrorCode::Unavailable, "Writer has no data folder here"))?;
    let identity = host.spawn_identity();
    Engine::system(dir, identity.as_ref())
        .map(Arc::new)
        .map_err(|e| IpcError::new(ErrorCode::Unavailable, e.to_string()))
}

/// The home folder a run of the app is resolved in: the engine's (the one its grants are
/// resolved against), else the host identity's, else the system's.
pub fn home_of(host: &dyn Host) -> Option<PathBuf> {
    host.python_engine()
        .and_then(|e| e.home.clone())
        .or_else(|| host.spawn_identity().map(|i| i.home))
        .or_else(crate::plugin_env::home_dir)
}

/// Does the vault `vault` get a copy-on-write layer for scripts (ADR 2026-12-11, 6)? The engine's
/// one decision ([`Engine::layer_for`]) for this host, taken where a vault line is read or a card is
/// built so it agrees with the run. Blocking: it may probe the machine once per vault.
pub fn layered(host: &dyn Host, vault: &std::path::Path) -> bool {
    layer(host, vault) != super::Layer::Mounts
}

/// The layer a script run of `vault` gets from `host` ([`layer_of`]).
pub fn layer(host: &dyn Host, vault: &std::path::Path) -> super::Layer {
    layer_of(host.python_engine(), host.data_dir(), vault)
}

/// The layer of `vault`: the host's own engine (a test's fake) when it gives one, else this
/// machine's, built once per data folder and kept (building it looks the sandbox up, which a
/// debounced form must not do on every keystroke). The engine's settings are never read from it.
pub fn layer_of(
    engine: Option<Arc<Engine>>,
    data_dir: Option<PathBuf>,
    vault: &std::path::Path,
) -> super::Layer {
    static SYSTEM: std::sync::Mutex<Option<(PathBuf, Arc<Engine>)>> = std::sync::Mutex::new(None);
    if let Some(e) = engine {
        return e.layer_for(vault);
    }
    let Some(dir) = data_dir else {
        return super::Layer::Mounts;
    };
    let cached = SYSTEM.lock().ok().and_then(|m| {
        m.as_ref()
            .filter(|(d, _)| *d == dir)
            .map(|(_, e)| e.clone())
    });
    let engine = match cached {
        Some(e) => e,
        None => match Engine::system(dir.clone(), None) {
            Ok(e) => {
                let e = Arc::new(e);
                if let Ok(mut m) = SYSTEM.lock() {
                    *m = Some((dir, e.clone()));
                }
                e
            }
            Err(_) => return super::Layer::Mounts,
        },
    };
    engine.layer_for(vault)
}

/// One run the app makes.
pub struct AppRun {
    /// The vault root (canonical).
    pub vault: PathBuf,
    pub request: Request,
    /// The run's network; an offline run never has it.
    pub network: bool,
    /// Decides a request that names secrets (and hands their values), and one that names none when
    /// `ask` is set; `None` for a run nobody decides.
    pub approver: Option<Box<dyn Approver + Send>>,
    /// The approver decides this run though it names no secret (an agent's online run). Explicit:
    /// the engine never infers it from the approver or the network.
    pub ask: bool,
    /// The chat that asked for the run: it gives the run a place and its token
    /// (`ChatHandle::begin_run`), held until the run ends. Its Stop, end, window and vault fire
    /// that token, which stops the run; a run whose chat already stopped is refused, and so is one
    /// the chat has no place for. `None`: a run of no chat, stopped with its call or the Python
    /// feature.
    pub chat: Option<Arc<dyn crate::ipc::ChatHandle>>,
}

/// Fires the run's own token when the future that awaits the run is dropped before the run
/// answered (its caller went away: a shell tool's limit, a Stop, a closed connection): the run is
/// killed the way its timeout kills it and writes nothing. A late run (`ipc::finish_later`) is
/// awaited by its own task, so it keeps going.
struct StopOnDrop(Option<crate::features::scope::CancelToken>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        if let Some(token) = self.0.take() {
            token.cancel();
        }
    }
}

/// Said when the run's token had already fired when it began (a Stop or the chat's end came
/// first): nothing runs, and it counts as stopped ([`was_stopped`]).
pub const STOPPED_BEFORE_START: &str = "the run was stopped before it started: nothing was run";

/// A run its token stopped (a Stop, the chat's end, the feature's stop) before it ended by itself:
/// nothing of it was written to the vault. A late run that ends so tells the chat nothing
/// ([`was_stopped`]): Stop stops everything (the maintainer's decision, 2026-12-17).
pub const RUN_STOPPED: &str = "the run was stopped: nothing of it was written to the vault";

/// Was this the error of a run its token stopped ([`RUN_STOPPED`], [`STOPPED_BEFORE_START`])?
pub fn was_stopped(e: &IpcError) -> bool {
    e.message == RUN_STOPPED || e.message == STOPPED_BEFORE_START
}

/// Runs `run` off the async threads, owned by the Python feature's scope, and answers its report.
/// Refused, never run unowned, while the feature is not started; an online run is refused the
/// way a tool call is ([`online_refusal`]).
pub async fn run_in_app(host: &Arc<dyn Host>, run: AppRun) -> Result<Report, IpcError> {
    let engine = engine_of(host.as_ref())?;
    let spawner = host.python_spawner().ok_or_else(|| {
        IpcError::new(ErrorCode::Unavailable, "the Python feature is not running")
    })?;
    if run.network {
        if let Some(why) = online_refusal(engine.settings.network) {
            return Err(IpcError::new(ErrorCode::Unavailable, why));
        }
    }
    // the run's own token: fired by the scope's stop, the chat's end, or this future's drop
    // the chat's place for the run, held until the run itself ends (not only its caller's wait)
    let lease = match run.chat.as_ref() {
        Some(chat) => chat
            .begin_run()
            .map_err(|why| IpcError::new(ErrorCode::Unavailable, why))?,
        None => None,
    };
    let token = match lease.as_ref() {
        Some(l) if l.token.is_cancelled() => {
            return Err(IpcError::new(ErrorCode::Unavailable, STOPPED_BEFORE_START))
        }
        Some(l) => crate::features::scope::CancelToken::child_of(&[spawner.token(), &l.token]),
        None => spawner.token().child(),
    };
    // the run is held by its own sandbox, which hides all that the agents' confinement does and more
    let spawner = spawner.with_token(token.clone()).for_own_sandbox();
    let mut stop = StopOnDrop(Some(token.clone()));
    let host = Arc::clone(host);
    let ran = tokio::task::spawn_blocking(move || {
        let _place = lease;
        // the user's folder choices, read here (the keyring) and never taken from the call
        let mut request = run.request;
        request.allowed = host.folder_choices();
        engine.run(
            run.vault,
            &request,
            run.network,
            run.approver.as_deref().map(|a| a as &dyn Approver),
            run.ask,
            &spawner,
        )
    })
    .await;
    // answered: nothing to stop
    stop.0 = None;
    let ran = ran.map_err(|_| IpcError::new(ErrorCode::Internal, "the run did not finish"))?;
    // a run its token stopped is stopped, also one whose report came back fine because the Stop
    // fired during the readback of a staged root: that result is the caller's to apply, and a
    // stopped run writes nothing (a run that applied its own writes already did, before this)
    let result_is_the_callers = ran.as_ref().is_ok_and(|report| report.root.is_some());
    if token.is_cancelled() && (ran.is_err() || result_is_the_callers) {
        return Err(IpcError::new(ErrorCode::Unavailable, RUN_STOPPED));
    }
    ran.map_err(|e| match e {
        super::Error::Denied(Denied::Refused(m)) => IpcError::invalid_args(m),
        other => IpcError::new(ErrorCode::Unavailable, other.to_string()),
    })
}

/// The largest answer frame the socket carries is `protocol::MAX_MESSAGE_BYTES` (1 MiB); the
/// run's text is capped well under it, after scrubbing, so a run that happened is never reported
/// as "too large" once its approval was spent.
const MAX_TEXT: usize = 40 * 1024;
/// What the JSON-escaped answer object may reach: a conservative legacy bound from the old
/// JSON-line protocol (a MessagePack frame carries the text without escaping, so it is smaller).
const MAX_ANSWER_JSON: usize = 56 * 1024;

/// The report text of a run, capped so the answer frame carrying it stays well under the socket
/// limit (the bound is measured on the JSON-escaped text, the longest escape form, so it stays
/// conservative for the MessagePack frame).
pub fn answer_text(text: &str) -> String {
    let mut budget = MAX_TEXT;
    loop {
        let capped = cap_ends(text, budget);
        let value = serde_json::json!({ "ok": true, "text": capped });
        if value.to_string().len() <= MAX_ANSWER_JSON || budget <= 1024 {
            return capped;
        }
        // escapes (`\n`, `\u00XX`) can make a text several times longer: try a smaller one
        budget /= 2;
    }
}

/// The text of a note the agent hears for a run that finished after its call ended: cut to
/// [`MAX_TEXT`] bytes in the middle, the same size cap as [`answer_text`]'s first pass without
/// its JSON-escape reduction loop.
pub fn capped(text: &str) -> String {
    cap_ends(text, MAX_TEXT)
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

#[cfg(test)]
mod cap_tests {
    use super::*;

    /// A note for a run that finished after its call ended is capped like an in-call answer.
    #[test]
    fn a_late_note_is_capped_like_an_in_call_answer() {
        let big = "x".repeat(MAX_TEXT * 3);
        let note = capped(&big);
        assert!(
            note.len() < MAX_TEXT + 64 && note.contains("bytes cut"),
            "{}",
            note.len()
        );
        assert_eq!(note, answer_text(&big));
        assert_eq!(capped("small"), "small");
    }
}

#[cfg(test)]
mod online_tests {
    use super::*;

    #[test]
    fn the_card_note_and_the_refusal_are_one_decision() {
        for (on, why) in [(false, Some(OnlineUnavailable::SettingOff)), (true, None)] {
            assert_eq!(online_unavailable(on), why);
            assert_eq!(online_refusal(on).is_some(), why.is_some());
            assert_eq!(online_blocked_note(on).is_some(), why.is_some());
        }
        assert!(online_refusal(false).unwrap().contains("Settings > Agent"));
        assert!(online_blocked_note(false)
            .unwrap()
            .contains("Settings > Agent"));
    }

    #[test]
    fn a_sandbox_that_runs_offline_only_refuses_the_network_and_says_why() {
        use crate::pysandbox::Mode;
        let offline = || Mode::OfflineOnly("the reason".into());
        assert_eq!(
            unavailable_in(true, offline),
            Some(OnlineUnavailable::Sandbox("the reason".into()))
        );
        // the setting comes first, and asks the machine nothing
        let never = || panic!("asked the machine");
        assert_eq!(
            unavailable_in(false, never),
            Some(OnlineUnavailable::SettingOff)
        );
        // no sandbox: the run's own refusal says so
        assert_eq!(unavailable_in(true, || Mode::Nothing("x".into())), None);
    }
}

#[cfg(test)]
mod run_wait_tests {
    use super::*;

    /// The one wait of a run's socket call outlasts its worst case at the most: the approval card,
    /// the install and the longest script, then the "Keep these changes?" card, with room left.
    #[test]
    fn the_run_wait_outlasts_the_longest_run_and_its_two_cards() {
        let longest = worst_case(
            std::time::Duration::from_secs(super::super::MAX_TIMEOUT_SECS),
            true,
        );
        assert!(RUN_WAIT > 2 * crate::ipc::CARD_WAIT + longest);
    }
}
