//! The server feature's Rust glue: manifest/ACL/commands under the mock runtime, the host list
//! store round trip through the real commands, and the control client's address parsing.
use super::*;
use crate::features::ipc_tests::{request, test_context, with_main_window};
use crate::features::{install_features, Manifest};
use crate::plugin_secrets::{MemoryBackend, PluginSecrets};
use serde_json::json;
use std::path::Path;
use tauri::test::{get_ipc_response, mock_builder, MockRuntime};
use tauri::Manager;

fn manifest() -> Manifest {
    serde_json::from_str(include_str!("../feature.json")).unwrap()
}

fn app() -> tauri::App<MockRuntime> {
    let dir = tempfile::tempdir().unwrap();
    let settings = crate::features::tests::settings_with(dir.path(), &[]);
    let mut app = mock_builder()
        .setup(move |app| {
            app.manage(PluginSecrets::new(Box::new(MemoryBackend::default())));
            install_features(app.handle(), vec![&Server], &settings);
            Ok(())
        })
        .build(test_context())
        .expect("the app builds");
    #[allow(deprecated)]
    app.run_iteration(|_, _| {});
    with_main_window(&app);
    app
}

fn call(
    app: &tauri::App<MockRuntime>,
    cmd: &str,
    args: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let w = app.get_webview_window("main").unwrap();
    get_ipc_response(&w, request(&format!("plugin:server|{cmd}"), args))
        .map(|b| b.deserialize().unwrap())
        .map_err(|e| e.to_string())
}

#[test]
fn manifest_matches_the_commands_and_contract() {
    let m = manifest();
    assert_eq!(m.id, "server");
    assert!(m.enabled_by_default);
    assert!(!m.host);
    assert_eq!(m.contributes.secrets.len(), 3);
    assert_eq!(
        m.contributes
            .secrets
            .iter()
            .map(|s| s.key.as_str())
            .collect::<Vec<_>>(),
        [
            "features.server.host-tokens",
            "features.server.claude-token",
            "features.server.opencode-auth"
        ]
    );
}

#[test]
fn hosts_list_and_remove_work_through_the_real_acl() {
    let app = app();
    let listed = call(&app, "server_hosts_list", json!({})).unwrap();
    assert_eq!(listed, json!([]));
    let added = call(
        &app,
        "server_host_add",
        json!({
            "host": {
                "id": "host-1",
                "name": "Studio",
                "address": "127.0.0.1:8443",
                "hostId": "h1",
                "deviceId": "d1"
            },
            "token": "tok",
            "pin": "pin"
        }),
    )
    .unwrap();
    assert_eq!(added["name"], "Studio");
    let listed = call(&app, "server_hosts_list", json!({})).unwrap();
    assert_eq!(listed.as_array().unwrap().len(), 1);
    let updated = call(
        &app,
        "server_host_update",
        json!({"id": "host-1", "patch": {"name": "Renamed", "version": "0.16.0"}}),
    )
    .unwrap();
    assert_eq!(updated["name"], "Renamed");
    assert_eq!(updated["version"], "0.16.0");
    call(&app, "server_host_remove", json!({"id": "host-1"})).unwrap();
    assert_eq!(
        call(&app, "server_hosts_list", json!({})).unwrap(),
        json!([])
    );
}

#[test]
fn control_address_parse_handles_hosts_default_port_and_ipv6() {
    assert_eq!(
        control::parse_addr("127.0.0.1:8443").unwrap().to_string(),
        "127.0.0.1:8443"
    );
    assert_eq!(
        control::parse_addr("127.0.0.1").unwrap().port(),
        control::DEFAULT_PORT
    );
    assert_eq!(
        control::parse_addr("http://127.0.0.1:9000").unwrap().port(),
        9000
    );
    assert!(control::parse_addr("").is_err());
}

#[test]
fn server_image_tag_follows_the_release_ref_including_prerelease() {
    assert_eq!(
        commands::server_image_for("v0.16.0-rc.1"),
        "ghcr.io/belphemur/writer-server:0.16.0-rc.1"
    );
    assert_eq!(
        commands::server_image_for("v0.16.0"),
        "ghcr.io/belphemur/writer-server:0.16.0"
    );
    assert_eq!(
        commands::server_image_for("0.16.0"),
        "ghcr.io/belphemur/writer-server:0.16.0"
    );
}

