//! The server feature's Rust glue: manifest/ACL/commands under the mock runtime, the host list
//! store round trip through the real commands, and the control client's address parsing.
use super::*;
use crate::features::ipc_tests::{request, test_context, with_main_window};
use crate::features::{install_features, Manifest};
use crate::plugin_secrets::{MemoryBackend, PluginSecrets};
use serde_json::json;
use std::path::Path;
use tauri::test::{get_ipc_response, mock_builder, MockRuntime};
use tauri::{Listener, Manager};

fn manifest() -> Manifest {
    serde_json::from_str(include_str!("../feature.json")).unwrap()
}

fn app_with_secrets(
    backend: Box<dyn crate::plugin_secrets::SecretBackend>,
) -> tauri::App<MockRuntime> {
    let dir = tempfile::tempdir().unwrap();
    let settings = crate::features::tests::settings_with(dir.path(), &[]);
    let appdata = dir.path().join("appdata");
    std::fs::create_dir_all(&appdata).unwrap();
    let mut context = test_context();
    context.config_mut().app.app_directories_override =
        Some(tauri::utils::config::AppDirectoriesOverride::Root(appdata));
    let mut app = mock_builder()
        .setup(move |app| {
            app.manage(PluginSecrets::new(backend));
            install_features(app.handle(), vec![&Server], &settings);
            Ok(())
        })
        .build(context)
        .expect("the app builds");
    #[allow(deprecated)]
    app.run_iteration(|_, _| {});
    with_main_window(&app);
    // keep the tempdir alive for the app's lifetime (its app data dir lives inside it)
    app.manage(dir);
    app
}

fn app() -> tauri::App<MockRuntime> {
    app_with_secrets(Box::new(MemoryBackend::default()))
}

/// `app()` plus the managed app state the desktop adopt paths use (`AppState`).
fn server_app() -> tauri::App<MockRuntime> {
    let dir = tempfile::tempdir().unwrap();
    let settings = crate::features::tests::settings_with(dir.path(), &[]);
    let appdata = dir.path().join("appdata");
    std::fs::create_dir_all(&appdata).unwrap();
    let mut context = test_context();
    context.config_mut().app.app_directories_override =
        Some(tauri::utils::config::AppDirectoriesOverride::Root(appdata));
    let mut app = mock_builder()
        .setup(move |app| {
            app.manage(PluginSecrets::new(Box::new(MemoryBackend::default())));
            app.manage(crate::state::AppState::new());
            install_features(app.handle(), vec![&Server], &settings);
            Ok(())
        })
        .build(context)
        .expect("the app builds");
    #[allow(deprecated)]
    app.run_iteration(|_, _| {});
    with_main_window(&app);
    app.manage(dir);
    app
}

static APP_DATA_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn app_lock() -> std::sync::MutexGuard<'static, ()> {
    APP_DATA_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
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
fn can_move_chat_allows_unowned_and_own_id_but_not_another_device() {
    let _g = app_lock();
    let app = app();
    assert_eq!(
        call(&app, "server_can_move_chat", json!({"owner": null})).unwrap(),
        true
    );
    let data = app.path().app_data_dir().unwrap();
    let id = crate::device::desktop_id(&data).unwrap();
    assert_eq!(
        call(&app, "server_can_move_chat", json!({"owner": id})).unwrap(),
        true
    );
    assert_eq!(
        call(
            &app,
            "server_can_move_chat",
            json!({"owner": "other-device"})
        )
        .unwrap(),
        false
    );
}

#[test]
fn manifest_matches_the_commands_and_contract() {
    let m = manifest();
    assert_eq!(m.id, "server");
    assert!(m.enabled_by_default);
    assert!(!m.host);
    assert_eq!(m.contributes.secrets.len(), 1);
    assert_eq!(
        m.contributes
            .secrets
            .iter()
            .map(|s| s.key.as_str())
            .collect::<Vec<_>>(),
        ["features.server.host-tokens"]
    );
}

#[test]
fn app_data_dir_is_isolated_in_the_test_temp_folder() {
    let _g = app_lock();
    let app = app();
    let dir = app.state::<tempfile::TempDir>();
    let data = app.path().app_data_dir().unwrap();
    assert!(data.starts_with(dir.path()), "{}", data.display());
    assert_eq!(
        call(&app, "server_hosts_list", json!({})).unwrap(),
        json!([])
    );
}

#[test]
fn hosts_list_and_remove_work_through_the_real_acl() {
    let _g = app_lock();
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
        json!({"id": " host-1 ", "patch": {"name": "Renamed", "version": " 0.16.0 "}}),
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
    assert_eq!(
        control::parse_addrs("[::1]:8443").unwrap(),
        vec!["[::1]:8443".parse::<std::net::SocketAddr>().unwrap()]
    );
    assert_eq!(
        control::parse_addrs("127.0.0.1:8443").unwrap(),
        vec!["127.0.0.1:8443".parse::<std::net::SocketAddr>().unwrap()]
    );
    assert!(control::parse_addr("").is_err());
    assert!(control::parse_addrs("").is_err());
    assert!(control::parse_addrs("does-not-exist.invalid:8443").is_err());
    // a name resolving to both loopback families lists IPv4 first, keeping the order within each
    let mut addrs: Vec<std::net::SocketAddr> = vec![
        "[::1]:1".parse().unwrap(),
        "[::2]:2".parse().unwrap(),
        "127.0.0.1:3".parse().unwrap(),
    ];
    control::order_addrs(&mut addrs);
    assert_eq!(
        addrs.iter().map(|a| a.to_string()).collect::<Vec<_>>(),
        vec!["127.0.0.1:3", "[::1]:1", "[::2]:2"]
    );
    let resolved = control::parse_addrs("localhost:8443").expect("localhost:8443 resolves");
    assert!(!resolved.is_empty());
    let first_v6 = resolved.iter().position(|a| a.is_ipv6());
    let last_v4 = resolved.iter().rposition(|a| a.is_ipv4());
    assert!(
        first_v6.zip(last_v4).is_none_or(|(v6, v4)| v4 < v6),
        "IPv4 precedes IPv6: {resolved:?}"
    );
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
        commands::resolve_host_address(true, None, 8443).unwrap(),
        "127.0.0.1:8443"
    );
    let err = commands::resolve_host_address(false, None, 8443).unwrap_err();
    assert!(err.contains("host address is required"), "{err}");
    assert_eq!(
        commands::resolve_host_address(false, Some("192.168.1.10:9000"), 8443).unwrap(),
        "192.168.1.10:9000"
    );
    // an explicit address without a port gets the chosen port, IPv4 and bracketed IPv6
    assert_eq!(
        commands::resolve_host_address(true, Some("127.0.0.1"), 9443).unwrap(),
        "127.0.0.1:9443"
    );
    assert_eq!(
        commands::resolve_host_address(true, Some("192.168.1.10"), 9443).unwrap(),
        "192.168.1.10:9443"
    );
    assert_eq!(
        commands::resolve_host_address(true, Some("[::1]"), 9443).unwrap(),
        "[::1]:9443"
    );
    // a bare IPv6 without brackets follows `parse_addr`'s existing rule (colon = host:port) and fails
    assert!(commands::resolve_host_address(true, Some("::1"), 9443).is_err());
    assert!(control::parse_addr("::1").is_err());
    assert!(commands::resolve_host_address(false, Some("not an address"), 8443).is_err());
    // locality comes from the context endpoint, never its name (B10)
    assert!(commands::is_local_endpoint(Some(
        "unix:///var/run/docker.sock"
    )));
    assert!(commands::is_local_endpoint(Some(
        "npipe:////./pipe/docker_engine"
    )));
    assert!(!commands::is_local_endpoint(Some("ssh://user@host")));
    assert!(!commands::is_local_endpoint(Some("tcp://10.0.0.5:2375")));
    assert!(!commands::is_local_endpoint(None));
    assert!(commands::context_is_local("default"));
    assert!(!commands::context_is_local("ssh://builder"));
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

    fn with_timeout_cap(script: &Path, cap: std::time::Duration) -> Self {
        let guard = Self::new(script);
        super::commands::set_docker_timeout_cap_for_tests(Some(cap));
        guard
    }
}

impl Drop for DockerOverrideGuard {
    fn drop(&mut self) {
        super::commands::set_docker_program_for_tests(None);
        super::commands::set_docker_timeout_cap_for_tests(None);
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
        context: Some("default".into()),
        container: container.map(str::to_string),
        data_volume: data_volume.map(str::to_string),
        vault_volume: None,
    }
}

/// MEDIUM 1: Docker's `"default"` context is the same target as no context, folded wherever
/// contexts are compared or stored (managed-host guard and failed-log lookup included).
#[test]
fn default_context_alias_folds_to_none_for_managed_hosts_and_failed_logs() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path();
    store::upsert(data, record_with("host-1", Some("writer-server"), None)).unwrap();
    assert!(commands::container_is_managed(
        data,
        "writer-server",
        Some("default")
    ));
    assert!(commands::container_is_managed(
        data,
        "writer-server",
        Some(" default ")
    ));
    assert!(commands::container_is_managed(data, "writer-server", None));
    // the reverse alias: a record carrying "default" matches a blank-context attempt
    let mut aliased = record_with("host-2", Some("writer-server-2"), None);
    aliased.context = Some("default".into());
    store::upsert(data, aliased).unwrap();
    assert!(commands::container_is_managed(
        data,
        "writer-server-2",
        None
    ));
    assert!(commands::container_is_managed(
        data,
        "writer-server-2",
        Some("default")
    ));
    // a refusal stores the folded context and reads back with None
    commands::store_failed_reason(data, Some("default"), "other-server", "boom");
    assert_eq!(
        store::failed_logs(data, "other-server", None).unwrap(),
        Some("boom".into())
    );
    // and never shadows a managed host
    commands::store_failed_reason(data, Some("default"), "writer-server", "refused");
    assert!(store::failed_logs(data, "writer-server", None)
        .unwrap()
        .is_none());
}

/// MEDIUM 1: saved host records fold Docker's default context alias to no context.
#[test]
fn host_record_save_and_trim_fold_the_default_context_alias() {
    let mut host = record_with("host-trim", Some("writer-server"), None);
    host.context = Some(" default ".into());
    commands::trim_record(&mut host);
    assert_eq!(
        host.context.as_deref(),
        Some("default"),
        "default stays pinned as a real context"
    );
    host.context = Some("  ssh://builder  ".into());
    commands::trim_record(&mut host);
    assert_eq!(host.context.as_deref(), Some("ssh://builder"));
    let _g = app_lock();
    let app = app();
    let added = call(
        &app,
        "server_host_add",
        json!({
            "host": {
                "id": "host-default-ctx",
                "name": "Studio",
                "address": "127.0.0.1:8443",
                "hostId": "h1",
                "deviceId": "d1",
                "context": " default "
            }
        }),
    )
    .unwrap();
    assert_eq!(added["context"], "default", "{added}");
    let data = app.path().app_data_dir().unwrap();
    assert_eq!(
        store::find(&data, "host-default-ctx")
            .unwrap()
            .unwrap()
            .context
            .as_deref(),
        Some("default")
    );
    call(
        &app,
        "server_host_remove",
        json!({"id": "host-default-ctx"}),
    )
    .unwrap();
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
            "#!/bin/sh\ncase $1 in --context) shift 2;; esac\nprintf '%s\\n' \"$*\" >> '{}'\nexit 7\n",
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
    assert!(logged.contains("stop -t 24 writer-server"), "{logged}");
    // the record and its secret are kept on failure
    assert_eq!(store::load(data.path()).unwrap().len(), 1);
    assert!(store::host_secret(&secrets, "h-host-1").unwrap().is_some());
}

/// M5: Stop/Remove are idempotent on an already-gone container/volume (retry reaches the record
/// removal); a genuine Docker error still keeps the record and its secret.
#[test]
fn stop_and_remove_treat_a_missing_container_or_volume_as_success_and_keep_real_errors() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let docker = dir.path().join("fake-docker");
    std::fs::write(
        &docker,
        format!(
            r#"#!/bin/sh
case $1 in --context) shift 2;; esac
printf '%s\n' "$*" >> '{log}'
case "$1" in
  stop) echo "Error response from daemon: No such container: $2" >&2; exit 1;;
  rm) echo "Error response from daemon: No such container: $3" >&2; exit 1;;
  volume) echo "Error response from daemon: No such volume: $3" >&2; exit 1;;
esac
exit 0
"#,
            log = log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
    let _guard = DockerOverrideGuard::new(&docker);
    let (data, secrets) = temp_hosts();
    let mut rec = record_with("host-1", Some("writer-server"), Some("writer-data"));
    rec.vault_volume = Some("writer-vault".into());
    store::store_host_secret(&secrets, &rec.host_id, "tok", "pin").unwrap();
    store::upsert(data.path(), rec).unwrap();
    commands::stop_host_in(data.path(), &secrets, "host-1").unwrap();
    commands::remove_host_in(data.path(), &secrets, "host-1", true).unwrap();
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(logged.contains("stop -t 24 writer-server"), "{logged}");
    assert!(logged.contains("rm -f writer-server"), "{logged}");
    assert!(logged.contains("volume rm writer-data"), "{logged}");
    assert!(logged.contains("volume rm writer-vault"), "{logged}");
    assert!(store::load(data.path()).unwrap().is_empty());
    assert!(store::host_secret(&secrets, "h-host-1").unwrap().is_none());

    // a genuine Docker error is not swallowed and keeps the record and its secret
    let dir2 = tempfile::tempdir().unwrap();
    let docker2 = dir2.path().join("fake-docker");
    std::fs::write(
        &docker2,
        "#!/bin/sh\ncase $1 in --context) shift 2;; esac\ncase \"$*\" in *\"volume rm\"*) echo 'Error response from daemon: conflict: volume is in use' >&2; exit 1;; *) exit 0;; esac\n",
    )
    .unwrap();
    std::fs::set_permissions(&docker2, std::fs::Permissions::from_mode(0o755)).unwrap();
    super::commands::set_docker_program_for_tests(Some(docker2.clone()));
    let (data2, secrets2) = temp_hosts();
    let rec2 = record_with("host-2", Some("writer-server"), Some("writer-data"));
    store::store_host_secret(&secrets2, &rec2.host_id, "tok", "pin").unwrap();
    store::upsert(data2.path(), rec2).unwrap();
    let err = commands::remove_host_in(data2.path(), &secrets2, "host-2", true).unwrap_err();
    assert!(err.to_string().contains("could not be removed"), "{err}");
    assert_eq!(store::load(data2.path()).unwrap().len(), 1);
    assert!(store::host_secret(&secrets2, "h-host-2").unwrap().is_some());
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
            "#!/bin/sh\ncase $1 in --context) shift 2;; esac\nprintf '%s\\n' \"$*\" >> '{}'\nexit 0\n",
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
    assert!(store::host_secret(&secrets, "h-host-2").unwrap().is_none());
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
        "--stop-timeout",
        &commands::docker_stop_timeout_secs().to_string(),
        "-p",
        "127.0.0.1:8443:8443",
        "-v",
        "writer-data:/data",
        "--mount",
        "type=bind,source=/srv/vault,target=/data/vault",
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
    assert_eq!(
        commands::docker_stop_args("c1"),
        [
            "stop",
            "-t",
            &commands::docker_stop_timeout_secs().to_string(),
            "c1"
        ]
    );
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
    assert!(
        crate::serve::agents::normalize_credential("auth-export", "{\"providers\":{}}").is_ok()
    );
    assert!(crate::serve::agents::normalize_credential("auth-export", "[]").is_err());
    assert_eq!(
        crate::serve::agents::normalize_credential("oauth-token", "  sk-ant-oat01-abc \n").unwrap(),
        "sk-ant-oat01-abc"
    );
    for bad in ["", "   ", "\n\t", " sk-ant- "] {
        assert!(
            crate::serve::agents::normalize_credential("oauth-token", bad).is_err(),
            "{bad:?}"
        );
    }
}

#[test]
fn server_commands_reject_invalid_host_and_docker_arguments() {
    let _g = app_lock();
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
case $1 in --context) shift 2;; esac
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
    let _app_guard = app_lock();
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
    identity: Option<crate::spawn_identity::SpawnIdentity>,
}

