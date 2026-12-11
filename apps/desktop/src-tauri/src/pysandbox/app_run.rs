//! A Python run the app itself makes for a socket call (ADR 2026-12-02 and its second addendum):
//! the engine, the Python feature's scope as the owner of the run's processes, the network gate,
//! and the one place secret values are looked up for a run ([`values`]: grants, the read-time
//! rules, the Keychain). `python:run_online` (a call that names secrets, approved on a
//! `SecretRunCard`) and `skills:run` (a skill's script, approved on the skill's card) both run
//! here, so a run is built, owned, capped and scrubbed one way. No value leaves this module but
//! inside the run: the answer is the scrubbed, capped report ([`answer`]).

use super::secrets::{self as engine, Approver, Denied, SecretPairs};
use super::{Engine, Report, Request};
use crate::ipc::{ErrorCode, Host, IpcError};
use std::path::PathBuf;
use std::sync::Arc;

/// How long a socket call that runs a script waits for it: its install (180 s) and its script (300 s
/// at most), after the wait for the user's answer (`CARD_WAIT`, ADR 2026-12-02 addendum D8) that
/// the call may have spent first. The one constant for `python:run_online` and `skills:run`.
pub const RUN_WAIT: std::time::Duration = std::time::Duration::from_secs(600);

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

/// Why a run cannot have the network, or `None` when it can: not on Linux (its sandbox cannot keep
/// a script from localhost and the host's local sockets while the network is on, ADR 2026-11-30),
/// and not while the person has not turned it on. The refusal of a call that asks for it
/// (`online=true`, `secrets`; ADR 2026-11-30 addendum 2026-12-03), and what decides the agent's
/// guidance about HTTP.
pub fn online_refusal(os: crate::platform::Os, network_on: bool) -> Option<String> {
    online_unavailable(os, network_on).map(|why| {
        match why {
            OnlineUnavailable::Linux => {
                "Network is not available for Python on Linux yet: run without online=true."
            }
            OnlineUnavailable::SettingOff => {
                "Network is off for Python: turn it on in Settings > Agent > Python, or run without online=true."
            }
        }
        .into()
    })
}

/// Why online runs are not available: the one decision, rendered by [`online_refusal`] (a call's
/// error) and [`online_blocked_note`] (a card's line).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnlineUnavailable {
    /// Linux never (its sandbox cannot keep a script from local sockets while the network is on).
    Linux,
    /// `agent.python.network` is off.
    SettingOff,
}

pub fn online_unavailable(os: crate::platform::Os, network_on: bool) -> Option<OnlineUnavailable> {
    if os == crate::platform::Os::Linux {
        return Some(OnlineUnavailable::Linux);
    }
    (!network_on).then_some(OnlineUnavailable::SettingOff)
}

/// The line a skill's card says when the skill uses the network and online runs are not available.
pub fn online_blocked_note(os: crate::platform::Os, network_on: bool) -> Option<String> {
    online_unavailable(os, network_on).map(|why| {
        match why {
            OnlineUnavailable::Linux => "Online runs are not available on Linux yet",
            OnlineUnavailable::SettingOff => "Online runs are off in Settings > Agent",
        }
        .into()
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
    Engine::system(dir)
        .map(Arc::new)
        .map_err(|e| IpcError::new(ErrorCode::Unavailable, e.to_string()))
}

/// Does the vault `vault` get a copy-on-write layer for scripts (ADR 2026-12-11, 6)? The engine's
/// one decision ([`Engine::layer_for`]) for this host, taken where a vault line is read or a card is
/// built so it agrees with the run. Blocking: it may probe the machine once per vault.
pub fn layered(host: &dyn Host, vault: &std::path::Path) -> bool {
    layer_of(host.python_engine(), host.data_dir(), vault) != super::Layer::Mounts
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
        None => match Engine::system(dir.clone()) {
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
        if let Some(why) = online_refusal(engine.os, engine.settings.network) {
            return Err(IpcError::new(ErrorCode::Unavailable, why));
        }
    }
    let host = Arc::clone(host);
    tokio::task::spawn_blocking(move || {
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
    .await
    .map_err(|_| IpcError::new(ErrorCode::Internal, "the run did not finish"))?
    .map_err(|e| match e {
        super::Error::Denied(Denied::Refused(m)) => IpcError::invalid_args(m),
        other => IpcError::new(ErrorCode::Unavailable, other.to_string()),
    })
}

/// The largest answer line the socket carries is 64 KiB (`protocol::MAX_MESSAGE_BYTES`); the
/// run's text is capped well under it, after scrubbing, so a run that happened is never reported
/// as "too large" once its approval was spent.
const MAX_TEXT: usize = 40 * 1024;
/// What the whole answer line may reach once JSON has escaped the text.
const MAX_LINE: usize = 56 * 1024;

pub fn answer(ok: bool, text: &str) -> serde_json::Value {
    let mut budget = MAX_TEXT;
    loop {
        let value = serde_json::json!({ "ok": ok, "text": cap_ends(text, budget) });
        if value.to_string().len() <= MAX_LINE || budget <= 1024 {
            return value;
        }
        // escapes (`\n`, `\u00XX`) can make a text several times longer: try a smaller one
        budget /= 2;
    }
}

/// The text of a note the agent hears for a run that finished after its call ended: capped like
/// an in-call answer (`answer`), the one cap.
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
        assert_eq!(note, answer(true, &big)["text"].as_str().unwrap());
        assert_eq!(capped("small"), "small");
    }
}

#[cfg(test)]
mod online_tests {
    use super::*;
    use crate::platform::Os;

    #[test]
    fn the_card_note_and_the_refusal_are_one_decision() {
        for (os, on, why) in [
            (Os::Linux, true, Some(OnlineUnavailable::Linux)),
            (Os::Linux, false, Some(OnlineUnavailable::Linux)),
            (Os::MacOs, false, Some(OnlineUnavailable::SettingOff)),
            (Os::MacOs, true, None),
        ] {
            assert_eq!(online_unavailable(os, on), why);
            assert_eq!(online_refusal(os, on).is_some(), why.is_some());
            assert_eq!(online_blocked_note(os, on).is_some(), why.is_some());
        }
        assert!(online_refusal(Os::MacOs, false)
            .unwrap()
            .contains("Settings > Agent"));
        assert!(online_blocked_note(Os::MacOs, false)
            .unwrap()
            .contains("Settings > Agent"));
    }
}