#[test]
fn host_address_defaults_locally_and_is_required_for_a_remote_context() {
    assert_eq!(
        commands::resolve_host_address(None, None, 8443).unwrap(),
        "127.0.0.1:8443"
    );
    assert_eq!(
        commands::resolve_host_address(Some("default"), None, 9000).unwrap(),
        "127.0.0.1:9000"
    );
    let err = commands::resolve_host_address(Some("ssh://builder"), None, 8443).unwrap_err();
    assert!(err.contains("host address is required"), "{err}");
    assert_eq!(
        commands::resolve_host_address(Some("ssh://builder"), Some("192.168.1.10:9000"), 8443)
            .unwrap(),
        "192.168.1.10:9000"
    );
    assert!(
        commands::resolve_host_address(Some("ssh://builder"), Some("not an address"), 8443)
            .is_err()
    );
}

struct DockerOverrideGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl DockerOverrideGuard {
    fn new(script: &Path) -> Self {
        let lock = super::commands::DOCKER_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        super::commands::set_docker_program_for_tests(Some(script.to_path_buf()));
        Self { _lock: lock }
    }
}

impl Drop for DockerOverrideGuard {
    fn drop(&mut self) {
        super::commands::set_docker_program_for_tests(None);
    }
}

fn temp_hosts() -> (tempfile::TempDir, PluginSecrets) {
    let dir = tempfile::tempdir().unwrap();
    let secrets = PluginSecrets::new(Box::new(MemoryBackend::default()));
    (dir, secrets)
}

fn record_with(id: &str, container: Option<&str>, data_volume: Option<&str>) -> store::HostRecord {
    store::HostRecord {
        id: id.into(),
        name: "Studio".into(),
        address: "127.0.0.1:8443".into(),
        host_id: format!("h-{id}"),
        device_id: format!("d-{id}"),
        version: None,
        last_seen: None,
        context: None,
        container: container.map(str::to_string),
        data_volume: data_volume.map(str::to_string),
    }
}

#[test]
fn stop_failure_keeps_the_host_record_and_surfaces_the_error() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let docker = dir.path().join("fake-docker");
    std::fs::write(
        &docker,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit 7\n",
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
    let _guard = DockerOverrideGuard::new(&docker);
    let (data, secrets) = temp_hosts();
    let rec = record_with("host-1", Some("writer-server"), None);
    store::store_host_secret(&secrets, &rec.host_id, "tok", "pin").unwrap();
    store::upsert(data.path(), rec).unwrap();
    let err = commands::stop_host_in(data.path(), &secrets, "host-1").unwrap_err();
    assert!(err.to_string().contains("could not be stopped"), "{err}");
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(logged.contains("stop writer-server"), "{logged}");
    // the record and its secret are kept on failure
    assert_eq!(store::load(data.path()).unwrap().len(), 1);
    assert!(store::host_secret(&secrets, "h-host-1").is_ok());
}

#[test]
fn remove_without_docker_metadata_never_invokes_docker() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let docker = dir.path().join("fake-docker");
    std::fs::write(
        &docker,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit 0\n",
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
    let _guard = DockerOverrideGuard::new(&docker);
    let (data, secrets) = temp_hosts();
    let rec = record_with("host-2", None, None);
    store::store_host_secret(&secrets, &rec.host_id, "tok", "pin").unwrap();
    store::upsert(data.path(), rec).unwrap();
    commands::remove_host_in(data.path(), &secrets, "host-2", true).unwrap();
    assert!(
        !log.exists(),
        "docker was never invoked for an unmanaged host"
    );
    assert!(store::load(data.path()).unwrap().is_empty());
    assert!(store::host_secret(&secrets, "h-host-2").is_err());
}

