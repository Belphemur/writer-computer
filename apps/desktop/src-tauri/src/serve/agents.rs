//! What the headless host knows and runs about the agent CLIs (SPECs/server-mode-spec.md §5.3–5.4):
//! detection with the host's directories, `agents.install`/`agents.update` through each vendor's
//! official installer/updater as `writer-agent`, and the OpenCode `auth import` on stdin from the
//! stored export. Everything runs with the host spawn identity (uid/gid 1000, caps cleared) and
//! never logs credentials or output containing them.

use crate::agent::api::BACKENDS;
use crate::agent::backend::VersionPolicy;
use crate::agent::binary::{self, AgentBinaryInfo, Program, CLAUDE};
use crate::agent::env;
use crate::agent::ports::CredentialsPort;
use crate::agent::program_file::{self, ProgramFile};
use crate::control::commands::{CREDENTIAL_CLAUDE_KEY, CREDENTIAL_OPENCODE_KEY};
use crate::features::scope::Spawner;
use crate::plugin_secrets::PluginSecrets;
use crate::spawn_identity::SpawnIdentity;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// How long an installer/updater may take (SPECs/server-mode-spec.md §4.3: 10 min).
pub const INSTALL_TIMEOUT: Duration = Duration::from_secs(600);
/// How long `opencode auth import` may take.
pub const AUTH_IMPORT_TIMEOUT: Duration = Duration::from_secs(30);
/// The `credentials.put` control deadline: the handler may run `opencode auth import`
/// (`AUTH_IMPORT_TIMEOUT`) plus the secret store write and its margin.
pub const CREDENTIALS_PUT_TIMEOUT: Duration = Duration::from_secs(40);
/// The `host.info` control deadline: `statuses` runs Claude's sign-in and version probes plus
/// OpenCode's version probe sequentially, each bounded by `binary::PROBE_TIMEOUT` (3 x 5 s), after
/// two looks per program as the agent (4 x `program_file::LOOK_WAIT` = 12 s), plus process-start
/// and identity-read margin.
pub const STATUS_CALL_TIMEOUT: Duration = Duration::from_secs(40);
const _: () = assert!(
    3 * binary::PROBE_TIMEOUT.as_secs() + 4 * program_file::LOOK_WAIT.as_secs() + 10
        <= STATUS_CALL_TIMEOUT.as_secs()
);
/// The `agents.install`/`agents.update` control deadline: the 10-minute installer
/// (`INSTALL_TIMEOUT`), the post-install probes (3 x `binary::PROBE_TIMEOUT` = 15 s), the looks for
/// the program (`program_file::LOOK_WAIT` each) and a possible OpenCode auth import
/// (`AUTH_IMPORT_TIMEOUT` = 30 s), plus margin.
pub const INSTALL_CALL_TIMEOUT: Duration = Duration::from_secs(700);

/// The agent backend ids the host supports.
pub const BACKEND_CLAUDE: &str = "claude";
pub const BACKEND_OPENCODE: &str = "opencode";

/// The host secret-store account recording the digest of the last OpenCode auth export that
/// `opencode auth import` accepted (never the export itself): `credentials.status` and
/// `host.info` report OpenCode configured only while the stored export matches it.
pub const CREDENTIAL_OPENCODE_IMPORTED_KEY: &str = "features.credentials.opencode.imported";

/// The OpenCode program descriptor: the binary and the installer's own folder (relative home).
pub const OPENCODE: Program = Program {
    name: "opencode",
    extra_dirs: &[".opencode/bin"],
};

/// The host's `CredentialsPort`: reads the stored Claude login from the host secret store and
/// hands `CLAUDE_CODE_OAUTH_TOKEN` to the child environment at spawn (never the process env).
pub struct HostCredentials {
    secrets: Option<Arc<PluginSecrets>>,
}

impl HostCredentials {
    pub fn new(secrets: Option<Arc<PluginSecrets>>) -> Self {
        Self { secrets }
    }
}

/// The injected vars for one backend child from the host secret store: only Claude receives
/// `CLAUDE_CODE_OAUTH_TOKEN`; OpenCode's login is imported into its own data dir (the export
/// travels on stdin), so OpenCode's probes, detect and children get nothing. Never log or print
/// values.
pub fn injected_env_for(secrets: Option<&PluginSecrets>, backend: &str) -> Vec<(String, String)> {
    if backend != BACKEND_CLAUDE {
        return Vec::new();
    }
    let Some(secrets) = secrets else {
        return Vec::new();
    };
    match claude_credential_state(secrets) {
        Ok(Some(value)) => vec![("CLAUDE_CODE_OAUTH_TOKEN".to_string(), value)],
        _ => Vec::new(),
    }
}

/// The stored Claude OAuth token: `Ok(None)` when none is stored (or the value is empty), an
/// explicit error when the host secret store cannot be read.
pub(crate) fn claude_credential_state(secrets: &PluginSecrets) -> Result<Option<String>, String> {
    let value = secrets
        .feature_get(CREDENTIAL_CLAUDE_KEY)
        .map_err(|_| "the stored Claude login could not be read".to_string())?;
    Ok(value.filter(|v| !v.is_empty()))
}

impl CredentialsPort for HostCredentials {
    fn injected_env_for(&self, backend: &str) -> Vec<(String, String)> {
        injected_env_for(self.secrets.as_deref(), backend)
    }
}

/// The host's spawner for one-off agent commands (`agents.install/update`, `opencode auth
/// import`, probes): the detached spawner carrying the host spawn identity, or the plain detached
/// spawner on a bare-machine host (children run as the caller).
pub fn host_spawner(identity: Option<&SpawnIdentity>) -> Spawner {
    match identity {
        Some(identity) => Spawner::for_host(Arc::new(identity.clone())),
        None => Spawner::detached(),
    }
}

/// The program descriptor of one host backend.
fn program_for(backend: &str) -> Option<&'static Program> {
    match backend {
        BACKEND_CLAUDE => Some(&CLAUDE),
        BACKEND_OPENCODE => Some(&OPENCODE),
        _ => None,
    }
}

/// Is a matching OpenCode login stored and imported? A stored-but-not-imported export is not
/// configured. A read failure of the secret store is an explicit error.
pub fn opencode_configured(secrets: &PluginSecrets) -> Result<bool, String> {
    let Some(export) = secrets
        .feature_get(CREDENTIAL_OPENCODE_KEY)
        .map_err(|_| "the stored OpenCode login could not be read".to_string())?
    else {
        return Ok(false);
    };
    if export.is_empty() {
        return Ok(false);
    }
    let imported = secrets
        .feature_get(CREDENTIAL_OPENCODE_IMPORTED_KEY)
        .map_err(|_| "the OpenCode login import state could not be read".to_string())?;
    Ok(imported.as_deref() == Some(export_digest(&export).as_str()))
}

fn export_digest(export: &str) -> String {
    crate::control::sha256_hex(export.as_bytes())
}

