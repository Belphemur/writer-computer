//! Everything a run needs from the machine, owned, so the CLI (`writer run_python`) and the app
//! (`python:run_online`, which runs a call that names secrets) build one the same way and a test
//! builds one with a fake interpreter and sandbox.

use super::policy::Layer;
use super::run::{run, Context, Report};
use super::secrets::Approver;
use super::{Error, Limits, Mode, Request, Settings};
use crate::agent_confinement::Rule;
use crate::features::scope::Spawner;
use crate::platform::Os;
use crate::spawn_identity::SpawnIdentity;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Looks a program up (`plugin_env::which` in the app, a fake in a test).
pub type Find = Arc<dyn Fn(&str) -> Option<PathBuf> + Send + Sync>;

pub struct Engine {
    pub os: Os,
    /// Writer's app data folder (the engine owns `python/` in it).
    pub data_dir: PathBuf,
    pub settings: Settings,
    /// The user's home folder, where a run's folder grants are (`pysandbox::grants`).
    pub home: Option<PathBuf>,
    /// The agent's child environment (secrets stripped); a run keeps a few names of it.
    pub env: Vec<(String, String)>,
    pub find: Find,
    pub sandbox: Box<dyn super::Sandbox>,
    /// What a server keeps from its agents, and so from a run ([`Context::server`]).
    pub server: Option<Rule>,
}

/// `agent.python.*` from the global config file in `data_dir` (the CLI reads it like the other
/// features' settings; the app writes it).
pub fn settings_from_config(data_dir: &Path) -> Settings {
    use crate::config::{read_global_bool, read_global_string};
    Settings {
        binary: read_global_string(data_dir, "agent.python.binary")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from),
        network: read_global_bool(data_dir, "agent.python.network").unwrap_or(false),
    }
}

