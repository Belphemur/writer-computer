//! "Another machine" of the setup dialog (`SPECs/server-mode-spec.md` §5.2 step 1, ADR
//! 2026-12-26-guide-remote-docker-setup-...): five checks in order, stopped at the first failure,
//! that end with a Docker context for a machine reached over SSH. Writer asks for the address only;
//! SSH uses the user's own keys, agent and known hosts, and accepts no unknown host key here; the
//! connections Docker makes through the context follow the user's SSH config. The context is made by Docker's own CLI; one that exists is reused or refused, never
//! overwritten or removed. Nothing logs the address.

use super::commands::{
    self, context_endpoint_args, docker_info_args, docker_program, docker_reason,
    image_unsupported_on, run_bounded, DockerContext, NO_DAEMON,
};
use crate::commands::blocking;
use crate::error::AppError;
use crate::features::scope::{CancelToken, Spawner};
use crate::process_run::{Output, RunError};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;
use tauri::{Emitter, Runtime};

/// Which check runs now, for the window that asked.
pub(crate) const REMOTE_PROGRESS: &str = "server:remote-progress";

/// The shared description of the checks (same data the dialog reads): their order, labels and
/// SSH's own default port.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RemoteSetupSpec {
    pub(crate) default_port: u16,
    pub(crate) steps: Vec<RemoteSetupStep>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct RemoteSetupStep {
    pub(crate) step: RemoteStep,
    #[allow(dead_code)]
    pub(crate) label: String,
}

pub(crate) fn setup_spec() -> &'static RemoteSetupSpec {
    static SPEC: OnceLock<RemoteSetupSpec> = OnceLock::new();
    SPEC.get_or_init(|| {
        serde_json::from_str(include_str!("../../../shared/remote-setup-vectors.json"))
            .expect("shared/remote-setup-vectors.json")
    })
}

/// SSH's own port: left out of every command and address, so the user's SSH config can name
/// another one for the machine.
fn ssh_port() -> u16 {
    setup_spec().default_port
}
/// More than SSH's own `ConnectTimeout`, so its reason comes first.
const SSH_LIMIT: Duration = Duration::from_secs(30);
/// Docker's CLI opens an SSH connection of its own.
const OVER_SSH_LIMIT: Duration = Duration::from_secs(45);
const DOCKER_LIMIT: Duration = Duration::from_secs(15);
/// One question to Docker after a stop: the user is not waiting for it.
const AFTER_STOP_LIMIT: Duration = Duration::from_secs(5);
/// How many stops that came before their check are remembered.
const EARLY_STOPS: usize = 16;

#[derive(Debug, Clone, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RemoteInput {
    pub host: String,
    pub user: String,
    pub port: u16,
    /// The name of the Docker context.
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum RemoteStep {
    Docker,
    Ssh,
    RemoteDocker,
    Context,
    Verify,
}

impl RemoteStep {
    /// The program it runs on this computer.
    fn program(self) -> &'static str {
        match self {
            RemoteStep::Ssh | RemoteStep::RemoteDocker => "SSH",
            RemoteStep::Docker | RemoteStep::Context | RemoteStep::Verify => "Docker",
        }
    }

    /// It ends on this computer: a failure says nothing about the other machine.
    fn is_local(self) -> bool {
        matches!(self, RemoteStep::Docker | RemoteStep::Context)
    }
}

#[derive(Debug, Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RemoteProgress {
    pub run: String,
    pub step: RemoteStep,
    /// The context this run made.
    pub created: Option<String>,
}

/// Why the checks stopped, and the one thing to do about it.
#[derive(Debug, Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RemoteFailure {
    pub step: RemoteStep,
    pub reason: String,
    pub fix: String,
    /// A command that goes with `fix`, to copy into a terminal.
    pub command: Option<String>,
    /// What SSH or Docker said, redacted and bounded.
    pub said: String,
}

/// The answer of one run. A stopped one has neither a context nor a failure.
#[derive(Debug, Clone, Default, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RemoteCheck {
    /// The verified context.
    pub context: Option<DockerContext>,
    pub failure: Option<RemoteFailure>,
    /// The context this run made, also when a later check failed.
    pub created: Option<String>,
    /// The machine works, but not with the published image.
    pub warning: Option<String>,
}

/// A checked address: every part is safe as an argument, none can be read as an option.
#[derive(Debug, Clone)]
pub(crate) struct Remote {
    host: String,
    user: String,
    port: u16,
    name: String,
}

