//! Update in place over a fake `docker` that keeps one container, and a stub server behind it.
use super::commands;
use super::connections::Operation;
use super::questions::Behind;
use super::store::{self, HostRecord, RunShape};
use super::tests::{
    app_lock, call, fake_docker_in, record_with, server_app, server_registry, stub_identity,
    wait_for, ControlStub, DockerOverrideGuard,
};
use super::update::{answered_is_ours, release_of, update_info, UpdateInfo};
use crate::test_script::HANG;
use serde_json::json;
use std::path::PathBuf;
use tauri::test::MockRuntime;
use tauri::{Listener, Manager};

const OLD: &str = "0.0.1";
/// The setup that made the server of these tests: no other test's record or fake has this one.
const MADE_BY: &str = "setup-of-this-server";
/// For the fakes that say where they are, and hang there until they are cut. After
/// [`Setup::let_go`] they go on at once.
fn holds() -> String {
    format!("at() {{ : > at; }}\nhang() {{ [ -e go ] || {HANG}; }}")
}

/// What Docker says over SSH while `unreachable` is there, with a user and a machine of its own.
const UNREACHABLE: &str = "error during connect: command [ssh -l r4-user -- r4-machine docker system dial-stdio] has exited: connect to host r4-machine port 22: Connection refused";

fn image(version: &str) -> String {
    if version == crate::version::build_version() {
        commands::default_server_image()
    } else {
        commands::server_image_for_release(version)
    }
}

fn ours() -> String {
    crate::version::build_version().into()
}

/// What `host.info` answers; `turn_running: None` is a server that does not send the field.
fn info(host_id: &str, version: &str, turn_running: Option<bool>) -> serde_json::Value {
    let mut info = json!({
        "version": version,
        "hostId": host_id,
        "hostName": "Stub",
        "deviceId": "host-device",
        "vault": "notes",
    });
    if let Some(running) = turn_running {
        info["turnRunning"] = running.into();
    }
    info
}

fn made_here(id: &str, image: &str) -> HostRecord {
    let mut host = record_with(id, Some("writer-server"), Some("writer-data"));
    host.context = Some("home".into());
    host.version = Some(OLD.into());
    host.setup = Some(MADE_BY.into());
    host.run_shape = Some(RunShape {
        vault_source: "/srv/notes".into(),
        secrets_source: Some("/srv/secrets".into()),
        git_key: Some("/srv/keys/vault".into()),
        bind: "0.0.0.0".into(),
        port: 9443,
        image: image.into(),
    });
    host
}

/// A server this desktop set up: its container (the image in `image`, its label in `label`, running
/// while `up` is there), its data volume (while `writer-data` is there), its record, and what answers
/// at its address while the container runs.
struct Setup {
    app: tauri::App<MockRuntime>,
    stub: ControlStub,
    dir: tempfile::TempDir,
    _docker: DockerOverrideGuard,
    _device: crate::device::GlobalsGuard,
    _app: std::sync::MutexGuard<'static, ()>,
}

impl Setup {
    /// `rules` come first in the fake; `$image` is the image of a `run`.
    fn new(rules: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().display();
        let docker = fake_docker_in(
            dir.path(),
            "docker",
            &format!(
                r#"#!/bin/sh
cd '{at}'
echo "$*" >> log
if [ "$1" = context ]; then echo ssh://me@homeserver; exit 0; fi
shift 2
label=
for image; do case "$image" in computer.writer.setup=*) label=${{image#*=}};; esac; done
line() {{ read -r l < "$1"; printf '%s\n' "$l"; }}
gone() {{ [ -e image ] || {{ echo 'Error: No such container: writer-server' >&2; exit 1; }}; }}
case "$*" in *Labels*)
  [ -e unreachable ] && {{ echo '{UNREACHABLE}' >&2; exit 1; }}
  gone; line label; exit 0;;
esac
{rules}
case "$1 $2" in
  "volume inspect") [ -e "$3" ] || {{ echo "Error response from daemon: get $3: no such volume" >&2; exit 1; }}; exit 0;;
  "image inspect") exit 1;;
  "ps -a") [ -e image ] && echo abc; exit 0;;
  "inspect -f") gone; if [ -e up ]; then echo true false 0; else echo false false 0; fi; exit 0;;
  "start writer-server") gone; : > up; exit 0;;
  "stop -t") gone; rm -f up; exit 0;;
  "rm -f") rm -f image up; exit 0;;
  "run -d") cat > given; echo "$label" > label; echo "$image" > image; : > up; exit 0;;
  "logs --tail") gone; echo "writer-server: log of $(line image)"; exit 0;;