/// What a vault's copy-on-write layer is on this machine, tried once per vault and sandbox.
type Decided = std::sync::Mutex<std::collections::HashMap<(PathBuf, &'static str), Layer>>;

/// How long a refused probe is remembered: a vault that can never get a layer (another volume, a
/// file system with no overlays) does not run the probe, or start `bwrap`, on every run, while a
/// passing state (a full disk) is tried again soon.
const FAILURE_TTL: std::time::Duration = std::time::Duration::from_secs(60);

type Failed = std::sync::Mutex<
    std::collections::HashMap<(PathBuf, &'static str), (std::time::Instant, String)>,
>;

/// The cause of a probe that was refused less than [`FAILURE_TTL`] before `now`.
fn failed_recently(
    failed: &Failed,
    key: &(PathBuf, &'static str),
    now: std::time::Instant,
) -> Option<String> {
    let map = failed.lock().ok()?;
    let (at, cause) = map.get(key)?;
    (now.saturating_duration_since(*at) < FAILURE_TTL).then(|| cause.clone())
}

/// The one decision of the layer (ADR 2026-12-11, 6): what the sandbox offers, and only when `probe`
/// says the machine can do it for this vault (the clone from the vault to the runs' folder, an
/// overlay over the vault). With it, why not when the sandbox offered one and the probe refused: the
/// real cause, for the answer. Pure over `probe`, so a test says both answers without a host.
pub fn decide_layer(
    offered: Layer,
    probe: impl FnOnce(Layer) -> Result<(), String>,
) -> (Layer, Option<String>) {
    match offered {
        Layer::Mounts => (Layer::Mounts, None),
        other => match probe(other) {
            Ok(()) => (other, None),
            Err(why) => (Layer::Mounts, Some(why)),
        },
    }
}

impl Engine {
    /// The layer a run of the vault `vault` gets: decided here once per vault, then handed to every
    /// place that reads a vault line, builds a card or runs the script, so they always agree. A
    /// vault the machine cannot clone (another volume) is on the 2026-12-10 rules.
    pub fn layer_for(&self, vault: &Path) -> Layer {
        self.layer_decision(vault).0
    }

    /// [`Self::layer_for`] and, for a vault the machine cannot give a layer though the sandbox
    /// offers one, the cause the answer names.
    pub fn layer_decision(&self, vault: &Path) -> (Layer, Option<String>) {
        let offered = self.sandbox.layer(&self.data_dir);
        if offered == Layer::Mounts {
            return (Layer::Mounts, None);
        }
        static DECIDED: std::sync::LazyLock<Decided> = std::sync::LazyLock::new(Default::default);
        let key = (vault.to_path_buf(), self.sandbox.name());
        if let Some(l) = DECIDED.lock().ok().and_then(|m| m.get(&key).copied()) {
            return (l, None);
        }
        static FAILED: std::sync::LazyLock<Failed> = std::sync::LazyLock::new(Default::default);
        if let Some(cause) = failed_recently(&FAILED, &key, std::time::Instant::now()) {
            return (Layer::Mounts, Some(cause));
        }
        let base = self.data_dir.join("python");
        let (layer, cause) = decide_layer(offered, |l| {
            std::fs::create_dir_all(&base).map_err(|e| e.to_string())?;
            let base = base.canonicalize().map_err(|e| e.to_string())?;
            match l {
                Layer::Clone => super::stage::clone_probe(vault, &base),
                _ => super::stage::overlay_probe(self.sandbox.as_ref(), vault, &base),
            }
        });
        // a success is kept for good; a failure for a minute only, for it may be the machine's
        // passing state (a full disk)
        if layer != Layer::Mounts {
            if let Ok(mut m) = DECIDED.lock() {
                m.insert(key, layer);
            }
        } else if let (Some(cause), Ok(mut m)) = (&cause, FAILED.lock()) {
            m.insert(key, (std::time::Instant::now(), cause.clone()));
        }
        (layer, cause)
    }

    /// This machine's engine: the real lookup, the host's sandbox and the agent's environment.
    /// On the host `identity` builds the child environment (host dirs, the `ANTHROPIC_*`/
    /// `CLAUDE_CODE_*` drop) and `home` through the one spawn seam; the desktop passes `None`. Not its
    /// `PATH`: the first folder there is the agents' own, and a run starts nothing an agent can write.
    pub fn system(data_dir: PathBuf, identity: Option<&SpawnIdentity>) -> Result<Engine, Error> {
        let find = |name: &str| crate::plugin_env::which(name).ok().flatten();
        let os = Os::current();
        let sandbox = super::host(os, &find)?;
        let login = crate::plugin_env::login_path();
        let mut env = crate::agent::env::child_env_with(identity, &[], &login, None);
        if identity.is_some() {
            env.retain(|(name, _)| name != "PATH");
            env.push(("PATH".into(), login));
        }
        Ok(Engine {
            os,
            settings: settings_from_config(&data_dir),
            home: identity
                .map(|i| i.home.clone())
                .or_else(crate::plugin_env::home_dir),
            data_dir,
            env,
            find: Arc::new(find),
            sandbox,
            server: identity.map(|i| i.rule.clone()),
        })
    }

    /// What its sandbox can run. Only the reason is the machine's ([`super::mode`]), so an engine with
    /// a sandbox of its own (a test's) says nothing of the machine it is on.
    pub fn mode(&self) -> Mode {
        if self.sandbox.online() {
            return Mode::Online;
        }
        match super::mode() {
            less @ Mode::OfflineOnly(_) => less,
            _ => Mode::OfflineOnly(format!("its sandbox is {}", self.sandbox.name())),
        }
    }

    /// Runs `req` over the vault `vault_root` (canonical). `network` is the tool's own (the
    /// offline tool never has it, the online one is only served while the setting is on);
    /// `approver` decides a request that names secrets, and one that names none when `ask` is set
    /// (an agent's online run, approved by the app's card). `spawner` owns the run's processes: the
    /// app passes the Python feature's scope (stopping the feature, closing the vault or quitting
    /// kills the run's process group), the CLI `Spawner::detached()`.
    pub fn run(
        &self,
        vault_root: PathBuf,
        req: &Request,
        network: bool,
        approver: Option<&dyn Approver>,
        ask: bool,
        spawner: &Spawner,
    ) -> Result<Report, Error> {
        let mut settings = self.settings.clone();
        settings.network = network;
        let find = |name: &str| (self.find)(name);
        let (layer, layer_cause) = self.layer_decision(&vault_root);
        let ctx = Context {
            settings,
            data_dir: self.data_dir.clone(),
            vault_root,
            home: self.home.clone(),
            env: self.env.clone(),
            find: &find,
            sandbox: self.sandbox.as_ref(),
            spawner,
            limits: Limits::default(),
            secrets: approver,
            ask,
            boot: super::boot::id(),
            layer,
            layer_cause,
            server: self.server.clone(),
        };
        run(&ctx, req)
    }
}

/// At startup: the run folders and overlay layers of an earlier boot (a crash left them) are deleted.
pub fn sweep_old_runs(data_dir: &std::path::Path) {
    let base = data_dir.join("python");
    super::stage::sweep_old_boots(&base, super::boot::id().as_deref());
}

/// A run's timeout in seconds, the one parser of it (`run_python`'s `timeout=`, `skill_update`'s
/// script, a skill's `run_timeout` and its `metadata.writer-timeout`): absent is the default;
/// anything else is ASCII digits only once trimmed (no sign, no unit, no fraction; leading zeros
/// read as the number, `0600` is 600) from 1 to the most. `key` names the value in the one message
/// of a refusal.
pub fn parse_timeout(key: &str, text: Option<&str>) -> Result<std::time::Duration, String> {
    let secs = match text.map(str::trim) {
        None => super::DEFAULT_TIMEOUT_SECS,
        Some(t) => Some(t)
            .filter(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|t| t.parse::<u64>().ok())
            .filter(|s| (1..=super::MAX_TIMEOUT_SECS).contains(s))
            .ok_or_else(|| {
                format!(
                    "{key} is a whole number of seconds from 1 to {}",
                    super::MAX_TIMEOUT_SECS
                )
            })?,
    };
    Ok(std::time::Duration::from_secs(secs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn a_refused_probe_is_remembered_for_a_minute_and_then_asked_again() {
        let failed = Failed::default();
        let key = (PathBuf::from("/vault"), "bwrap");
        let t0 = Instant::now();
        assert_eq!(failed_recently(&failed, &key, t0), None);
        failed
            .lock()
            .unwrap()
            .insert(key.clone(), (t0, "no overlays here".into()));
        assert_eq!(
            failed_recently(&failed, &key, t0 + Duration::from_secs(30)).as_deref(),
            Some("no overlays here")
        );
        assert_eq!(failed_recently(&failed, &key, t0 + FAILURE_TTL), None);
        let other = (PathBuf::from("/other"), "bwrap");
        assert_eq!(failed_recently(&failed, &other, t0), None);
    }

    struct EnvRestore(Vec<(&'static str, Option<std::ffi::OsString>)>);

    impl Drop for EnvRestore {
        fn drop(&mut self) {
            for (k, v) in self.0.drain(..) {
                match v {
                    Some(v) => std::env::set_var(k, v),
                    None => std::env::remove_var(k),
                }
            }
        }
    }

    #[test]
    fn system_engine_uses_the_host_identity_env_and_home() {
        let _guard = crate::cli::ENV_LOCK.lock();
        // warm the cached login PATH before the dropped variables are set, so no login shell
        // inherits them
        let _ = crate::plugin_env::login_path();
        let keys = [
            "ANTHROPIC_BASE_URL",
            "ANTHROPIC_API_KEY",
            "CLAUDE_CODE_OAUTH_TOKEN",
        ];
        let _restore = EnvRestore(keys.iter().map(|k| (*k, std::env::var_os(k))).collect());
        for k in keys {
            std::env::set_var(k, "operator-secret");
        }
        let data = tempfile::tempdir().unwrap();
        let identity = SpawnIdentity::for_host_data_dir(&data.path().join("writer"));
        let value = |engine: &Engine, name: &str| {
            engine
                .env
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.clone())
        };
        let host = Engine::system(data.path().to_path_buf(), Some(&identity))
            .expect("the system engine builds");
        assert_eq!(host.home, Some(identity.home.clone()));
        for (name, expected) in [
            ("HOME", &identity.home),
            ("TMPDIR", &identity.tmp_dir),
            ("CLAUDE_CONFIG_DIR", &identity.claude_dir),
            ("XDG_DATA_HOME", &identity.agents_data_home()),
        ] {
            assert_eq!(
                value(&host, name).as_deref(),
                Some(expected.to_string_lossy().as_ref()),
                "{name} comes from the identity"
            );
        }
        // nothing an agent writes is looked in: neither its programs nor its home
        let path = value(&host, "PATH").unwrap();
        let agents = identity.home.parent().unwrap();
        assert!(!path.is_empty() && std::env::split_paths(&path).all(|d| !d.starts_with(agents)));
        assert_eq!(host.server, Some(identity.rule.clone()));
        for dropped in keys {
            assert_eq!(
                value(&host, dropped),
                None,
                "{dropped} reached the host engine"
            );
        }

        let desktop =
            Engine::system(data.path().to_path_buf(), None).expect("the system engine builds");
        assert_eq!(desktop.home, crate::plugin_env::home_dir());
        assert_eq!(desktop.server, None);
        assert_eq!(
            value(&desktop, "ANTHROPIC_API_KEY").as_deref(),
            Some("operator-secret"),
            "the desktop path keeps the operator's CLI credential"
        );
        assert_eq!(
            desktop.env,
            crate::agent::env::child_env(
                crate::host_env::vars_utf8().into_iter(),
                &crate::plugin_env::login_path(),
                None,
            )
        );
    }
}