impl crate::ipc::host::Host for DelayedHost {
    fn app_version(&self) -> String {
        std::thread::sleep(self.delay);
        "9.9.9".into()
    }
    fn spawn_identity(&self) -> Option<crate::spawn_identity::SpawnIdentity> {
        self.identity.clone()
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
        ("credentials.delete", control::CREDENTIALS_PUT),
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
    let host_identity = {
        let id = crate::spawn_identity::tests_support::identity_for_current_user(&data);
        crate::spawn_identity::tests_support::host_identity_dirs(&id).unwrap();
        id
    };
    let inner: std::sync::Arc<dyn crate::ipc::host::Host> = std::sync::Arc::new(DelayedHost {
        delay: std::time::Duration::from_millis(80),
        identity: Some(host_identity),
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
    // LOW 6: a host name resolving to both loopback families reaches the service published only
    // on 127.0.0.1 (the container's `-p 127.0.0.1:8443:8443`), trying the IPv4 address first.
    let via_localhost = control::call::<control::HostInfo, ()>(
        &format!("localhost:{}", addr.port()),
        &identity.pin,
        &token,
        "desk-1",
        "Desk",
        control::HOST_INFO,
        "host.info",
        None,
    )
    .unwrap();
    assert_eq!(via_localhost.version, "9.9.9");
    // a refused first address falls through to the next resolved address
    let hello = crate::control::protocol::Hello {
        v: crate::control::PROTOCOL_VERSION,
        device_id: "desk-1".into(),
        device_name: "Desk".into(),
        token: Some(token.clone()),
        pair_code: None,
        persistent: false,
        replaced_ids: Vec::new(),
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let connected = rt
        .block_on(control::connect_any(
            &["[::1]:9".parse().unwrap(), addr],
            &identity.pin,
            hello,
            tokio::time::Instant::now() + std::time::Duration::from_secs(5),
        ))
        .unwrap();
    assert!(matches!(
        connected,
        crate::control::client::Connected::Welcome { .. }
    ));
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

/// A peer that accepts TCP and holds the connection open without answering the TLS handshake,
/// counting how many connections it accepted.
struct StallingPeer {
    addr: std::net::SocketAddr,
    accepted: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl StallingPeer {
    fn start() -> Self {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let accepted = std::sync::Arc::new(AtomicUsize::new(0));
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let counted = std::sync::Arc::clone(&accepted);
        let flag = std::sync::Arc::clone(&stop);
        let join = std::thread::spawn(move || {
            let mut held = Vec::new();
            while !flag.load(Ordering::SeqCst) {
                if let Ok((stream, _)) = listener.accept() {
                    counted.fetch_add(1, Ordering::SeqCst);
                    held.push(stream);
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            drop(held);
        });
        Self {
            addr,
            accepted,
            stop,
            join: Some(join),
        }
    }
}

impl Drop for StallingPeer {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering;
        self.stop.store(true, Ordering::SeqCst);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

/// LOW 3: connect attempts, the TLS/Hello handshake and the Call fit one overall deadline; a
/// partly consumed or elapsed deadline never starts a fresh full-timeout attempt.
#[test]
fn control_calls_time_out_near_the_one_overall_budget_against_a_stalled_handshake() {
    use std::sync::atomic::Ordering;
    let peer = StallingPeer::start();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let hello = || crate::control::protocol::Hello {
        v: crate::control::PROTOCOL_VERSION,
        device_id: "desk-1".into(),
        device_name: "Desk".into(),
        token: Some("token".into()),
        pair_code: None,
        persistent: false,
        replaced_ids: Vec::new(),
    };
    let pin = "0".repeat(64);
    let budget = std::time::Duration::from_millis(300);

    // one control call: the stalled TLS handshake is cut at the overall budget
    let started = std::time::Instant::now();
    let err = control::call_typed::<control::HostInfo, ()>(
        &peer.addr.to_string(),
        &pin,
        "token",
        "desk-1",
        "Desk",
        budget,
        "host.info",
        None,
    )
    .unwrap_err();
    let elapsed = started.elapsed();
    assert_eq!(
        err.code,
        crate::control::protocol::ControlErrorCode::Timeout,
        "{err:?}"
    );
    assert!(err.message.contains("did not answer in time"), "{err:?}");
    assert!(
        elapsed >= budget / 2,
        "returned before the budget: {elapsed:?}"
    );
    assert!(elapsed < budget * 2, "overran the one budget: {elapsed:?}");

    // pairing shares that one deadline through connect and host.info
    let started = std::time::Instant::now();
    let err = match control::pair(
        &peer.addr.to_string(),
        &pin,
        "desk-1",
        "Desk",
        "host-id",
        "code",
        budget,
    ) {
        Ok(_) => panic!("pairing a stalled handshake must time out"),
        Err(err) => err,
    };
    let elapsed = started.elapsed();
    assert!(err.contains("did not answer in time"), "{err}");
    assert!(
        elapsed >= budget / 2,
        "returned before the budget: {elapsed:?}"
    );
    assert!(elapsed < budget * 2, "overran the one budget: {elapsed:?}");

    // a partly consumed deadline leaves only the remainder to the connect attempt
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(200);
    std::thread::sleep(std::time::Duration::from_millis(150));
    let started = std::time::Instant::now();
    let err = rt
        .block_on(control::connect_any(&[peer.addr], &pin, hello(), deadline))
        .unwrap_err();
    let elapsed = started.elapsed();
    assert_eq!(
        err.code,
        crate::control::protocol::ControlErrorCode::Timeout,
        "{err:?}"
    );
    assert!(
        elapsed < std::time::Duration::from_millis(150),
        "started a fresh full wait: {elapsed:?}"
    );

    // an elapsed deadline fails at once and never opens a connection
    let accepted = peer.accepted.load(Ordering::SeqCst);
    let started = std::time::Instant::now();
    let err = rt
        .block_on(control::connect_any(
            &[peer.addr],
            &pin,
            hello(),
            tokio::time::Instant::now() - std::time::Duration::from_secs(1),
        ))
        .unwrap_err();
    assert_eq!(
        err.code,
        crate::control::protocol::ControlErrorCode::Timeout,
        "{err:?}"
    );
    assert!(
        started.elapsed() < std::time::Duration::from_millis(50),
        "waited on an elapsed deadline: {:?}",
        started.elapsed()
    );
    assert_eq!(
        peer.accepted.load(Ordering::SeqCst),
        accepted,
        "an elapsed deadline started a fresh connect attempt"
    );
}

/// LOW 4: `server_pair` validates trimmed input and forwards the trimmed `host_id`/`code`.
#[test]
fn server_pair_trims_the_host_id_and_pairing_code_before_pairing() {
    let dir = tempfile::tempdir().unwrap();
    let host_data = dir.path().join("host-data");
    std::fs::create_dir_all(&host_data).unwrap();
    let vault = dir.path().join("host-vault");
    std::fs::create_dir_all(&vault).unwrap();
    let (identity, issued) = {
        let _g = crate::device::lock_globals();
        crate::device::identity_pinned(&host_data).unwrap();
        let identity = crate::control::identity::load_or_create(&host_data).unwrap();
        let issued =
            crate::control::pairing::issue(&host_data, crate::features::recovery::now_ms())
                .unwrap();
        (identity, issued)
    };
    let host_identity = {
        let id = crate::spawn_identity::tests_support::identity_for_current_user(&host_data);
        crate::spawn_identity::tests_support::host_identity_dirs(&id).unwrap();
        id
    };
    let inner: std::sync::Arc<dyn crate::ipc::host::Host> = std::sync::Arc::new(DelayedHost {
        delay: std::time::Duration::ZERO,
        identity: Some(host_identity),
    });
    let server = crate::control::server::ControlServer::bind(
        "127.0.0.1:0".parse().unwrap(),
        std::sync::Arc::new(crate::control::commands::ControlHost::new(
            inner,
            host_data.clone(),
            vault.clone(),
            Vec::new(),
        )),
        crate::control::server::ServerLimits::default(),
        &identity,
    )
    .unwrap();
    let address = server.local_addr().to_string();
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
    let _g = app_lock();
    let app = app();
    let record = call(
        &app,
        "server_pair",
        json!({
            "name": "Studio",
            "address": format!("  {address}  "),
            "pin": format!("  {}  ", identity.pin),
            "hostId": format!("  {}  ", identity.host_id),
            "code": format!("  {}  ", issued.code),
        }),
    )
    .unwrap();
    assert_eq!(record["id"], identity.host_id.as_str());
    assert_eq!(record["hostId"], identity.host_id.as_str());
    assert_eq!(record["address"], address.as_str());
    let stored = call(&app, "server_hosts_list", json!({})).unwrap();
    assert_eq!(stored[0]["id"], identity.host_id.as_str());
    assert_eq!(stored[0]["hostId"], identity.host_id.as_str());
    call(&app, "server_host_remove", json!({"id": identity.host_id})).unwrap();
    let _ = tx.send(());
    join.join().unwrap();
}

/// LOW 3: pairing stores a validated record — a host-supplied host_id, device id or version
/// that violates the HostRecord invariants is refused before anything is written.
#[test]
fn paired_record_validates_host_supplied_fields_before_storing() {
    let _g = app_lock();
    let app = app();
    let paired = |host_id: &str, device_id: &str, version: &str| control::Paired {
        token: "tok".into(),
        host_device_id: device_id.into(),
        host_id: host_id.into(),
        host_version: Some(version.into()),
    };
    let store = |p: &control::Paired| {
        commands::store_paired(
            app.handle(),
            p,
            "Studio".into(),
            "127.0.0.1:8443".into(),
            "pin".into(),
            None,
            Some("writer-server".into()),
            Some("writer-data".into()),
            Some("writer-vault".into()),
        )
    };
    let id = "0123456789abcdef0123456789abcdef";
    assert!(
        store(&paired("bad\nid", id, "0.16.0"))
            .unwrap_err()
            .contains("host id"),
        "an invalid host_id is refused"
    );
    let too_long_id = "a".repeat(65);
    assert!(
        store(&paired(&too_long_id, id, "0.16.0"))
            .unwrap_err()
            .contains("host id"),
        "an over-long host_id is refused"
    );
    assert!(
        store(&paired(id, "bad device", "0.16.0"))
            .unwrap_err()
            .contains("device id"),
        "an invalid device id is refused"
    );
    let too_long_device = "d".repeat(65);
    assert!(
        store(&paired(id, &too_long_device, "0.16.0"))
            .unwrap_err()
            .contains("device id"),
        "an over-long device id is refused"
    );
    assert!(
        store(&paired(id, id, "0.16\n0"))
            .unwrap_err()
            .contains("version"),
        "a control-character version is refused"
    );
    let too_long_version = "v".repeat(65);
    assert!(
        store(&paired(id, id, &too_long_version))
            .unwrap_err()
            .contains("version"),
        "an over-long version is refused"
    );
    assert_eq!(
        call(&app, "server_hosts_list", json!({})).unwrap(),
        json!([]),
        "no invalid record was written"
    );

    let saved = store(&paired(id, id, " 0.16.0 ")).unwrap();
    assert_eq!(saved.id, id);
    assert_eq!(saved.host_id, id);
    assert_eq!(saved.device_id, id);
    assert_eq!(saved.version.as_deref(), Some("0.16.0"));
    assert_eq!(
        call(&app, "server_hosts_list", json!({}))
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        1
    );
    call(&app, "server_host_remove", json!({"id": id})).unwrap();
}

#[test]
fn vault_target_keeps_a_bind_path_and_names_a_volume_for_a_blank_path() {
    assert_eq!(
        commands::vault_target(None, None).unwrap(),
        ("writer-vault".into(), Some("writer-vault".into()))
    );
    assert_eq!(
        commands::vault_target(Some("  ".into()), Some("my-vault".into())).unwrap(),
        ("my-vault".into(), Some("my-vault".into()))
    );
    assert_eq!(
        commands::vault_target(Some("/srv/vault".into()), Some("ignored".into())).unwrap(),
        ("/srv/vault".into(), None)
    );
    assert!(commands::vault_target(Some("relative".into()), None).is_err());
    assert!(commands::vault_target(None, Some("-bad".into())).is_err());
    // B5: /, system roots and home roots are refused; a normal folder (even under /home/x/...)
    // is allowed
    for bad in [
        "/",
        "/etc",
        "/usr",
        "/var",
        "/home",
        "/Users",
        "/home/alice",
        "/Users/alice",
        "/root",
    ] {
        assert!(
            commands::vault_target(Some(bad.into()), None).is_err(),
            "{bad} must be refused as a vault folder"
        );
    }
    assert!(commands::vault_target(Some("/home/alice/Vault".into()), None).is_ok());
    assert!(commands::vault_target(Some("/srv/data/vault".into()), None).is_ok());
}

#[test]
fn remove_with_delete_volumes_removes_both_named_volumes_but_no_bind_path() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let docker = dir.path().join("fake-docker");
    std::fs::write(
        &docker,
        format!(
            "#!/bin/sh\ncase $1 in --context) shift 2;; esac\nprintf '%s\\n' \"$*\" >> '{}'\nexit 0\n",
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
    let _guard = DockerOverrideGuard::new(&docker);
    let (data, secrets) = temp_hosts();
    let mut rec = record_with("host-1", Some("writer-server"), Some("writer-data"));
    rec.vault_volume = Some("writer-vault".into());
    store::store_host_secret(&secrets, &rec.host_id, "tok", "pin").unwrap();
    store::upsert(data.path(), rec).unwrap();
    commands::remove_host_in(data.path(), &secrets, "host-1", true).unwrap();
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(logged.contains("volume rm writer-data"), "{logged}");
    assert!(logged.contains("volume rm writer-vault"), "{logged}");
    assert!(logged.contains("rm -f writer-server"), "{logged}");
    assert!(store::load(data.path()).unwrap().is_empty());

    // a bind-mounted vault has no named vault volume to remove
    let log2 = dir.path().join("docker2.log");
    let docker2 = dir.path().join("fake-docker-2");
    std::fs::write(
        &docker2,
        format!(
            "#!/bin/sh\ncase $1 in --context) shift 2;; esac\nprintf '%s\\n' \"$*\" >> '{}'\nexit 0\n",
            log2.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&docker2, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (data2, secrets2) = temp_hosts();
    let rec2 = record_with("host-2", Some("writer-server"), Some("writer-data"));
    store::store_host_secret(&secrets2, &rec2.host_id, "tok", "pin").unwrap();
    store::upsert(data2.path(), rec2).unwrap();
    // call with the second fake docker via the same static override
    super::commands::set_docker_program_for_tests(Some(docker2.clone()));
    commands::remove_host_in(data2.path(), &secrets2, "host-2", true).unwrap();
    let logged2 = std::fs::read_to_string(&log2).unwrap();
    assert!(logged2.contains("volume rm writer-data"), "{logged2}");
    assert!(!logged2.contains("writer-vault"), "{logged2}");
}

#[test]
fn failed_pair_captures_bounded_logs_before_cleanup_and_show_logs_reads_them() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let removed = dir.path().join("removed.marker");
    let docker = dir.path().join("fake-docker");
    std::fs::write(
        &docker,
        format!(
            r#"#!/bin/sh
case $1 in --context) shift 2;; esac
printf '%s\n' "$*" >> '{log}'
if [ "$1 $2" = "image inspect" ]; then exit 0; fi
if [ "$1" = "run" ]; then exit 0; fi
if [ "$1" = "inspect" ]; then echo true; exit 0; fi
case "$*" in
  *"serve health"*) exit 0;;
  *"serve pair"*) exit 1;;
  *"logs --tail"*)
    if [ -e '{removed}' ]; then echo "Error: No such container" >&2; exit 1; fi
    echo "startup log sentinel"; exit 0;;
esac
if [ "$1 $2" = "rm -f" ]; then touch '{removed}'; exit 0; fi
exit 0
"#,
            log = log.display(),
            removed = removed.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
    let _guard = DockerOverrideGuard::new(&docker);
    let _app_guard = app_lock();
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
                "dataVolume": null,
                "port": 18443,
                "bind": "127.0.0.1",
                "address": "127.0.0.1:9",
                "image": "test:1"
            }
        }),
    )
    .unwrap_err();
    assert!(err.contains("pairing the server failed"), "{err}");
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(logged.contains("logs --tail 200 writer-server"), "{logged}");
    assert!(logged.contains("rm -f writer-server"), "{logged}");
    assert!(
        removed.exists(),
        "container removed after logs were captured"
    );
    // after removal docker logs fails; Show logs still shows the captured startup failure
    let shown = call(
        &app,
        "server_container_logs",
        json!({"container": "writer-server", "context": null, "lines": 80}),
    )
    .unwrap();
    assert_eq!(shown, json!("startup log sentinel\n"));
    if let Ok(data) = app.path().app_data_dir() {
        let _ = store::set_failed_logs(&data, None);
    }
}

#[test]
fn a_docker_timeout_during_the_health_wait_still_removes_the_container() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let docker = dir.path().join("fake-docker");
    std::fs::write(
        &docker,
        format!(
            r#"#!/bin/sh
case $1 in --context) shift 2;; esac
printf '%s\n' "$*" >> '{log}'
if [ "$1 $2" = "image inspect" ]; then exit 0; fi
if [ "$1" = "run" ]; then exit 0; fi
if [ "$1" = "inspect" ]; then echo true; exit 0; fi
case "$*" in
  *"serve health"*) sleep 5; exit 0;;
esac
if [ "$1" = "logs" ]; then echo "captured"; exit 0; fi
exit 0
"#,
            log = log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
    let _guard =
        DockerOverrideGuard::with_timeout_cap(&docker, std::time::Duration::from_millis(150));
    let _app_guard = app_lock();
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
                "port": 18444,
                "bind": "127.0.0.1",
                "address": "127.0.0.1:9",
                "image": "test:1"
            }
        }),
    )
    .unwrap_err();
    assert!(err.contains("did not answer in time"), "{err}");
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(logged.contains("rm -f writer-server"), "{logged}");
    if let Ok(data) = app.path().app_data_dir() {
        let _ = store::set_failed_logs(&data, None);
    }
}

/// M2: a `docker run` that creates the container then fails still captures logs and removes it,
/// so the fixed container name is free for a retry.
#[test]
fn docker_run_failure_captures_logs_and_frees_the_container_name_for_a_retry() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let container = dir.path().join("container.exists");
    let fail_once = dir.path().join("fail-once");
    let run_succeeded = dir.path().join("run-succeeded");
    let docker = dir.path().join("fake-docker");
    std::fs::write(&fail_once, b"").unwrap();

    // a real control host on loopback so the retry pairs and stores the record
    let host_data = dir.path().join("host-data");
    std::fs::create_dir_all(&host_data).unwrap();
    let vault = dir.path().join("host-vault");
    std::fs::create_dir_all(&vault).unwrap();
    let (identity, issued) = {
        let _g = crate::device::lock_globals();
        crate::device::identity_pinned(&host_data).unwrap();
        let identity = crate::control::identity::load_or_create(&host_data).unwrap();
        let issued =
            crate::control::pairing::issue(&host_data, crate::features::recovery::now_ms())
                .unwrap();
        (identity, issued)
    };
    let host_identity = {
        let id = crate::spawn_identity::tests_support::identity_for_current_user(&host_data);
        crate::spawn_identity::tests_support::host_identity_dirs(&id).unwrap();
        id
    };
    let inner: std::sync::Arc<dyn crate::ipc::host::Host> = std::sync::Arc::new(DelayedHost {
        delay: std::time::Duration::ZERO,
        identity: Some(host_identity),
    });
    let server = crate::control::server::ControlServer::bind(
        "127.0.0.1:0".parse().unwrap(),
        std::sync::Arc::new(crate::control::commands::ControlHost::new(
            inner,
            host_data.clone(),
            vault.clone(),
            Vec::new(),
        )),
        crate::control::server::ServerLimits::default(),
        &identity,
    )
    .unwrap();
    let address = server.local_addr().to_string();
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

    std::fs::write(
        &docker,
        format!(
            r#"#!/bin/sh
case $1 in --context) shift 2;; esac
printf '%s\n' "$*" >> '{log}'
if [ "$1 $2" = "image inspect" ]; then exit 0; fi
if [ "$1" = "run" ]; then
  if [ -e '{container}' ]; then
    echo 'docker: Error response from daemon: Conflict. The container name "/writer-server" is already in use' >&2
    exit 125
  fi
  touch '{container}'
  if [ -e '{fail_once}' ]; then
    rm -f '{fail_once}'
    echo 'docker: Error response from daemon: bind: address already in use' >&2
    exit 125
  fi
  touch '{run_succeeded}'
  exit 0
fi
if [ "$1 $2" = "inspect -f" ]; then echo true; exit 0; fi
case "$*" in
  *"serve health"*) exit 0;;
  *"serve pair"*)
    echo '{host_id} {pin} {code}'
    exit 0;;