esac
exit 0
"#
            ),
        );
        std::fs::write(dir.path().join("image"), format!("{}\n", image(OLD))).unwrap();
        std::fs::write(dir.path().join("label"), format!("{MADE_BY}\n")).unwrap();
        std::fs::write(dir.path().join("up"), "").unwrap();
        std::fs::write(dir.path().join("writer-data"), "").unwrap();
        let docker = DockerOverrideGuard::new(&docker);
        let lock = app_lock();
        let device = crate::device::GlobalsGuard::new();
        let app = server_app();
        let identity = stub_identity(dir.path());
        let stub = ControlStub::start(&identity, None);
        *stub.up_with.lock().unwrap() = Some(dir.path().join("up"));
        let mut host = made_here("host-1", &image(OLD));
        host.address = stub.addr.to_string();
        host.host_id = identity.host_id.clone();
        let data = app.path().app_data_dir().unwrap();
        store::upsert(&data, host).unwrap();
        let secrets = app.state::<crate::plugin_secrets::PluginSecrets>();
        store::store_host_secret(&secrets, &identity.host_id, "tok", &identity.pin).unwrap();
        let setup = Self {
            app,
            stub,
            dir,
            _docker: docker,
            _device: device,
            _app: lock,
        };
        setup.server_says(&identity.host_id, false);
        setup
    }

    /// Makes the record and its running container use `image` (the server still answers this app).
    fn host_image(&self, image: &str) {
        store::update_host(&self.data(), "host-1", |h| {
            h.run_shape.as_mut().unwrap().image = image.into();
        })
        .unwrap();
        std::fs::write(self.dir.path().join("image"), format!("{image}\n")).unwrap();
        let host_id = self.host().host_id;
        self.server_says(&host_id, false);
    }

    fn server_says(&self, host_id: &str, turn_running: bool) {
        *self.stub.info.lock().unwrap() = Some(info(host_id, &ours(), Some(turn_running)));
    }

    fn server_says_unavailable(&self, why: &'static str) {
        *self.stub.info_error.lock().unwrap() = Some(why);
    }

    /// Runs `then` as the update begins `phase`, before it does anything of it.
    fn on_phase(&self, phase: &'static str, then: impl Fn() + Send + 'static) {
        let window = self.app.get_webview_window("main").unwrap();
        window.listen("server:start-progress", move |e| {
            let v: serde_json::Value = serde_json::from_str(e.payload()).unwrap();
            if v["phase"] == phase {
                then();
            }
        });
    }

    /// The container is gone, as when the app ended in the middle of an update.
    fn lose_container(&self) {
        std::fs::remove_file(self.dir.path().join("image")).unwrap();
        std::fs::remove_file(self.dir.path().join("up")).unwrap();
    }

    /// It is gone from this Docker, but the server still answers: it runs on another machine.
    fn runs_elsewhere(&self) {
        self.lose_container();
        *self.stub.up_with.lock().unwrap() = None;
    }

    /// Neither Start nor Update makes the container that is gone, and both say `why`.
    fn assert_not_made_again(&self, why: &str) {
        let before = self.host();
        for cmd in ["server_start_host", "server_update_host"] {
            let err = call(&self.app, cmd, json!({"id": "host-1"})).unwrap_err();
            assert!(err.contains(why), "{cmd}: {err}");
            self.assert_untouched();
            assert!(!self.log().contains("pull "), "{cmd}: {}", self.log());
            assert_eq!(self.host(), before, "{cmd}");
        }
    }

    fn assert_untouched(&self) {
        for never in ["stop -t", "rm -f", "run -d"] {
            assert!(!self.log().contains(never), "{never}: {}", self.log());
        }
    }

    fn data(&self) -> PathBuf {
        self.app.path().app_data_dir().unwrap()
    }

    fn host(&self) -> HostRecord {
        store::find(&self.data(), "host-1").unwrap().unwrap()
    }

    fn update(&self) -> Result<serde_json::Value, String> {
        call(&self.app, "server_update_host", json!({"id": "host-1"}))
    }

    /// An update on its way, held by the fake: nothing of Docker ends by a timeout here.
    fn held_update(&self) -> tauri::async_runtime::JoinHandle<Ended> {
        commands::set_docker_timeout_cap_for_tests(Some(std::time::Duration::from_secs(120)));
        let window = self.app.get_webview_window("main").unwrap();
        let update = tauri::async_runtime::spawn(super::update::server_update_host(
            "host-1".into(),
            window.as_ref().clone(),
            self.app.handle().clone(),
        ));
        let at = self.dir.path().join("at");
        assert!(
            wait_for(crate::test_script::PATIENCE, || at.exists()),
            "{}",
            self.log()
        );
        update
    }

    fn let_go(&self) {
        std::fs::write(self.dir.path().join("go"), "").unwrap();
    }

    fn registry(&self) -> std::sync::Arc<super::connections::ConnectionRegistry> {
        server_registry(&self.app).unwrap()
    }

    /// The container there is belongs to the record, by its label.
    fn assert_own_container(&self) {
        let label = std::fs::read_to_string(self.dir.path().join("label")).unwrap();
        assert_eq!(label.trim(), MADE_BY);
        assert_eq!(commands::behind(&self.host()).unwrap(), Behind::Own);
    }

    /// The image of the container there is, and whether it runs.
    fn container(&self) -> (String, bool) {
        let image = std::fs::read_to_string(self.dir.path().join("image")).unwrap_or_default();
        (image.trim().into(), self.dir.path().join("up").exists())
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("log")).unwrap_or_default()
    }

    fn shown_logs(&self) -> String {
        let shown = call(
            &self.app,
            "server_container_logs",
            json!({"container": "writer-server", "context": "home", "lines": 50}),
        );
        shown.unwrap().as_str().unwrap().to_string()
    }

    /// How often a server was told that it stays, after which it removes what the old one needs.
    fn accepted(&self) -> usize {
        let calls = self.stub.calls.lock().unwrap();
        calls.iter().filter(|cmd| *cmd == "host.accept").count()
    }

    /// The old server runs, its record says so, and its volumes were never named to `rm`. The new one
    /// was not told that it stays: the old one still finds its files.
    fn assert_rolled_back(&self, before: &HostRecord) {
        assert_eq!(self.accepted(), 0);
        assert_eq!(self.container(), (image(OLD), true), "{}", self.log());
        assert_eq!(&self.host(), before);
        assert!(!self.log().contains("volume"), "{}", self.log());
    }
}

/// What `server_update_host` answers.
type Ended = Result<Option<HostRecord>, crate::error::AppError>;

fn ended(update: tauri::async_runtime::JoinHandle<Ended>) -> Ended {
    tauri::async_runtime::block_on(update).unwrap()
}

impl Drop for Setup {
    fn drop(&mut self) {
        if let Some(registry) = server_registry(&self.app) {
            registry.stop_all();
        }
    }
}