impl Remote {
    pub(crate) fn new(input: &RemoteInput) -> Result<Self, String> {
        let plain = |value: &str, max: usize, what: &str| {
            let value = value.trim();
            if value.is_empty() {
                return Err(format!("Enter the {what}"));
            }
            commands::plain_name(value, max, &['.', '-', '_'])
                .ok_or_else(|| format!("This {what} cannot be used"))
        };
        let host = plain(&input.host, 253, "host")?;
        let user = plain(&input.user, 64, "user")?;
        let name = plain(&input.name, 64, "name")?;
        if input.port == 0 {
            return Err("The port must be between 1 and 65535".into());
        }
        // Docker's own reserved name; a one-letter name is not one it takes
        if name.len() < 2 || name == "default" {
            return Err("This name cannot be used".into());
        }
        Ok(Self {
            host,
            user,
            port: input.port,
            name,
        })
    }

    fn login(&self) -> String {
        format!("{}@{}", self.user, self.host)
    }

    fn port_args(&self) -> Vec<String> {
        if self.port == ssh_port() {
            Vec::new()
        } else {
            vec!["-p".into(), self.port.to_string()]
        }
    }

    pub(crate) fn endpoint(&self) -> String {
        if self.port == ssh_port() {
            format!("ssh://{}", self.login())
        } else {
            format!("ssh://{}:{}", self.login(), self.port)
        }
    }

    /// `remote` is one argument, run by the login shell there: a constant, never a user's value. An
    /// unknown host key fails the check, also when the user's own SSH config would accept it.
    pub(crate) fn ssh_args(&self, remote: &'static str) -> Vec<String> {
        let mut args: Vec<String> = [
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "ConnectTimeout=10",
        ]
        .map(String::from)
        .to_vec();
        args.extend(self.port_args());
        args.push(self.login());
        args.push(remote.into());
        args
    }

    pub(crate) fn create_args(&self) -> Vec<String> {
        vec![
            "context".into(),
            "create".into(),
            self.name.clone(),
            "--docker".into(),
            format!("host={}", self.endpoint()),
        ]
    }

    /// `text` with this machine's own words in it.
    fn fill(&self, text: &str) -> String {
        let port = self.port.to_string();
        let connect = ["ssh".to_string()]
            .into_iter()
            .chain(self.port_args())
            .chain([self.login()])
            .collect::<Vec<_>>()
            .join(" ");
        // as SSH's list of known hosts writes it; the quotes are for the shell the user pastes it in
        let known = if self.port == ssh_port() {
            self.host.clone()
        } else {
            format!("\"[{}]:{}\"", self.host, self.port)
        };
        let create = format!("docker {}", self.create_args().join(" "));
        text.replace("{connect}", &connect)
            .replace("{create}", &create)
            .replace("{known}", &known)
            .replace("{host}", &self.host)
            .replace("{user}", &self.user)
            .replace("{port}", &port)
            .replace("{name}", &self.name)
    }
}

const REMOTE_DOCKER: &str = "docker version --format '{{.Server.Version}}'";

/// What one failure means. `says`: any of these, in lower case, in the output.
struct Meaning {
    says: &'static [&'static str],
    reason: &'static str,
    fix: &'static str,
    command: Option<&'static str>,
}