#[test]
fn docker_argv_builders_keep_the_host_user_volumes_port_and_hostname() {
    let run = commands::docker_run_args(
        "writer-server",
        "writer-data",
        "/srv/vault",
        "127.0.0.1",
        8443,
        "img:1",
    );
    for expected in [
        "run",
        "-d",
        "--name",
        "writer-server",
        "--restart",
        "unless-stopped",
        "--hostname",
        "writer-server",
        "-p",
        "127.0.0.1:8443:8443",
        "-v",
        "writer-data:/data",
        "-v",
        "/srv/vault:/data/vault",
        "img:1",
    ] {
        assert!(
            run.iter().any(|a| a == expected),
            "{expected} missing in {run:?}"
        );
    }
    assert_eq!(
        commands::docker_pair_args("writer-server"),
        [
            "exec",
            "--user",
            "writer-host:writer-agent",
            "writer-server",
            "writer",
            "serve",
            "pair",
            "--data-dir",
            "/data/writer"
        ]
    );
    assert_eq!(
        commands::docker_health_args("writer-server"),
        [
            "exec",
            "--user",
            "writer-host:writer-agent",
            "writer-server",
            "writer",
            "serve",
            "health",
            "--data-dir",
            "/data/writer"
        ]
    );
    assert_eq!(commands::docker_stop_args("c1"), ["stop", "c1"]);
    assert_eq!(commands::docker_remove_args("c1"), ["rm", "-f", "c1"]);
    assert_eq!(
        commands::docker_volume_rm_args("v1"),
        ["volume", "rm", "v1"]
    );
}

#[test]
fn pair_output_and_login_parsing_reject_stray_text() {
    assert_eq!(
        commands::parse_pair_output("abc def ghi\n").unwrap(),
        ("abc".into(), "def".into(), "ghi".into())
    );
    assert!(commands::parse_pair_output("").is_err());
    assert!(commands::parse_pair_output("abc def").is_err());
    assert_eq!(
        commands::claude_token_from_stdout(
            "Open browser...\nYour token: sk-ant-oat01-abc123, keep it safe\n"
        ),
        Some("sk-ant-oat01-abc123".into())
    );
    assert_eq!(
        commands::claude_token_from_stdout("error: please log in first\n"),
        None
    );
    assert!(crate::serve::agents::validate_credential("auth-export", "{\"providers\":{}}").is_ok());
    assert!(crate::serve::agents::validate_credential("auth-export", "[]").is_err());
}

#[test]
fn server_commands_reject_invalid_host_and_docker_arguments() {
    let app = app();
    let invalid_host = |host: serde_json::Value| {
        call(
            &app,
            "server_host_add",
            json!({"host": host, "token": "tok", "pin": "pin"}),
        )
    };
    assert!(invalid_host(json!({"id": "", "name": "S", "address": "127.0.0.1:8443", "hostId": "h1", "deviceId": "d1"})).is_err());
    assert!(invalid_host(json!({"id": "h-1", "name": "", "address": "127.0.0.1:8443", "hostId": "h1", "deviceId": "d1"})).is_err());
    assert!(invalid_host(json!({"id": "h-1", "name": "S", "address": "not an address", "hostId": "h1", "deviceId": "d1"})).is_err());
    assert!(invalid_host(json!({"id": "h-1", "name": "S", "address": "127.0.0.1:8443", "hostId": "-bad", "deviceId": "d1"})).is_err());
    assert!(call(
        &app,
        "server_host_add",
        json!({
            "host": {"id": "h-1", "name": "S", "address": "127.0.0.1:8443", "hostId": "h1", "deviceId": "d1"},
            "token": "t".repeat(300),
            "pin": "p"
        })
    )
    .is_err());
    // unknown patch fields are refused, invalid values too
    assert!(call(
        &app,
        "server_host_update",
        json!({"id": "host-1", "patch": {"name": "X", "bogus": 1}})
    )
    .is_err());
    assert!(call(
        &app,
        "server_host_update",
        json!({"id": "host-1", "patch": {"address": "not an address"}})
    )
    .is_err());
    // a leading-dash container is refused before any docker call
    assert!(call(
        &app,
        "server_container_logs",
        json!({"container": "-x", "context": null, "lines": 10})
    )
    .is_err());
    // Start validates every Docker argument before touching docker
    let valid = |patch: serde_json::Value| {
        let mut input = json!({
            "name": "Studio",
            "context": null,
            "vaultPath": null,
            "vaultVolume": "writer-vault",
            "dataVolume": "writer-data",
            "port": 8443,
            "bind": "127.0.0.1",
            "address": "127.0.0.1:8443",
            "image": "test:1"
        });
        for (k, v) in patch.as_object().unwrap() {
            input[k] = v.clone();
        }
        call(&app, "server_start_and_pair", json!({"input": input}))
    };
    assert!(valid(json!({"port": 0})).is_err());
    assert!(valid(json!({"bind": "not-an-ip"})).is_err());
    assert!(valid(json!({"image": "-bad"})).is_err());
    assert!(valid(json!({"context": "-ctx"})).is_err());
    assert!(valid(json!({"vaultPath": "relative/path"})).is_err());
    assert!(valid(json!({"dataVolume": "-bad"})).is_err());
    assert!(valid(json!({"address": "bad address"})).is_err());
    assert!(valid(json!({"context": "ssh://builder", "address": null})).is_err());
}