#[test]
fn an_update_keeps_the_volumes_the_name_and_the_pairing() {
    let s = Setup::new("");
    let before = s.host();
    let heard = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = heard.clone();
    let window = s.app.get_webview_window("main").unwrap();
    window.listen("server:start-progress", move |e| {
        let v: serde_json::Value = serde_json::from_str(e.payload()).unwrap();
        assert_eq!(v["hostId"], "host-1");
        sink.lock()
            .unwrap()
            .push(v["phase"].as_str().unwrap().to_string());
    });
    s.update().unwrap();
    assert_eq!(s.container(), (image(&ours()), true));

    // the record is the one before, its name and its setup too, with another version
    let after = s.host();
    let mut expected = before.clone();
    expected.version = Some(ours());
    expected.last_seen = after.last_seen;
    expected.run_shape.as_mut().unwrap().image = image(&ours());
    assert_eq!(after, expected);
    assert!(after.last_seen.is_some());
    s.assert_own_container();

    let log = s.log();
    let run = log.lines().find(|l| l.contains(" run -d ")).unwrap();
    for part in [
        "--context home ",
        "--name writer-server",
        &format!("--label computer.writer.setup={MADE_BY} "),
        "--hostname writer-server",
        "-p 0.0.0.0:9443:8443",
        "-v writer-data:/data",
        "--mount type=bind,source=/srv/notes,target=/data/vault",
        // a server set up before they were passed has them from its next update on
        "--security-opt seccomp=/dev/stdin",
        "--security-opt systempaths=unconfined",
    ] {
        assert!(run.contains(part), "{part}: {run}");
    }
    // the file the first of them names is what the container was given
    let given = std::fs::read(s.dir.path().join("given")).unwrap();
    let given: serde_json::Value = serde_json::from_slice(&given).unwrap();
    assert_eq!(given["defaultAction"], "SCMP_ACT_ERRNO");
    assert!(run.ends_with(&image(&ours())), "{run}");
    assert!(!log.contains("volume rm") && !log.contains("serve pair"));
    let place = |what: &str| log.find(what).unwrap_or_else(|| panic!("{what}: {log}"));
    assert!(place("pull ") < place("stop -t"));
    assert!(place("stop -t") < place("rm -f"));
    assert!(place("rm -f") < place("run -d"));
    assert_eq!(
        *heard.lock().unwrap(),
        ["pull", "stop", "start", "open-vault"]
    );
    let info = call(&s.app, "server_update_info", json!({"id": "host-1"})).unwrap();
    assert_eq!(info, json!({"managed": true, "available": null}));
    assert_eq!(s.accepted(), 1);
}

/// `image inspect` succeeds while Docker already has a cached copy of the image.
const CACHED: &str = r#"if [ "$1 $2" = "image inspect" ] && [ -e cached ]; then exit 0; fi"#;

/// Finding A: a mutable `:dev` tag names whatever the registry holds now, so an update pulls it
/// again even when Docker already has a cached copy; a cached copy must not skip the pull.
#[test]
fn an_update_pulls_a_cached_dev_tag_again() {
    let dev = commands::default_server_image();
    assert!(dev.ends_with(":dev"), "a dev test build pulls :dev: {dev}");
    let s = Setup::new(CACHED);
    std::fs::write(s.dir.path().join("cached"), "").unwrap();
    let host_id = s.host().host_id.clone();
    store::update_host(&s.data(), "host-1", |h| {
        h.run_shape.as_mut().unwrap().image = dev.clone();
    })
    .unwrap();
    std::fs::write(s.dir.path().join("image"), format!("{dev}\n")).unwrap();
    s.server_says(&host_id, false);
    s.update().unwrap();
    let log = s.log();
    assert!(log.contains(&format!("pull {dev}")), "{log}");
    let log = s.log();
    let pull = log.find(&format!("pull {dev}")).unwrap();
    assert!(pull < log.find("stop -t").unwrap(), "{log}");
    assert_eq!(s.container(), (dev.clone(), true));
    let after = s.host();
    assert_eq!(after.version, Some(ours()));
    assert_eq!(after.run_shape.unwrap().image, dev);
}

/// A plain Start never pulls a cached image, even a mutable `:dev` tag: only an update does.
#[test]
fn a_plain_start_does_not_pull_a_cached_dev_tag() {
    let dev = commands::default_server_image();
    let s = Setup::new(CACHED);
    std::fs::write(s.dir.path().join("cached"), "").unwrap();
    let host_id = s.host().host_id.clone();
    store::update_host(&s.data(), "host-1", |h| {
        h.run_shape.as_mut().unwrap().image = dev.clone();
    })
    .unwrap();
    std::fs::write(s.dir.path().join("image"), format!("{dev}\n")).unwrap();
    s.server_says(&host_id, false);
    s.lose_container();
    call(&s.app, "server_start_host", json!({"id": "host-1"})).unwrap();
    let log = s.log();
    assert!(!log.contains("pull "), "{log}");
    assert_eq!(s.container(), (dev, true));
}

/// A cached release-tagged image is not pulled when the pull is not forced; `force_pull` pulls it.
#[test]
fn a_cached_release_image_is_not_pulled_when_the_pull_is_not_forced() {
    let s = Setup::new(CACHED);
    std::fs::write(s.dir.path().join("cached"), "").unwrap();
    let host = s.host();
    let window = s.app.get_webview_window("main").unwrap();
    let start = commands::Start::begin(
        s.app.handle(),
        window.label(),
        Operation::Start,
        Some("home"),
        "writer-server",
        Some(&host),
    )
    .unwrap();
    let release = image(OLD);
    assert_ne!(release, commands::default_server_image());
    commands::image_ready(&start, &start.docker, &release, false).unwrap();
    assert!(!s.log().contains("pull "), "{}", s.log());
    commands::image_ready(&start, &start.docker, &release, true).unwrap();
    assert!(s.log().contains(&format!("pull {release}")), "{}", s.log());
}

/// A forced dev pull still rides the ARM guard before the pull, even with the image cached.
#[test]
fn a_forced_dev_pull_still_refuses_an_arm_machine_before_the_pull() {
    let dev = commands::default_server_image();
    let s = Setup::new(&format!(
        "{CACHED}\nif [ \"$1\" = info ]; then echo 'Ubuntu 24.04|aarch64'; exit 0; fi"
    ));
    std::fs::write(s.dir.path().join("cached"), "").unwrap();
    let host_id = s.host().host_id.clone();
    store::update_host(&s.data(), "host-1", |h| {
        h.run_shape.as_mut().unwrap().image = dev.clone();
    })
    .unwrap();
    std::fs::write(s.dir.path().join("image"), format!("{dev}\n")).unwrap();
    s.server_says(&host_id, false);
    let before = s.host();
    let err = s.update().unwrap_err();
    assert!(err.contains("is for x86_64"), "{err}");
    let log = s.log();
    assert!(!log.contains("pull "), "{log}");
    s.assert_untouched();
    assert_eq!(s.host(), before);
}

#[test]
fn a_failed_download_touches_nothing() {
    let s = Setup::new("if [ \"$1\" = pull ]; then echo 'manifest unknown' >&2; exit 1; fi");
    let before = s.host();
    let err = s.update().unwrap_err();
    assert!(err.contains("manifest unknown"), "{err}");
    s.assert_rolled_back(&before);
    let log = s.log();
    s.assert_untouched();
    assert!(!log.contains("start writer-server"), "{log}");
}