esac
if [ "$1" = "logs" ]; then
  if [ -e '{container}' ]; then echo 'startup log sentinel'; exit 0; fi
  echo 'Error: No such container' >&2
  exit 1
fi
if [ "$1 $2" = "rm -f" ]; then
  rm -f '{container}'
  exit 0
fi
exit 0
"#,
            log = log.display(),
            container = container.display(),
            fail_once = fail_once.display(),
            run_succeeded = run_succeeded.display(),
            host_id = identity.host_id.as_str(),
            pin = identity.pin.as_str(),
            code = issued.code.as_str(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
    let _guard = DockerOverrideGuard::new(&docker);
    let _app_guard = app_lock();
    let app = app();
    let input = json!({
        "name": "Studio",
        "context": null,
        "vaultPath": null,
        "vaultVolume": "writer-vault",
        "dataVolume": "writer-data",
        "port": 18445,
        "bind": "127.0.0.1",
        "address": address,
        "image": "test:1"
    });
    let err = call(
        &app,
        "server_start_and_pair",
        json!({"input": input.clone()}),
    )
    .unwrap_err();
    assert!(err.contains("could not start"), "{err}");
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(logged.contains("logs --tail 200 writer-server"), "{logged}");
    assert!(logged.contains("rm -f writer-server"), "{logged}");
    assert!(!container.exists(), "the failed container was removed");
    let shown = call(
        &app,
        "server_container_logs",
        json!({"container": "writer-server", "context": null, "lines": 80}),
    )
    .unwrap();
    assert_eq!(shown, json!("startup log sentinel\n"));

    // the retry with a working run has no container-name conflict and pairs
    let record = call(&app, "server_start_and_pair", json!({"input": input})).unwrap();
    assert_eq!(record["hostId"].as_str(), Some(identity.host_id.as_str()));
    assert_eq!(record["container"], "writer-server");
    assert!(run_succeeded.exists(), "the second docker run succeeded");
    // a successful start leaves no stored failed log, so Show logs returns the live docker logs
    let live = call(
        &app,
        "server_container_logs",
        json!({"container": "writer-server", "context": null, "lines": 80}),
    )
    .unwrap();
    assert_eq!(live, json!("startup log sentinel\n"));

    call(&app, "server_host_remove", json!({"id": record["id"]})).unwrap();
    if let Ok(data) = app.path().app_data_dir() {
        let _ = store::set_failed_logs(&data, None);
    }
    let _ = tx.send(());
    join.join().unwrap();
}

/// A `docker run` that fails before creating a container reports Docker's own stderr and never
/// saves `docker logs`'s `No such container` daemon error as the diagnosis.
#[test]
fn docker_run_refusal_without_a_container_reports_dockers_stderr() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let docker = dir.path().join("fake-docker");
    std::fs::write(
        &docker,
        format!(
            r#"#!/bin/sh
case $1 in --context) shift 2;; esac
printf '%s\n' "$*" >> '{log}'
if [ "$1 $2" = "image inspect" ]; then exit 0; fi
if [ "$1" = "ps" ]; then exit 0; fi
if [ "$1" = "run" ]; then
  echo 'docker: Error response from daemon: driver failed programming external connectivity on endpoint writer-server: Bind for 0.0.0.0:18447 failed: bind: address already in use' >&2
  exit 125
fi
if [ "$1" = "logs" ]; then
  echo 'Error response from daemon: No such container: writer-server' >&2
  exit 1
fi
if [ "$1 $2" = "rm -f" ]; then exit 0; fi
exit 0
"#,
            log = log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
    let _guard = DockerOverrideGuard::new(&docker);
    let _app_guard = app_lock();
    let app = app();
    let data = app.path().app_data_dir().unwrap();
    let _ = store::set_failed_logs(&data, None);
    let err = call(&app, "server_start_and_pair", start_input("127.0.0.1:9")).unwrap_err();
    assert!(err.contains("bind: address already in use"), "{err}");
    assert!(!err.contains("No such container"), "{err}");
    let stored = store::failed_logs(&data, "writer-server", None)
        .unwrap()
        .expect("Docker's reason is stored for Show logs when no container log exists");
    assert!(stored.contains("bind: address already in use"), "{stored}");
    assert!(!stored.contains("No such container"), "{stored}");
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(logged.contains("rm -f writer-server"), "{logged}");
    let _ = store::set_failed_logs(&data, None);
}

/// LOW 3 (1): a `docker run` that returns Err (timeout) before creating a container still stores
/// the bounded error reason, and "Show logs" returns it instead of Docker's `No such container`.
#[test]
fn a_docker_run_error_without_a_container_stores_the_reason_for_show_logs() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let docker = fake_docker_in(
        dir.path(),
        "fake-docker",
        &format!(
            r#"#!/bin/sh
case $1 in --context) shift 2;; esac
printf '%s\n' "$*" >> '{log}'
if [ "$1 $2" = "image inspect" ]; then exit 0; fi
if [ "$1" = "ps" ]; then exit 0; fi
if [ "$1" = "run" ]; then sleep 5; exit 0; fi
if [ "$1" = "logs" ]; then
  echo 'Error response from daemon: No such container: writer-server' >&2
  exit 1
fi
if [ "$1 $2" = "rm -f" ]; then exit 0; fi
exit 0
"#,
            log = log.display()
        ),
    );
    let _guard =
        DockerOverrideGuard::with_timeout_cap(&docker, std::time::Duration::from_millis(150));
    let _app_guard = app_lock();
    let app = app();
    let data = app.path().app_data_dir().unwrap();
    let err = call(&app, "server_start_and_pair", start_input("127.0.0.1:9")).unwrap_err();
    assert!(err.contains("did not answer in time"), "{err}");
    assert!(!err.contains("No such container"), "{err}");
    let stored = store::failed_logs(&data, "writer-server", None)
        .unwrap()
        .expect("the docker run error is stored for Show logs");
    assert!(stored.contains("did not answer in time"), "{stored}");
    assert!(!stored.contains("No such container"), "{stored}");
    let shown = call(
        &app,
        "server_container_logs",
        json!({"container": "writer-server", "context": null, "lines": 80}),
    )
    .unwrap();
    let shown = shown.as_str().unwrap();
    assert!(shown.contains("did not answer in time"), "{shown}");
    assert!(!shown.contains("No such container"), "{shown}");
    let _ = store::set_failed_logs(&data, None);
}

/// LOW 3 (2): a post-run failure whose `docker logs` is empty stores the bounded error reason
/// and "Show logs" returns it rather than a post-removal `No such container` error.
#[test]
fn a_post_run_failure_with_empty_docker_logs_stores_the_reason_for_show_logs() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let container = dir.path().join("container.exists");
    let docker = fake_docker_in(
        dir.path(),
        "fake-docker",
        &format!(
            r#"#!/bin/sh
case $1 in --context) shift 2;; esac
printf '%s\n' "$*" >> '{log}'
if [ "$1 $2" = "image inspect" ]; then exit 0; fi
if [ "$1" = "ps" ]; then exit 0; fi
if [ "$1" = "run" ]; then touch '{container}'; exit 0; fi
if [ "$1" = "inspect" ]; then echo true; exit 0; fi
case "$*" in
  *"serve health"*) exit 0;;
  *"serve pair"*) echo 'not a pairing line'; exit 0;;
esac
if [ "$1" = "logs" ]; then
  if [ -e '{container}' ]; then exit 0; fi
  echo 'Error response from daemon: No such container: writer-server' >&2
  exit 1
fi
if [ "$1 $2" = "rm -f" ]; then rm -f '{container}'; exit 0; fi
exit 0
"#,
            log = log.display(),
            container = container.display()
        ),
    );
    let _guard = DockerOverrideGuard::new(&docker);
    let _app_guard = app_lock();
    let app = app();
    let data = app.path().app_data_dir().unwrap();
    let err = call(&app, "server_start_and_pair", start_input("127.0.0.1:9")).unwrap_err();
    assert!(err.contains("pairing output"), "{err}");
    assert!(!container.exists(), "the failed container was removed");
    let stored = store::failed_logs(&data, "writer-server", None)
        .unwrap()
        .expect("the post-run error is stored when docker logs is empty");
    assert!(stored.contains("pairing output"), "{stored}");
    assert!(!stored.contains("No such container"), "{stored}");
    let shown = call(
        &app,
        "server_container_logs",
        json!({"container": "writer-server", "context": null, "lines": 80}),
    )
    .unwrap();
    let shown = shown.as_str().unwrap();
    assert!(shown.contains("pairing output"), "{shown}");
    assert!(!shown.contains("No such container"), "{shown}");
    let _ = store::set_failed_logs(&data, None);
}

/// LOW 3 (3): an earlier failed start's stored log is cleared when the next attempt fails at the
/// image inspect/pull, so "Show logs" never returns the previous attempt's diagnosis.
#[test]
fn a_failed_start_at_pull_clears_the_previous_attempts_stored_log() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let docker = fake_docker_in(
        dir.path(),
        "fake-docker",
        &format!(
            r#"#!/bin/sh
case $1 in --context) shift 2;; esac
printf '%s\n' "$*" >> '{log}'
if [ "$1 $2" = "image inspect" ]; then exit 1; fi
if [ "$1" = "pull" ]; then echo 'pull access denied' >&2; exit 1; fi
if [ "$1" = "logs" ]; then
  echo 'Error response from daemon: No such container: writer-server' >&2
  exit 1
fi
exit 0
"#,
            log = log.display()
        ),
    );
    let _guard = DockerOverrideGuard::new(&docker);
    let _app_guard = app_lock();
    let app = app();
    let data = app.path().app_data_dir().unwrap();
    store::set_failed_logs(
        &data,
        Some(store::FailedContainerLogs {
            container: "writer-server".into(),
            context: None,
            text: "earlier diagnosis".into(),
        }),
    )
    .unwrap();
    let err = call(&app, "server_start_and_pair", start_input("127.0.0.1:9")).unwrap_err();
    assert!(err.contains("could not be pulled"), "{err}");
    assert_eq!(
        store::failed_logs(&data, "writer-server", None).unwrap(),
        Some("the server image could not be pulled".to_string()),
        "the previous attempt's log is cleared and the pull failure reason is stored"
    );
    let shown = call(
        &app,
        "server_container_logs",
        json!({"container": "writer-server", "context": null, "lines": 80}),
    )
    .unwrap();
    let shown = shown.as_str().unwrap();
    assert!(shown.contains("could not be pulled"), "{shown}");
    assert!(!shown.contains("earlier diagnosis"), "{shown}");
    assert!(!shown.contains("No such container"), "{shown}");
    let _ = store::set_failed_logs(&data, None);
}

/// A `created` container whose `docker logs` exits 0 with empty output is not a capture: the
/// bounded start reason is stored and Show logs returns it, never a post-removal `No such
/// container` error.
#[test]
fn an_empty_docker_logs_keeps_the_bounded_start_reason_for_show_logs() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let container = dir.path().join("container.exists");
    let docker = dir.path().join("fake-docker");
    std::fs::write(
        &docker,
        format!(
            r#"#!/bin/sh
case $1 in --context) shift 2;; esac
printf '%s\n' "$*" >> '{log}'
if [ "$1 $2" = "image inspect" ]; then exit 0; fi
if [ "$1" = "ps" ]; then exit 0; fi
if [ "$1" = "run" ]; then
  touch '{container}'
  echo 'docker: Error response from daemon: bind: address already in use' >&2
  exit 125
fi
if [ "$1" = "logs" ]; then
  if [ -e '{container}' ]; then exit 0; fi
  echo 'Error response from daemon: No such container: writer-server' >&2
  exit 1
fi
if [ "$1 $2" = "rm -f" ]; then
  rm -f '{container}'
  exit 0
fi
exit 0
"#,
            log = log.display(),
            container = container.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
    let _guard = DockerOverrideGuard::new(&docker);
    let _app_guard = app_lock();
    let app = app();
    let data = app.path().app_data_dir().unwrap();
    let _ = store::set_failed_logs(&data, None);
    let err = call(&app, "server_start_and_pair", start_input("127.0.0.1:9")).unwrap_err();
    assert!(err.contains("bind: address already in use"), "{err}");
    assert!(!err.contains("No such container"), "{err}");
    assert!(!container.exists(), "the failed container was removed");
    let stored = store::failed_logs(&data, "writer-server", None)
        .unwrap()
        .expect("the bounded start reason is stored when container logs are empty");
    assert!(stored.contains("bind: address already in use"), "{stored}");
    assert!(!stored.contains("No such container"), "{stored}");
    let shown = call(
        &app,
        "server_container_logs",
        json!({"container": "writer-server", "context": null, "lines": 80}),
    )
    .unwrap();
    let shown = shown.as_str().unwrap();
    assert!(shown.contains("bind: address already in use"), "{shown}");
    assert!(!shown.contains("No such container"), "{shown}");
    let _ = store::set_failed_logs(&data, None);
}

/// A failed `docker logs` never wipes logs already stored for a failed start.
#[test]
fn a_failed_docker_logs_does_not_wipe_a_previously_stored_failed_log() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let docker = dir.path().join("fake-docker");
    std::fs::write(
        &docker,
        r#"#!/bin/sh
case $1 in --context) shift 2;; esac
if [ "$1" = "logs" ]; then
  echo 'Error response from daemon: No such container: writer-server' >&2
  exit 1
fi
exit 0
"#,
    )
    .unwrap();
    std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
    let _guard = DockerOverrideGuard::new(&docker);
    let data = tempfile::tempdir().unwrap();
    store::set_failed_logs(
        data.path(),
        Some(store::FailedContainerLogs {
            container: "writer-server".into(),
            context: None,
            text: "earlier diagnosis".into(),
        }),
    )
    .unwrap();
    assert!(!commands::cleanup_failed_start(
        data.path(),
        None,
        "writer-server"
    ));
    assert_eq!(
        store::failed_logs(data.path(), "writer-server", None).unwrap(),
        Some("earlier diagnosis".into())
    );
    // an empty store stays empty on a failed `docker logs`
    store::set_failed_logs(data.path(), None).unwrap();
    assert!(!commands::cleanup_failed_start(
        data.path(),
        None,
        "writer-server"
    ));
    assert_eq!(
        store::failed_logs(data.path(), "writer-server", None).unwrap(),
        None
    );
}

/// `bounded_tail` keeps the end of Docker's message, trimmed, on a UTF-8 character boundary.
#[test]
fn bounded_tail_keeps_the_end_on_a_char_boundary() {
    assert_eq!(commands::bounded_tail("  short  ", 1024), "short");
    let text = format!("{}…tail", "a".repeat(20));
    assert_eq!(commands::bounded_tail(&text, 7), "…tail");
    assert_eq!(commands::bounded_tail(&text, 6), "tail");
}

fn fake_docker_in(dir: &Path, name: &str, script: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn start_input(address: &str) -> serde_json::Value {
    json!({
        "input": {
            "name": "Studio",
            "context": null,
            "vaultPath": null,
            "vaultVolume": "writer-vault",
            "dataVolume": "writer-data",
            "port": 18447,
            "bind": "127.0.0.1",
            "address": address,
            "image": "test:1"
        }
    })
}

/// H1 (a): a pre-existing container named writer-server is a clean refusal: the probe reports it,
/// `docker run` is never attempted, and neither logs nor `rm -f` touch the existing container.
#[test]
fn start_refuses_a_preexisting_container_of_the_same_name_without_touching_it() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let ran = dir.path().join("ran");
    let logs = dir.path().join("logs");
    let removed = dir.path().join("removed");
    let docker = fake_docker_in(
        dir.path(),
        "fake-docker",
        &format!(
            r#"#!/bin/sh
case $1 in --context) shift 2;; esac
printf '%s\n' "$*" >> '{log}'
if [ "$1" = "ps" ]; then echo 'live-container-id'; exit 0; fi
if [ "$1" = "run" ]; then touch '{ran}'; echo 'docker: Error response from daemon: Conflict. The container name "/writer-server" is already in use' >&2; exit 125; fi
if [ "$1" = "logs" ]; then touch '{logs}'; echo 'live host logs'; exit 0; fi
if [ "$1 $2" = "rm -f" ]; then touch '{removed}'; exit 0; fi
exit 0
"#,
            log = log.display(),
            ran = ran.display(),
            logs = logs.display(),
            removed = removed.display(),
        ),
    );
    let _guard = DockerOverrideGuard::new(&docker);
    let _app_guard = app_lock();
    let app = app();
    let data = app.path().app_data_dir().unwrap();
    let _ = store::set_failed_logs(&data, None);
    let err = call(&app, "server_start_and_pair", start_input("127.0.0.1:9")).unwrap_err();
    assert!(
        err.contains("a container named writer-server already exists"),
        "{err}"
    );
    assert!(err.contains("stop/remove it first"), "{err}");
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(
        logged.contains("ps -a -q -f name=^/writer-server$"),
        "{logged}"
    );
    assert!(
        !logged.contains(" run "),
        "no docker run after the probe: {logged}"
    );
    assert!(logged.lines().all(|l| !l.starts_with("logs")), "{logged}");
    assert!(!logged.contains("rm -f"), "{logged}");
    assert!(!ran.exists() && !logs.exists() && !removed.exists());
    let stored = store::failed_logs(&data, "writer-server", None)
        .unwrap()
        .expect("the refusal reason is stored for Show logs");
    assert!(stored.contains("already exists"), "{stored}");
    // Show logs returns the stored refusal reason without reading the pre-existing container
    let shown = call(
        &app,
        "server_container_logs",
        json!({"container": "writer-server", "context": null, "lines": 80}),
    )
    .unwrap();
    let shown = shown.as_str().unwrap();
    assert!(shown.contains("already exists"), "{shown}");
    assert!(!shown.contains("live host logs"), "{shown}");
    assert!(
        !logs.exists(),
        "Show logs never reads the pre-existing container's logs"
    );
    let _ = store::set_failed_logs(&data, None);
}