/// The one table of what SSH's and Docker's errors mean, first match wins: Docker over SSH prints
/// SSH's error inside its own, so the same rows serve every check, and what names Docker comes
/// before what SSH also says.
const MEANINGS: &[Meaning] = &[
    Meaning {
        says: &["remote host identification has changed"],
        reason: "The host key of {host} is not the one this computer knows",
        // SSH refuses a changed key in a terminal too, until the old one is gone
        fix: "First make sure it is the right machine. Then remove its old key with this command, and connect once with {connect}",
        command: Some("ssh-keygen -R {known}"),
    },
    Meaning {
        says: &["revoked host key"],
        reason: "The host key of {host} is marked as revoked on this computer",
        fix: "Do not connect: ask who runs that machine",
        command: None,
    },
    Meaning {
        says: &["host key verification failed"],
        reason: "This computer does not know {host} yet",
        fix: "Connect once in a terminal and accept its host key",
        command: Some("{connect}"),
    },
    Meaning {
        says: &[
            "permission denied while trying to connect to the docker",
            "docker.sock: connect: permission denied",
        ],
        reason: "{user} may not use Docker on {host}",
        fix: "Add this user to the docker group on that machine",
        command: Some("sudo usermod -aG docker {user}"),
    },
    // through the context, Docker calls the machine by a made-up web address: it answered before, so
    // the connection ended, not the daemon
    Meaning {
        says: &["cannot connect to the docker daemon at http"],
        reason: "Docker on {host} did not answer through SSH",
        fix: "Check again. If it stays, try to connect in a terminal",
        command: Some("{connect}"),
    },
    Meaning {
        says: NO_DAEMON,
        reason: "Docker is not running on {host}",
        fix: "Start Docker on that machine",
        command: None,
    },
    Meaning {
        says: &[
            "docker: command not found",
            "docker: not found",
            "command not found: docker",
            "unknown command: docker",
            "'docker' is not recognized",
        ],
        reason: "Docker was not found on {host}",
        fix: "Install Docker on that machine, for {user} to run without a full path",
        command: None,
    },
    Meaning {
        says: &["permission denied (", "too many authentication failures"],
        reason: "{host} did not accept a key for {user}",
        fix: "Add your key to the SSH agent, and allow it for this user on that machine",
        command: Some("ssh-add"),
    },
    Meaning {
        says: &["could not resolve hostname"],
        reason: "{host} was not found",
        fix: "Check the host name, or use its IP address",
        command: None,
    },
    Meaning {
        says: &["connection refused"],
        reason: "{host} refused the connection on port {port}",
        fix: "Turn on SSH on that machine, or correct the port",
        command: None,
    },
    Meaning {
        says: &["timed out"],
        reason: "{host} did not answer in time",
        fix: "Check that it is on and can be reached from this computer",
        command: None,
    },
    Meaning {
        says: &["no route to host", "network is unreachable", "host is down"],
        reason: "{host} cannot be reached",
        fix: "Check that it is on and on a network this computer can reach",
        command: None,
    },
    Meaning {
        says: &[NAME_TAKEN],
        reason: "A Docker context named {name} exists for another machine",
        fix: "Choose another name",
        command: None,
    },
];

/// Docker's own words for it.
const NAME_TAKEN: &str = "already exists";

/// An output no row knows: the same step by hand shows more than Writer can.
const UNKNOWN: Meaning = Meaning {
    says: &[],
    reason: "This check failed",
    fix: "Try to connect in a terminal",
    command: Some("{connect}"),
};

/// [`UNKNOWN`] of a step that does not leave this computer.
const UNKNOWN_HERE: Meaning = Meaning {
    says: &[],
    reason: "This check failed",
    fix: "Try the same command in a terminal",
    command: Some("{create}"),
};

fn explain(remote: &Remote, step: RemoteStep, said: &str, shown: String) -> RemoteFailure {
    let lower = said.to_lowercase();
    let meaning = MEANINGS
        .iter()
        .find(|m| m.says.iter().any(|s| lower.contains(s)))
        .unwrap_or(if step.is_local() {
            &UNKNOWN_HERE
        } else {
            &UNKNOWN
        });
    RemoteFailure {
        step,
        reason: remote.fill(meaning.reason),
        fix: remote.fill(meaning.fix),
        command: meaning.command.map(|c| remote.fill(c)),
        said: shown,
    }
}

/// The meaning of a command that ran and failed. The table reads the output as it came: redaction
/// changes addresses.
pub(crate) fn failure_of(remote: &Remote, step: RemoteStep, out: &Output) -> RemoteFailure {
    let said = format!("{}\n{}", out.stderr, out.stdout);
    let shown = crate::plain_text::plain(commands::bounded_tail(&docker_reason(out), 512));
    explain(remote, step, &said, shown)
}

/// Why a run ended early.
enum Ended {
    Stopped,
    Failed(RemoteFailure),
}

impl From<RemoteFailure> for Ended {
    fn from(failure: RemoteFailure) -> Self {
        Ended::Failed(failure)
    }
}

/// One run's programs and what stops them.
struct Run<'a> {
    remote: &'a Remote,
    spawner: &'a Spawner,
    step: RemoteStep,
}