/// Whatever fails once the old container is stopped, the old version runs again.
#[test]
fn an_update_that_fails_brings_the_old_version_back() {
    let new = image(&ours());
    let stopped = format!(
        "if [ \"$1\" = inspect ] && [ \"$(line image)\" = '{new}' ]; then echo false false 0; exit 0; fi"
    );
    let no_run = format!(
        "if [ \"$1\" = run ] && [ \"$image\" = '{new}' ]; then echo \"$image\" > image; echo 'port is already allocated' >&2; exit 125; fi"
    );
    for (rules, why) in [
        (stopped.as_str(), "log of"),
        (no_run.as_str(), "port is already allocated"),
        (
            "if [ \"$1\" = rm ]; then echo 'device is busy' >&2; exit 1; fi",
            "device is busy",
        ),
        (
            "if [ \"$1\" = stop ]; then rm -f up; echo 'no answer' >&2; exit 1; fi",
            "no answer",
        ),
    ] {
        let s = Setup::new(rules);
        let before = s.host();
        let err = s.update().unwrap_err();
        assert!(
            err.contains(why) && err.contains("old version runs again"),
            "{why}: {err}"
        );
        s.assert_rolled_back(&before);
        // the pairing is the one before: the old server answers this desktop
        let check = call(&s.app, "server_test_connection", json!({"id": "host-1"})).unwrap();
        assert_eq!(check["status"], "connected");
    }
}

/// Show logs has the failure, and what runs now is not hidden by it; the next start clears it.
#[test]
fn a_failed_update_shows_its_own_log_and_the_running_one() {
    let new = image(&ours());
    let s = Setup::new(&format!(
        "if [ \"$1\" = inspect ] && [ \"$(line image)\" = '{new}' ]; then echo false false 0; exit 0; fi"
    ));
    s.update().unwrap_err();
    let shown = s.shown_logs();
    let failed = shown
        .find(&format!("log of {new}"))
        .expect("the failed one");
    let live = shown.find(&format!("log of {}", image(OLD))).expect("live");
    assert!(failed < live, "{shown}");
    call(&s.app, "server_start_host", json!({"id": "host-1"})).unwrap();
    assert!(!s.shown_logs().contains(&new));
}

/// Another server at the address is not this one, however well it answers.
#[test]
fn a_new_container_that_is_not_the_same_server_is_not_kept() {
    let s = Setup::new("");
    std::fs::remove_file(s.dir.path().join("up")).unwrap();
    s.server_says("another", false);
    let err = s.update().unwrap_err();
    assert!(err.contains("another server answered"), "{err}");
    assert_eq!(s.container().0, image(OLD));
    assert_eq!(s.host().run_shape.unwrap().image, image(OLD));
}

#[test]
fn an_update_is_refused_while_a_turn_runs_or_nobody_can_tell() {
    let s = Setup::new("");
    let before = s.host();
    s.server_says(&before.host_id, true);
    let err = s.update().unwrap_err();
    assert!(err.contains("An agent is working"), "{err}");
    // a server that does not say is not one without a turn
    *s.stub.info.lock().unwrap() = Some(info(&before.host_id, OLD, None));
    let err = s.update().unwrap_err();
    assert!(err.contains("too old to say"), "{err}");
    *s.stub.info.lock().unwrap() = None;
    let err = s.update().unwrap_err();
    assert!(err.contains("did not say whether"), "{err}");
    s.assert_rolled_back(&before);
    assert!(!s.log().contains("pull"), "{}", s.log());

    // a stopped server has no turn to lose
    s.server_says(&before.host_id, false);
    call(&s.app, "server_stop_host", json!({"id": "host-1"})).unwrap();
    s.update().unwrap();
    assert_eq!(s.container(), (image(&ours()), true));
}

/// A host that answers `unavailable` is still there: Start and Update refuse instead of making
/// another container beside the server that answers at the stored address.
#[test]
fn a_server_that_answers_unavailable_is_not_made_again() {
    let s = Setup::new("");
    s.runs_elsewhere();
    s.server_says_unavailable("too many calls are running");
    s.assert_not_made_again("This server still runs");
}

/// An update cut short by the app's end left no container: the next one makes it.
#[test]
fn an_update_without_a_container_makes_it() {
    let s = Setup::new("");
    s.lose_container();
    s.update().unwrap();
    assert_eq!(s.container(), (image(&ours()), true));
}

/// So does Start, with the version that ran; a server the user set up has no such record.
#[test]
fn a_start_without_a_container_makes_it_again() {
    let s = Setup::new("");
    s.lose_container();
    let before = s.host();
    call(&s.app, "server_start_host", json!({"id": "host-1"})).unwrap();
    assert_eq!(s.container(), (image(OLD), true));
    assert_eq!(s.host(), before);
    let log = s.log();
    let run = log.lines().find(|l| l.contains(" run -d ")).unwrap();
    for part in ["-v writer-data:/data", "source=/srv/notes,", "9443:8443"] {
        assert!(run.contains(part), "{part}: {run}");
    }

    // one that is there is only started
    call(&s.app, "server_stop_host", json!({"id": "host-1"})).unwrap();
    call(&s.app, "server_start_host", json!({"id": "host-1"})).unwrap();
    assert_eq!(s.log().matches(" run -d ").count(), 1, "{}", s.log());

    s.lose_container();
    store::update_host(&s.data(), "host-1", |h| h.run_shape = None).unwrap();
    let err = call(&s.app, "server_start_host", json!({"id": "host-1"})).unwrap_err();
    assert!(err.contains("No such container"), "{err}");
    assert_eq!(s.log().matches(" run -d ").count(), 1);
}

/// The context points at another machine now, or its engine was changed for another one: neither has
/// the server's data, and a new server is not what Start and Update are for.
#[test]
fn a_container_is_not_made_again_where_its_data_is_not() {
    let s =
        Setup::new("if [ \"$1\" = volume ] && [ -e mute ]; then echo 'no answer' >&2; exit 1; fi");
    s.lose_container();
    // Docker that does not say is no yes
    let mute = s.dir.path().join("mute");
    std::fs::write(&mute, "").unwrap();
    s.assert_not_made_again("Docker did not answer: no answer");
    std::fs::remove_file(mute).unwrap();

    std::fs::remove_file(s.dir.path().join("writer-data")).unwrap();
    s.assert_not_made_again("data is not on this Docker machine");
}