/// Validate and normalise a forwarded credential value for its kind: values are trimmed, then
/// limited to [`crate::plugin_secrets::MAX_SECRET_BYTES`] bytes (2048, the store's per-secret cap,
/// on the host file store and the desktop keychain alike; rejected here with a clear message
/// before any JSON parse or store write), then shape-checked: a Claude OAuth token is in the
/// `sk-ant-…` form (no whitespace inside or control characters) and an OpenCode auth export is a
/// JSON object.
pub fn normalize_credential(kind: &str, value: &str) -> Result<String, String> {
    let trimmed = value.trim();
    let what = match kind {
        "oauth-token" => "the Claude token",
        "auth-export" => "the OpenCode auth export",
        _ => return Err("unknown credential".into()),
    };
    let limit = crate::plugin_secrets::MAX_SECRET_BYTES;
    if trimmed.len() > limit {
        return Err(format!(
            "{what} is {} bytes; the store holds at most {limit}",
            trimmed.len()
        ));
    }
    match kind {
        "oauth-token" => {
            if !trimmed.starts_with("sk-ant-")
                || trimmed.len() <= "sk-ant-".len()
                || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
            {
                return Err("the Claude token is not in the sk-ant-… format".into());
            }
            Ok(trimmed.to_string())
        }
        "auth-export" => {
            let parsed: serde_json::Value = serde_json::from_str(trimmed)
                .map_err(|_| "the OpenCode auth export is not valid JSON".to_string())?;
            if !parsed.is_object() {
                return Err("the OpenCode auth export must be a JSON object".into());
            }
            Ok(trimmed.to_string())
        }
        _ => unreachable!(),
    }
}

/// Find a backend program with the host's directories (`/data/agents/bin` + home), or the normal
/// program discovery on a bare-machine host (no identity).
pub fn find_program(identity: Option<&SpawnIdentity>, backend: &str) -> Option<PathBuf> {
    let program = program_for(backend)?;
    binary::find_with(&host_spawner(identity), program, None)
}

/// Detect one backend with the host's directories (or the caller's on a bare host) and the stored
/// credential injection.
pub fn detect_one(
    identity: Option<&SpawnIdentity>,
    secrets: Option<&PluginSecrets>,
    backend: &str,
) -> Option<AgentBinaryInfo> {
    let program = program_for(backend)?;
    let injected = injected_env_for(secrets, backend);
    let spawner = host_spawner(identity);
    Some(binary::detect_program(
        &spawner,
        program,
        None,
        backend == BACKEND_CLAUDE,
        &injected,
    ))
}

/// The `host.info` agent status rows (installed, version, minimum, ok?, supported/version issue).
/// The one reply shape shared by the host strip and the desktop `server` feature's deserializer
/// (`features/server/rust/control.rs`), so a field rename cannot drift between them.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct HostAgent {
    pub backend: String,
    pub installed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default)]
    pub min_version: Option<String>,
    #[serde(default)]
    pub ok: Option<bool>,
    #[serde(default)]
    pub supported: Option<bool>,
    #[serde(default)]
    pub version_issue: Option<String>,
}

/// The backend's own version policy for a found version, asked through the `agent.backends`
/// point first (no feature module is named here), then from the feature registry for a feature
/// that owns the rule but is not started on this host (a host never starts the OpenCode feature,
/// so its point has no contributor). No answer means no policy.
fn backend_version_policy(
    points: Option<&crate::features::points::Points>,
    backend: &str,
    version: Option<&str>,
) -> VersionPolicy {
    if let Some(points) = points {
        if let Some(answer) = points.ask(&BACKENDS, &backend.to_string()) {
            return answer.ops().version_policy(version);
        }
    }
    crate::features::registry()
        .iter()
        .find_map(|feature| feature.agent_version_policy(backend, version))
        .unwrap_or_default()
}

/// Build the agent status of every host backend for `host.info` (the identity is `None` on a
/// bare-machine host, where children run as the caller).
pub fn statuses(
    identity: Option<&SpawnIdentity>,
    secrets: Option<&PluginSecrets>,
    points: Option<&crate::features::points::Points>,
) -> Vec<HostAgent> {
    let mut out = Vec::new();
    let claude_credential = secrets.map(claude_credential_state);
    if let Some(Err(e)) = &claude_credential {
        log::warn!(target: "serve", "claude login status could not be read: {e}");
    }
    // Claude: VERIFIED_VERSION is a warning only; `supported: None`, no minimum.
    if let Some(info) = detect_one(identity, secrets, BACKEND_CLAUDE) {
        // An unreadable secret store is reported honestly as unknown (`ok: None`, warning
        // logged), never coerced to `false` ("signed out"); `credentials.status` keeps its
        // explicit error.
        let ok = match &claude_credential {
            None => Some(false),
            Some(Ok(Some(_))) => Some(info.authenticated == Some(true)),
            Some(Ok(None)) => Some(false),
            Some(Err(_)) => None,
        };
        out.push(HostAgent {
            backend: BACKEND_CLAUDE.to_string(),
            installed: info.found,
            version: info.version,
            min_version: None,
            ok: if info.found { ok } else { None },
            supported: None,
            version_issue: None,
        });
    }
    // OpenCode: contract/VERSION is a hard refusal (newer minor accepted, newer major refused);
    // the backend answers its own rule and wording through `agent.backends`.
    if let Some(info) = detect_one(identity, secrets, BACKEND_OPENCODE) {
        let policy = backend_version_policy(points, BACKEND_OPENCODE, info.version.as_deref());
        // An unreadable secret store is reported honestly as unknown (`ok: None`, warning logged),
        // never coerced to `false` like a valid "not logged in"; `credentials.status` keeps its
        // explicit error.
        let ok = match secrets {
            Some(s) => match opencode_configured(s) {
                Ok(configured) => Some(configured),
                Err(e) => {
                    log::warn!(target: "serve", "opencode login status could not be read: {e}");
                    None
                }
            },
            None => Some(false),
        };
        out.push(HostAgent {
            backend: BACKEND_OPENCODE.to_string(),
            installed: info.found,
            version: info.version,
            min_version: policy.min_version,
            ok: if info.found { ok } else { None },
            supported: policy.supported,
            version_issue: policy.version_issue,
        });
    }
    out
}

/// Where an install command runs (the vendor's official script or the found program's own
/// updater/installer). Kept as data so tests can see the command without running a network fetch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
}

/// An existing install of `backend` for this host: the one program lookup (`find_program`)
/// searches the host's bin dir and home folders (`$HOME/.local/bin`, `$HOME/.opencode/bin`),
/// where the official vendor installers actually write; on a bare-machine host it is the normal
/// program discovery.
fn installed_binary(identity: Option<&SpawnIdentity>, backend: &str) -> Option<PathBuf> {
    find_program(identity, backend)
}

/// Makes a program the vendor installer placed under the agent home reachable at
/// `/data/agents/bin/<name>` (the host's launcher and discovery folder) by linking it there.
fn link_into_bin_dir(
    identity: &SpawnIdentity,
    backend: &str,
    program: &Path,
) -> Result<PathBuf, String> {
    let name = program_for(backend)
        .ok_or_else(|| "unknown backend".to_string())?
        .name;
    let target = identity.bin_dir.join(name);
    if program == target {
        return Ok(target);
    }
    std::fs::create_dir_all(&identity.bin_dir)
        .map_err(|e| format!("the agents bin folder could not be created ({})", e.kind()))?;
    match std::fs::symlink_metadata(&target) {
        Ok(_) => std::fs::remove_file(&target).map_err(|e| {
            format!(
                "the old agents bin link could not be replaced ({})",
                e.kind()
            )
        })?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(format!(
                "the agents bin folder could not be read ({})",
                e.kind()
            ))
        }
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(program, &target)
        .map_err(|e| format!("the installed program could not be linked ({})", e.kind()))?;
    #[cfg(not(unix))]
    std::fs::copy(program, &target)
        .map_err(|e| format!("the installed program could not be copied ({})", e.kind()))?;
    Ok(target)
}