impl Run<'_> {
    /// Runs one program of the current step; `Err` when it did not run to its end.
    fn output(
        &self,
        program: Result<PathBuf, RemoteFailure>,
        args: &[String],
        limit: Duration,
    ) -> Result<Output, Ended> {
        run_bounded(&program?, self.spawner, args, limit).map_err(|e| match e {
            RunError::Cancelled => Ended::Stopped,
            RunError::Timeout if self.step.is_local() => self
                .here("did not answer in time on this computer", CHECK_HERE)
                .into(),
            RunError::Timeout => explain(self.remote, self.step, "timed out", String::new()).into(),
            RunError::Absent | RunError::Io(_) => self
                .here("could not start on this computer", CHECK_HERE)
                .into(),
        })
    }

    fn ok(
        &self,
        program: Result<PathBuf, RemoteFailure>,
        args: &[String],
        limit: Duration,
    ) -> Result<Output, Ended> {
        let out = self.output(program, args, limit)?;
        if out.ok() {
            Ok(out)
        } else {
            Err(failure_of(self.remote, self.step, &out).into())
        }
    }

    /// What went wrong with this step's program itself, whatever the other machine does.
    fn here(&self, what: &str, fix: &str) -> RemoteFailure {
        RemoteFailure {
            step: self.step,
            reason: format!("{} {what}", self.step.program()),
            fix: fix.into(),
            command: None,
            said: String::new(),
        }
    }

    fn docker(&self) -> Result<PathBuf, RemoteFailure> {
        docker_program().map_err(|_| self.here(NOT_FOUND, "Install Docker on this computer"))
    }

    fn ssh(&self) -> Result<PathBuf, RemoteFailure> {
        ssh_program().ok_or_else(|| self.here(NOT_FOUND, "Install OpenSSH on this computer"))
    }

    /// Whether the machine's context is there, asked once after its `create` was cut short: Docker
    /// may have made it all the same. The run's own token is spent by then.
    fn made_anyway(&self) -> bool {
        let args = context_endpoint_args(&self.remote.name);
        docker_program()
            .ok()
            .and_then(|p| run_bounded(&p, &Spawner::detached(), &args, AFTER_STOP_LIMIT).ok())
            .is_some_and(|o| o.ok() && same_endpoint(&o.stdout, &self.remote.endpoint()))
    }
}

const NOT_FOUND: &str = "was not found on this computer";
const CHECK_HERE: &str = "Check that its command works in a terminal";

#[cfg(test)]
pub(crate) static SSH_PROGRAM_OVERRIDE: Mutex<Option<PathBuf>> = Mutex::new(None);

fn ssh_program() -> Option<PathBuf> {
    #[cfg(test)]
    {
        // a test never reaches a real SSH
        SSH_PROGRAM_OVERRIDE.lock().clone()
    }
    #[cfg(not(test))]
    {
        crate::plugin_env::which("ssh").ok().flatten()
    }
}

/// An endpoint as two of them are compared: SSH's own port said or not is the same address.
fn same_endpoint(a: &str, b: &str) -> bool {
    let norm = |e: &str| {
        let e = e.trim().trim_end_matches('/');
        e.strip_suffix(":22").unwrap_or(e).to_string()
    };
    norm(a) == norm(b)
}

/// The checks, in order. `at` hears each step as it starts, with the context made so far.
pub(crate) fn check(
    remote: &Remote,
    spawner: &Spawner,
    at: &dyn Fn(RemoteStep, Option<&str>),
) -> RemoteCheck {
    let mut done = RemoteCheck::default();
    match run_checks(remote, spawner, at, &mut done) {
        Ok(()) | Err(Ended::Stopped) => {}
        Err(Ended::Failed(failure)) => done.failure = Some(failure),
    }
    done
}