/// The other machine can have a volume of that name: a server that answers is not one that is gone.
#[test]
fn a_container_is_not_made_again_while_its_server_answers() {
    let s = Setup::new("");
    s.runs_elsewhere();
    s.assert_not_made_again("still runs, but not where its Docker context points");
    // so does one that answers something else
    *s.stub.info.lock().unwrap() = None;
    s.assert_not_made_again("Writer cannot tell whether this server still runs");
}

/// The server that answers must be the new one: an old one that still runs elsewhere is no update.
#[test]
fn an_update_is_done_only_when_the_new_version_answers() {
    let s = Setup::new("");
    let before = s.host();
    *s.stub.info.lock().unwrap() = Some(info(&before.host_id, OLD, Some(false)));
    let err = s.update().unwrap_err();
    assert!(err.contains("still says version 0.0.1"), "{err}");
    s.assert_rolled_back(&before);
    let offered = call(&s.app, "server_update_info", json!({"id": "host-1"})).unwrap();
    assert_eq!(offered["available"], ours());
}

/// What Docker says of an SSH machine names it and the user there: the log has neither.
#[test]
fn the_log_does_not_name_the_other_machine() {
    crate::logging::test_logger();
    let new = image(&ours());
    let s = Setup::new(&format!(
        "if [ \"$1\" = run ] && [ \"$image\" = '{new}' ]; then echo 'no luck' >&2; exit 125; fi"
    ));
    let unreachable = s.dir.path().join("unreachable");
    s.on_phase("restore", move || std::fs::write(&unreachable, "").unwrap());
    s.update().unwrap_err();
    let records = crate::logging::test_records();
    assert!(records.iter().any(|r| r.contains("could not be looked at")));
    for private in ["r4-user", "r4-machine"] {
        assert!(!records.iter().any(|r| r.contains(private)), "{private}");
    }
}

#[test]
fn a_turn_that_starts_during_the_download_is_not_cut_short() {
    let s = Setup::new("");
    let before = s.host();
    let answers = s.stub.info.clone();
    let working = info(&before.host_id, OLD, Some(true));
    s.on_phase("pull", move || {
        *answers.lock().unwrap() = Some(working.clone());
    });
    let err = s.update().unwrap_err();
    assert!(err.contains("An agent is working"), "{err}");
    assert!(s.log().contains("pull "), "{}", s.log());
    s.assert_untouched();
    s.assert_rolled_back(&before);
}

/// The new container must be the server this desktop paired with, by its certificate too.
#[test]
fn a_new_container_with_another_certificate_is_not_kept() {
    let s = Setup::new("");
    let before = s.host();
    let host_id = before.host_id.clone();
    let pin = move |app: &tauri::AppHandle<MockRuntime>, pin: &str| {
        let secrets = app.state::<crate::plugin_secrets::PluginSecrets>();
        store::store_host_secret(&secrets, &host_id, "tok", pin).unwrap();
    };
    let secrets = s.app.state::<crate::plugin_secrets::PluginSecrets>();
    let paired = store::host_secret(&secrets, &before.host_id)
        .unwrap()
        .unwrap()
        .pin;
    for (phase, stored) in [
        ("open-vault", "0".repeat(paired.len())),
        ("restore", paired),
    ] {
        let (app, pin) = (s.app.handle().clone(), pin.clone());
        s.on_phase(phase, move || pin(&app, &stored));
    }
    let err = s.update().unwrap_err();
    assert!(err.contains("old version runs again"), "{err}");
    s.assert_rolled_back(&before);
}

/// Both reasons are told, the record stays, and the update can be tried again.
#[test]
fn a_rollback_that_fails_says_both_reasons() {
    let s = Setup::new(
        "if [ \"$1\" = run ] && [ -e full ]; then echo 'no space left' >&2; exit 125; fi",
    );
    let full = s.dir.path().join("full");
    std::fs::write(&full, "").unwrap();
    let before = s.host();
    let err = s.update().unwrap_err();
    assert!(err.contains("The update failed: "), "{err}");
    assert!(err.contains("did not come back: "), "{err}");
    assert_eq!(err.matches("no space left").count(), 2, "{err}");
    assert_eq!(s.host(), before);
    std::fs::remove_file(&full).unwrap();
    s.update().unwrap();
    assert_eq!(s.container(), (image(&ours()), true));
}

/// A container replaced by hand with a later release than this app's is never downgraded.
/// A `:dev` server may answer a newer build than this app after the default branch bumped its
/// version: that is accepted and recorded, not refused as "still says version" or rolled back.
#[test]
fn a_dev_image_server_answering_a_newer_core_is_accepted_and_recorded() {
    let s = Setup::new("");
    let dev = commands::default_server_image();
    s.host_image(&dev);
    let host_id = s.host().host_id.clone();
    let answers = s.stub.info.clone();
    s.on_phase("open-vault", move || {
        *answers.lock().unwrap() = Some(info(&host_id, "999.0.0+abc", Some(false)));
    });
    s.update().unwrap();
    let after = s.host();
    assert_eq!(after.version.as_deref(), Some("999.0.0+abc"));
    assert_eq!(after.run_shape.unwrap().image, dev);
    assert_eq!(s.container(), (dev, true));
}