/// The install/update command of a backend as `writer-agent` (or as the caller on a bare host).
pub fn install_command(
    identity: Option<&SpawnIdentity>,
    backend: &str,
    update: bool,
) -> Result<HostCommand, String> {
    if program_for(backend).is_none() {
        return Err("unknown backend".into());
    }
    let existing = installed_binary(identity, backend);
    match backend {
        BACKEND_CLAUDE => {
            if let Some(program) = existing {
                // the official CLI's own in-place installer/updater
                return Ok(HostCommand {
                    program,
                    args: vec!["install".into()],
                });
            }
            // official install script, fetched with curl and run by bash; it installs under the
            // agent home (`$HOME/.local/bin`), which `link_into_bin_dir` links into bin_dir
            Ok(HostCommand {
                program: PathBuf::from("bash"),
                args: vec![
                    "-c".into(),
                    "set -o pipefail; curl -fsSL https://claude.ai/install.sh | bash".into(),
                ],
            })
        }
        BACKEND_OPENCODE => {
            if let Some(program) = existing {
                return Ok(HostCommand {
                    program,
                    args: vec!["upgrade".into()],
                });
            }
            if update {
                return Err("OpenCode is not installed".into());
            }
            // official install script, installs under `$HOME/.opencode/bin`
            Ok(HostCommand {
                program: PathBuf::from("bash"),
                args: vec![
                    "-c".into(),
                    "set -o pipefail; curl -fsSL https://opencode.ai/install | bash".into(),
                ],
            })
        }
        _ => Err("unknown backend".into()),
    }
}

/// Run `agents.install`/`agents.update` as `writer-agent`, bounded to 10 minutes. Returns the
/// installed version (probed after the run). Output is not logged (it can carry tokens).
/// One host agent install/update at a time per backend (issue #120 A8): a second concurrent
/// command is refused rather than racing the vendor installer into the same folder.
static INSTALLING: std::sync::Mutex<Option<std::collections::HashSet<String>>> =
    std::sync::Mutex::new(None);

pub struct InstallGuard {
    backend: String,
}

impl Drop for InstallGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = INSTALLING.lock() {
            if let Some(set) = guard.as_mut() {
                set.remove(&self.backend);
            }
        }
    }
}

pub fn try_begin_install(backend: &str) -> Option<InstallGuard> {
    let mut guard = INSTALLING.lock().ok()?;
    let set = guard.get_or_insert_with(std::collections::HashSet::new);
    if !set.insert(backend.to_string()) {
        return None;
    }
    Some(InstallGuard {
        backend: backend.to_string(),
    })
}

/// A program that works on the agents' own folders (the vendor installer, `opencode auth import`,
/// `rm`): the environment an agent gets here, never with a stored login (the probes after an
/// install and the auth import read `secrets` themselves).
fn agent_command(
    identity: Option<&SpawnIdentity>,
    program: impl AsRef<std::ffi::OsStr>,
) -> std::process::Command {
    let mut cmd = std::process::Command::new(program);
    crate::host_env::apply(&mut cmd);
    cmd.env_clear().envs(env::child_env_with(
        identity,
        &[],
        &crate::plugin_env::login_path(),
        None,
    ));
    cmd
}

/// The most of an installer's last line that is shown.
const LAST_LINE_BYTES: usize = 512;

/// The last line a failed program printed with words in it (a progress bar has none), as it is
/// shown on a screen, redacted and bounded: its error stream's, else its output's.
fn last_line(out: &crate::process_run::Output) -> Option<String> {
    [&out.stderr, &out.stdout].into_iter().find_map(|text| {
        let shown = crate::plain_text::plain(text);
        let line = shown
            .lines()
            .rev()
            .map(str::trim)
            .find(|line| line.contains(char::is_alphabetic))?;
        let line = crate::logging::redact(&line.replace('\t', " "));
        Some(crate::logging::truncated(&line, LAST_LINE_BYTES))
    })
}