/// LOW 3: a refused Start against a managed host (a host record owns the container name) never
/// stores a failed log under that name, so Settings > Server keeps showing the host's live logs.
#[test]
fn start_conflict_refusal_against_a_managed_host_keeps_its_live_logs() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let ran = dir.path().join("ran");
    let removed = dir.path().join("removed");
    let docker = fake_docker_in(
        dir.path(),
        "fake-docker",
        &format!(
            r#"#!/bin/sh
case $1 in --context) shift 2;; esac
printf '%s\n' "$*" >> '{log}'
if [ "$1" = "ps" ]; then echo 'live-container-id'; exit 0; fi
if [ "$1" = "run" ]; then touch '{ran}'; exit 0; fi
if [ "$1" = "logs" ]; then echo 'live host logs'; exit 0; fi
if [ "$1 $2" = "rm -f" ]; then touch '{removed}'; exit 0; fi
exit 0
"#,
            log = log.display(),
            ran = ran.display(),
            removed = removed.display(),
        ),
    );
    let _guard = DockerOverrideGuard::new(&docker);
    let _app_guard = app_lock();
    let app = app();
    let data = app.path().app_data_dir().unwrap();
    store::upsert(&data, record_with("host-live", Some("writer-server"), None)).unwrap();
    let err = call(&app, "server_start_and_pair", start_input("127.0.0.1:9")).unwrap_err();
    assert!(
        err.contains("a container named writer-server already exists"),
        "{err}"
    );
    assert!(
        store::failed_logs(&data, "writer-server", None)
            .unwrap()
            .is_none(),
        "the refusal must not shadow the managed host's logs"
    );
    let shown = call(
        &app,
        "server_container_logs",
        json!({"container": "writer-server", "context": null, "lines": 80}),
    )
    .unwrap();
    assert_eq!(shown, json!("live host logs\n"));
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(logged.contains("logs --tail 80 writer-server"), "{logged}");
    assert!(!logged.contains(" run "), "{logged}");
    assert!(!logged.contains("rm -f"), "{logged}");
    assert!(!ran.exists() && !removed.exists());
}

/// LOW 3: a pull failure while a host record owns the container stores nothing, so the host's
/// live logs still show.
#[test]
fn pull_failure_under_a_managed_host_keeps_its_live_logs() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let docker = fake_docker_in(
        dir.path(),
        "fake-docker",
        &format!(
            r#"#!/bin/sh
case $1 in --context) shift 2;; esac
printf '%s\n' "$*" >> '{log}'
if [ "$1 $2" = "image inspect" ]; then exit 1; fi
if [ "$1" = "ps" ]; then exit 0; fi
if [ "$1" = "pull" ]; then echo 'pull access denied' >&2; exit 1; fi
if [ "$1" = "logs" ]; then echo 'live host logs'; exit 0; fi
exit 0
"#,
            log = log.display()
        ),
    );
    let _guard = DockerOverrideGuard::new(&docker);
    let _app_guard = app_lock();
    let app = app();
    let data = app.path().app_data_dir().unwrap();
    store::upsert(&data, record_with("host-live", Some("writer-server"), None)).unwrap();
    let err = call(&app, "server_start_and_pair", start_input("127.0.0.1:9")).unwrap_err();
    assert!(err.contains("could not be pulled"), "{err}");
    assert!(
        store::failed_logs(&data, "writer-server", None)
            .unwrap()
            .is_none(),
        "the pull failure must not shadow the managed host's logs"
    );
    let shown = call(
        &app,
        "server_container_logs",
        json!({"container": "writer-server", "context": null, "lines": 80}),
    )
    .unwrap();
    assert_eq!(shown, json!("live host logs\n"));
}

/// H1 (b): the probe said absent but `docker run` reports a name conflict (a race): still a clean
/// refusal, never logs or removes the container the other process created.
#[test]
fn start_refuses_a_name_conflict_reported_by_docker_run_without_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let logs = dir.path().join("logs");
    let removed = dir.path().join("removed");
    let docker = fake_docker_in(
        dir.path(),
        "fake-docker",
        &format!(
            r#"#!/bin/sh
case $1 in --context) shift 2;; esac
printf '%s\n' "$*" >> '{log}'
if [ "$1 $2" = "image inspect" ]; then exit 0; fi
if [ "$1" = "ps" ]; then exit 0; fi
if [ "$1" = "run" ]; then echo 'docker: Error response from daemon: Conflict. The container name "/writer-server" is already in use' >&2; exit 125; fi
if [ "$1" = "logs" ]; then touch '{logs}'; echo 'other container logs'; exit 0; fi
if [ "$1 $2" = "rm -f" ]; then touch '{removed}'; exit 0; fi
exit 0
"#,
            log = log.display(),
            logs = logs.display(),
            removed = removed.display(),
        ),
    );
    let _guard = DockerOverrideGuard::new(&docker);
    let _app_guard = app_lock();
    let app = app();
    let data = app.path().app_data_dir().unwrap();
    let _ = store::set_failed_logs(&data, None);
    let err = call(&app, "server_start_and_pair", start_input("127.0.0.1:9")).unwrap_err();
    assert!(
        err.contains("a container named writer-server already exists"),
        "{err}"
    );
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(
        !logged.contains("logs"),
        "no logs read from the raced container: {logged}"
    );
    assert!(!logged.contains("rm -f"), "{logged}");
    assert!(!logs.exists() && !removed.exists());
    let stored = store::failed_logs(&data, "writer-server", None)
        .unwrap()
        .expect("the raced conflict refusal is stored for Show logs");
    assert!(stored.contains("already exists"), "{stored}");
    let _ = store::set_failed_logs(&data, None);
}

/// H1 (d): when the probe itself cannot reach Docker, the probe's error is returned and nothing
/// destructive runs.
#[test]
fn start_returns_the_probe_error_without_destructive_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let ran = dir.path().join("ran");
    let removed = dir.path().join("removed");
    let docker = fake_docker_in(
        dir.path(),
        "fake-docker",
        &format!(
            r#"#!/bin/sh
case $1 in --context) shift 2;; esac
printf '%s\n' "$*" >> '{log}'
if [ "$1" = "ps" ]; then sleep 5; exit 0; fi
if [ "$1" = "run" ]; then touch '{ran}'; exit 0; fi
if [ "$1 $2" = "rm -f" ]; then touch '{removed}'; exit 0; fi
exit 0
"#,
            log = log.display(),
            ran = ran.display(),
            removed = removed.display(),
        ),
    );
    let _guard =
        DockerOverrideGuard::with_timeout_cap(&docker, std::time::Duration::from_millis(150));
    let _app_guard = app_lock();
    let app = app();
    let data = app.path().app_data_dir().unwrap();
    let _ = store::set_failed_logs(&data, None);
    let err = call(&app, "server_start_and_pair", start_input("127.0.0.1:9")).unwrap_err();
    assert!(err.contains("did not answer in time"), "{err}");
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(!logged.contains(" run "), "{logged}");
    assert!(!logged.contains("logs"), "{logged}");
    assert!(!logged.contains("rm -f"), "{logged}");
    assert!(!ran.exists() && !removed.exists());
    assert!(store::failed_logs(&data, "writer-server", None)
        .unwrap()
        .is_none());
}

#[test]
fn a_docker_run_timeout_still_captures_logs_and_removes_the_container() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let container = dir.path().join("container.exists");
    let docker = dir.path().join("fake-docker");
    std::fs::write(
        &docker,
        format!(
            r#"#!/bin/sh
case $1 in --context) shift 2;; esac
printf '%s\n' "$*" >> '{log}'
if [ "$1 $2" = "image inspect" ]; then exit 0; fi
if [ "$1" = "run" ]; then
  touch '{container}'
  sleep 5
  exit 0
fi
if [ "$1" = "logs" ]; then
  if [ -e '{container}' ]; then echo 'timed out run sentinel'; exit 0; fi
  echo 'Error: No such container' >&2
  exit 1
fi
if [ "$1 $2" = "rm -f" ]; then
  rm -f '{container}'
  exit 0
fi
exit 0
"#,
            log = log.display(),
            container = container.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
    let _guard =
        DockerOverrideGuard::with_timeout_cap(&docker, std::time::Duration::from_millis(150));
    let _app_guard = app_lock();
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
                "port": 18446,
                "bind": "127.0.0.1",
                "address": "127.0.0.1:9",
                "image": "test:1"
            }
        }),
    )
    .unwrap_err();
    assert!(err.contains("did not answer in time"), "{err}");
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(logged.contains("logs --tail 200 writer-server"), "{logged}");
    assert!(logged.contains("rm -f writer-server"), "{logged}");
    assert!(!container.exists(), "the timed-out container was removed");
    let shown = call(
        &app,
        "server_container_logs",
        json!({"container": "writer-server", "context": null, "lines": 80}),
    )
    .unwrap();
    assert_eq!(shown, json!("timed out run sentinel\n"));
    if let Ok(data) = app.path().app_data_dir() {
        let _ = store::set_failed_logs(&data, None);
    }
}

/// M4: the 64 KiB log cap cuts on a UTF-8 char boundary, never panicking mid-character.
#[test]
fn combined_log_text_truncates_on_a_char_boundary() {
    let cap = 64 * 1024;
    assert_eq!(commands::combined_log_text("abc".into(), ""), "abc");
    let ascii = "a".repeat(cap + 10);
    let cut = commands::combined_log_text(ascii, "");
    assert_eq!(cut.len(), cap);
    // a 3-byte character starts one byte before the cap and straddles byte `cap`
    let mut straddling = "a".repeat(cap - 1);
    straddling.push('…');
    straddling.push_str(&"b".repeat(16));
    let cut = commands::combined_log_text(straddling, "");
    assert_eq!(cut.len(), cap - 1);
    assert!(cut.is_char_boundary(cut.len()));
    // the stderr join is cut on a boundary too
    let mut joined = "a".repeat(cap - 1);
    joined.push('é');
    let cut = commands::combined_log_text(joined, "tail");
    assert_eq!(cut.len(), cap - 1);
    assert!(cut.is_char_boundary(cut.len()));
}

/// M1: container logs (stdout + stderr) are redacted before the 64 KiB cap, so a token crossing
/// the cut never leaks and the returned text is bounded valid UTF-8.
#[test]
fn combined_log_text_redacts_secrets_before_the_cap() {
    let cap = 64 * 1024;
    let secret = "sk-ant-oat01-secret-secret-1234";
    let bearer = "abcdef-token-that-must-not-leak";
    let long = format!(
        "Authorization: Bearer {bearer}\n{secret}\n{}\nend",
        "é".repeat(cap / 2 + 100)
    );
    let cut = commands::combined_log_text(long, "");
    assert_eq!(cut.len(), cap);
    assert!(cut.is_char_boundary(cut.len()));
    assert!(!cut.contains(bearer), "bearer leaked");
    assert!(!cut.contains(secret), "sk token leaked");
    assert!(cut.contains("Authorization: [redacted]"), "{cut:.120}");

    let out = commands::combined_log_text(
        "stdout line\n".into(),
        &format!("Authorization: Bearer {bearer}\n{secret}\n"),
    );
    assert!(!out.contains(bearer) && !out.contains(secret), "{out}");
    assert!(out.contains("[redacted]"), "{out}");
    assert!(out.ends_with('\n'));
}

/// M1: live `docker logs` and the stored failed-start logs are redacted, never the raw token.
#[test]
fn container_logs_are_redacted_live_and_in_the_stored_failed_log() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let container = dir.path().join("container.exists");
    let secret = "sk-ant-oat01-e2e-secret-1234";
    let bearer = "e2e-bearer-token-secret";
    let docker = fake_docker_in(
        dir.path(),
        "fake-docker",
        &format!(
            r#"#!/bin/sh
case $1 in --context) shift 2;; esac
printf '%s\n' "$*" >> '{log}'
if [ "$1 $2" = "image inspect" ]; then exit 0; fi
if [ "$1" = "ps" ]; then exit 0; fi
if [ "$1" = "run" ]; then touch '{container}'; exit 0; fi
if [ "$1" = "inspect" ]; then echo true; exit 0; fi
case "$*" in
  *"serve health"*) exit 0;;
  *"serve pair"*) echo 'not a pairing line'; exit 0;;
esac
if [ "$1" = "logs" ]; then
  echo 'startup log line'
  echo 'Authorization: Bearer {bearer}' >&2
  echo '{secret}' >&2
  exit 0
fi
if [ "$1 $2" = "rm -f" ]; then rm -f '{container}'; exit 0; fi
exit 0
"#,
            log = log.display(),
            container = container.display(),
            bearer = bearer,
            secret = secret,
        ),
    );
    let _guard = DockerOverrideGuard::new(&docker);
    let _app_guard = app_lock();
    let app = app();
    let data = app.path().app_data_dir().unwrap();
    let _ = store::set_failed_logs(&data, None);
    let live = call(
        &app,
        "server_container_logs",
        json!({"container": "writer-server", "context": null, "lines": 80}),
    )
    .unwrap();
    let live = live.as_str().unwrap();
    assert!(live.contains("startup log line"), "{live}");
    assert!(!live.contains(secret) && !live.contains(bearer), "{live}");
    assert!(live.contains("[redacted]"), "{live}");

    let err = call(&app, "server_start_and_pair", start_input("127.0.0.1:9")).unwrap_err();
    assert!(err.contains("pairing output"), "{err}");
    let stored = store::failed_logs(&data, "writer-server", None)
        .unwrap()
        .expect("the failed start captured the container logs");
    assert!(
        !stored.contains(secret) && !stored.contains(bearer),
        "{stored}"
    );
    assert!(stored.contains("[redacted]"), "{stored}");
    let shown = call(
        &app,
        "server_container_logs",
        json!({"container": "writer-server", "context": null, "lines": 80}),
    )
    .unwrap();
    let shown = shown.as_str().unwrap();
    assert!(
        !shown.contains(secret) && !shown.contains(bearer),
        "{shown}"
    );
    assert!(shown.contains("[redacted]"), "{shown}");
    let _ = store::set_failed_logs(&data, None);
}

#[test]
fn server_host_add_replacing_a_host_rolls_back_metadata_when_the_keychain_fails() {
    let _app_guard = app_lock();
    let flaky = crate::plugin_secrets::Flaky::default();
    let app = app_with_secrets(Box::new(flaky.clone()));
    let host = json!({
        "id": "host-rollback",
        "name": "Studio",
        "address": "127.0.0.1:8443",
        "hostId": "h-rollback",
        "deviceId": "d1"
    });
    call(
        &app,
        "server_host_add",
        json!({"host": host, "token": "tok1", "pin": "pin1"}),
    )
    .unwrap();
    *flaky.fail.lock() = Some("keychain locked".into());
    let renamed = json!({
        "id": "host-rollback",
        "name": "Renamed",
        "address": "127.0.0.1:8443",
        "hostId": "h-rollback",
        "deviceId": "d1"
    });
    let err = call(
        &app,
        "server_host_add",
        json!({"host": renamed, "token": "tok2", "pin": "pin2"}),
    );
    assert!(err.is_err(), "the failed keychain write is reported");
    *flaky.fail.lock() = None;
    let listed = call(&app, "server_hosts_list", json!({})).unwrap();
    assert_eq!(
        listed[0]["name"], "Studio",
        "replacement metadata rolled back"
    );
    let secrets = app.state::<PluginSecrets>();
    assert_eq!(
        store::host_secret(&secrets, "h-rollback")
            .unwrap()
            .unwrap()
            .token,
        "tok1"
    );
    call(&app, "server_host_remove", json!({"id": "host-rollback"})).unwrap();
}

#[test]
fn removing_a_host_rolls_back_the_record_when_the_keychain_delete_fails() {
    let _app_guard = app_lock();
    let flaky = crate::plugin_secrets::Flaky::default();
    let app = app_with_secrets(Box::new(flaky.clone()));
    let host = json!({
        "id": "host-remove",
        "name": "Studio",
        "address": "127.0.0.1:8443",
        "hostId": "h-remove",
        "deviceId": "d1"
    });
    call(
        &app,
        "server_host_add",
        json!({"host": host, "token": "tok1", "pin": "pin1"}),
    )
    .unwrap();
    *flaky.fail.lock() = Some("keychain locked".into());
    let err = call(&app, "server_host_remove", json!({"id": "host-remove"}));
    assert!(err.is_err());
    *flaky.fail.lock() = None;
    let listed = call(&app, "server_hosts_list", json!({})).unwrap();
    assert_eq!(listed.as_array().unwrap().len(), 1, "record restored");
    let secrets = app.state::<PluginSecrets>();
    assert_eq!(
        store::host_secret(&secrets, "h-remove")
            .unwrap()
            .unwrap()
            .token,
        "tok1"
    );
    call(&app, "server_host_remove", json!({"id": "host-remove"})).unwrap();
}

/// L11: the connection status comes from the typed control error code, never from message text.
#[test]
fn test_connection_error_classification_uses_the_control_error_code() {
    use crate::control::protocol::{ControlError, ControlErrorCode};
    let unrelated = commands::host_check_for_control_error(ControlError::new(
        ControlErrorCode::Internal,
        "the pair store could not be read",
    ));
    assert_eq!(unrelated.status, "offline");
    assert_eq!(
        unrelated.error.as_deref(),
        Some("the pair store could not be read")
    );
    let unauthorized = commands::host_check_for_control_error(ControlError::new(
        ControlErrorCode::Unauthorized,
        "unauthorized",
    ));
    assert_eq!(unauthorized.status, "not-paired");
}