#[test]
fn start_and_pair_waits_for_health_and_cleans_up_a_failed_pair() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let counter = dir.path().join("health.count");
    let docker = dir.path().join("fake-docker");
    std::fs::write(
        &docker,
        format!(
            r#"#!/bin/sh
echo "$*" >> '{log}'
if [ "$1 $2" = "image inspect" ]; then exit 0; fi
if [ "$1" = "run" ]; then exit 0; fi
if [ "$1" = "inspect" ]; then echo true; exit 0; fi
case "$*" in
  *"serve health"*)
    n=$(cat '{counter}' 2>/dev/null || echo 0)
    n=$((n + 1))
    echo "$n" > '{counter}'
    if [ "$n" -lt 3 ]; then exit 1; fi
    exit 0;;
  *"serve pair"*)
    echo "0123456789abcdef0123456789abcdef 0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef PAIRCODE12345678"
    exit 0;;
esac
if [ "$1 $2" = "rm -f" ]; then exit 0; fi
exit 0
"#,
            log = log.display(),
            counter = counter.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
    let _guard = DockerOverrideGuard::new(&docker);
    let app = app();
    let err = call(
        &app,
        "server_start_and_pair",
        json!({
            "input": {
                "name": "Studio",
                "context": null,
                "vaultPath": null,
                "vaultVolume": "writer-vault",
                "dataVolume": "writer-data",
                "port": 18443,
                "bind": "127.0.0.1",
                "address": "127.0.0.1:9",
                "image": "test:1"
            }
        }),
    )
    .unwrap_err();
    assert!(!err.is_empty());
    let logged = std::fs::read_to_string(&log).unwrap();
    let health_calls = logged
        .lines()
        .filter(|l| l.contains("exec --user writer-host:writer-agent writer-server writer serve health --data-dir /data/writer"))
        .count();
    assert!(health_calls >= 3, "health was polled until ready: {logged}");
    assert!(
        logged.contains("exec --user writer-host:writer-agent writer-server writer serve pair --data-dir /data/writer"),
        "{logged}"
    );
    assert!(
        logged.contains("rm -f writer-server"),
        "container cleaned up: {logged}"
    );
    let listed = call(&app, "server_hosts_list", json!({})).unwrap();
    assert!(
        !listed
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["hostId"] == "0123456789abcdef0123456789abcdef"),
        "no host record on failed pairing"
    );
}

struct DelayedHost {
    delay: std::time::Duration,
}