/// Finding B: a `:dev` record whose old container was never replaced keeps the old-version wording;
/// a `:dev` record whose old container was replaced says the updated `:dev` tag was started again;
/// a pinned `:dev-<sha>` record keeps the old-version wording (the pull did not move its tag).
#[test]
fn rollback_wording_only_names_a_mutated_dev_tag_when_the_old_container_was_replaced() {
    let dev = commands::default_server_image();
    assert!(dev.ends_with(":dev"), "a dev test build pulls :dev: {dev}");
    let fail_new = "if [ \"$1\" = run ] && [ ! -e image ] && [ -e fail-new ]; then rm -f fail-new; echo 'no luck' >&2; exit 125; fi";

    // Left::Old: the stop fails, so the old container keeps its image
    let s = Setup::new("if [ \"$1\" = stop ]; then rm -f up; echo 'no answer' >&2; exit 1; fi");
    s.host_image(&dev);
    let err = s.update().unwrap_err();
    assert!(err.contains("old version runs again"), "{err}");
    assert!(!err.contains("updated `:dev` tag"), "{err}");
    assert_eq!(s.container(), (dev.clone(), true));
    drop(s);

    // Left::New: the old container was replaced and the new one fails; the tag moved
    let s = Setup::new(fail_new);
    s.host_image(&dev);
    std::fs::write(s.dir.path().join("fail-new"), "").unwrap();
    let err = s.update().unwrap_err();
    assert!(
        err.contains("started again from the updated `:dev` tag"),
        "{err}"
    );
    assert!(s.log().contains(&format!("pull {dev}")), "{}", s.log());
    drop(s);

    // Left::New on a pinned `:dev-<sha>` record: the pull did not move that tag
    let pinned = format!("{dev}-1a2b3c4");
    let s = Setup::new(fail_new);
    s.host_image(&pinned);
    std::fs::write(s.dir.path().join("fail-new"), "").unwrap();
    let err = s.update().unwrap_err();
    assert!(err.contains("old version runs again"), "{err}");
    assert!(!err.contains("updated `:dev` tag"), "{err}");
}

/// The answer rule: a dev tag accepts a newer core, a release tag keeps the same-release check.
#[test]
fn the_answered_version_rule_depends_on_the_image_tag() {
    let dev = "ghcr.io/belphemur/writer-server:dev";
    let base = "ghcr.io/belphemur/writer-server";
    assert!(answered_is_ours(dev, "0.17.0+def", "0.16.0+abc"));
    assert!(answered_is_ours(dev, "999.0.0+abc", "0.16.0+abc"));
    assert!(answered_is_ours(dev, "0.16.0+abc", "0.16.0+abc"));
    assert!(!answered_is_ours(dev, "0.15.0+abc", "0.16.0+abc"));
    assert!(!answered_is_ours(dev, "0.16.0+aaa", "0.16.0+abc"));
    // an unparseable dev answer is refused, never recorded
    assert!(!answered_is_ours(dev, "unknown", "0.16.0+abc"));
    assert!(!answered_is_ours(dev, "dev", "0.16.0+abc"));
    assert!(!answered_is_ours(dev, "", "0.16.0+abc"));
    let release = format!("{base}:0.16.0");
    assert!(answered_is_ours(&release, "0.16.0", "0.16.0+abc"));
    assert!(!answered_is_ours(&release, "0.17.0", "0.16.0+abc"));
    assert!(!answered_is_ours(&release, "0.16.1", "0.16.0+abc"));
}

/// A `:dev` image host whose server reports a later release is refused before any pull, like any
/// other ahead server: a dev tag is never used to downgrade a newer release.
#[test]
fn a_dev_image_host_that_is_ahead_of_this_app_is_left_alone() {
    let s = Setup::new("");
    let dev = "ghcr.io/belphemur/writer-server:dev";
    store::update_host(&s.data(), "host-1", |h| {
        h.run_shape.as_mut().unwrap().image = dev.into();
    })
    .unwrap();
    std::fs::write(s.dir.path().join("image"), format!("{dev}\n")).unwrap();
    let before = s.host();
    *s.stub.info.lock().unwrap() = Some(info(&before.host_id, "999.0.0", Some(false)));
    let err = s.update().unwrap_err();
    assert!(err.contains("newer Writer than this app"), "{err}");
    assert!(!s.log().contains("pull"), "{}", s.log());
    s.assert_untouched();
    assert_eq!(s.host(), before);
    // once the record knows the answered version, nothing is offered either
    call(&s.app, "server_test_connection", json!({"id": "host-1"})).unwrap();
    let offered = call(&s.app, "server_update_info", json!({"id": "host-1"})).unwrap();
    assert_eq!(offered, json!({"managed": true, "available": null}));
}

#[test]
fn a_server_that_is_ahead_of_this_app_is_left_alone() {
    let s = Setup::new("");
    let before = s.host();
    *s.stub.info.lock().unwrap() = Some(info(&before.host_id, "999.0.0", Some(false)));
    let err = s.update().unwrap_err();
    assert!(err.contains("newer Writer than this app"), "{err}");
    assert!(!s.log().contains("pull"), "{}", s.log());
    s.assert_untouched();
    // once it was asked, the record knows
    call(&s.app, "server_test_connection", json!({"id": "host-1"})).unwrap();
    let info = call(&s.app, "server_update_info", json!({"id": "host-1"})).unwrap();
    assert_eq!(info, json!({"managed": true, "available": null}));
}

/// Switched off during the download: the server is not touched after that. Switched off while the new
/// container opens the vault: that one stays, and runs.
#[test]
fn an_update_ends_with_the_feature() {
    let s = Setup::new(&format!(
        "{}\nif [ \"$1\" = pull ]; then at; hang; fi",
        holds()
    ));
    let update = s.held_update();
    crate::features::stop_feature(s.app.handle(), "server", true);
    assert_eq!(ended(update).unwrap(), None);
    s.assert_untouched();
    drop(s);

    let s = Setup::new(&format!(
        "{}\ncase \"$*\" in *'serve health'*) at; exit 1;; esac",
        holds()
    ));
    let before = s.host();
    let update = s.held_update();
    crate::features::stop_feature(s.app.handle(), "server", true);
    assert_eq!(ended(update).unwrap(), None);
    assert_eq!(s.container(), (image(&ours()), true), "{}", s.log());
    assert_eq!(s.host(), before);
}

