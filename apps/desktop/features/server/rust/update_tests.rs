//! Update in place over a fake `docker` that keeps one container, and a stub server behind it.
use super::commands;
use super::store::{self, HostRecord, RunShape};
use super::tests::{
    app_lock, call, fake_docker_in, record_with, server_app, server_registry, stub_identity,
    ControlStub, DockerOverrideGuard,
};
use super::update::{begin_operation, update_info, UpdateInfo};
use serde_json::json;
use std::path::PathBuf;
use tauri::test::MockRuntime;
use tauri::{Listener, Manager};

const OLD: &str = "0.0.1";

fn image(version: &str) -> String {
    commands::server_image_for(version)
}

fn ours() -> String {
    commands::build_version().trim_start_matches('v').into()
}

fn made_here(id: &str, image: &str) -> HostRecord {
    let mut host = record_with(id, Some("writer-server"), Some("writer-data"));
    host.context = Some("home".into());
    host.version = Some(OLD.into());
    host.run_shape = Some(RunShape {
        vault_source: "/srv/notes".into(),
        bind: "0.0.0.0".into(),
        port: 9443,
        image: image.into(),
    });
    host
}

/// A server this desktop set up: its container (the image in `image`, running while `up` is
/// there), its record, and what answers at its address.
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
for image; do :; done
{rules}
gone() {{ [ -e image ] || {{ echo 'Error: No such container: writer-server' >&2; exit 1; }}; }}
case "$1 $2" in
  "image inspect") exit 1;;
  "ps -a") [ -e image ] && echo abc; exit 0;;
  "inspect -f") gone; if [ -e up ]; then echo true false 0; else echo false false 0; fi; exit 0;;
  "start writer-server") gone; touch up; exit 0;;
  "stop -t") gone; rm -f up; exit 0;;
  "rm -f") rm -f image up; exit 0;;
  "run -d") echo "$image" > image; touch up; exit 0;;
  "logs --tail") gone; echo "writer-server: log of $(cat image)"; exit 0;;
esac
exit 0
"#
            ),
        );
        std::fs::write(dir.path().join("image"), format!("{}\n", image(OLD))).unwrap();
        std::fs::write(dir.path().join("up"), "").unwrap();
        let docker = DockerOverrideGuard::new(&docker);
        let lock = app_lock();
        let device = crate::device::GlobalsGuard::new();
        let app = server_app();
        let identity = stub_identity(dir.path());
        let stub = ControlStub::start(&identity, None);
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

    fn server_says(&self, host_id: &str, turn_running: bool) {
        *self.stub.info.lock().unwrap() = Some(json!({
            "version": ours(),
            "hostId": host_id,
            "hostName": "Stub",
            "deviceId": "host-device",
            "vault": "notes",
            "turnRunning": turn_running,
        }));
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

    /// The old server runs, its record says so, and its volumes were never named to `rm`.
    fn assert_rolled_back(&self, before: &HostRecord) {
        assert_eq!(self.container(), (image(OLD), true), "{}", self.log());
        assert_eq!(&self.host(), before);
        assert!(!self.log().contains("volume"), "{}", self.log());
    }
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
        assert_eq!(v["host"], "host-1");
        sink.lock()
            .unwrap()
            .push(v["phase"].as_str().unwrap().to_string());
    });
    s.update().unwrap();
    assert_eq!(s.container(), (image(&ours()), true));

    let after = s.host();
    assert_eq!(after.run_shape.as_ref().unwrap().image, image(&ours()));
    assert_eq!(after.version, Some(ours()));
    assert_eq!(after.host_id, before.host_id);
    assert_eq!(
        after.run_shape.as_ref().unwrap().vault_source,
        before.run_shape.as_ref().unwrap().vault_source
    );

    let log = s.log();
    let run = log.lines().find(|l| l.contains(" run -d ")).unwrap();
    for part in [
        "--context home ",
        "--name writer-server",
        "--hostname writer-server",
        "-p 0.0.0.0:9443:8443",
        "-v writer-data:/data",
        "--mount type=bind,source=/srv/notes,target=/data/vault",
    ] {
        assert!(run.contains(part), "{part}: {run}");
    }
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
}

#[test]
fn a_failed_download_touches_nothing() {
    let s = Setup::new("if [ \"$1\" = pull ]; then echo 'manifest unknown' >&2; exit 1; fi");
    let before = s.host();
    let err = s.update().unwrap_err();
    assert!(err.contains("manifest unknown"), "{err}");
    s.assert_rolled_back(&before);
    let log = s.log();
    for never in ["stop -t", "rm -f", "run -d", "start writer-server"] {
        assert!(!log.contains(never), "{never}: {log}");
    }
}

/// Whatever fails once the old container is stopped, the old version runs again.
#[test]
fn an_update_that_fails_brings_the_old_version_back() {
    let new = image(&ours());
    let stopped = format!(
        "if [ \"$1\" = inspect ] && [ \"$(cat image)\" = '{new}' ]; then echo false false 0; exit 0; fi"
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
        "if [ \"$1\" = inspect ] && [ \"$(cat image)\" = '{new}' ]; then echo false false 0; exit 0; fi"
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

/// An update cut short by the app's end left no container: the next one makes it.
#[test]
fn an_update_without_a_container_makes_it() {
    let s = Setup::new("");
    std::fs::remove_file(s.dir.path().join("image")).unwrap();
    std::fs::remove_file(s.dir.path().join("up")).unwrap();
    s.update().unwrap();
    assert_eq!(s.container(), (image(&ours()), true));
}

#[test]
fn one_operation_at_a_time_for_each_server() {
    let s = Setup::new("");
    let held = begin_operation(s.app.handle(), "host-1").unwrap();
    for (cmd, args) in [
        ("server_update_host", json!({"id": "host-1"})),
        ("server_start_host", json!({"id": " host-1 "})),
        ("server_stop_host", json!({"id": "host-1"})),
        (
            "server_remove_host",
            json!({"id": "host-1", "deleteVolumes": true}),
        ),
        ("server_host_remove", json!({"id": "host-1"})),
    ] {
        let err = call(&s.app, cmd, args).unwrap_err();
        assert!(err.contains("already being"), "{cmd}: {err}");
    }
    assert_eq!(s.log(), "", "Docker was asked nothing");
    assert!(begin_operation(s.app.handle(), "host-2").is_ok());
    drop(held);
    assert!(begin_operation(s.app.handle(), "host-1").is_ok());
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
    let same = made_here("a", &image(&ours()));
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

/// How the container was made is the setup's to say: a caller neither gives it nor loses it.
#[test]
fn adding_a_host_keeps_the_run_shape_the_setup_wrote() {
    let s = Setup::new("");
    let known = s.host();
    let mut given = known.clone();
    given.name = "Renamed".into();
    given.run_shape = Some(RunShape {
        image: "example.test/other:1".into(),
        ..known.run_shape.clone().unwrap()
    });
    let added = call(&s.app, "server_host_add", json!({"host": given})).unwrap();
    assert_eq!(added["name"], "Renamed");
    assert_eq!(s.host().run_shape, known.run_shape);

    let mut new = given.clone();
    new.id = "host-2".into();
    call(&s.app, "server_host_add", json!({"host": new})).unwrap();
    let new = store::find(&s.data(), "host-2").unwrap().unwrap();
    assert_eq!(new.run_shape, None);
}