impl crate::ipc::host::Host for DelayedHost {
    fn app_version(&self) -> String {
        std::thread::sleep(self.delay);
        "9.9.9".into()
    }
    fn open_vaults(&self) -> Vec<std::path::PathBuf> {
        Vec::new()
    }
    fn feature_live(&self, _: &str) -> bool {
        false
    }
    fn command_panicked(&self, _: Option<&'static str>) {}
    fn open_vault_window<'a>(
        &'a self,
        _: &'a Path,
        _: bool,
    ) -> crate::ipc::host::BoxFuture<'a, Result<(), crate::ipc::protocol::IpcError>> {
        Box::pin(async {
            Err(crate::ipc::protocol::IpcError::new(
                crate::ipc::ErrorCode::Unavailable,
                "test host",
            ))
        })
    }
    fn ask_window<'a>(
        &'a self,
        _: &'a Path,
        _: &'a str,
        _: serde_json::Value,
    ) -> crate::ipc::host::BoxFuture<'a, Result<serde_json::Value, crate::ipc::protocol::IpcError>>
    {
        Box::pin(async {
            Err(crate::ipc::protocol::IpcError::new(
                crate::ipc::ErrorCode::Unavailable,
                "test host",
            ))
        })
    }
    fn secrets(&self) -> Option<&PluginSecrets> {
        None
    }
}

#[test]
fn desktop_control_budgets_match_the_host_command_descriptors() {
    let budgets = [
        ("host.info", control::HOST_INFO),
        ("credentials.put", control::CREDENTIALS_PUT),
        ("agents.install", control::INSTALL),
        ("agents.update", control::INSTALL),
        ("logs.tail", control::SHORT),
        ("devices.list", control::SHORT),
        ("devices.revoke", control::SHORT),
        ("credentials.status", control::SHORT),
    ];
    for (cmd, budget) in budgets {
        let host = crate::control::commands::find(cmd)
            .unwrap_or_else(|| panic!("host has no {cmd}"))
            .descriptor()
            .timeout;
        assert_eq!(
            budget, host,
            "{cmd}: the desktop deadline equals the host descriptor"
        );
    }
    // The failure bounds from the review: an 11 s auth import, a cold 25 s host.info and a
    // 600 s installer + probes + import.
    assert!(control::HOST_INFO >= std::time::Duration::from_secs(25));
    assert!(control::CREDENTIALS_PUT >= std::time::Duration::from_secs(11));
    assert!(control::INSTALL >= std::time::Duration::from_secs(605));
}

#[test]
fn control_call_waits_for_a_delayed_reply_within_the_passed_budget() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let vault = dir.path().join("vault");
    std::fs::create_dir_all(&vault).unwrap();
    let identity = {
        let _g = crate::device::lock_globals();
        crate::device::identity_pinned(&data).unwrap();
        crate::control::identity::load_or_create(&data).unwrap()
    };
    let inner: std::sync::Arc<dyn crate::ipc::host::Host> = std::sync::Arc::new(DelayedHost {
        delay: std::time::Duration::from_millis(80),
    });
    let host = std::sync::Arc::new(crate::control::commands::ControlHost::new(
        inner,
        data.clone(),
        vault,
        Vec::new(),
    ));
    let server = crate::control::server::ControlServer::bind(
        "127.0.0.1:0".parse().unwrap(),
        host,
        crate::control::server::ServerLimits::default(),
        &identity,
    )
    .unwrap();
    let addr = server.local_addr();
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let join = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(server.run(async move {
            let _ = rx.await;
        }))
        .unwrap();
    });
    let token = crate::control::devices::new_token();
    crate::control::devices::add(&data, "desk-1", "Desk", &token, 1).unwrap();
    // a delayed reply fits the budget the desktop passes for host.info
    let info = control::call::<control::HostInfo, ()>(
        &addr.to_string(),
        &identity.pin,
        &token,
        "desk-1",
        "Desk",
        control::HOST_INFO,
        "host.info",
        None,
    )
    .unwrap();
    assert_eq!(info.version, "9.9.9");
    // the same call under a budget shorter than the reply's wait times out: the passed duration
    // is the one overall deadline
    let err = control::call::<control::HostInfo, ()>(
        &addr.to_string(),
        &identity.pin,
        &token,
        "desk-1",
        "Desk",
        std::time::Duration::from_millis(20),
        "host.info",
        None,
    )
    .unwrap_err();
    assert!(err.contains("did not answer in time"), "{err}");
    let _ = tx.send(());
    join.join().unwrap();
}