/// Stop in every phase of an update: it ends with no error, the server has its old container or its
/// new one, stopped, and never none. The record still says the version that is known to work, so the
/// next update finishes the work.
#[test]
fn a_stop_during_an_update_leaves_one_container() {
    let new = image(&ours());
    for (phase, rule, left) in [
        (
            "the download",
            "if [ \"$1\" = pull ]; then at; hang; fi".to_string(),
            image(OLD),
        ),
        // these two are not cut: the Stop waits
        (
            "the stop of the old one",
            "if [ \"$1\" = stop ]; then at; sleep 1; fi".to_string(),
            new.clone(),
        ),
        (
            "the start of the new one",
            "if [ \"$1\" = run ]; then at; sleep 1; fi".to_string(),
            new.clone(),
        ),
        (
            "the wait for the new one",
            "case \"$*\" in *'serve health'*) if [ ! -e go ]; then at; exit 1; fi;; esac"
                .to_string(),
            new.clone(),
        ),
        // removed after all, though Docker said it failed: the old one is made again
        (
            "the removal of the old one",
            "if [ \"$1\" = rm ] && [ ! -e go ]; then rm -f image up; at; sleep 1; echo busy >&2; exit 1; fi"
                .to_string(),
            image(OLD),
        ),
        // the new one failed: the old one is back, and only its wait ends
        (
            "the wait for the old one",
            format!(
                "case \"$*\" in
  *State.Running*) if [ ! -e go ] && [ \"$(line image)\" = '{new}' ]; then echo false false 0; exit 0; fi;;
  *'serve health'*) if [ ! -e go ]; then at; exit 1; fi;;
esac"
            ),
            image(OLD),
        ),
    ] {
        let s = Setup::new(&format!("{}\n{rule}", holds()));
        let before = s.host();
        let update = s.held_update();
        call(&s.app, "server_stop_host", json!({"id": "host-1"})).unwrap();
        assert_eq!(ended(update).unwrap(), None, "{phase}: stopped is no error");
        assert_eq!(s.container(), (left, false), "{phase}: {}", s.log());
        s.assert_own_container();
        assert_eq!(s.host(), before, "{phase}");
        s.let_go();
        s.update().unwrap();
        assert_eq!(s.container(), (new.clone(), true), "{phase}");
        assert_eq!(s.host().version, Some(ours()), "{phase}");
    }
}

/// A Stop that gave up before the update let go would leave the server running.
#[test]
fn a_stop_outlasts_what_it_cannot_cut_of_an_update() {
    use super::connections::START_LETS_GO;
    use super::update::UNCUT;
    // the two containers alone: a look and a step for each of the old one's two, and a run
    assert!(UNCUT >= (commands::LOOK + commands::STEP) * 2 + commands::STEP);
    assert!(UNCUT > commands::CLEAN_UP, "of a setup");
    assert!(START_LETS_GO > UNCUT, "{START_LETS_GO:?} {UNCUT:?}");
}

/// The container of an update, of one that failed and of a repaired start is the record's own:
/// nothing done to the row takes it for another server's, and Remove takes it with its volumes.
#[test]
fn every_container_this_desktop_makes_again_is_the_servers_own() {
    let new = image(&ours());
    let no_run = format!(
        "if [ \"$1\" = run ] && [ \"$image\" = '{new}' ]; then echo 'no luck' >&2; exit 125; fi"
    );
    for (what, rules) in [("update", ""), ("rollback", no_run.as_str()), ("start", "")] {
        let s = Setup::new(rules);
        match what {
            "update" => drop(s.update().unwrap()),
            "rollback" => drop(s.update().unwrap_err()),
            _ => {
                s.lose_container();
                call(&s.app, "server_start_host", json!({"id": "host-1"})).unwrap();
            }
        }
        assert_eq!(
            s.log().matches(" run -d ").count(),
            if what == "rollback" { 2 } else { 1 }
        );
        s.assert_own_container();
        call(&s.app, "server_stop_host", json!({"id": "host-1"})).unwrap();
        assert!(!s.container().1, "{what}");
        let gone = call(
            &s.app,
            "server_remove_host",
            json!({"id": "host-1", "deleteVolumes": true}),
        );
        assert_eq!(gone.unwrap(), json!({"end": "removed"}), "{what}");
        assert_eq!(s.container().0, "", "{what}");
        assert!(s.log().contains("volume rm writer-data"), "{what}");
    }
}

/// A container of that name with another label is another server's, however well the record fits.
#[test]
fn another_servers_container_is_not_updated() {
    let refused = |s: &Setup| {
        let before = s.host();
        let err = s.update().unwrap_err();
        assert!(err.contains("belongs to another server"), "{err}");
        s.assert_untouched();
        assert!(!s.log().contains("start writer-server"), "{}", s.log());
        assert_eq!(s.host(), before);
    };
    // it took the name while the update ran
    for phase in ["pull", "stop"] {
        let s = Setup::new("");
        let label = s.dir.path().join("label");
        s.on_phase(phase, move || {
            std::fs::write(&label, "another-setup\n").unwrap();
        });
        refused(&s);
        assert!(s.log().contains("pull "), "{phase}: {}", s.log());
    }

    // it has it; one without a label was not made by Writer
    let s = Setup::new("");
    for theirs in ["\n", "another-setup\n"] {
        std::fs::write(s.dir.path().join("label"), theirs).unwrap();
        refused(&s);
    }
    assert!(!s.log().contains("pull"), "{}", s.log());

    // once that server has a record too, this one no longer says how its container was made
    let mut other = made_here("host-2", &image(OLD));
    other.name = "Attic".into();
    other.setup = Some("another-setup".into());
    store::upsert(&s.data(), other).unwrap();
    let info = call(&s.app, "server_update_info", json!({"id": "host-1"})).unwrap();
    assert_eq!(info["managed"], false);
}

/// Nothing of the guided setup or of the update answers while the feature is off.
#[test]
fn the_setup_checks_and_the_update_are_off_with_the_feature() {
    let s = Setup::new("");
    crate::features::stop_feature(s.app.handle(), "server", true);
    let address = json!({"host": "homeserver", "user": "me", "port": 22, "name": "home"});
    for (cmd, args) in [
        ("server_remote_check", json!({"run": "a", "input": address})),
        ("server_remote_cancel", json!({"run": "a"})),
        ("server_update_info", json!({"id": "host-1"})),
        ("server_update_host", json!({"id": "host-1"})),
    ] {
        assert!(call(&s.app, cmd, args).is_err(), "{cmd}");
    }
    assert_eq!(s.log(), "");
}

