//! The five checks of a remote machine, over fake `ssh` and `docker` programs.
use super::remote_setup::{
    check, failure_of, Remote, RemoteCheck, RemoteChecks, RemoteInput, RemoteStep,
    SSH_PROGRAM_OVERRIDE,
};
use super::tests::{
    app, app_lock, call, fake_docker_in, wait_for, DockerOverrideGuard, TIMEOUT_CAP,
};
use crate::features::scope::{CancelToken, Spawner};
use crate::process_run::Output;
use serde_json::json;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tauri::{Listener, Manager};

fn input(host: &str, user: &str, port: u16, name: &str) -> RemoteInput {
    RemoteInput {
        host: host.into(),
        user: user.into(),
        port,
        name: name.into(),
    }
}

fn homeserver(port: u16) -> Remote {
    Remote::new(&input("homeserver", "me", port, "home")).unwrap()
}

/// Fake `ssh` and `docker`, each writing its arguments to one log, one argument in `[]`.
struct Fakes {
    dir: tempfile::TempDir,
    _docker: DockerOverrideGuard,
}

impl Fakes {
    fn new(ssh: &str, docker: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        let script = |name: &str, rules: &str| {
            let log = log.display();
            format!(
                "#!/bin/sh\n{{ printf '{name}'; printf ' [%s]' \"$@\"; echo; }} >> '{log}'\n{rules}\nexit 0\n"
            )
        };
        let docker = fake_docker_in(dir.path(), "docker", &script("docker", docker));
        let ssh = fake_docker_in(dir.path(), "ssh", &script("ssh", ssh));
        let guard = DockerOverrideGuard::new(&docker);
        *SSH_PROGRAM_OVERRIDE.lock() = Some(ssh);
        Self {
            dir,
            _docker: guard,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn log(&self) -> Vec<String> {
        std::fs::read_to_string(self.path("log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }
}

impl Drop for Fakes {
    fn drop(&mut self) {
        *SSH_PROGRAM_OVERRIDE.lock() = None;
    }
}

const NO_CONTEXT: &str = r#"
if [ "$1 $2" = "context inspect" ]; then echo 'context "home": context not found' >&2; exit 1; fi
if [ "$3" = info ]; then echo 'Debian GNU/Linux 13 (trixie)|x86_64'; fi"#;

fn run(remote: &Remote) -> (RemoteCheck, Vec<RemoteStep>) {
    let steps = std::sync::Mutex::new(Vec::new());
    let done = check(remote, &Spawner::detached(), &|step, _| {
        steps.lock().unwrap().push(step)
    });
    (done, steps.into_inner().unwrap())
}

/// The shared remote-setup data (`shared/remote-setup-vectors.json`) is the one source of the
/// checks' order and SSH's default port for both Rust and the dialog.
#[test]
fn the_shared_spec_pins_the_check_order_labels_and_default_port() {
    let spec = super::remote_setup::setup_spec();
    assert_eq!(spec.default_port, 22);
    assert_eq!(
        spec.steps.iter().map(|s| s.step).collect::<Vec<_>>(),
        [
            RemoteStep::Docker,
            RemoteStep::Ssh,
            RemoteStep::RemoteDocker,
            RemoteStep::Context,
            RemoteStep::Verify,
        ]
    );
    assert!(spec.steps.iter().all(|s| !s.label.trim().is_empty()));
    let _fakes = Fakes::new("", NO_CONTEXT);
    let (done, heard) = run(&homeserver(spec.default_port));
    assert!(done.failure.is_none(), "{:?}", done.failure);
    assert_eq!(heard, spec.steps.iter().map(|s| s.step).collect::<Vec<_>>());
}

#[test]
fn a_machine_that_works_ends_with_a_verified_context() {
    let fakes = Fakes::new("", NO_CONTEXT);
    let (done, steps) = run(&homeserver(2222));
    assert!(done.failure.is_none(), "{:?}", done.failure);
    let context = done.context.unwrap();
    assert_eq!(context.name, "home");
    assert_eq!(
        context.endpoint.as_deref(),
        Some("ssh://me@homeserver:2222")
    );
    assert!(!context.local);
    assert_eq!(done.created.as_deref(), Some("home"));
    assert_eq!(done.warning, None);
    assert_eq!(
        steps,
        [
            RemoteStep::Docker,
            RemoteStep::Ssh,
            RemoteStep::RemoteDocker,
            RemoteStep::Context,
            RemoteStep::Verify
        ]
    );
    // every value is an argument of its own, and an unknown host key is refused whatever the user's
    // SSH config says: a command line option wins over it
    assert_eq!(
        fakes.log(),
        [
            "ssh [-o] [BatchMode=yes] [-o] [StrictHostKeyChecking=yes] [-o] [ConnectTimeout=10] [-p] [2222] [me@homeserver] [true]",
            "ssh [-o] [BatchMode=yes] [-o] [StrictHostKeyChecking=yes] [-o] [ConnectTimeout=10] [-p] [2222] [me@homeserver] [docker version --format '{{.Server.Version}}']",
            "docker [context] [inspect] [home] [--format] [{{.Endpoints.docker.Host}}]",
            "docker [context] [create] [home] [--docker] [host=ssh://me@homeserver:2222]",
            "docker [--context] [home] [info] [--format] [{{.OperatingSystem}}|{{.Architecture}}]",
        ]
    );
}

/// Every program of the checks, and every other Docker command, is made here.
#[test]
fn no_docker_setting_of_the_environment_reaches_a_program() {
    let cmd = super::commands::cli_command(std::path::Path::new("docker"), &["info".into()]);
    for name in ["DOCKER_HOST", "DOCKER_CONTEXT"] {
        assert!(
            cmd.get_envs().any(|(k, v)| k == name && v.is_none()),
            "{name} is not cleared"
        );
    }
}

#[test]
fn the_ssh_port_is_named_only_when_it_is_not_the_usual_one() {
    let remote = homeserver(22);
    assert!(!remote.ssh_args("true").contains(&"-p".to_string()));
    assert_eq!(remote.endpoint(), "ssh://me@homeserver");
}

#[test]
fn an_address_that_could_be_an_option_or_a_command_is_refused() {
    let ok = |host: &str, user: &str, name: &str| Remote::new(&input(host, user, 22, name));
    assert!(ok("home-server.example.test", "me_2", "home.1").is_ok());
    assert!(ok(" 192.168.1.10 ", "me", "home").is_ok());
    for bad in [
        "",
        " ",
        "-oProxyCommand=x",
        "a b",
        "a;b",
        "a$(b)",
        "a`b`",
        "a|b",
        "a&b",
        "a'b",
        "a\"b",
        "a,b",
        "a/b",
        "a@b",
        "a:b",
        "a\nb",
        "a\\b",
        "_a",
    ] {
        assert!(ok(bad, "me", "home").is_err(), "host {bad:?}");
        assert!(ok("homeserver", bad, "home").is_err(), "user {bad:?}");
        assert!(ok("homeserver", "me", bad).is_err(), "name {bad:?}");
    }
    assert!(ok("homeserver", "me", "default").is_err());
    assert!(ok("homeserver", "me", "x").is_err());
    assert!(ok(&"a".repeat(300), "me", "home").is_err());
    assert!(Remote::new(&input("homeserver", "me", 0, "home")).is_err());
}

fn said(stderr: &str) -> Output {
    Output {
        code: Some(255),
        stdout: String::new(),
        stderr: stderr.into(),
    }
}

/// Every row of the table, over what SSH and Docker print.
#[test]
fn each_failure_has_its_reason_and_what_to_do() {
    let remote = homeserver(2222);
    let connect = Some("ssh -p 2222 me@homeserver");
    for (stderr, reason, fix, command) in [
        (
            "@@@@@@@@@@@\n@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @\nHost key verification failed.",
            "not the one this computer knows",
            "make sure it is the right machine. Then remove its old key with this command, and connect once with ssh -p 2222 me@homeserver",
            Some("ssh-keygen -R \"[homeserver]:2222\""),
        ),
        (
            "@ WARNING: REVOKED HOST KEY DETECTED! @\nHost key verification failed.",
            "marked as revoked",
            "Do not connect",
            None,
        ),
        // what `BatchMode` leaves of the question about a new key
        (
            "Host key verification failed.",
            "does not know homeserver yet",
            "accept its host key",
            connect,
        ),
        (
            "No ED25519 host key is known for homeserver and you have requested strict checking.\nHost key verification failed.",
            "does not know homeserver yet",
            "accept its host key",
            connect,
        ),
        (
            "permission denied while trying to connect to the Docker daemon socket at unix:///var/run/docker.sock: Get \"http://%2Fvar%2Frun%2Fdocker.sock/v1.47/version\": dial unix /var/run/docker.sock: connect: permission denied",
            "me may not use Docker on homeserver",
            "docker group",
            Some("sudo usermod -aG docker me"),
        ),
        (
            "permission denied while trying to connect to the docker API at unix:///var/run/docker.sock",
            "me may not use Docker on homeserver",
            "docker group",
            Some("sudo usermod -aG docker me"),
        ),
        (
            "Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?",
            "Docker is not running on homeserver",
            "Start Docker",
            None,
        ),
        // through the context: the connection ended, whatever Docker says about its daemon
        (
            "Cannot connect to the Docker daemon at http://docker.example.com. Is the docker daemon running?",
            "did not answer through SSH",
            "Check again",
            connect,
        ),
        (
            "bash: line 1: docker: command not found",
            "Docker was not found on homeserver",
            "Install Docker",
            None,
        ),
        (
            "sh: 1: docker: not found",
            "Docker was not found on homeserver",
            "Install Docker",
            None,
        ),
        (
            "zsh:1: command not found: docker",
            "Docker was not found on homeserver",
            "Install Docker",
            None,
        ),
        (
            "me@homeserver: Permission denied (publickey,password).",
            "did not accept a key for me",
            "SSH agent",
            Some("ssh-add"),
        ),
        (
            "ssh: Could not resolve hostname homeserver: nodename nor servname provided, or not known",
            "homeserver was not found",
            "IP address",
            None,
        ),
        (
            "ssh: connect to host homeserver port 2222: Connection refused",
            "refused the connection on port 2222",
            "Turn on SSH",
            None,
        ),
        (
            "ssh: connect to host homeserver port 2222: Operation timed out",
            "did not answer in time",
            "reached from this computer",
            None,
        ),
        (
            "Connection timed out during banner exchange",
            "did not answer in time",
            "reached from this computer",
            None,
        ),
        (
            "ssh: connect to host homeserver port 2222: No route to host",
            "cannot be reached",
            "network",
            None,
        ),
        (
            "context \"home\" already exists",
            "named home exists",
            "another name",
            None,
        ),
        // Docker over SSH prints SSH's error inside its own
        (
            "error during connect: Get \"http://docker.example.com/v1.47/info\": command [ssh -o ConnectTimeout=30 -T -l me -p 2222 -- homeserver docker system dial-stdio] has exited with exit status 255, make sure the URL is valid, and Docker 18.09 or later is installed on the remote host: stderr=me@homeserver: Permission denied (publickey).",
            "did not accept a key for me",
            "SSH agent",
            Some("ssh-add"),
        ),
        ("something new", "This check failed", "in a terminal", connect),
    ] {
        let failure = failure_of(&remote, RemoteStep::Ssh, &said(stderr));
        assert!(failure.reason.contains(reason), "{stderr}: {failure:?}");
        assert!(failure.fix.contains(fix), "{stderr}: {failure:?}");
        assert_eq!(failure.command.as_deref(), command, "{stderr}");
        assert!(!failure.said.is_empty() && failure.said.len() <= 512);
        let all = format!("{failure:?}");
        for slot in ["{host}", "{user}", "{port}", "{name}", "{connect}", "{known}"] {
            assert!(!all.contains(slot), "{all}");
        }
    }
}

/// On SSH's own port the known hosts have the bare name.
#[test]
fn a_changed_host_key_is_removed_under_the_name_ssh_keeps_it() {
    let changed = said("WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!");
    let failure = failure_of(&homeserver(22), RemoteStep::Ssh, &changed);
    assert_eq!(failure.command.as_deref(), Some("ssh-keygen -R homeserver"));
    assert!(failure.fix.ends_with("ssh me@homeserver"), "{failure:?}");
}

/// A step that does not leave this computer never blames the other machine.
#[test]
fn a_local_failure_names_this_computer() {
    let unknown = failure_of(&homeserver(22), RemoteStep::Context, &said("disk full"));
    assert_eq!(unknown.said, "disk full");
    assert_eq!(
        unknown.command.as_deref(),
        Some("docker context create home --docker host=ssh://me@homeserver")
    );

    let _fakes = Fakes::new("", "if [ \"$1\" = context ]; then sleep 60; fi");
    super::commands::set_docker_timeout_cap_for_tests(Some(TIMEOUT_CAP));
    let (done, _) = run(&homeserver(22));
    let failure = done.failure.unwrap();
    assert_eq!(failure.step, RemoteStep::Context);
    assert!(
        failure
            .reason
            .contains("Docker did not answer in time on this computer"),
        "{failure:?}"
    );
    assert_eq!(done.created, None);
}

#[test]
fn a_program_that_cannot_start_is_named() {
    let fakes = Fakes::new("", NO_CONTEXT);
    std::fs::remove_file(fakes.path("ssh")).unwrap();
    let (done, _) = run(&homeserver(22));
    let failure = done.failure.unwrap();
    assert_eq!(failure.step, RemoteStep::Ssh);
    assert!(
        failure
            .reason
            .contains("SSH could not start on this computer"),
        "{failure:?}"
    );
}

/// Docker may have made the context when the stop reached it: the user is told its name.
#[test]
fn a_stop_while_the_context_is_made_still_names_it() {
    let fakes = Fakes::new(
        "",
        r#"cd "$(dirname "$0")"
if [ "$1 $2" = "context inspect" ]; then
  if [ -e made ]; then echo ssh://me@homeserver; exit 0; fi
  exit 1
fi
if [ "$1 $2" = "context create" ]; then touch made; sleep 60; fi"#,
    );
    let token = CancelToken::default();
    let spawner = Spawner::detached().with_token(token.clone());
    let remote = homeserver(22);
    let done = std::thread::scope(|s| {
        let running = s.spawn(|| check(&remote, &spawner, &|_, _| {}));
        assert!(wait_for(Duration::from_secs(20), || fakes
            .path("made")
            .exists()));
        token.cancel();
        running.join().unwrap()
    });
    assert_eq!(done.created.as_deref(), Some("home"));
    assert!(done.context.is_none() && done.failure.is_none());
}

/// Stops whose check never comes are forgotten after a while; one that is waited for is not.
#[test]
fn stops_of_no_run_do_not_pile_up() {
    let checks = RemoteChecks::new(Spawner::detached());
    for n in 0..100 {
        checks.stop(&format!("never-{n}"));
    }
    assert!(checks.held() <= 16, "{}", checks.held());
    checks.stop("early");
    assert!(checks.begin("early").is_cancelled());
    let going = checks.begin("going");
    assert!(!going.is_cancelled());
    checks.stop("going");
    assert!(going.is_cancelled());
    let held = checks.held();
    checks.end("early");
    checks.end("going");
    assert_eq!(checks.held(), held - 2);
}

#[test]
fn what_ssh_said_is_shown_plain() {
    let failure = failure_of(
        &homeserver(22),
        RemoteStep::Ssh,
        &said("bad \u{1b}[31mred\u{1b}[0m \u{202e}moc.evil\u{200d}"),
    );
    assert_eq!(failure.said, "bad red moc.evil");
    assert!(
        !failure
            .said
            .chars()
            .any(|c| c.is_control() || crate::plain_text::is_invisible(c)),
        "{:?}",
        failure.said
    );
}

#[test]
fn what_ssh_said_is_redacted() {
    let failure = failure_of(
        &homeserver(22),
        RemoteStep::Ssh,
        &said("identity file /home/me/.ssh/key: token=abcdefghijkl"),
    );
    assert!(
        !failure.said.contains("abcdefghijkl") && !failure.said.contains("/home/me"),
        "{}",
        failure.said
    );
}

/// The first failure ends the run: nothing after it is tried, and no context is made.
#[test]
fn it_stops_at_the_first_failure() {
    for (ssh, step, runs) in [
        (
            "echo 'Host key verification failed.' >&2; exit 255",
            RemoteStep::Ssh,
            1,
        ),
        (
            "case \"$*\" in *'docker version'*) echo 'bash: docker: command not found' >&2; exit 127;; esac",
            RemoteStep::RemoteDocker,
            2,
        ),
    ] {
        let fakes = Fakes::new(ssh, NO_CONTEXT);
        let (done, steps) = run(&homeserver(22));
        assert_eq!(done.failure.unwrap().step, step);
        assert_eq!(steps.last(), Some(&step));
        assert!(done.context.is_none() && done.created.is_none());
        assert_eq!(fakes.log().len(), runs, "{:?}", fakes.log());
        let strict = "[-o] [StrictHostKeyChecking=yes]";
        assert!(fakes.log().iter().all(|l| l.contains(strict)));
    }
}

#[test]
fn a_program_that_is_not_here_is_named() {
    let _fakes = Fakes::new("", NO_CONTEXT);
    *SSH_PROGRAM_OVERRIDE.lock() = None;
    let (done, _) = run(&homeserver(22));
    let failure = done.failure.unwrap();
    assert_eq!(failure.step, RemoteStep::Ssh);
    assert!(failure
        .reason
        .contains("SSH was not found on this computer"));
}

#[test]
fn a_context_for_the_same_machine_is_reused_and_another_is_never_touched() {
    let found = |endpoint: &str| {
        format!(
            "if [ \"$1 $2\" = 'context inspect' ]; then echo '{endpoint}'; exit 0; fi\nif [ \"$3\" = info ]; then echo 'Ubuntu 26.04|x86_64'; fi"
        )
    };
    for same in ["ssh://me@homeserver", "ssh://me@homeserver:22"] {
        let fakes = Fakes::new("", &found(same));
        let (done, _) = run(&homeserver(22));
        assert!(done.context.is_some(), "{same}: {:?}", done.failure);
        assert_eq!(done.created, None, "Writer did not make it");
        assert!(!fakes.log().iter().any(|l| l.contains("[create]")));
    }
    for other in [
        "ssh://me@other",
        "ssh://you@homeserver",
        "ssh://me@homeserver:2222",
        "unix:///var/run/docker.sock",
    ] {
        let fakes = Fakes::new("", &found(other));
        let (done, _) = run(&homeserver(22));
        let failure = done.failure.unwrap();
        assert_eq!(failure.step, RemoteStep::Context, "{other}");
        assert!(failure.fix.contains("another name"), "{failure:?}");
        let log = fakes.log().join("\n");
        assert!(!log.contains("[create]") && !log.contains("[rm]"), "{log}");
    }
}

/// The context stays when the check after it fails, and is named.
#[test]
fn a_context_that_does_not_answer_is_kept_and_named() {
    for info in [
        "echo 'error during connect: Connection refused' >&2; exit 1",
        // some versions end well with nothing to say
        "echo 'Cannot connect to the Docker daemon' >&2; echo '|'; exit 0",
    ] {
        let fakes = Fakes::new(
            "",
            &format!("if [ \"$1 $2\" = 'context inspect' ]; then exit 1; fi\nif [ \"$3\" = info ]; then {info}; fi"),
        );
        let (done, _) = run(&homeserver(22));
        assert_eq!(done.failure.unwrap().step, RemoteStep::Verify);
        assert_eq!(done.created.as_deref(), Some("home"));
        assert!(done.context.is_none());
        assert!(!fakes.log().iter().any(|l| l.contains("[rm]")));
    }
}

#[test]
fn an_arm_machine_is_ready_with_a_warning() {
    let _fakes = Fakes::new("", &NO_CONTEXT.replace("|x86_64", "|aarch64"));
    let (done, _) = run(&homeserver(22));
    assert!(done.context.is_some());
    assert!(done.warning.unwrap().contains("x86_64"));
}

#[test]
fn a_stop_ends_the_program_that_runs() {
    let fakes = Fakes::new("sleep 60", NO_CONTEXT);
    let token = CancelToken::default();
    let spawner = Spawner::detached().with_token(token.clone());
    let began = Instant::now();
    let remote = homeserver(22);
    let done = std::thread::scope(|s| {
        let running = s.spawn(|| check(&remote, &spawner, &|_, _| {}));
        assert!(wait_for(Duration::from_secs(20), || !fakes
            .log()
            .is_empty()));
        token.cancel();
        running.join().unwrap()
    });
    assert!(began.elapsed() < Duration::from_secs(40));
    assert!(done.context.is_none() && done.failure.is_none() && done.created.is_none());
    assert_eq!(fakes.log().len(), 1);
}

/// The commands, as the dialog calls them: the steps are heard, and a stop that comes first wins.
#[test]
fn the_commands_report_each_step_and_a_stop_is_never_lost() {
    let fakes = Fakes::new("", NO_CONTEXT);
    let _g = app_lock();
    let app = app();
    let heard = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = heard.clone();
    app.get_webview_window("main")
        .unwrap()
        .listen("server:remote-progress", move |e| {
            let v: serde_json::Value = serde_json::from_str(e.payload()).unwrap();
            sink.lock().unwrap().push(v);
        });
    let address = json!({"host": "homeserver", "user": "me", "port": 22, "name": "home"});
    let ask = |run: &str| {
        call(
            &app,
            "server_remote_check",
            json!({"run": run, "input": address}),
        )
    };
    let done = ask("a").unwrap();
    assert_eq!(done["context"]["name"], "home");
    assert_eq!(done["failure"], json!(null));
    let heard = heard.lock().unwrap().clone();
    assert_eq!(heard.len(), 5, "{heard:?}");
    assert_eq!(
        heard[4],
        json!({"run": "a", "step": "verify", "created": "home"})
    );

    let before = fakes.log().len();
    call(&app, "server_remote_cancel", json!({"run": "b"})).unwrap();
    let done = ask("b").unwrap();
    assert_eq!(done["context"], json!(null));
    assert_eq!(fakes.log().len(), before, "nothing was started");

    let refused = call(
        &app,
        "server_remote_check",
        json!({"run": "c", "input": {"host": "-oProxyCommand=x", "user": "me", "port": 22, "name": "home"}}),
    )
    .unwrap_err();
    assert!(refused.contains("cannot be used"), "{refused}");
    assert_eq!(fakes.log().len(), before, "nothing was started");
}