/// L11: update_host serializes with remove, re-reads under the lock and never resurrects or
/// leaves a half-written file.
#[test]
fn concurrent_update_host_and_remove_keep_servers_json_consistent() {
    let dir = tempfile::tempdir().unwrap();
    store::upsert(dir.path(), record_with("host-1", None, None)).unwrap();
    let d1 = dir.path().to_path_buf();
    let updates = std::thread::spawn(move || {
        for i in 0..40 {
            store::update_host(&d1, "host-1", |h| h.version = Some(i.to_string())).unwrap();
        }
    });
    let d2 = dir.path().to_path_buf();
    let removes = std::thread::spawn(move || {
        for _ in 0..10 {
            store::remove(&d2, "host-1").unwrap();
        }
    });
    updates.join().unwrap();
    removes.join().unwrap();
    // every read parses cleanly; update_host on a removed host is a no-op
    assert!(store::load(dir.path()).unwrap().len() <= 1);
    store::remove(dir.path(), "host-1").unwrap();
    assert_eq!(
        store::update_host(dir.path(), "host-1", |h| h.version = Some("late".into())).unwrap(),
        None
    );
    assert!(store::load(dir.path()).unwrap().is_empty());
}

/// L14: unknown fields are refused on HostRecord/StartServerInput and server_host_add trims.
#[test]
fn host_record_and_start_input_refuse_unknown_fields_and_add_trims() {
    let _g = app_lock();
    let app = app();
    let added = call(
        &app,
        "server_host_add",
        json!({
            "host": {
                "id": "  host-trim  ",
                "name": "  Studio  ",
                "address": " 127.0.0.1:8443 ",
                "hostId": " h1 ",
                "deviceId": " d1 "
            }
        }),
    )
    .unwrap();
    assert_eq!(added["id"], "host-trim");
    assert_eq!(added["name"], "Studio");
    assert_eq!(added["address"], "127.0.0.1:8443");
    assert_eq!(added["hostId"], "h1");
    assert_eq!(added["deviceId"], "d1");
    assert!(call(
        &app,
        "server_host_add",
        json!({
            "host": {
                "id": "host-bogus",
                "name": "Studio",
                "address": "127.0.0.1:8443",
                "hostId": "h1",
                "deviceId": "d1",
                "bogus": 1
            }
        }),
    )
    .is_err());
    assert!(call(
        &app,
        "server_start_and_pair",
        json!({
            "input": {
                "name": "Studio",
                "port": 8443,
                "bind": "127.0.0.1",
                "bogus": true
            }
        }),
    )
    .is_err());
    call(&app, "server_host_remove", json!({"id": "host-trim"})).unwrap();
}

/// LOW 5: the desktop `logs.tail` reply is the host's one `LogLine` type (re-exported through
/// `control.rs`), so structured `fields` survive the control wire and a line without them has
/// `None`; no second log-line struct exists to drift.
#[test]
fn logs_tail_reuses_the_host_log_line_and_keeps_structured_fields() {
    assert_eq!(
        std::any::TypeId::of::<control::LogLine>(),
        std::any::TypeId::of::<crate::logging::tail::LogLine>()
    );
    let host_line = crate::logging::tail::parse_line(
        r#"{"timestamp":"2026-01-02T03:04:05Z","level":"INFO","target":"serve","fields":{"message":"started","port":8443,"ok":true}}"#,
    )
    .expect("a host log line");
    assert!(host_line.fields.is_some());
    let wire = crate::ipc::protocol::to_wire(&vec![host_line]).unwrap();
    let decoded: Vec<control::LogLine> = control::decode_reply(wire).unwrap();
    assert_eq!(decoded.len(), 1);
    let fields = decoded[0].fields.as_ref().expect("structured fields kept");
    assert_eq!(fields["port"], 8443);
    assert_eq!(fields["ok"], true);
    assert_eq!(decoded[0].message, "started");
    assert_eq!(decoded[0].target, "serve");

    let without = crate::logging::tail::parse_line(
        r#"{"timestamp":"2026-01-02T03:04:05Z","level":"info","target":"serve","fields":{"message":"only"}}"#,
    )
    .expect("a log line without structured fields");
    assert_eq!(without.fields, None);
    let wire = crate::ipc::protocol::to_wire(&vec![without]).unwrap();
    let decoded: Vec<control::LogLine> = control::decode_reply(wire).unwrap();
    assert_eq!(decoded[0].fields, None);
    assert_eq!(decoded[0].message, "only");
}

/// L16: the shared host.info reply shape round-trips with an agents row and pins its camelCase
/// field names (a rename in either side breaks this test).
#[test]
fn host_info_reply_round_trips_through_the_shared_desktop_type() {
    use crate::control::commands::{GatewayStatus, HostInfo};
    use crate::serve::agents::HostAgent;
    let reply = HostInfo {
        version: "0.16.0".into(),
        host_id: "host-id".into(),
        host_name: "Host".into(),
        device_id: "device-id".into(),
        vault: "vault".into(),
        features: vec!["code-files".into()],
        safe_mode: false,
        crash_disabled: vec!["gateway".into()],
        agents: vec![HostAgent {
            backend: "claude".into(),
            installed: true,
            version: Some("2.1.325".into()),
            min_version: None,
            ok: Some(true),
            supported: None,
            version_issue: None,
        }],
        gateway: GatewayStatus {
            state: "off".into(),
            ..GatewayStatus::default()
        },
        paired_devices: 2,
    };
    let bytes = rmp_serde::to_vec_named(&reply).unwrap();
    let parsed: control::HostInfo = rmp_serde::from_slice(&bytes).unwrap();
    let json = serde_json::to_value(&parsed).unwrap();
    assert_eq!(json["hostId"], "host-id");
    assert_eq!(json["hostName"], "Host");
    assert_eq!(json["deviceId"], "device-id");
    assert_eq!(json["pairedDevices"], 2);
    assert_eq!(json["features"][0], "code-files");
    assert_eq!(json["safeMode"], false);
    assert_eq!(json["crashDisabled"][0], "gateway");
    assert_eq!(json["agents"][0]["backend"], "claude");
    assert_eq!(json["agents"][0]["ok"], true);
    assert_eq!(json["agents"][0]["minVersion"], serde_json::Value::Null);
    assert_eq!(json["gateway"]["state"], "off");
    assert_eq!(json["vault"], "vault");
    assert_eq!(json["version"], "0.16.0");

    // L6: the two other control replies are the host's own types (re-exported through control.rs)
    let status = control::CredentialsStatusReply { configured: true };
    let bytes = rmp_serde::to_vec_named(&status).unwrap();
    let parsed: control::CredentialsStatusReply = rmp_serde::from_slice(&bytes).unwrap();
    assert!(parsed.configured);
    assert_eq!(serde_json::to_value(&parsed).unwrap()["configured"], true);

    let installed = control::AgentsInstallReply {
        version: "2.1.325".into(),
    };
    let bytes = rmp_serde::to_vec_named(&installed).unwrap();
    let parsed: control::AgentsInstallReply = rmp_serde::from_slice(&bytes).unwrap();
    assert_eq!(parsed.version, "2.1.325");
    assert_eq!(serde_json::to_value(&parsed).unwrap()["version"], "2.1.325");
}

#[test]
fn test_connection_reports_not_paired_without_a_token_and_errors_on_malformed_store() {
    let _g = app_lock();
    let app = app();
    let host = json!({
        "id": "host-nopair",
        "name": "Studio",
        "address": "127.0.0.1:8443",
        "hostId": "h-nopair",
        "deviceId": "d1"
    });
    call(&app, "server_host_add", json!({"host": host})).unwrap();
    let check = call(&app, "server_test_connection", json!({"id": "host-nopair"})).unwrap();
    assert_eq!(check["status"], "not-paired");
    // a malformed secret document is still an explicit error, never silently "not paired"
    {
        let secrets = app.state::<PluginSecrets>();
        secrets
            .feature_set(store::HOST_TOKENS_KEY, "{not json")
            .unwrap();
    }
    let err = call(&app, "server_test_connection", json!({"id": "host-nopair"}));
    assert!(err.is_err());
    assert!(
        err.unwrap_err().contains("unreadable"),
        "the malformed secret store error is explicit"
    );
    {
        let secrets = app.state::<PluginSecrets>();
        let _ = secrets.feature_delete(store::HOST_TOKENS_KEY);
    }
    call(&app, "server_host_remove", json!({"id": "host-nopair"})).unwrap();
}

/// The stream scanner holds a token word that spans read chunks, redacts it and still yields the
/// token for the forward step.
#[test]
fn login_stream_scanner_redacts_and_captures_a_split_token() {
    use super::login::LoginStreamScanner;
    let mut scanner = LoginStreamScanner::default();
    let mut emitted = String::new();
    emitted.push_str(&scanner.feed("Visit https://example.test/device\nYour code: "));
    assert!(emitted.contains("Visit https://example.test/device"));
    emitted.push_str(&scanner.feed("sk-ant-"));
    assert!(
        !emitted.contains("sk-ant-"),
        "partial token prefix held: {emitted}"
    );
    assert_eq!(scanner.token(), None);
    emitted.push_str(&scanner.feed("oat01-split-secret-token, then more\n"));
    emitted.push_str(&scanner.feed("second sk-ant-oat01-other-token here\n"));
    emitted.push_str(&scanner.finish());
    assert_eq!(scanner.token(), Some("sk-ant-oat01-split-secret-token"));
    assert!(
        !emitted.contains("sk-ant-"),
        "no emitted text ever carries a token: {emitted}"
    );
    assert!(emitted.contains("[redacted]"));
    assert!(emitted.contains("then more"));
    // a token split with no trailing newline is still flushed redacted at the end
    let mut tail = LoginStreamScanner::default();
    let first = tail.feed("token sk-ant-oat01-tail");
    assert!(!first.contains("sk-ant-"));
    let last = tail.finish();
    assert!(!last.contains("sk-ant-"));
    assert_eq!(tail.token(), Some("sk-ant-oat01-tail"));
}

/// LOW 2: a token word that crosses the >16 KiB overflow boundary is never emitted in pieces and
/// never captured truncated; the rest of an over-cap word is discarded, not leaked as text.
#[test]
fn login_stream_scanner_overflow_never_emits_or_captures_a_partial_token() {
    use super::login::LoginStreamScanner;
    // a trailing token after an oversized unbroken prefix: the whole word exceeds the cap
    let mut scanner = LoginStreamScanner::default();
    let out = scanner.feed(&format!("{}sk-ant-oat01-", "a".repeat(16 * 1024)));
    assert!(!out.contains("sk-ant-"), "{out}");
    assert_eq!(scanner.token(), None);
    let more = scanner.feed("live-secret-tail");
    assert!(!more.contains("live-secret-tail"), "{more}");
    assert_eq!(scanner.token(), None);
    // the word ends at the newline; a complete token later on that line is still captured
    let rest = scanner.feed("\nnormal sk-ant-oat01-complete-token\n");
    assert!(!rest.contains("sk-ant-oat01-complete"), "{rest}");
    assert!(rest.contains("[redacted]"), "{rest}");
    assert_eq!(scanner.token(), Some("sk-ant-oat01-complete-token"));
    assert_eq!(scanner.finish(), "");

    // a token straddling the overflow boundary after a large safe prefix is held and completed
    let mut straddle = LoginStreamScanner::default();
    let mut emitted = String::new();
    emitted.push_str(&straddle.feed(&format!("{}sk-ant-oat01-strad", "a ".repeat(9000))));
    emitted.push_str(&straddle.feed("dled-token more\n"));
    emitted.push_str(&straddle.finish());
    assert!(!emitted.contains("sk-ant-"), "{emitted}");
    assert!(!emitted.contains("straddled"), "{emitted}");
    assert!(emitted.contains("[redacted]"), "{emitted}");
    assert_eq!(straddle.token(), Some("sk-ant-oat01-straddled-token"));
}

/// LOW 2: the stream is decoded through a carry buffer, so a multibyte UTF-8 character split
/// across read chunks survives and a split token is still redacted; a genuinely invalid byte is
/// the only source of U+FFFD.
#[test]
fn login_utf8_carry_keeps_split_characters_and_still_redacts_split_tokens() {
    use super::login::{LoginStreamScanner, Utf8Carry};
    let mut carry = Utf8Carry::default();
    let mut out = carry.push(&vec![b'a'; 4095]);
    assert_eq!(out.len(), 4095);
    assert!(out.bytes().all(|b| b == b'a'));
    // the 2-byte `é` straddles the next read boundary
    out = carry.push(&[0xC3]);
    assert!(out.is_empty(), "{out:?}");
    out = carry.push(&[0xA9]);
    assert_eq!(out, "é");
    // a genuinely invalid byte yields one U+FFFD and nothing is lost after it
    assert_eq!(carry.push(&[0xFF, b'x']), "\u{FFFD}x");
    // an incomplete trailing sequence is flushed as U+FFFD when the stream closes
    assert_eq!(carry.push(&[0xE2, 0x82]), "");
    assert_eq!(carry.finish(), "\u{FFFD}");

    let mut carry = Utf8Carry::default();
    let mut scanner = LoginStreamScanner::default();
    let mut emitted = String::new();
    // a multibyte char and an sk-ant- token around the same byte split
    emitted.push_str(&scanner.feed(&carry.push(b"prefix \xC3")));
    emitted.push_str(&scanner.feed(&carry.push(b"\xA9 sk-ant-oat01-split-")));
    emitted.push_str(&scanner.feed(&carry.push(b"token, then more\n")));
    emitted.push_str(&scanner.feed(&carry.finish()));
    emitted.push_str(&scanner.finish());
    assert!(emitted.contains("prefix é"), "{emitted}");
    assert!(!emitted.contains('\u{FFFD}'), "{emitted}");
    assert!(!emitted.contains("sk-ant-"), "{emitted}");
    assert!(emitted.contains("[redacted]"), "{emitted}");
    assert_eq!(scanner.token(), Some("sk-ant-oat01-split-token"));
}

/// LOW 2: a fake CLI writing a multibyte character's two bytes across a read boundary delivers
/// the character intact to the dialog (the raw chunk decode would emit two U+FFFD).
#[test]
fn claude_login_stream_keeps_a_multibyte_character_split_across_reads() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("fake-claude");
    std::fs::write(
        &script,
        "#!/bin/sh\ncase $1 in --context) shift 2;; esac\nprintf 'Open https://example.test/device\\n'\nprintf '%4095s' '' | tr ' ' a\nprintf '\\303'\nsleep 0.3\nprintf '\\251\\n'\necho 'token: sk-ant-oat01-split-utf8-token'\n",
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let _guard = ClaudeProgramGuard::new(&script);
    let app = app();
    let outputs = std::sync::Arc::new(std::sync::Mutex::new(Vec::<serde_json::Value>::new()));
    let finished = std::sync::Arc::new(std::sync::Mutex::new(Vec::<serde_json::Value>::new()));
    let main_window = app.get_webview_window("main").unwrap();
    {
        let out_sink = outputs.clone();
        main_window.listen("server:login-output", move |e| {
            out_sink
                .lock()
                .unwrap()
                .push(serde_json::from_str(e.payload()).unwrap());
        });
        let fin_sink = finished.clone();
        main_window.listen("server:login-finished", move |e| {
            fin_sink
                .lock()
                .unwrap()
                .push(serde_json::from_str(e.payload()).unwrap());
        });
    }
    let login_id = call(
        &app,
        "server_login_start",
        json!({"id": "host-missing", "backend": "claude"}),
    )
    .unwrap();
    let _login_id = login_id.as_str().unwrap().to_string();
    assert!(
        wait_for(std::time::Duration::from_secs(10), || {
            !finished.lock().unwrap().is_empty()
        }),
        "the login finished"
    );
    let text: String = outputs
        .lock()
        .unwrap()
        .iter()
        .filter_map(|v| v["text"].as_str())
        .collect::<Vec<_>>()
        .join("");
    assert!(text.contains(&format!("{}é", "a".repeat(4095))), "{text}");
    assert!(
        !text.contains('\u{FFFD}'),
        "no replacement character: {text}"
    );
    assert!(!text.contains("sk-ant-"), "token redacted: {text}");
    assert!(text.contains("[redacted]"), "{text}");
}

struct ClaudeProgramGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl ClaudeProgramGuard {
    fn new(script: &Path) -> Self {
        let lock = app_lock();
        commands::set_claude_program_for_tests(Some(script.to_path_buf()));
        Self { _lock: lock }
    }
}

impl Drop for ClaudeProgramGuard {
    fn drop(&mut self) {
        commands::set_claude_program_for_tests(None);
    }
}

fn wait_for(timeout: std::time::Duration, mut check: impl FnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if check() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    check()
}