#[test]
fn one_operation_at_a_time_for_each_server() {
    let s = Setup::new("");
    let begin = |what, keys| s.registry().operate(what, keys);
    let this = commands::operation_keys(&s.host());
    let held = begin(Operation::Update, this.clone()).unwrap();
    let rows = call(&s.app, "server_hosts_list", json!({})).unwrap();
    assert_eq!(rows[0]["operation"], "updating");
    for (cmd, args) in [
        ("server_update_host", json!({"id": "host-1"})),
        ("server_start_host", json!({"id": "host-1"})),
        (
            "server_remove_host",
            json!({"id": "host-1", "deleteVolumes": true}),
        ),
        ("server_host_remove", json!({"id": "host-1"})),
    ] {
        let err = call(&s.app, cmd, args).unwrap_err();
        assert!(err.contains("is being updated"), "{cmd}: {err}");
    }
    assert_eq!(s.log(), "", "Docker was asked nothing");
    let elsewhere = vec![commands::container_key(Some("other"), "writer-server")];
    assert!(begin(Operation::SetUp, elsewhere).is_ok());

    // a new server cannot take the name of one that is between its two containers
    let setup = json!({"input": {
        "name": "Second", "context": "home", "vaultPath": null, "vaultVolume": null,
        "dataVolume": null, "port": 9444, "bind": "0.0.0.0", "address": "127.0.0.1:9444",
        "image": null,
    }});
    s.lose_container();
    let err = call(&s.app, "server_start_and_pair", setup).unwrap_err();
    assert!(err.contains("is being updated"), "{err}");
    assert!(!s.log().contains("run -d"), "{}", s.log());

    // what the feature could not end in time goes on when it is switched off, so it still counts
    // once it is on again
    crate::features::stop_feature(s.app.handle(), "server", true);
    crate::features::start_feature(s.app.handle(), &super::Server).unwrap();
    assert!(begin(Operation::Start, this.clone()).is_err());
    drop(held);
    assert!(begin(Operation::Start, this).is_ok());

    let here = vec![commands::container_key(Some("home"), "writer-server")];
    let setting_up = begin(Operation::SetUp, here).unwrap();
    let err = s.update().unwrap_err();
    assert!(err.contains("already starting"), "{err}");
    drop(setting_up);
}

#[test]
fn a_server_the_user_set_up_is_named_and_refused() {
    let s = Setup::new("");
    store::update_host(&s.data(), "host-1", |h| h.run_shape = None).unwrap();
    let err = s.update().unwrap_err();
    assert!(
        err.contains("Writer did not set up Studio"),
        "by name: {err}"
    );
    assert_eq!(s.log(), "");
}

#[test]
fn a_run_shape_that_was_changed_by_hand_is_checked() {
    type Change = fn(&mut RunShape);
    let changes: [Change; 5] = [
        |r| r.vault_source = "/etc".into(),
        |r| r.vault_source = String::new(),
        |r| r.bind = "0.0.0.0:1".into(),
        |r| r.port = 0,
        |r| r.vault_source = "-v".into(),
    ];
    let s = Setup::new("");
    let good = s.host().run_shape.unwrap();
    for (n, change) in changes.iter().enumerate() {
        let mut shape = good.clone();
        change(&mut shape);
        store::update_host(&s.data(), "host-1", |h| h.run_shape = Some(shape)).unwrap();
        s.update().unwrap_err();
        assert!(!s.log().contains("stop"), "change {n}: {}", s.log());
    }
}

#[test]
fn an_update_is_offered_by_version_and_by_who_set_the_server_up() {
    let info = |managed, available: bool| UpdateInfo {
        managed,
        available: available.then(ours),
    };
    assert_eq!(update_info(&made_here("a", &image(OLD))), info(true, true));
    // a dev image compares the running server's version, not the `:dev` tag
    let mut same = made_here("a", &image(&ours()));
    same.version = Some(ours());
    assert_eq!(update_info(&same), info(true, false));
    let newer = made_here("a", &image("999.0.0"));
    assert_eq!(update_info(&newer), info(true, false));
    // an image the user chose is theirs: its tag says nothing about this app
    let own = made_here("a", "example.test/writer:0.0.1");
    assert_eq!(update_info(&own), info(true, false));

    let mut by_hand = record_with("b", None, None);
    assert_eq!(update_info(&by_hand), info(false, false));
    by_hand.version = Some(OLD.into());
    assert_eq!(update_info(&by_hand), info(false, true));
    by_hand.version = Some(ours());
    assert_eq!(update_info(&by_hand), info(false, false));
}

#[test]
fn a_dev_image_is_compared_by_the_version_its_server_reports() {
    let ours = ours();
    let core = ours.split('+').next().unwrap();
    let dev = "ghcr.io/belphemur/writer-server:dev";
    let with_version = |version: Option<String>| {
        let mut host = made_here("a", dev);
        host.version = version;
        update_info(&host)
    };
    let available = UpdateInfo {
        managed: true,
        available: Some(ours.clone()),
    };
    let none = UpdateInfo {
        managed: true,
        available: None,
    };
    // an older dev commit of the same core is an update
    assert_eq!(with_version(Some(format!("{core}+0"))), available);
    // this build's own commit is up to date
    assert_eq!(with_version(Some(ours.clone())), none);
    // a stable release of that core is ahead of a dev build, never a downgrade
    assert_eq!(with_version(Some(core.to_string())), none);
    // a server that never reported its version has nothing to compare
    assert_eq!(with_version(None), none);
}

#[test]
fn a_dev_image_tag_is_a_dev_release_and_a_user_image_has_none() {
    let base = "ghcr.io/belphemur/writer-server";
    assert_eq!(release_of(&format!("{base}:dev")), Some("dev"));
    assert_eq!(release_of(&format!("{base}:dev-1a2b3c4")), Some("dev"));
    assert_eq!(
        release_of(&format!("{base}:0.16.0-rc.1")),
        Some("0.16.0-rc.1")
    );
    assert_eq!(release_of("example.test/writer:0.16.0"), None);
}

/// The record of a new server says how it was made from its first write on: one without it is the
/// user's to update.
#[test]
fn a_paired_server_is_stored_with_its_run_shape() {
    let s = Setup::new("");
    let known = s.host();
    let saved = commands::store_paired(
        s.app.handle(),
        &super::control::Paired {
            token: "tok".into(),
            host_device_id: "host-device".into(),
            host_id: "another".into(),
            host_version: Some(OLD.into()),
        },
        "Attic".into(),
        s.stub.addr.to_string(),
        "pin".into(),
        store::Place {
            context: known.context.clone(),
            container: known.container.clone(),
            data_volume: known.data_volume.clone(),
            setup: Some("another-setup".into()),
            run_shape: known.run_shape.clone(),
        },
        None,
    )
    .unwrap();
    let stored = store::find(&s.data(), &saved.id).unwrap().unwrap();
    assert_eq!(stored.run_shape, known.run_shape);
}