pub fn install_or_update(
    identity: Option<&SpawnIdentity>,
    secrets: Option<&PluginSecrets>,
    backend: &str,
    update: bool,
) -> Result<String, String> {
    if program_for(backend).is_none() {
        return Err("unknown backend".into());
    }
    let spec = install_command(identity, backend, update)?;
    let before_stamp = installed_binary(identity, backend)
        .as_deref()
        .and_then(|p| ProgramFile::of(identity, p));
    let spawner = host_spawner(identity);
    let mut cmd = agent_command(identity, &spec.program);
    cmd.args(&spec.args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let opts = crate::process_run::RunOptions::new(INSTALL_TIMEOUT).max_out(64 * 1024);
    // both ends of the output: what went wrong is said last
    let keep = crate::process_run::Keep::Ends;
    let out = crate::process_run::run_keeping(&spawner, cmd, &opts, keep).map_err(|e| match e {
        crate::process_run::RunError::Absent => "the installer program was not found".to_string(),
        crate::process_run::RunError::Timeout => "the installer timed out".to_string(),
        crate::process_run::RunError::Cancelled => "the installer was stopped".to_string(),
        crate::process_run::RunError::Io(_) => "the installer could not start".to_string(),
    })?;
    if !out.ok() {
        log::warn!(
            target: "serve",
            "agent install failed for {backend} (exit {})",
            out.code.map_or("none".to_string(), |c| c.to_string())
        );
        return Err(match last_line(&out) {
            Some(line) => format!("the installer failed: {line}"),
            None => "the installer failed".into(),
        });
    }
    let found = find_program(identity, backend);
    let Some(found) = found else {
        log::warn!(target: "serve", "agent install finished without the program installed");
        return Err(
            "the installer finished without placing the program in the agents bin folder".into(),
        );
    };
    let installed = match identity {
        Some(identity) => link_into_bin_dir(identity, backend, &found)?,
        None => found,
    };
    if let Some(before) = before_stamp {
        if ProgramFile::of(identity, &installed) == Some(before) {
            // The vendor updater exits 0 without touching the binary when it is already current:
            // success with the current version (the login import below still runs).
            log::info!(target: "serve", "agent update found {backend} already current");
        }
    }
    let info = detect_one(identity, secrets, backend);
    let version = info
        .and_then(|i| i.version)
        .or_else(|| find_program(identity, backend).map(|_| "unknown".to_string()))
        .ok_or_else(|| "the program was not found after install".to_string())?;
    // an OpenCode install/update re-imports the stored auth export when one is stored; a failed
    // import is reported (the installer is not reported installed+logged-in)
    if backend == BACKEND_OPENCODE {
        if let Some(secrets) = secrets {
            match secrets.feature_get(CREDENTIAL_OPENCODE_KEY) {
                Ok(Some(export)) if !export.is_empty() => {
                    match import_opencode_auth(identity, secrets, &export) {
                        Ok(true) => {}
                        Ok(false) => {
                            return Err(
                                "the OpenCode login could not be imported: OpenCode was not found"
                                    .into(),
                            )
                        }
                        Err(e) => {
                            return Err(format!("the OpenCode login could not be imported ({e})"))
                        }
                    }
                }
                Ok(_) => {}
                Err(_) => return Err("the stored OpenCode login could not be read".into()),
            }
        }
    }
    Ok(version)
}

/// Import an OpenCode auth export (`opencode auth import`) reading the JSON on **stdin** (never
/// argv, a vault file or a log) and record the imported export's digest on success, clearing it
/// on a failed import. Returns `Ok(true)` when imported, `Ok(false)` when OpenCode is not
/// installed yet (the export stays stored for a later install/update).
pub fn import_opencode_auth(
    identity: Option<&SpawnIdentity>,
    secrets: &PluginSecrets,
    export: &str,
) -> Result<bool, String> {
    let Some(program) = find_program(identity, BACKEND_OPENCODE) else {
        return Ok(false);
    };
    let spawner = host_spawner(identity);
    let mut cmd = agent_command(identity, &program);
    cmd.args(["auth", "import"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let opts = crate::process_run::RunOptions::new(AUTH_IMPORT_TIMEOUT)
        .max_out(16 * 1024)
        .stdin(export);
    let out = match crate::process_run::run_to_end(
        &spawner,
        cmd,
        &opts,
        crate::process_run::Keep::Ends,
    ) {
        Ok(out) => out,
        Err(_) => {
            clear_opencode_imported(secrets);
            return Err("opencode auth import could not run".into());
        }
    };
    if out.timed_out {
        log::warn!(target: "serve", "opencode auth import timed out");
        clear_opencode_imported(secrets);
        return Err("opencode auth import timed out".into());
    }
    if !out.output.ok() {
        log::warn!(target: "serve", "opencode auth import failed");
        clear_opencode_imported(secrets);
        return Err("opencode auth import failed".into());
    }
    secrets
        .feature_set(CREDENTIAL_OPENCODE_IMPORTED_KEY, &export_digest(export))
        .map_err(|_| "the OpenCode login import state could not be stored".to_string())?;
    Ok(true)
}

/// Take a backend's login off this host: the stored value, and for OpenCode everything it keeps
/// in its own data folder too, because the import left its own copy there. That folder also holds
/// OpenCode's sessions; the chats are in the vault and continue from their notes. The folder above
/// it is `XDG_DATA_HOME` of every program an agent runs, and is not OpenCode's to clear. The files
/// belong to the agents' user, so a child of that user removes them. No login stored is not an
/// error.
///
/// Answers what is left for the user to do, if anything: on a server without agent folders
/// OpenCode's data is the user's own and is never removed, so its copy of a login that was
/// imported there needs OpenCode's own sign-out. Said once; the login is off this host's store.
pub fn forget_login(
    identity: Option<&SpawnIdentity>,
    secrets: &PluginSecrets,
    backend: &str,
) -> Result<Option<&'static str>, String> {
    let (key, _) = crate::control::commands::backend_credential(backend)
        .ok_or_else(|| "unknown backend".to_string())?;
    let store = |_| "the stored login could not be removed".to_string();
    secrets.feature_delete(key).map_err(store)?;
    if backend != BACKEND_OPENCODE {
        return Ok(None);
    }
    let imported = secrets
        .feature_get(CREDENTIAL_OPENCODE_IMPORTED_KEY)
        .map_err(store)?
        .is_some();
    let forget_import = || {
        secrets
            .feature_delete(CREDENTIAL_OPENCODE_IMPORTED_KEY)
            .map_err(store)
    };
    let Some(identity) = identity else {
        forget_import()?;
        return Ok(imported.then_some(OPENCODE_KEEPS_A_COPY));
    };
    let mut cmd = agent_command(Some(identity), "rm");
    cmd.args(["-rf", "--"])
        .arg(identity.agents_data_home().join("opencode"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let removed = crate::process_run::run_to_end(
        &host_spawner(Some(identity)),
        cmd,
        &crate::process_run::RunOptions::new(AUTH_IMPORT_TIMEOUT),
        crate::process_run::Keep::Ends,
    )
    .is_ok_and(|out| !out.timed_out && out.output.ok());
    if !removed {
        log::warn!(target: "serve", "the OpenCode login could not be removed");
        return Err("OpenCode's copy of the login could not be removed".into());
    }
    forget_import()?;
    Ok(None)
}

const OPENCODE_KEEPS_A_COPY: &str =
    "OpenCode keeps its own copy: run `opencode auth logout` on the server";

fn clear_opencode_imported(secrets: &PluginSecrets) {
    let _ = secrets.feature_delete(CREDENTIAL_OPENCODE_IMPORTED_KEY);
}

#[cfg(test)]
mod tests {
    const OPENCODE_MIN: &str =
        include_str!("../../../features/opencode/contract/VERSION").trim_ascii();
    use super::*;
    use crate::spawn_identity::tests_support::{
        host_identity_dirs, host_test_tempdir, identity_for_current_user, skip_unless_host_ids,
    };
    use std::os::unix::fs::PermissionsExt;

    fn host_identity_in(dir: &std::path::Path) -> SpawnIdentity {
        let data = dir.join("writer");
        std::fs::create_dir_all(&data).unwrap();
        let id = SpawnIdentity::for_host_data_dir(&data);
        host_identity_dirs(&id).unwrap();
        id
    }

    fn current_identity_in(dir: &std::path::Path) -> SpawnIdentity {
        let data = dir.join("writer");
        std::fs::create_dir_all(&data).unwrap();
        let id = identity_for_current_user(&data);
        host_identity_dirs(&id).unwrap();
        id
    }

    struct PolicyOps(VersionPolicy);

    impl crate::agent::backend::BackendOps for PolicyOps {
        fn setting_keys(&self) -> &'static crate::agent::backend::SettingKeys {
            crate::agent::backend::SettingKeys::of_a_test()
        }
        fn find(&self, _: &Spawner, _: Option<&str>) -> Option<PathBuf> {
            None
        }
        fn detect(&self, _: &Spawner, _: Option<&str>, _: &[(String, String)]) -> AgentBinaryInfo {
            unreachable!()
        }
        fn skills_installed(&self, _: &Path) -> bool {
            false
        }
        fn mcp_switches(&self) -> Option<crate::agent::mcp_menu::SwitchSpec> {
            None
        }
        fn mcp_list(
            &self,
            _: &crate::agent::backend::HelperCtx<'_>,
            _: &dyn crate::agent::config_sync::McpProbe,
        ) -> Result<Vec<crate::agent::events::McpServerStatus>, String> {
            Ok(Vec::new())
        }
        fn version_policy(&self, _: Option<&str>) -> VersionPolicy {
            self.0.clone()
        }
        fn session_id_ok(&self, _: &str) -> bool {
            false
        }
        fn connect(
            &self,
            _: crate::agent::transport::TransportInit,
        ) -> Result<Arc<dyn crate::agent::transport::Transport>, String> {
            Err("not used".into())
        }
        fn titler<'a>(
            &self,
            _: &crate::agent::backend::HelperCtx<'a>,
        ) -> Option<Box<dyn crate::agent::title::TitleAsker + 'a>> {
            None
        }
    }

    /// The host `host.info` rows copy the `supported`/`min_version`/`version_issue` answered by
    /// the backend through `agent.backends`; no feature module is named by the core.
    #[test]
    fn statuses_copy_the_backends_version_policy_answer() {
        for (version, issue) in [
            ("1.0.0", "Not supported: __MIN__ or newer"),
            ("99.0.0", "Not supported yet"),
        ] {
            let tmp = host_test_tempdir();
            let id = current_identity_in(tmp.path());
            let opencode = id.bin_dir.join("opencode");
            std::fs::write(&opencode, format!("#!/bin/sh\necho '{version}'\n")).unwrap();
            std::fs::set_permissions(&opencode, std::fs::Permissions::from_mode(0o755)).unwrap();
            let policy = VersionPolicy {
                supported: Some(false),
                min_version: Some(OPENCODE_MIN.into()),
                version_issue: Some(issue.into()),
            };
            let answer = policy.clone();
            let points = crate::features::points::Points::default();
            points.provide_raw(&crate::agent::api::BACKENDS, "test-opencode", move |id| {
                (id == BACKEND_OPENCODE).then(|| {
                    Arc::new(crate::agent::backend::Backend::new(
                        BACKEND_OPENCODE,
                        &crate::agent::claude_adapter::ClaudeAdapter,
                        Arc::new(PolicyOps(answer.clone())),
                    ))
                })
            });
            let rows = statuses(Some(&id), None, Some(&points));
            let row = rows
                .iter()
                .find(|r| r.backend == BACKEND_OPENCODE)
                .expect("the opencode row");
            assert_eq!(row.version.as_deref(), Some(version));
            assert_eq!(row.supported, policy.supported);
            assert_eq!(row.min_version, policy.min_version);
            assert_eq!(row.version_issue, policy.version_issue);
        }
    }

    #[test]
    fn claude_install_finds_the_host_program_and_runs_as_the_agent_uid() {
        if !skip_unless_host_ids("claude_install_finds_the_host_program_and_runs_as_the_agent_uid")
        {
            return;
        }
        let tmp = host_test_tempdir();
        let id = host_identity_in(tmp.path());
        let log = tmp.path().join("install.log");
        let program = id.bin_dir.join("claude");
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\nif [ \"$1\" = install ]; then\n  echo \"uid=$(id -u) gid=$(id -g) args=$*\" > '{}'\n  cp \"$0\" \"$0.new\" && printf '\\n# updated\\n' >> \"$0.new\" && chmod 0755 \"$0.new\" && mv \"$0.new\" \"$0\"\n  exit 0\nfi\necho '2.1.325 (Claude Code)'\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let version = install_or_update(Some(&id), None, "claude", true).unwrap();
        assert_eq!(version, "2.1.325");
        let text = std::fs::read_to_string(&log).unwrap();
        assert!(text.contains("uid=1000 gid=1000 args=install"), "{text}");
    }

    #[test]
    fn opencode_auth_import_feeds_the_export_on_stdin_only() {
        let tmp = host_test_tempdir();
        let id = current_identity_in(tmp.path());
        let log = tmp.path().join("import.log");
        let program = id.bin_dir.join("opencode");
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\nif [ \"$1 $2\" = \"auth import\" ]; then\n  echo \"args=$* uid=$(id -u)\" > '{}'\n  cat >> '{}'\n  exit 0\nfi\necho '{}'\n",
                log.display(),
                log.display(),
                OPENCODE_MIN
            ),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let export = "{\"providers\":{\"x\":{\"token\":\"sentinel-not-logged\"}}}";
        let store = crate::plugin_secrets::PluginSecrets::new(Box::new(
            crate::plugin_secrets::MemoryBackend::default(),
        ));
        assert!(import_opencode_auth(Some(&id), &store, export).unwrap());
        let text = std::fs::read_to_string(&log).unwrap();
        assert!(
            text.contains(&format!("args=auth import uid={}", id.uid)),
            "{text}"
        );
        assert!(text.contains(export), "stdin carries the export");
        assert_eq!(
            export,
            "{\"providers\":{\"x\":{\"token\":\"sentinel-not-logged\"}}}"
        );
    }

    #[test]
    fn a_login_is_taken_back_on_a_server_without_agent_folders_too() {
        let store = PluginSecrets::new(Box::new(crate::plugin_secrets::MemoryBackend::default()));
        store
            .feature_set(CREDENTIAL_OPENCODE_KEY, "{\"provider\":{}}")
            .unwrap();
        store
            .feature_set(CREDENTIAL_OPENCODE_IMPORTED_KEY, "digest")
            .unwrap();
        assert_eq!(
            forget_login(None, &store, BACKEND_OPENCODE).unwrap(),
            Some(OPENCODE_KEEPS_A_COPY)
        );
        for key in [CREDENTIAL_OPENCODE_KEY, CREDENTIAL_OPENCODE_IMPORTED_KEY] {
            assert_eq!(store.feature_get(key).unwrap(), None, "{key}");
        }
        assert_eq!(forget_login(None, &store, BACKEND_OPENCODE).unwrap(), None);
    }

    #[test]
    fn signing_out_of_opencode_leaves_the_data_of_other_programs() {
        let tmp = host_test_tempdir();
        let id = current_identity_in(tmp.path());
        let data = id.agents_data_home();
        for file in ["opencode/auth.json", "opencode/storage/s", "gh/state"] {
            std::fs::create_dir_all(data.join(file).parent().unwrap()).unwrap();
            std::fs::write(data.join(file), "x").unwrap();
        }
        let store = PluginSecrets::new(Box::new(crate::plugin_secrets::MemoryBackend::default()));
        assert_eq!(
            forget_login(Some(&id), &store, BACKEND_OPENCODE).unwrap(),
            None
        );
        assert!(!data.join("opencode").exists());
        assert!(data.join("gh/state").exists());
    }

    #[test]
    fn fresh_install_lands_in_the_host_bin_dir_from_the_vendor_home_target() {
        for (backend, vendor, home_dir, version) in [
            ("claude", "claude", ".local/bin", "2.1.325"),
            ("opencode", "opencode", ".opencode/bin", OPENCODE_MIN),
        ] {
            let tmp = host_test_tempdir();
            let id = current_identity_in(tmp.path());
            let env_log = tmp.path().join(format!("{backend}.env"));
            let fake_curl = id.bin_dir.join("curl");
            // the vendors' official scripts ignore any install-dir override and write under the
            // agent home; this fake does the same (no network)
            std::fs::write(
                &fake_curl,
                format!(
                    "#!/bin/sh\nprintf 'claude_install_dir=%s\\nopencode_install_dir=%s\\n' \"${{CLAUDE_INSTALL_DIR:-unset}}\" \"${{OPENCODE_INSTALL_DIR:-unset}}\" > '{log}'\ncat <<'INSTALL'\n#!/bin/bash\nmkdir -p \"$HOME/{home_dir}\"\nprintf '#!/bin/sh\\necho \"{version}\\n\"' > \"$HOME/{home_dir}/{vendor}\"\nchmod 0755 \"$HOME/{home_dir}/{vendor}\"\nINSTALL\n",
                    log = env_log.display()
                ),
            )
            .unwrap();
            std::fs::set_permissions(&fake_curl, std::fs::Permissions::from_mode(0o755)).unwrap();
            let got = install_or_update(Some(&id), None, backend, false).unwrap();
            assert_eq!(got, version, "{backend}");
            assert_eq!(
                find_program(Some(&id), backend),
                Some(id.bin_dir.join(vendor)),
                "{backend}: the installed program is reachable in identity.bin_dir"
            );
            assert!(
                std::fs::read_to_string(id.bin_dir.join(vendor))
                    .unwrap()
                    .starts_with("#!/bin/sh"),
                "{backend}: the bin_dir link resolves to the executable"
            );
            let env = std::fs::read_to_string(&env_log).unwrap();
            assert_eq!(
                env.trim(),
                "claude_install_dir=unset\nopencode_install_dir=unset",
                "{backend}: the invented install-dir overrides are not passed"
            );
        }
    }

    /// P5-N1: the vendor installer leaves the agent's home closed to every other account (0700 on
    /// the image, where the host is another uid). The host here cannot look inside it at all (0000);
    /// only a helper that took the agent's identity can, which the fake shell stands for.
    #[test]
    fn an_install_below_a_home_the_host_cannot_read_is_found_and_linked() {
        let tmp = host_test_tempdir();
        let mut id = current_identity_in(tmp.path());
        let home = id.home.display().to_string();
        id.helper_shell = tmp.path().join("agent-sh");
        std::fs::write(
            &id.helper_shell,
            format!("#!/bin/sh\nchmod 0700 '{home}'\n/bin/sh \"$@\"\nrc=$?\nchmod 0000 '{home}'\nexit $rc\n"),
        )
        .unwrap();
        let fake_curl = id.bin_dir.join("curl");
        std::fs::write(
            &fake_curl,
            "#!/bin/sh\ncat <<'INSTALL'\n#!/bin/bash\nchmod 0700 \"$HOME\"\nmkdir -p \"$HOME/.local/bin\"\nprintf '#!/bin/sh\\necho 2.1.325\\n' > \"$HOME/.local/bin/claude\"\nchmod 0755 \"$HOME/.local/bin/claude\"\nchmod 0000 \"$HOME\"\nINSTALL\n",
        )
        .unwrap();
        for f in [&id.helper_shell, &fake_curl] {
            std::fs::set_permissions(f, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let installed = install_or_update(Some(&id), None, "claude", false);
        let found = find_program(Some(&id), "claude");
        let link = std::fs::read_link(id.bin_dir.join("claude"));
        std::fs::set_permissions(&id.home, std::fs::Permissions::from_mode(0o700)).unwrap();
        installed.unwrap();
        assert_eq!(found, Some(id.bin_dir.join("claude")));
        assert_eq!(link.unwrap(), id.home.join(".local/bin/claude"));
    }

    #[test]
    fn installer_child_env_never_carries_the_host_claude_token() {
        let tmp = host_test_tempdir();
        let id = current_identity_in(tmp.path());
        let store = crate::plugin_secrets::PluginSecrets::new(Box::new(
            crate::plugin_secrets::MemoryBackend::default(),
        ));
        store
            .feature_set(CREDENTIAL_CLAUDE_KEY, "sentinel-installer-token")
            .unwrap();
        let env_log = tmp.path().join("installer.env");
        let probe_log = tmp.path().join("probe.env");
        let fake_curl = id.bin_dir.join("curl");
        std::fs::write(
            &fake_curl,
            format!(
                r#"#!/bin/sh
printf 'token=%s\n' "${{CLAUDE_CODE_OAUTH_TOKEN:-absent}}" > '{log}'
cat <<'SCRIPT'
#!/bin/bash
mkdir -p "$HOME/.local/bin"
cat > "$HOME/.local/bin/claude" <<'CLAUDE'
#!/bin/sh
if [ "$1 $2" = "auth status" ]; then
  printf '%s' "${{CLAUDE_CODE_OAUTH_TOKEN:-absent}}" > '{probe}'
  echo '{{"loggedIn":true,"authMethod":"apiKey"}}'
  exit 0
fi
echo '2.1.325 (Claude Code)'
CLAUDE
chmod 0755 "$HOME/.local/bin/claude"
SCRIPT
"#,
                log = env_log.display(),
                probe = probe_log.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake_curl, std::fs::Permissions::from_mode(0o755)).unwrap();
        install_or_update(Some(&id), Some(&store), "claude", false).unwrap();
        assert_eq!(
            std::fs::read_to_string(&env_log).unwrap().trim(),
            "token=absent",
            "the vendor installer never sees the stored token"
        );
        assert_eq!(
            std::fs::read_to_string(&probe_log).unwrap(),
            "sentinel-installer-token",
            "the post-install probe still receives the injected token"
        );
    }

    /// L15: host.info reports an unreadable secret store as unknown (`ok: None`) for OpenCode,
    /// logging a warning, never as a silent valid `false`.
    #[test]
    fn host_info_reports_an_unreadable_opencode_secret_store_as_unknown() {
        let tmp = host_test_tempdir();
        let id = current_identity_in(tmp.path());
        let opencode = id.bin_dir.join("opencode");
        std::fs::write(&opencode, format!("#!/bin/sh\necho '{OPENCODE_MIN}'\n")).unwrap();
        std::fs::set_permissions(&opencode, std::fs::Permissions::from_mode(0o755)).unwrap();
        let flaky = crate::plugin_secrets::Flaky::default();
        let store = PluginSecrets::new(Box::new(flaky.clone()));
        *flaky.fail.lock() = Some("keychain locked".into());
        let rows = statuses(Some(&id), Some(&store), None);
        let row = rows.iter().find(|r| r.backend == BACKEND_OPENCODE).unwrap();
        assert!(row.installed);
        assert_eq!(row.ok, None, "an unreadable store is unknown, not false");
        // the explicit credentials.status path still reports the read error
        let err = opencode_configured(&store).unwrap_err();
        assert!(err.contains("could not be read"), "{err}");
    }

    /// M3: host.info reports an unreadable Claude secret store as unknown (`ok: None`) with a
    /// warning, and a readable token reports true only when the probe sees it authenticated.
    #[test]
    fn host_info_reports_claude_status_honestly_for_a_store_error_and_probe_results() {
        fn write_fake_claude(id: &SpawnIdentity, authenticated: bool) {
            let claude = id.bin_dir.join("claude");
            let body = format!(
                "#!/bin/sh\nif [ \"$1 $2 $3\" = \"auth status --json\" ]; then\n  if [ \"${{CLAUDE_CODE_OAUTH_TOKEN:-}}\" = \"sk-ant-sentinel\" ] && [ \"{authenticated}\" = \"true\" ]; then\n    echo '{{\"loggedIn\":true,\"authMethod\":\"apiKey\"}}'\n  else\n    echo '{{\"loggedIn\":false,\"authMethod\":\"none\"}}'\n  fi\n  exit 0\nfi\necho '2.1.325 (Claude Code)'\n"
            );
            std::fs::write(&claude, body).unwrap();
            std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        // unreadable secret store: unknown, not "signed out", and a warning is logged
        let tmp = host_test_tempdir();
        let id = current_identity_in(tmp.path());
        write_fake_claude(&id, true);
        let flaky = crate::plugin_secrets::Flaky::default();
        let store = PluginSecrets::new(Box::new(flaky.clone()));
        *flaky.fail.lock() = Some("keychain locked".into());
        crate::logging::test_logger();
        let before = crate::logging::test_records().len();
        let rows = statuses(Some(&id), Some(&store), None);
        let row = rows.iter().find(|r| r.backend == BACKEND_CLAUDE).unwrap();
        assert!(row.installed);
        assert_eq!(row.ok, None, "an unreadable store is unknown, not false");
        let records = crate::logging::test_records();
        assert!(
            records[before..]
                .iter()
                .any(|r| r.contains("claude login status could not be read")),
            "{records:?}"
        );

        // readable store with a token: authenticated probe -> true, logged-out probe -> false
        for (authenticated, expected) in [(true, Some(true)), (false, Some(false))] {
            let tmp = host_test_tempdir();
            let id = current_identity_in(tmp.path());
            write_fake_claude(&id, authenticated);
            let store =
                PluginSecrets::new(Box::new(crate::plugin_secrets::MemoryBackend::default()));
            store
                .feature_set(CREDENTIAL_CLAUDE_KEY, "sk-ant-sentinel")
                .unwrap();
            let rows = statuses(Some(&id), Some(&store), None);
            let row = rows.iter().find(|r| r.backend == BACKEND_CLAUDE).unwrap();
            assert!(row.installed);
            assert_eq!(row.ok, expected, "authenticated={authenticated}");
        }
    }

    /// B7: an "Update" on an already-current agent exits 0 without touching the binary; that is
    /// success with the current version, not an error. A real update replaces the binary (here
    /// in place) and the new version is reported.
    #[test]
    fn existing_binary_update_treats_a_no_op_as_success_and_reports_the_new_version() {
        for (backend, vendor, install_arg, v1, v2, version2) in [
            (
                "claude",
                "claude",
                "install",
                "2.1.325 (Claude Code)",
                "2.1.326 (Claude Code)",
                "2.1.326",
            ),
            (
                "opencode",
                "opencode",
                "upgrade",
                OPENCODE_MIN,
                "2.999.0",
                "2.999.0",
            ),
        ] {
            // no-op: the updater exits 0 without touching the binary
            let tmp = host_test_tempdir();
            let id = current_identity_in(tmp.path());
            let v1_path = id.bin_dir.join(vendor);
            std::fs::write(
                &v1_path,
                format!(
                    "#!/bin/sh\nif [ \"$1\" = \"{install_arg}\" ]; then\n  exit 0\nfi\necho \"{v1}\"\n"
                ),
            )
            .unwrap();
            std::fs::set_permissions(&v1_path, std::fs::Permissions::from_mode(0o755)).unwrap();
            let version = install_or_update(Some(&id), None, backend, true).unwrap();
            assert_eq!(version, v1.split_whitespace().next().unwrap(), "{backend}");

            // in-place update: the updater replaces the binary with v2
            let tmp2 = host_test_tempdir();
            let id2 = current_identity_in(tmp2.path());
            let v1_path2 = id2.bin_dir.join(vendor);
            std::fs::write(
                &v1_path2,
                format!(
                    "#!/bin/sh\nif [ \"$1\" = \"{install_arg}\" ]; then\n  printf '#!/bin/sh\\necho \"%s\"\\n' \"{v2}\" > \"$0.new\"\n  chmod 0755 \"$0.new\"\n  mv \"$0.new\" \"$0\"\n  exit 0\nfi\necho \"{v1}\"\n"
                ),
            )
            .unwrap();
            std::fs::set_permissions(&v1_path2, std::fs::Permissions::from_mode(0o755)).unwrap();
            let version = install_or_update(Some(&id2), None, backend, true).unwrap();
            assert_eq!(version, version2, "{backend}");
            assert!(std::fs::read_to_string(&v1_path2).unwrap().contains(v2));
        }
    }

    #[test]
    fn credential_values_are_validated_and_normalised_for_their_kind() {
        assert_eq!(
            normalize_credential("oauth-token", "sk-ant-oat01-abc123").unwrap(),
            "sk-ant-oat01-abc123"
        );
        assert_eq!(
            normalize_credential("oauth-token", "  sk-ant-oat01-abc123 \n").unwrap(),
            "sk-ant-oat01-abc123"
        );
        for bad in [
            "",
            "   ",
            "\n\t",
            "token",
            "sk-ant-",
            "sk-ant-has space",
            "Bearer sk-ant-x",
        ] {
            assert!(normalize_credential("oauth-token", bad).is_err(), "{bad:?}");
        }
        assert_eq!(
            normalize_credential("auth-export", "{\"providers\":{}}").unwrap(),
            "{\"providers\":{}}"
        );
        // L10: the export is stored trimmed, whitespace around the JSON is not part of it
        assert_eq!(
            normalize_credential("auth-export", "  {\"providers\":{}}\n").unwrap(),
            "{\"providers\":{}}"
        );
        for bad in ["", "not json", "[]", "\"string\"", "null", "42"] {
            assert!(normalize_credential("auth-export", bad).is_err(), "{bad:?}");
        }
        // M8: the export shares the 2048-byte secret-store cap; over it is invalid_args with the limit
        let prefix = "{\"providers\":{\"x\":\"";
        let suffix = "\"}}";
        let pad = crate::plugin_secrets::MAX_SECRET_BYTES - prefix.len() - suffix.len();
        let at_cap = format!("{prefix}{}{suffix}", "a".repeat(pad));
        assert_eq!(at_cap.len(), 2048);
        assert_eq!(
            normalize_credential("auth-export", &at_cap).unwrap(),
            at_cap
        );
        let big = format!("{prefix}{}{suffix}", "a".repeat(pad + 1));
        assert_eq!(big.len(), 2049);
        let err = normalize_credential("auth-export", &big).unwrap_err();
        assert!(err.contains("2049"), "{err}");
        assert!(err.contains("2048"), "{err}");
        // N8: the cap is enforced before JSON parsing, so an oversized malformed export names
        // the limit instead of "not valid JSON"; the Claude token shares the cap
        let malformed = "x".repeat(2049);
        let err = normalize_credential("auth-export", &malformed).unwrap_err();
        assert!(err.contains("2049"), "{err}");
        assert!(err.contains("2048"), "{err}");
        assert!(!err.contains("not valid JSON"), "{err}");
        let token_at_cap = format!("sk-ant-{}", "a".repeat(2048 - "sk-ant-".len()));
        assert_eq!(token_at_cap.len(), 2048);
        assert_eq!(
            normalize_credential("oauth-token", &token_at_cap).unwrap(),
            token_at_cap
        );
        let token_over_cap = format!("sk-ant-{}", "a".repeat(2049 - "sk-ant-".len()));
        assert_eq!(token_over_cap.len(), 2049);
        let err = normalize_credential("oauth-token", &token_over_cap).unwrap_err();
        assert!(err.contains("2049"), "{err}");
        assert!(err.contains("2048"), "{err}");
        assert!(normalize_credential("auth-export", &"x".repeat(3000)).is_err());
        assert!(normalize_credential("other", "x").is_err());
    }

    #[test]
    fn opencode_probes_and_detect_never_receive_the_claude_token() {
        let tmp = host_test_tempdir();
        let id = current_identity_in(tmp.path());
        let store = crate::plugin_secrets::PluginSecrets::new(Box::new(
            crate::plugin_secrets::MemoryBackend::default(),
        ));
        let sentinel = "sk-ant-sentinel-opencode-probe";
        store.feature_set(CREDENTIAL_CLAUDE_KEY, sentinel).unwrap();
        let claude_log = tmp.path().join("claude.env");
        let opencode_log = tmp.path().join("opencode.env");
        let claude = id.bin_dir.join("claude");
        std::fs::write(
            &claude,
            format!(
                "#!/bin/sh\nif [ \"$1 $2 $3\" = \"auth status --json\" ]; then\n  printf '%s' \"${{CLAUDE_CODE_OAUTH_TOKEN:-absent}}\" > '{log}'\n  if [ \"$CLAUDE_CODE_OAUTH_TOKEN\" = \"{sentinel}\" ]; then echo '{{\"loggedIn\":true,\"authMethod\":\"apiKey\"}}'; else echo '{{\"loggedIn\":false,\"authMethod\":\"none\"}}'; fi\n  exit 0\nfi\necho '2.1.325 (Claude Code)'\n",
                log = claude_log.display(),
                sentinel = sentinel,
            ),
        )
        .unwrap();
        let opencode = id.bin_dir.join("opencode");
        std::fs::write(
            &opencode,
            format!(
                "#!/bin/sh\nprintf '%s' \"${{CLAUDE_CODE_OAUTH_TOKEN:-absent}}\" > '{log}'\necho '{min}'\n",
                log = opencode_log.display(),
                min = OPENCODE_MIN,
            ),
        )
        .unwrap();
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&opencode, std::fs::Permissions::from_mode(0o755)).unwrap();
        let rows = statuses(Some(&id), Some(&store), None);
        let claude_row = rows.iter().find(|r| r.backend == BACKEND_CLAUDE).unwrap();
        assert_eq!(
            claude_row.ok,
            Some(true),
            "Claude's auth probe keeps the token"
        );
        assert_eq!(
            std::fs::read_to_string(&claude_log).unwrap(),
            sentinel,
            "the sentinel reached Claude's probe"
        );
        let opencode_row = rows.iter().find(|r| r.backend == BACKEND_OPENCODE).unwrap();
        assert!(opencode_row.installed);
        assert_eq!(
            std::fs::read_to_string(&opencode_log).unwrap(),
            "absent",
            "OpenCode's version probe never receives the Claude token"
        );
        // detect_one on its own (a fresh identity so the probe cache is cold) also injects nothing
        let tmp2 = host_test_tempdir();
        let id2 = current_identity_in(tmp2.path());
        let log2 = tmp2.path().join("opencode.env");
        let opencode2 = id2.bin_dir.join("opencode");
        std::fs::write(
            &opencode2,
            format!(
                "#!/bin/sh\nprintf '%s' \"${{CLAUDE_CODE_OAUTH_TOKEN:-absent}}\" > '{log}'\necho '{min}'\n",
                log = log2.display(),
                min = OPENCODE_MIN,
            ),
        )
        .unwrap();
        std::fs::set_permissions(&opencode2, std::fs::Permissions::from_mode(0o755)).unwrap();
        let detected = detect_one(Some(&id2), Some(&store), BACKEND_OPENCODE).unwrap();
        assert!(detected.found);
        assert_eq!(
            std::fs::read_to_string(&log2).unwrap(),
            "absent",
            "detect_one for OpenCode injects nothing"
        );
        let port = HostCredentials::new(Some(std::sync::Arc::new(store)));
        assert!(port.injected_env_for(BACKEND_OPENCODE).is_empty());
        assert_eq!(
            port.injected_env_for(BACKEND_CLAUDE),
            vec![("CLAUDE_CODE_OAUTH_TOKEN".to_string(), sentinel.to_string())]
        );
    }

    #[test]
    fn installer_failing_download_is_reported() {
        for backend in ["claude", "opencode"] {
            let tmp = host_test_tempdir();
            let id = current_identity_in(tmp.path());
            let fake_curl = id.bin_dir.join("curl");
            std::fs::write(&fake_curl, "#!/bin/sh\nexit 22\n").unwrap();
            std::fs::set_permissions(&fake_curl, std::fs::Permissions::from_mode(0o755)).unwrap();
            let err = install_or_update(Some(&id), None, backend, false).unwrap_err();
            assert_eq!(err, "the installer failed", "{backend}");
            assert_eq!(find_program(Some(&id), backend), None, "{backend}");
        }
    }

    /// P5-N5: what the installer said last reaches the user as one plain, redacted, bounded line:
    /// its error stream first, a progress bar and an empty line never.
    #[test]
    fn a_failed_installer_is_reported_with_its_last_line() {
        let long = "x".repeat(4000);
        for (prints, want) in [
            (
                "echo 'fetching'; echo 'curl: (6) Could not resolve host: claude.ai' >&2; echo >&2",
                "curl: (6) Could not resolve host: claude.ai",
            ),
            // nothing on the error stream but a progress bar
            (
                r"printf '\033[0;31mUnsupported OS/Arch\033[0m\n' >&1; printf '####   50%%\r######## 100%%\n' >&2",
                "Unsupported OS/Arch",
            ),
            (
                "echo 'refused: Authorization: Bearer abcdef0123456789abcdef' >&2",
                "refused: Authorization: [redacted]",
            ),
            // a right-to-left override and a zero-width joiner
            (
                r"printf 'no host \342\200\256moc.evil\342\200\215 here\n' >&2",
                "no host moc.evil here",
            ),
            (&format!("echo 'no: {long}' >&2"), "no: xxxx"),
        ] {
            let tmp = host_test_tempdir();
            let id = current_identity_in(tmp.path());
            let fake_curl = id.bin_dir.join("curl");
            // on this script's own streams: what curl writes to stdout is the script bash runs
            std::fs::write(
                &fake_curl,
                format!("#!/bin/sh\ncat <<'INSTALL'\n{prints}\nexit 3\nINSTALL\n"),
            )
            .unwrap();
            std::fs::set_permissions(&fake_curl, std::fs::Permissions::from_mode(0o755)).unwrap();
            let err = install_or_update(Some(&id), None, "claude", false).unwrap_err();
            let said = err.strip_prefix("the installer failed: ").unwrap_or(&err);
            assert!(said.starts_with(want), "{said:?} is not {want:?}");
            assert!(said.len() < 600 && !said.contains("abcdef"), "{said:?}");
            assert!(!said.contains(|c: char| c.is_control()), "{said:?}");
        }
    }

    #[test]
    fn installer_exiting_zero_without_a_binary_is_a_clear_error() {
        for backend in ["claude", "opencode"] {
            let tmp = host_test_tempdir();
            let id = current_identity_in(tmp.path());
            let fake_curl = id.bin_dir.join("curl");
            std::fs::write(
                &fake_curl,
                "#!/bin/sh\ncat <<'INSTALL'\n#!/bin/bash\nexit 0\nINSTALL\n",
            )
            .unwrap();
            std::fs::set_permissions(&fake_curl, std::fs::Permissions::from_mode(0o755)).unwrap();
            let err = install_or_update(Some(&id), None, backend, false).unwrap_err();
            assert_eq!(
                err, "the installer finished without placing the program in the agents bin folder",
                "{backend}"
            );
            assert_eq!(find_program(Some(&id), backend), None, "{backend}");
        }
    }

    #[test]
    fn only_one_agent_install_runs_per_backend_at_a_time() {
        let first = try_begin_install("fixture-a").unwrap();
        assert!(
            try_begin_install("fixture-a").is_none(),
            "a concurrent install of the same backend is refused"
        );
        let other = try_begin_install("fixture-b").unwrap();
        drop(first);
        assert!(try_begin_install("fixture-a").is_some());
        drop(other);
    }
}