/// M4: the interactive Claude login streams output, takes a pasted line on stdin, scans the token
/// from the same stream, redacts it from every event, and settles the login on exit.
#[test]
fn claude_login_streams_output_takes_stdin_and_redacts_the_token() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("typed.txt");
    let script = dir.path().join("fake-claude");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\ncase $1 in --context) shift 2;; esac\necho 'Open https://example.test/device'\nIFS= read -r typed\nprintf 'typed:%s' \"$typed\" > '{}'\necho 'token: sk-ant-oat01-live-secret-token'\n",
            marker.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let _guard = ClaudeProgramGuard::new(&script);
    let app = app();
    let outputs = std::sync::Arc::new(std::sync::Mutex::new(Vec::<serde_json::Value>::new()));
    let finished = std::sync::Arc::new(std::sync::Mutex::new(Vec::<serde_json::Value>::new()));
    let other_outputs = std::sync::Arc::new(std::sync::Mutex::new(Vec::<serde_json::Value>::new()));
    let other_finished =
        std::sync::Arc::new(std::sync::Mutex::new(Vec::<serde_json::Value>::new()));
    tauri::WebviewWindowBuilder::new(&app, "other", Default::default())
        .build()
        .unwrap();
    let main_window = app.get_webview_window("main").unwrap();
    let other_window = app.get_webview_window("other").unwrap();
    {
        let out_sink = outputs.clone();
        main_window.listen("server:login-output", move |e| {
            out_sink
                .lock()
                .unwrap()
                .push(serde_json::from_str(e.payload()).unwrap());
        });
        let fin_sink = finished.clone();
        main_window.listen("server:login-finished", move |e| {
            fin_sink
                .lock()
                .unwrap()
                .push(serde_json::from_str(e.payload()).unwrap());
        });
        let out_sink = other_outputs.clone();
        other_window.listen("server:login-output", move |e| {
            out_sink
                .lock()
                .unwrap()
                .push(serde_json::from_str(e.payload()).unwrap());
        });
        let fin_sink = other_finished.clone();
        other_window.listen("server:login-finished", move |e| {
            fin_sink
                .lock()
                .unwrap()
                .push(serde_json::from_str(e.payload()).unwrap());
        });
    }
    let login_id = call(
        &app,
        "server_login_start",
        json!({"id": "host-missing", "backend": "claude"}),
    )
    .unwrap();
    let login_id = login_id.as_str().unwrap().to_string();
    assert!(
        wait_for(std::time::Duration::from_secs(5), || {
            outputs.lock().unwrap().iter().any(|v| {
                v["text"]
                    .as_str()
                    .is_some_and(|t| t.contains("Open https://example.test/device"))
            })
        }),
        "the URL line streamed to the dialog"
    );
    call(
        &app,
        "server_login_input",
        json!({"loginId": login_id, "line": "code-1234"}),
    )
    .unwrap();
    assert!(
        wait_for(std::time::Duration::from_secs(5), || {
            !finished.lock().unwrap().is_empty()
        }),
        "the login finished"
    );
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "typed:code-1234");
    let text: String = outputs
        .lock()
        .unwrap()
        .iter()
        .filter_map(|v| v["text"].as_str())
        .collect::<Vec<_>>()
        .join("");
    assert!(
        !text.contains("sk-ant-oat01-live-secret-token") && !text.contains("sk-ant-"),
        "the token never appears in streamed output: {text}"
    );
    assert!(text.contains("[redacted]"), "{text}");
    let finished = finished.lock().unwrap().clone();
    let ev = &finished[0];
    assert_eq!(ev["loginId"], login_id);
    assert_eq!(ev["backend"], "claude");
    assert_eq!(ev["ok"], false);
    let err = ev["error"].as_str().unwrap();
    assert!(
        !err.contains("no sk-ant- login token was produced"),
        "the token was captured and forwarded: {err}"
    );
    assert!(!err.contains("sk-ant-oat01-live-secret-token"), "{err}");
    assert!(
        other_outputs.lock().unwrap().is_empty(),
        "login output goes only to the starting window"
    );
    assert!(
        other_finished.lock().unwrap().is_empty(),
        "login finish goes only to the starting window"
    );
}

/// M4: Stop kills the running child immediately (and the child's whole group); its exit emits the
/// stopped finish event and never leaves a process behind.
#[test]
fn claude_login_stop_kills_the_child_at_once() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("child.pid");
    let script = dir.path().join("fake-claude");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\ncase $1 in --context) shift 2;; esac\necho 'Open https://example.test/device'\necho $$ > '{}'\nsleep 30\n",
            pid_file.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let _guard = ClaudeProgramGuard::new(&script);
    let app = app();
    let finished = std::sync::Arc::new(std::sync::Mutex::new(Vec::<serde_json::Value>::new()));
    let main_window = app.get_webview_window("main").unwrap();
    let fin_sink = finished.clone();
    main_window.listen("server:login-finished", move |e| {
        fin_sink
            .lock()
            .unwrap()
            .push(serde_json::from_str(e.payload()).unwrap());
    });
    let login_id = call(
        &app,
        "server_login_start",
        json!({"id": "host-missing", "backend": "claude"}),
    )
    .unwrap();
    let login_id = login_id.as_str().unwrap().to_string();
    assert!(wait_for(std::time::Duration::from_secs(5), || {
        std::fs::read_to_string(&pid_file)
            .ok()
            .is_some_and(|s| !s.trim().is_empty())
    }));
    let pid: i32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    call(&app, "server_login_stop", json!({"loginId": login_id})).unwrap();
    assert!(
        wait_for(std::time::Duration::from_secs(5), || {
            !finished.lock().unwrap().is_empty()
        }),
        "the stopped login reported its finish"
    );
    assert_eq!(
        finished.lock().unwrap()[0]["error"],
        "the login was stopped"
    );
    assert!(
        wait_for(std::time::Duration::from_secs(2), || {
            // SAFETY: signal 0 only probes whether the pid still exists.
            (unsafe { libc::kill(pid, 0) }) != 0
        }),
        "the login child is dead"
    );
}

/// M4: OpenCode's non-interactive export keeps using `server_forward_login`; the interactive
/// streaming command refuses other backends.
#[test]
fn login_start_refuses_non_claude_backends() {
    let _guard = app_lock();
    let app = app();
    let err = call(
        &app,
        "server_login_start",
        json!({"id": "host-1", "backend": "opencode"}),
    )
    .unwrap_err();
    assert!(err.contains("OpenCode"), "{err}");
    let err = call(
        &app,
        "server_login_start",
        json!({"id": "host-1", "backend": "other"}),
    )
    .unwrap_err();
    assert!(err.contains("unknown backend"), "{err}");
}

/// A6: the host stores the paired device before it writes `PairIssued`, so a host that closes
/// right after `PairIssued` must still leave the desktop paired with the token stored.
#[test]
fn pairing_stores_the_host_and_token_even_if_the_host_closes_after_pair_issued() {
    let _g = app_lock();
    let app = app();
    let host_dir = tempfile::tempdir().unwrap();
    let identity = {
        let _g = crate::device::lock_globals();
        crate::device::identity_pinned(host_dir.path()).unwrap();
        crate::control::identity::load_or_create(host_dir.path()).unwrap()
    };
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let pin = identity.pin.clone();
    let config = crate::control::tls::server_config(&identity.cert_der, &identity.key_der).unwrap();
    let token = "a".repeat(64);
    let token_for_wire = token.clone();
    let server = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            let (stream, _) = listener.accept().await.unwrap();
            let acceptor = tokio_rustls::TlsAcceptor::from(config);
            let mut tls = acceptor.accept(stream).await.unwrap();
            let frame = crate::control::protocol::read_frame(
                &mut tls,
                crate::control::MAX_CONTROL_FRAME_BYTES,
            )
            .await
            .unwrap()
            .unwrap();
            assert!(matches!(
                frame,
                crate::control::protocol::ControlFrame::Hello(_)
            ));
            crate::control::protocol::write_frame(
                &mut tls,
                &crate::control::protocol::ControlFrame::PairIssued(
                    crate::control::protocol::PairIssued {
                        token: token_for_wire,
                        device_id: "host-device-1".into(),
                    },
                ),
            )
            .await
            .unwrap();
            // drop immediately: no host.info answer
        })
    });
    let stored = call(
        &app,
        "server_pair",
        json!({
            "name": "Studio",
            "address": addr,
            "pin": pin,
            "hostId": "host-id-1",
            "code": "PAIRCODE12345678"
        }),
    )
    .unwrap();
    server.join().unwrap();
    assert_eq!(stored["id"], "host-id-1");
    assert_eq!(stored["hostId"], "host-id-1");
    assert_eq!(stored["deviceId"], "host-device-1");
    let listed = call(&app, "server_hosts_list", json!({})).unwrap();
    assert_eq!(listed.as_array().unwrap().len(), 1);
    let data = app.path().app_data_dir().unwrap();
    let secrets = app.state::<PluginSecrets>();
    let secret = crate::features::server::store::host_secret(&secrets, "host-id-1")
        .unwrap()
        .expect("the token was stored with the host record");
    assert_eq!(secret.token, token);
    assert_eq!(secret.pin, identity.pin);
    let _ = data;
}

/// S10: a pairing record that could not be stored revokes the issued device using the desktop's
/// own device id (the id the pairing Hello authenticated with), not the host's id from PairIssued.
#[test]
fn refused_paired_record_revokes_the_orphan_device_with_the_desktop_id() {
    let dir = tempfile::tempdir().unwrap();
    let host_data = dir.path().join("host-data");
    std::fs::create_dir_all(&host_data).unwrap();
    let vault = dir.path().join("host-vault");
    std::fs::create_dir_all(&vault).unwrap();
    let (identity, issued) = {
        let _g = crate::device::lock_globals();
        crate::device::identity_pinned(&host_data).unwrap();
        let identity = crate::control::identity::load_or_create(&host_data).unwrap();
        let issued =
            crate::control::pairing::issue(&host_data, crate::features::recovery::now_ms())
                .unwrap();
        (identity, issued)
    };
    let host_identity = {
        let id = crate::spawn_identity::tests_support::identity_for_current_user(&host_data);
        crate::spawn_identity::tests_support::host_identity_dirs(&id).unwrap();
        id
    };
    let inner: std::sync::Arc<dyn crate::ipc::host::Host> = std::sync::Arc::new(DelayedHost {
        delay: std::time::Duration::ZERO,
        identity: Some(host_identity),
    });
    let server = crate::control::server::ControlServer::bind(
        "127.0.0.1:0".parse().unwrap(),
        std::sync::Arc::new(crate::control::commands::ControlHost::new(
            inner,
            host_data.clone(),
            vault.clone(),
            Vec::new(),
        )),
        crate::control::server::ServerLimits::default(),
        &identity,
    )
    .unwrap();
    let address = server.local_addr().to_string();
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
    let _g = app_lock();
    let flaky = crate::plugin_secrets::Flaky::default();
    let app = app_with_secrets(Box::new(flaky.clone()));
    let data = app.path().app_data_dir().unwrap();
    let desktop_id = crate::device::desktop_id(&data).unwrap();
    *flaky.fail.lock() = Some("keychain locked".into());
    let err = call(
        &app,
        "server_pair",
        json!({
            "name": "Studio",
            "address": address,
            "pin": identity.pin,
            "hostId": identity.host_id,
            "code": issued.code,
        }),
    )
    .unwrap_err();
    *flaky.fail.lock() = None;
    assert!(
        err.contains("host tokens") || err.contains("keychain"),
        "{err}"
    );
    assert_eq!(
        call(&app, "server_hosts_list", json!({})).unwrap(),
        json!([])
    );
    let devices = crate::control::devices::list(&host_data).unwrap();
    assert!(
        devices.is_empty(),
        "the orphan device must be revoked (desktop id {desktop_id}): {devices:?}"
    );
    let _ = tx.send(());
    join.join().unwrap();
}

/// B3: every Docker operation on a managed host passes the pinned context explicitly, including
/// Docker's `default`, so a switched current context or DOCKER_CONTEXT can never retarget Stop/
/// Remove/Delete volumes.
#[test]
fn every_docker_operation_pins_the_stored_context_including_default() {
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
    let mut rec = record_with("host-1", Some("writer-server"), Some("writer-data"));
    rec.context = Some("desk-local".into());
    store::store_host_secret(&secrets, &rec.host_id, "tok", "pin").unwrap();
    store::upsert(data.path(), rec).unwrap();
    commands::stop_host_in(data.path(), &secrets, "host-1").unwrap();
    let mut rec2 = record_with("host-2", Some("writer-server-2"), Some("writer-data"));
    rec2.context = Some("default".into());
    store::store_host_secret(&secrets, &rec2.host_id, "tok", "pin").unwrap();
    store::upsert(data.path(), rec2).unwrap();
    commands::remove_host_in(data.path(), &secrets, "host-2", true).unwrap();
    let logged = std::fs::read_to_string(&log).unwrap();
    let lines: Vec<&str> = logged.lines().collect();
    assert!(!lines.is_empty());
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("--context desk-local stop")),
        "{logged}"
    );
    for line in lines
        .iter()
        .filter(|l| l.contains("writer-server-2") || l.contains("writer-data"))
    {
        assert!(
            line.starts_with("--context default "),
            "{line:?} in {logged}"
        );
    }
}
/// S2 (decision 4): a new host with no explicit context resolves the current context's name
/// via `docker context show`, and every docker child clears ambient DOCKER_HOST/DOCKER_CONTEXT.
#[test]
fn setup_resolves_the_current_context_name_and_children_clear_docker_env() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let docker = fake_docker_in(
        dir.path(),
        "fake-docker",
        &format!(
            "#!/bin/sh\nprintf '%s|%s|%s\\n' \"$*\" \"${{DOCKER_HOST:-}}\" \"${{DOCKER_CONTEXT:-}}\" >> '{}'\ncase \"$*\" in *\"context show\"*) echo 'desk-local'; exit 0;; esac\nexit 0\n",
            log.display()
        ),
    );
    let guard = DockerOverrideGuard::new(&docker);
    let ctx = commands::resolve_current_context().unwrap();
    assert_eq!(ctx, "desk-local");
    drop(guard);
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(logged.contains("context show|"), "{logged}");
    // the ambient variables are cleared in the child
    assert!(logged.lines().all(|l| l.ends_with("||")), "{logged}");
}

/// S2 (decision 4): an old record that stored no context refuses Delete volumes instead of
/// guessing the current context; dropping the row without touching volumes still works.
#[test]
fn removing_an_old_record_without_a_context_refuses_to_delete_volumes() {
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
    let mut rec = record_with("old", Some("writer-server"), Some("writer-data"));
    rec.context = None;
    store::store_host_secret(&secrets, &rec.host_id, "tok", "pin").unwrap();
    store::upsert(data.path(), rec).unwrap();
    let err = commands::remove_host_in(data.path(), &secrets, "old", true).unwrap_err();
    assert!(err.to_string().contains("Docker context"), "{err}");
    assert!(!log.exists() || !std::fs::read_to_string(&log).unwrap().contains("volume rm"));
    assert!(store::find(data.path(), "old").unwrap().is_some());
    commands::remove_host_in(data.path(), &secrets, "old", false).unwrap();
    assert!(store::find(data.path(), "old").unwrap().is_none());
}

/// S6: an address that answers (Unauthorized) wins over a silent/refused address; a silent first
/// address only gets its share of the deadline so the second is tried; a certificate mismatch is
/// preferred over a later connect error.
#[test]
fn connect_any_stops_on_a_host_answer_and_caps_each_address_attempt() {
    use std::sync::atomic::Ordering;
    use std::time::Duration;
    let _g = crate::device::lock_globals();
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let vault = dir.path().join("vault");
    std::fs::create_dir_all(&vault).unwrap();
    let identity = {
        crate::device::identity_pinned(&data).unwrap();
        crate::control::identity::load_or_create(&data).unwrap()
    };
    let host_identity = {
        let id = crate::spawn_identity::tests_support::identity_for_current_user(&data);
        crate::spawn_identity::tests_support::host_identity_dirs(&id).unwrap();
        id
    };
    let inner: std::sync::Arc<dyn crate::ipc::host::Host> = std::sync::Arc::new(DelayedHost {
        delay: Duration::from_millis(1),
        identity: Some(host_identity),
    });
    let server = crate::control::server::ControlServer::bind(
        "127.0.0.1:0".parse().unwrap(),
        std::sync::Arc::new(crate::control::commands::ControlHost::new(
            inner,
            data.clone(),
            vault.clone(),
            Vec::new(),
        )),
        crate::control::server::ServerLimits::default(),
        &identity,
    )
    .unwrap();
    let server_addr = server.local_addr();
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
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let hello = || crate::control::protocol::Hello {
        v: crate::control::PROTOCOL_VERSION,
        device_id: "desk-1".into(),
        device_name: "Desk".into(),
        token: Some("wrong-token".into()),
        pair_code: None,
        persistent: false,
        replaced_ids: Vec::new(),
    };
    // a silent first address gets its share; the second answers Unauthorized
    let peer = StallingPeer::start();
    let started = std::time::Instant::now();
    let err = rt
        .block_on(control::connect_any(
            &[peer.addr, server_addr],
            &identity.pin,
            hello(),
            tokio::time::Instant::now() + Duration::from_secs(1),
        ))
        .unwrap_err();
    assert_eq!(
        err.code,
        crate::control::protocol::ControlErrorCode::Unauthorized,
        "expected the host answer, got {err:?} (after {:?})",
        started.elapsed()
    );
    assert!(
        peer.accepted.load(Ordering::SeqCst) > 0,
        "the silent address was tried"
    );
    // a refused address followed by the real host still returns the host's answer
    let closed = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap()
    };
    let err = rt
        .block_on(control::connect_any(
            &[closed, server_addr],
            &identity.pin,
            hello(),
            tokio::time::Instant::now() + Duration::from_secs(1),
        ))
        .unwrap_err();
    assert_eq!(
        err.code,
        crate::control::protocol::ControlErrorCode::Unauthorized,
        "{err:?}"
    );
    let _ = tx.send(());
    join.join().unwrap();
}