fn run_checks(
    remote: &Remote,
    spawner: &Spawner,
    at: &dyn Fn(RemoteStep, Option<&str>),
    done: &mut RemoteCheck,
) -> Result<(), Ended> {
    let begin = |step, created: Option<&str>| {
        if spawner.token().is_cancelled() {
            return Err(Ended::Stopped);
        }
        at(step, created);
        Ok(Run {
            remote,
            spawner,
            step,
        })
    };
    for step in setup_spec().steps.iter().map(|s| s.step) {
        match step {
            RemoteStep::Docker => {
                begin(RemoteStep::Docker, None)?.docker()?;
            }
            RemoteStep::Ssh => {
                let run = begin(RemoteStep::Ssh, None)?;
                run.ok(run.ssh(), &remote.ssh_args("true"), SSH_LIMIT)?;
            }
            RemoteStep::RemoteDocker => {
                let run = begin(RemoteStep::RemoteDocker, None)?;
                run.ok(run.ssh(), &remote.ssh_args(REMOTE_DOCKER), SSH_LIMIT)?;
            }
            RemoteStep::Context => {
                let run = begin(RemoteStep::Context, None)?;
                let inspect = context_endpoint_args(&remote.name);
                let found = run.output(run.docker(), &inspect, DOCKER_LIMIT)?;
                if !found.ok() {
                    // it does not exist, or Docker says why it cannot be made: `create` never replaces one
                    let made = run.output(run.docker(), &remote.create_args(), DOCKER_LIMIT);
                    if made.as_ref().map_or_else(|_| run.made_anyway(), Output::ok) {
                        done.created = Some(remote.name.clone());
                    }
                    let made = made?;
                    if !made.ok() {
                        return Err(failure_of(remote, run.step, &made).into());
                    }
                } else if !same_endpoint(&found.stdout, &remote.endpoint()) {
                    return Err(explain(remote, run.step, NAME_TAKEN, String::new()).into());
                }
            }
            RemoteStep::Verify => {
                let run = begin(RemoteStep::Verify, done.created.as_deref())?;
                let mut info = vec!["--context".to_string(), remote.name.clone()];
                info.extend(docker_info_args());
                let info = run.ok(run.docker(), &info, OVER_SSH_LIMIT)?;
                // some Docker versions end well with nothing to say when the machine did not answer
                if info.stdout.trim().trim_matches('|').is_empty() {
                    return Err(failure_of(remote, run.step, &info).into());
                }
                done.warning = image_unsupported_on(&info.stdout);
                done.context = Some(DockerContext {
                    name: remote.name.clone(),
                    current: false,
                    endpoint: Some(remote.endpoint()),
                    local: false,
                });
            }
        }
    }
    Ok(())
}

/// The runs a window can stop, by the id it gave them.
pub(crate) struct RemoteChecks {
    spawner: Spawner,
    runs: Mutex<Runs>,
}

#[derive(Default)]
struct Runs {
    going: HashMap<String, CancelToken>,
    /// Stops with no run: the check comes after them, or never does, or has ended.
    early: VecDeque<String>,
}

impl RemoteChecks {
    pub(crate) fn new(spawner: Spawner) -> Self {
        Self {
            spawner,
            runs: Mutex::default(),
        }
    }

    /// The token of a run that begins, spent already when its stop came first.
    pub(crate) fn begin(&self, run: &str) -> CancelToken {
        let mut runs = self.runs.lock();
        let token = self.spawner.token().child();
        if let Some(n) = runs.early.iter().position(|r| r == run) {
            runs.early.remove(n);
            token.cancel();
        }
        runs.going.insert(run.to_string(), token.clone());
        token
    }

    pub(crate) fn end(&self, run: &str) {
        self.runs.lock().going.remove(run);
    }

    pub(crate) fn stop(&self, run: &str) {
        let mut runs = self.runs.lock();
        if let Some(token) = runs.going.get(run) {
            token.cancel();
            return;
        }
        if runs.early.len() >= EARLY_STOPS {
            runs.early.pop_front();
        }
        runs.early.push_back(run.to_string());
    }

    /// How many ids are held.
    #[cfg(test)]
    pub(crate) fn held(&self) -> usize {
        let runs = self.runs.lock();
        runs.going.len() + runs.early.len()
    }
}

fn checks_of<R: Runtime>(
    app: &tauri::AppHandle<R>,
) -> Result<std::sync::Arc<RemoteChecks>, AppError> {
    crate::features::state_of::<R, RemoteChecks>(app, "server")
        .ok_or_else(|| AppError::Refused("the server feature is not running".into()))
}

/// Check a machine and make the Docker context for it. The reply ends the run; the progress events
/// only say how far it is.
#[tauri::command]
pub async fn server_remote_check<R: Runtime>(
    run: String,
    input: RemoteInput,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<RemoteCheck, AppError> {
    let window = webview.label().to_string();
    blocking(move || {
        let remote = Remote::new(&input).map_err(AppError::Refused)?;
        let checks = checks_of(&app)?;
        let spawner = checks.spawner.with_token(checks.begin(&run));
        let done = check(&remote, &spawner, &|step, created| {
            let progress = RemoteProgress {
                run: run.clone(),
                step,
                created: created.map(str::to_string),
            };
            let _ = app.emit_to(window.as_str(), REMOTE_PROGRESS, progress);
        });
        checks.end(&run);
        Ok(done)
    })
    .await
}

/// Stop a run: its program ends at once, and a context it made stays.
#[tauri::command]
pub async fn server_remote_cancel<R: Runtime>(
    run: String,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    blocking(move || {
        checks_of(&app)?.stop(&run);
        Ok(())
    })
    .await
}