#[test]
fn desktop_ownership_request_from_host_hands_off_and_refuses_foreign_chats() {
    use super::connection::AskHandler;
    let _g = app_lock();
    let dir = tempfile::tempdir().unwrap();
    let vault = dir.path().join("vault");
    std::fs::create_dir_all(vault.join("Projects/Demo")).unwrap();
    let vault = vault.canonicalize().unwrap();
    let appdata = dir.path().join("appdata");
    std::fs::create_dir_all(&appdata).unwrap();
    let mut context = test_context();
    context.config_mut().app.app_directories_override =
        Some(tauri::utils::config::AppDirectoriesOverride::Root(appdata));
    let mut app = mock_builder()
        .setup(|app| {
            app.manage(PluginSecrets::new(Box::new(MemoryBackend::default())));
            app.manage(crate::state::AppState::new());
            Ok(())
        })
        .build(context)
        .unwrap();
    #[allow(deprecated)]
    app.run_iteration(|_, _| {});
    with_main_window(&app);
    {
        let state = app.state::<crate::state::AppState>();
        let ws = state.get_or_create("main");
        *ws.workspace_root.write() = Some(vault.clone());
    }
    let data = app.path().app_data_dir().unwrap();
    let device = crate::device::desktop_id(&data).unwrap();
    let note = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/agent-chat-notes/basic.md"),
    )
    .unwrap();
    let fixed = note.replace(
        &crate::agent::chat_store::meta_from_text(&note)
            .unwrap()
            .unwrap()
            .chat_id,
        "11111111-1111-4111-8111-111111111111",
    );
    let chat_id = "11111111-1111-4111-8111-111111111111";
    crate::agent::chat_store::save(&vault, chat_id, &fixed, None).unwrap();
    crate::agent::chat_store::claim_if_unowned(
        &vault,
        chat_id,
        &device,
        1000,
        &crate::agent::chat_store::Quiet,
    )
    .unwrap();

    let asker = connections::DesktopAsk {
        app: app.handle().clone(),
        expected_device_id: "host-device-1".into(),
    };
    let before_handoff = std::fs::read(chat_note_path_for_tests(&vault, chat_id)).unwrap();
    let mismatch = AskHandler::answer(
        &asker,
        "ownership.request",
        json!({
            "chatId": chat_id,
            "hostDeviceId": "other-host-device",
            "requester": "host"
        }),
    )
    .unwrap();
    assert_eq!(mismatch["accepted"], false, "{mismatch}");
    assert_eq!(
        std::fs::read(chat_note_path_for_tests(&vault, chat_id)).unwrap(),
        before_handoff,
        "a mismatched hostDeviceId leaves the note untouched"
    );
    let reply = AskHandler::answer(
        &asker,
        "ownership.request",
        json!({
            "chatId": chat_id,
            "hostDeviceId": "host-device-1",
            "requester": "host"
        }),
    )
    .unwrap();
    assert_eq!(reply["accepted"], true);
    assert_eq!(reply["epoch"], 2);
    let markdown = reply["markdown"].as_str().unwrap();
    assert!(markdown.contains("<!-- writer:handoff "));
    let meta = crate::agent::chat_store::meta_from_text(markdown)
        .unwrap()
        .unwrap();
    assert_eq!(meta.owner.as_deref(), Some("host-device-1"));
    assert_eq!(meta.owner_epoch, Some(2));
    // the local note was adopted (owner keys written with own-write marks)
    let (disk_summary, _) = crate::agent::chat_store::load(&vault, chat_id).unwrap();
    assert_eq!(disk_summary.owner.as_deref(), Some("host-device-1"));

    // a chat owned by another device is refused and left untouched
    let other_id = "22222222-2222-4222-8222-222222222222";
    let other = fixed.replace(chat_id, other_id);
    crate::agent::chat_store::save(&vault, other_id, &other, None).unwrap();
    crate::agent::chat_store::claim_if_unowned(
        &vault,
        other_id,
        "other-device",
        1000,
        &crate::agent::chat_store::Quiet,
    )
    .unwrap();
    let before = std::fs::read(chat_note_path_for_tests(&vault, other_id)).unwrap();
    let refused = AskHandler::answer(
        &asker,
        "ownership.request",
        json!({
            "chatId": other_id,
            "hostDeviceId": "host-device-1",
            "requester": "host"
        }),
    )
    .unwrap();
    assert_eq!(refused["accepted"], false);
    assert!(refused["reason"].as_str().unwrap().contains("not owned"));
    assert_eq!(
        std::fs::read(chat_note_path_for_tests(&vault, other_id)).unwrap(),
        before
    );
    assert!(AskHandler::answer(
        &asker,
        "ownership.request",
        json!({"chatId": chat_id, "hostDeviceId": "h", "requester": "other"})
    )
    .is_err());
    assert!(AskHandler::answer(&asker, "something.else", json!({})).is_err());

    // a request past its host deadline refuses before summarizing or writing ownership
    let expired_id = "33333333-3333-4333-8333-333333333333";
    let expired = fixed.replace(chat_id, expired_id);
    crate::agent::chat_store::save(&vault, expired_id, &expired, None).unwrap();
    crate::agent::chat_store::claim_if_unowned(
        &vault,
        expired_id,
        &device,
        1000,
        &crate::agent::chat_store::Quiet,
    )
    .unwrap();
    let before = std::fs::read(chat_note_path_for_tests(&vault, expired_id)).unwrap();
    let deadline = crate::features::recovery::now_ms() + 30;
    std::thread::sleep(std::time::Duration::from_millis(50));
    let refused = AskHandler::answer(
        &asker,
        "ownership.request",
        json!({
            "chatId": expired_id,
            "hostDeviceId": "host-device-1",
            "requester": "host",
            "deadlineMs": deadline
        }),
    )
    .unwrap();
    assert_eq!(refused["accepted"], false, "{refused}");
    assert!(
        refused["reason"].as_str().unwrap().contains("expired"),
        "{refused}"
    );
    assert_eq!(
        std::fs::read(chat_note_path_for_tests(&vault, expired_id)).unwrap(),
        before,
        "an expired request leaves the note unchanged"
    );
}

fn chat_note_path_for_tests(root: &Path, chat_id: &str) -> std::path::PathBuf {
    crate::agent::chat_store::find(root, chat_id)
        .unwrap()
        .unwrap()
}

#[test]
fn desktop_handoff_closes_the_session_only_when_the_handoff_succeeded() {
    use crate::agent::events::{
        AgentMemory, AgentPermissionMode, AgentSettings, StartSessionRequest,
    };
    use crate::agent::ports::InjectAgentsMd;
    use crate::agent::session::{AgentSessions, SessionOrigin, StartParams, Timing};
    use std::sync::Arc;
    let _g = app_lock();
    let dir = tempfile::tempdir().unwrap();
    let vault = dir.path().join("vault");
    std::fs::create_dir_all(vault.join("Projects/Demo")).unwrap();
    let vault = vault.canonicalize().unwrap();
    let appdata = dir.path().join("appdata");
    std::fs::create_dir_all(&appdata).unwrap();
    let mut context = test_context();
    context.config_mut().app.app_directories_override =
        Some(tauri::utils::config::AppDirectoriesOverride::Root(appdata));
    let mut app = mock_builder()
        .setup(|app| {
            app.manage(PluginSecrets::new(Box::new(MemoryBackend::default())));
            app.manage(crate::state::AppState::new());
            Ok(())
        })
        .build(context)
        .unwrap();
    #[allow(deprecated)]
    app.run_iteration(|_, _| {});
    with_main_window(&app);
    {
        let state = app.state::<crate::state::AppState>();
        let ws = state.get_or_create("main");
        *ws.workspace_root.write() = Some(vault.clone());
    }
    let data = app.path().app_data_dir().unwrap();
    let device = crate::device::desktop_id(&data).unwrap();
    let note = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/agent-chat-notes/basic.md"),
    )
    .unwrap();
    let chat_id = "11111111-1111-4111-8111-111111111111";
    let fixed = note.replace(
        &crate::agent::chat_store::meta_from_text(&note)
            .unwrap()
            .unwrap()
            .chat_id,
        chat_id,
    );
    crate::agent::chat_store::save(&vault, chat_id, &fixed, None).unwrap();
    crate::agent::chat_store::claim_if_unowned(
        &vault,
        chat_id,
        &device,
        1_000,
        &crate::agent::chat_store::Quiet,
    )
    .unwrap();
    let sessions = Arc::new(AgentSessions::with_timing(Timing::default()));
    let settings = AgentSettings {
        binary_path: Some("/nonexistent-writer-claude".into()),
        model: None,
        effort: None,
        permission_mode: AgentPermissionMode::Manual,
        allowed_tools: Vec::new(),
        disallowed_tools: Vec::new(),
        orchestrate: false,
        show_thinking: false,
        memory: AgentMemory::Default,
        auto_reload: false,
        tier_models: Default::default(),
    };
    let sink: crate::agent::session::Sink = Arc::new(|_| {});
    sessions
        .start(StartParams {
            label: "main".into(),
            root: vault.clone(),
            request: StartSessionRequest {
                chat_id: chat_id.into(),
                project_path: None,
                resume_session_id: None,
                settings,
                append_system_prompt: None,
                backend: None,
            },
            inject_agents_md: InjectAgentsMd::Auto,
            cli_dir: None,
            skills_bundle: None,
            user_skills: None,
            denied_skills: Vec::new(),
            sources: None,
            sink,
            origin: SessionOrigin::Desktop,
            note_exists: None,
        })
        .unwrap();
    assert!(!sessions.by_chat(chat_id).unwrap().is_terminal());
    // a failing handoff (wrong owner) leaves the desktop session open
    let other_id = "22222222-2222-4222-8222-222222222222";
    let other = fixed.replace(chat_id, other_id);
    crate::agent::chat_store::save(&vault, other_id, &other, None).unwrap();
    crate::agent::chat_store::claim_if_unowned(
        &vault,
        other_id,
        "other-device",
        1_000,
        &crate::agent::chat_store::Quiet,
    )
    .unwrap();
    let err = connections::desktop_handoff_to_host_with(
        &app.handle().clone(),
        other_id,
        "host-1",
        Some(Arc::clone(&sessions)),
    )
    .unwrap_err();
    assert!(err.contains("not owned"), "{err}");
    assert!(
        sessions.by_chat(chat_id).is_some(),
        "session left open after the failed handoff"
    );
    // a successful handoff closes it
    connections::desktop_handoff_to_host_with(
        &app.handle().clone(),
        chat_id,
        "host-1",
        Some(Arc::clone(&sessions)),
    )
    .unwrap();
    assert!(
        sessions.by_chat(chat_id).is_none_or(|s| s.is_terminal()),
        "session closed after the successful handoff"
    );
    sessions.stop();
}

#[test]
fn move_chat_to_host_offline_returns_without_waiting_the_call_timeout() {
    let _g = app_lock();
    let dir = tempfile::tempdir().unwrap();
    let vault = dir.path().join("vault");
    std::fs::create_dir_all(vault.join("Projects/Demo")).unwrap();
    let vault = vault.canonicalize().unwrap();
    let appdata = dir.path().join("appdata");
    std::fs::create_dir_all(&appdata).unwrap();
    let mut context = test_context();
    context.config_mut().app.app_directories_override = Some(
        tauri::utils::config::AppDirectoriesOverride::Root(appdata.clone()),
    );
    let settings = crate::features::tests::settings_with(&appdata, &[]);
    let mut app = mock_builder()
        .setup(move |app| {
            app.manage(PluginSecrets::new(Box::new(MemoryBackend::default())));
            app.manage(crate::state::AppState::new());
            install_features(app.handle(), vec![&Server], &settings);
            Ok(())
        })
        .build(context)
        .unwrap();
    #[allow(deprecated)]
    app.run_iteration(|_, _| {});
    with_main_window(&app);
    {
        let state = app.state::<crate::state::AppState>();
        let ws = state.get_or_create("main");
        *ws.workspace_root.write() = Some(vault.clone());
    }
    let data = app.path().app_data_dir().unwrap();
    let device = crate::device::desktop_id(&data).unwrap();
    let note = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/agent-chat-notes/basic.md"),
    )
    .unwrap();
    let chat_id = "11111111-1111-4111-8111-111111111111";
    let fixed = note.replace(
        &crate::agent::chat_store::meta_from_text(&note)
            .unwrap()
            .unwrap()
            .chat_id,
        chat_id,
    );
    crate::agent::chat_store::save(&vault, chat_id, &fixed, None).unwrap();
    crate::agent::chat_store::claim_if_unowned(
        &vault,
        chat_id,
        &device,
        1_000,
        &crate::agent::chat_store::Quiet,
    )
    .unwrap();
    // an unreachable address: the connection attempts fail while the move must not wait 20 s
    let closed = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap()
    };
    call(
        &app,
        "server_host_add",
        json!({
            "host": {
                "id": "h1",
                "name": "Offline",
                "address": closed.to_string(),
                "hostId": "host-1",
                "deviceId": "host-device"
            },
            "token": "tok",
            "pin": "pin"
        }),
    )
    .unwrap();
    let began = std::time::Instant::now();
    let moved = call(
        &app,
        "server_move_chat_to_host",
        json!({ "hostId": "h1", "chatId": chat_id }),
    )
    .unwrap();
    assert!(
        began.elapsed() < std::time::Duration::from_secs(4),
        "{:?}",
        began.elapsed()
    );
    assert!(moved["markdown"]
        .as_str()
        .unwrap()
        .contains("writer-chat-owner"));
    let (summary, _) = crate::agent::chat_store::load(&vault, chat_id).unwrap();
    assert_eq!(summary.owner.as_deref(), Some("host-device"));
    if let Some(registry) = crate::features::state_of::<
        tauri::test::MockRuntime,
        connections::ConnectionRegistry,
    >(app.handle(), "server")
    {
        registry.stop_all();
    }
}

#[test]
fn handoff_accepts_a_chat_owned_by_a_replaced_device_id() {
    use crate::agent::chat_store;
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let dir = tempfile::tempdir().unwrap();
    let vault = dir.path().join("vault");
    std::fs::create_dir_all(vault.join("Projects/Demo")).unwrap();
    let vault = vault.canonicalize().unwrap();
    let appdata = dir.path().join("appdata");
    std::fs::create_dir_all(&appdata).unwrap();
    let old_id = "11111111-1111-4111-8111-111111111111";
    let other_host = format!(
        "other-host-{}",
        crate::device::hostname().unwrap_or_default()
    );
    std::fs::write(
        appdata.join(crate::device::ID_FILE),
        format!("{old_id}\n{other_host}\n"),
    )
    .unwrap();
    let mut context = test_context();
    context.config_mut().app.app_directories_override = Some(
        tauri::utils::config::AppDirectoriesOverride::Root(appdata.clone()),
    );
    let settings = crate::features::tests::settings_with(&appdata, &[]);
    let mut app = mock_builder()
        .setup(move |app| {
            app.manage(PluginSecrets::new(Box::new(MemoryBackend::default())));
            app.manage(crate::state::AppState::new());
            install_features(app.handle(), vec![&Server], &settings);
            Ok(())
        })
        .build(context)
        .unwrap();
    #[allow(deprecated)]
    app.run_iteration(|_, _| {});
    with_main_window(&app);
    {
        let state = app.state::<crate::state::AppState>();
        let ws = state.get_or_create("main");
        *ws.workspace_root.write() = Some(vault.clone());
    }
    let current = crate::device::desktop_id(&appdata).unwrap();
    assert_ne!(current, old_id);
    assert_eq!(
        crate::device::existing_identity(&appdata).unwrap().previous,
        vec![old_id.to_string()]
    );
    let note = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/agent-chat-notes/basic.md"),
    )
    .unwrap();
    let chat_id = "22222222-2222-4222-8222-222222222222";
    let fixed = note.replace(
        &chat_store::meta_from_text(&note).unwrap().unwrap().chat_id,
        chat_id,
    );
    chat_store::save(&vault, chat_id, &fixed, None).unwrap();
    chat_store::claim_if_unowned(&vault, chat_id, old_id, 1_000, &chat_store::Quiet).unwrap();
    assert_eq!(
        call(&app, "server_can_move_chat", json!({"owner": old_id})).unwrap(),
        true,
        "the history list offers Move to server for a replaced-id chat"
    );
    let outcome =
        connections::desktop_handoff_to_host_with(&app.handle().clone(), chat_id, "host-1", None)
            .unwrap();
    assert_eq!(outcome.epoch, 2);
    let (summary, md) = chat_store::load(&vault, chat_id).unwrap();
    assert_eq!(summary.owner.as_deref(), Some("host-1"));
    assert_eq!(summary.owner_epoch, Some(2));
    assert!(md.contains("<!-- writer:handoff "), "{md}");
    assert!(md.contains(&format!("\"from\":\"{old_id}\"")), "{md}");

    // a connection opened before the host name changed takes it back for the id it had then
    let at_host = chat_store::meta_from_text(&md).unwrap().unwrap();
    let (back, epoch) = chat_store::handoff(
        &vault,
        chat_id,
        &chat_store::ExpectedWriter::from_meta(&at_host),
        old_id,
        chat_store::handoff_comment(&md).unwrap(),
        9_000,
        &chat_store::Quiet,
    )
    .unwrap();
    let path = chat_store::find(&vault, chat_id).unwrap().unwrap();
    std::fs::write(&path, &md).unwrap();
    let adopted = chat_store::adopt_owned_handoff(
        &vault,
        chat_id,
        &current,
        &back,
        epoch,
        &chat_store::Quiet,
    )
    .unwrap();
    assert_eq!(adopted.owner_epoch, Some(3));
    assert_eq!(chat_store::load(&vault, chat_id).unwrap().1, back);
}

// ----- server mode fix round 9: persistent address update and take without an open tab -----

struct ControlStub {
    addr: std::net::SocketAddr,
    subscribes: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    calls: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    call_args: std::sync::Arc<std::sync::Mutex<Vec<(String, serde_json::Value)>>>,
    hellos: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl ControlStub {
    fn start(
        identity: &crate::control::identity::ControlIdentity,
        take_reply: Option<crate::control::protocol::OwnershipTakeReply>,
    ) -> Self {
        Self::start_losing(identity, take_reply, 0)
    }

    /// [`Self::start`], closing the connection instead of answering the first `lost` takes.
    fn start_losing(
        identity: &crate::control::identity::ControlIdentity,
        take_reply: Option<crate::control::protocol::OwnershipTakeReply>,
        mut lost: usize,
    ) -> Self {
        use std::sync::atomic::{AtomicBool, Ordering};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let config =
            crate::control::tls::server_config(&identity.cert_der, &identity.key_der).unwrap();
        let host_id = identity.host_id.clone();
        let subscribes = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let call_args = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let hellos = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let subs_thread = std::sync::Arc::clone(&subscribes);
        let calls_thread = std::sync::Arc::clone(&calls);
        let call_args_thread = std::sync::Arc::clone(&call_args);
        let hellos_thread = std::sync::Arc::clone(&hellos);
        let stop_thread = std::sync::Arc::clone(&stop);
        let join = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                let acceptor = tokio_rustls::TlsAcceptor::from(config);
                while !stop_thread.load(Ordering::SeqCst) {
                    let accepted = tokio::time::timeout(
                        std::time::Duration::from_millis(50),
                        listener.accept(),
                    )
                    .await;
                    let Ok(Ok((stream, _))) = accepted else {
                        continue;
                    };
                    let Ok(Ok(tls)) = tokio::time::timeout(
                        std::time::Duration::from_secs(2),
                        acceptor.accept(stream),
                    )
                    .await
                    else {
                        continue;
                    };
                    let (mut reader, mut writer) = tokio::io::split(tls);
                    let first = match crate::control::protocol::read_frame(
                        &mut reader,
                        crate::control::MAX_CONTROL_FRAME_BYTES,
                    )
                    .await
                    {
                        Ok(Some(frame)) => frame,
                        _ => continue,
                    };
                    match first {
                        crate::control::protocol::ControlFrame::Hello(hello) => {
                            hellos_thread
                                .lock()
                                .unwrap()
                                .push(hello.token.unwrap_or_default());
                        }
                        _ => continue,
                    }
                    let welcome = crate::control::protocol::ControlFrame::Welcome(
                        crate::control::protocol::Welcome {
                            v: crate::control::PROTOCOL_VERSION,
                            host_id: host_id.clone(),
                            host_name: "Stub".into(),
                            host_version: "1".into(),
                            device_id: "host-device".into(),
                            paired: true,
                        },
                    );
                    if crate::control::protocol::write_frame(&mut writer, &welcome)
                        .await
                        .is_err()
                    {
                        continue;
                    }
                    loop {
                        if stop_thread.load(Ordering::SeqCst) {
                            break;
                        }
                        let frame = match tokio::time::timeout(
                            std::time::Duration::from_millis(100),
                            crate::control::protocol::read_frame(
                                &mut reader,
                                crate::control::MAX_CONTROL_FRAME_BYTES,
                            ),
                        )
                        .await
                        {
                            Err(_) => continue,
                            Ok(Err(_)) | Ok(Ok(None)) => break,
                            Ok(Ok(Some(frame))) => frame,
                        };
                        match frame {
                            crate::control::protocol::ControlFrame::Subscribe(
                                crate::control::protocol::Subscribe { id, topic, args },
                            ) => {
                                if topic != "follow" {
                                    continue;
                                }
                                let parsed: crate::control::protocol::FollowSubscribeArgs =
                                    crate::ipc::protocol::from_value(args).unwrap();
                                subs_thread.lock().unwrap().push(parsed.chat_id.clone());
                                let snapshot = crate::ipc::protocol::to_wire(&serde_json::json!({
                                    "chatId": parsed.chat_id,
                                    "ownerDeviceId": "host-device",
                                    "ownerEpoch": 1,
                                    "state": "idle",
                                    "afterSeq": 0,
                                    "events": [],
                                    "resync": false
                                }))
                                .unwrap();
                                let _ = crate::control::protocol::write_frame(
                                    &mut writer,
                                    &crate::control::protocol::ControlFrame::Subscribed(
                                        crate::control::protocol::Subscribed { id, snapshot },
                                    ),
                                )
                                .await;
                            }
                            crate::control::protocol::ControlFrame::Call(
                                crate::control::protocol::Call { id, cmd, args },
                            ) => {
                                calls_thread.lock().unwrap().push(cmd.clone());
                                call_args_thread.lock().unwrap().push((
                                    cmd.clone(),
                                    crate::ipc::protocol::value_to_json(&args)
                                        .unwrap_or(serde_json::Value::Null),
                                ));
                                if cmd == "ownership.take" && lost > 0 {
                                    lost -= 1;
                                    break;
                                }
                                let outcome = if cmd == "ownership.take" {
                                    match &take_reply {
                                        Some(reply) => crate::ipc::protocol::to_wire(reply)
                                            .map_err(crate::control::protocol::ControlError::from),
                                        None => Err(
                                            crate::control::protocol::ControlError::bad_request(
                                                "no take reply",
                                            ),
                                        ),
                                    }
                                } else {
                                    Ok(rmpv::Value::Map(Vec::new()))
                                };
                                let _ = crate::control::protocol::write_frame(
                                    &mut writer,
                                    &crate::control::protocol::ControlFrame::Reply(
                                        crate::control::protocol::Reply {
                                            id,
                                            to: crate::control::protocol::ReplyTo::Call,
                                            outcome,
                                        },
                                    ),
                                )
                                .await;
                            }
                            crate::control::protocol::ControlFrame::Ping(
                                crate::control::protocol::Ping { nonce },
                            ) => {
                                let _ = crate::control::protocol::write_frame(
                                    &mut writer,
                                    &crate::control::protocol::ControlFrame::Pong(
                                        crate::control::protocol::Pong { nonce },
                                    ),
                                )
                                .await;
                            }
                            _ => {}
                        }
                    }
                }
            });
        });
        Self {
            addr,
            subscribes,
            calls,
            call_args,
            hellos,
            stop,
            join: Some(join),
        }
    }
}

impl Drop for ControlStub {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn server_registry(
    app: &tauri::App<MockRuntime>,
) -> Option<std::sync::Arc<connections::ConnectionRegistry>> {
    crate::features::state_of::<tauri::test::MockRuntime, connections::ConnectionRegistry>(
        app.handle(),
        "server",
    )
}

fn stub_identity(dir: &Path) -> crate::control::identity::ControlIdentity {
    crate::device::identity_pinned(dir).unwrap();
    crate::control::identity::load_or_create(dir).unwrap()
}

#[test]
fn updating_a_host_address_restarts_the_persistent_connection() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let app = server_app();
    let data = app.path().app_data_dir().unwrap();
    let device = crate::device::desktop_id(&data).unwrap();
    let vault_dir = tempfile::tempdir().unwrap();
    let root = vault_dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("Projects/Demo")).unwrap();
    {
        let state = app.state::<crate::state::AppState>();
        let ws = state.get_or_create("main");
        *ws.workspace_root.write() = Some(root.clone());
    }
    let note = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/agent-chat-notes/basic.md"),
    )
    .unwrap();
    let chat_id = "44444444-4444-4444-8444-444444444444";
    let fixed = note.replace(
        &crate::agent::chat_store::meta_from_text(&note)
            .unwrap()
            .unwrap()
            .chat_id,
        chat_id,
    );
    crate::agent::chat_store::save(&root, chat_id, &fixed, None).unwrap();
    crate::agent::chat_store::claim_if_unowned(
        &root,
        chat_id,
        &device,
        1000,
        &crate::agent::chat_store::Quiet,
    )
    .unwrap();
    let host_dir = tempfile::tempdir().unwrap();
    let identity = stub_identity(host_dir.path());
    let old_addr = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().to_string()
    };
    call(
        &app,
        "server_host_add",
        json!({
            "host": {
                "id": "host-1",
                "name": "Studio",
                "address": old_addr,
                "hostId": identity.host_id,
                "deviceId": "host-device"
            },
            "token": "tok",
            "pin": identity.pin
        }),
    )
    .unwrap();
    // Move to server creates the persistent client entry at the old address (offline)
    call(
        &app,
        "server_move_chat_to_host",
        json!({ "hostId": "host-1", "chatId": chat_id }),
    )
    .unwrap();
    let registry = server_registry(&app).expect("server registry");
    assert!(registry.get("host-1").is_some());
    let stub = ControlStub::start(&identity, None);
    let updated = call(
        &app,
        "server_host_update",
        json!({"id": "host-1", "patch": {"address": stub.addr.to_string()}}),
    )
    .unwrap();
    assert_eq!(updated["address"], stub.addr.to_string());
    assert!(
        registry.get("host-1").is_none(),
        "the old persistent client is dropped on an address change"
    );
    let reply = call(
        &app,
        "server_follow_subscribe",
        json!({"hostId": "host-1", "chatId": chat_id, "afterSeq": null}),
    )
    .unwrap();
    assert_eq!(reply["snapshot"]["chatId"], chat_id);
    assert!(
        stub.subscribes
            .lock()
            .unwrap()
            .iter()
            .any(|chat| chat == chat_id),
        "the next subscribe connected to the updated address"
    );
    registry.stop_all();
}

#[test]
fn move_chat_to_host_delivers_ownership_give_on_a_fresh_connection() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let app = server_app();
    let data = app.path().app_data_dir().unwrap();
    let device = crate::device::desktop_id(&data).unwrap();
    let vault_dir = tempfile::tempdir().unwrap();
    let root = vault_dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("Projects/Demo")).unwrap();
    {
        let state = app.state::<crate::state::AppState>();
        let ws = state.get_or_create("main");
        *ws.workspace_root.write() = Some(root.clone());
    }
    let note = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/agent-chat-notes/basic.md"),
    )
    .unwrap();
    let chat_id = "66666666-6666-4666-8666-666666666666";
    let fixed = note.replace(
        &crate::agent::chat_store::meta_from_text(&note)
            .unwrap()
            .unwrap()
            .chat_id,
        chat_id,
    );
    crate::agent::chat_store::save(&root, chat_id, &fixed, None).unwrap();
    crate::agent::chat_store::claim_if_unowned(
        &root,
        chat_id,
        &device,
        1000,
        &crate::agent::chat_store::Quiet,
    )
    .unwrap();
    let host_dir = tempfile::tempdir().unwrap();
    let identity = stub_identity(host_dir.path());
    let stub = ControlStub::start(&identity, None);
    call(
        &app,
        "server_host_add",
        json!({
            "host": {
                "id": "host-1",
                "name": "Studio",
                "address": stub.addr.to_string(),
                "hostId": identity.host_id,
                "deviceId": "host-device"
            },
            "token": "tok",
            "pin": identity.pin
        }),
    )
    .unwrap();
    let registry = server_registry(&app).expect("server registry");
    assert!(registry.get("host-1").is_none(), "no client exists yet");
    let reply = call(
        &app,
        "server_move_chat_to_host",
        json!({ "hostId": "host-1", "chatId": chat_id }),
    )
    .unwrap();
    let markdown = reply["markdown"].as_str().unwrap().to_string();
    let epoch = reply["epoch"].as_u64().unwrap();
    let call_args = stub.call_args.lock().unwrap();
    let give = call_args
        .iter()
        .find(|(cmd, _)| cmd == "ownership.give")
        .map(|(_, args)| args)
        .expect("the host received ownership.give on the fresh connection");
    assert_eq!(give["chatId"], chat_id);
    assert_eq!(give["markdown"], markdown);
    assert_eq!(give["epoch"], epoch);
    registry.stop_all();
}

#[test]
fn repairing_or_updating_a_host_invalidates_the_persistent_client() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let app = server_app();
    let host_dir = tempfile::tempdir().unwrap();
    let identity = stub_identity(host_dir.path());
    let stub = ControlStub::start(&identity, None);
    let host_id = identity.host_id.clone();
    call(
        &app,
        "server_host_add",
        json!({
            "host": {
                "id": host_id,
                "name": "Studio",
                "address": stub.addr.to_string(),
                "hostId": identity.host_id,
                "deviceId": "host-device"
            },
            "token": "tok",
            "pin": identity.pin
        }),
    )
    .unwrap();
    let registry = server_registry(&app).expect("server registry");
    let first = call(
        &app,
        "server_follow_subscribe",
        json!({"hostId": host_id, "chatId": "chat-x", "afterSeq": null}),
    )
    .unwrap();
    assert_eq!(first["snapshot"]["chatId"], "chat-x");
    let old_client = registry.get(&host_id).expect("first persistent client");
    assert_eq!(stub.hellos.lock().unwrap().as_slice(), ["tok"]);

    // re-pairing the same host id writes a fresh token through store_paired
    commands::store_paired(
        app.handle(),
        &control::Paired {
            token: "tok2".into(),
            host_device_id: "host-device".into(),
            host_id: identity.host_id.clone(),
            host_version: Some("1".into()),
        },
        "Studio".into(),
        stub.addr.to_string(),
        identity.pin.clone(),
        None,
        None,
        None,
        None,
    )
    .unwrap();
    assert!(
        registry.get(&host_id).is_none(),
        "re-pairing drops the cached client"
    );
    call(
        &app,
        "server_follow_subscribe",
        json!({"hostId": host_id, "chatId": "chat-x", "afterSeq": null}),
    )
    .unwrap();
    let second = registry.get(&host_id).expect("second persistent client");
    assert!(!std::sync::Arc::ptr_eq(&old_client, &second));
    assert_eq!(stub.hellos.lock().unwrap().as_slice(), ["tok", "tok2"]);

    // updating the same host id through server_host_add also drops the stale client
    call(
        &app,
        "server_host_add",
        json!({
            "host": {
                "id": host_id,
                "name": "Studio",
                "address": stub.addr.to_string(),
                "hostId": identity.host_id,
                "deviceId": "host-device"
            },
            "token": "tok3",
            "pin": identity.pin
        }),
    )
    .unwrap();
    assert!(registry.get(&host_id).is_none());
    call(
        &app,
        "server_follow_subscribe",
        json!({"hostId": host_id, "chatId": "chat-x", "afterSeq": null}),
    )
    .unwrap();
    let third = registry.get(&host_id).expect("third persistent client");
    assert!(!std::sync::Arc::ptr_eq(&second, &third));
    assert_eq!(
        stub.hellos.lock().unwrap().as_slice(),
        ["tok", "tok2", "tok3"]
    );
    registry.stop_all();
}

#[test]
fn ownership_take_with_no_open_chat_tab_adopts_into_the_open_vault() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let app = server_app();
    let data = app.path().app_data_dir().unwrap();
    let device = crate::device::desktop_id(&data).unwrap();
    let vault_dir = tempfile::tempdir().unwrap();
    let root = vault_dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("Projects/Demo")).unwrap();
    {
        let state = app.state::<crate::state::AppState>();
        let ws = state.get_or_create("main");
        *ws.workspace_root.write() = Some(root.clone());
    }
    let note = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/agent-chat-notes/basic.md"),
    )
    .unwrap();
    let chat_id = "55555555-5555-4555-8555-555555555555";
    let fixed = note
        .replace(
            &crate::agent::chat_store::meta_from_text(&note)
                .unwrap()
                .unwrap()
                .chat_id,
            chat_id,
        )
        .replace(
            "writer-chat-title: Plan the Q4 review",
            &format!(
                "writer-chat-title: Plan the Q4 review\nwriter-chat-owner: {device}\nwriter-chat-owner-epoch: 3\nwriter-chat-owner-at: 1000"
            ),
        );
    let host_dir = tempfile::tempdir().unwrap();
    let identity = stub_identity(host_dir.path());
    let stub = ControlStub::start(
        &identity,
        Some(crate::control::protocol::OwnershipTakeReply {
            markdown: fixed,
            epoch: 3,
        }),
    );
    call(
        &app,
        "server_host_add",
        json!({
            "host": {
                "id": "host-1",
                "name": "Studio",
                "address": stub.addr.to_string(),
                "hostId": identity.host_id,
                "deviceId": "host-device"
            },
            "token": "tok",
            "pin": identity.pin
        }),
    )
    .unwrap();
    assert!(
        crate::agent::chat_store::find(&root, chat_id)
            .unwrap()
            .is_none(),
        "the chat note is not present in the vault yet"
    );
    let reply = call(
        &app,
        "server_ownership_take",
        json!({"hostId": "host-1", "chatId": chat_id, "requestId": "req-1"}),
    )
    .unwrap();
    assert_eq!(reply["epoch"], 3);
    let (summary, _) = crate::agent::chat_store::load(&root, chat_id).unwrap();
    assert_eq!(summary.owner.as_deref(), Some(device.as_str()));
    assert_eq!(summary.owner_epoch, Some(3));
    assert!(stub
        .calls
        .lock()
        .unwrap()
        .iter()
        .any(|cmd| cmd == "ownership.take"));
    if let Some(registry) = server_registry(&app) {
        registry.stop_all();
    }
}

#[test]
fn a_take_whose_answer_was_lost_is_asked_again_and_adopted() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let app = server_app();
    let data = app.path().app_data_dir().unwrap();
    let device = crate::device::desktop_id(&data).unwrap();
    let vault_dir = tempfile::tempdir().unwrap();
    let root = vault_dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("Projects/Demo")).unwrap();
    {
        let state = app.state::<crate::state::AppState>();
        let ws = state.get_or_create("main");
        *ws.workspace_root.write() = Some(root.clone());
    }
    let note = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/agent-chat-notes/basic.md"),
    )
    .unwrap();
    let chat_id = "77777777-7777-4777-8777-777777777777";
    let fixed = note
        .replace(
            &crate::agent::chat_store::meta_from_text(&note)
                .unwrap()
                .unwrap()
                .chat_id,
            chat_id,
        )
        .replace(
            "writer-chat-title: Plan the Q4 review",
            &format!(
                "writer-chat-title: Plan the Q4 review\nwriter-chat-owner: {device}\nwriter-chat-owner-epoch: 3\nwriter-chat-owner-at: 1000"
            ),
        );
    let host_dir = tempfile::tempdir().unwrap();
    let identity = stub_identity(host_dir.path());
    let stub = ControlStub::start_losing(
        &identity,
        Some(crate::control::protocol::OwnershipTakeReply {
            markdown: fixed,
            epoch: 3,
        }),
        1,
    );
    call(
        &app,
        "server_host_add",
        json!({
            "host": {
                "id": "host-1",
                "name": "Studio",
                "address": stub.addr.to_string(),
                "hostId": identity.host_id,
                "deviceId": "host-device"
            },
            "token": "tok",
            "pin": identity.pin
        }),
    )
    .unwrap();
    assert!(
        crate::agent::chat_store::find(&root, chat_id)
            .unwrap()
            .is_none(),
        "the chat note is not present in the vault yet"
    );
    let reply = call(
        &app,
        "server_ownership_take",
        json!({"hostId": "host-1", "chatId": chat_id, "requestId": "req-1"}),
    )
    .unwrap();
    assert_eq!(reply["epoch"], 3);
    let (summary, _) = crate::agent::chat_store::load(&root, chat_id).unwrap();
    assert_eq!(summary.owner.as_deref(), Some(device.as_str()));
    assert_eq!(summary.owner_epoch, Some(3));
    let takes: Vec<_> = stub
        .call_args
        .lock()
        .unwrap()
        .iter()
        .filter(|(cmd, _)| cmd == "ownership.take")
        .map(|(_, args)| args["requestId"].clone())
        .collect();
    assert_eq!(
        takes,
        ["req-1", "req-1"],
        "asked once more, as the same take"
    );
    if let Some(registry) = server_registry(&app) {
        registry.stop_all();
    }
}
