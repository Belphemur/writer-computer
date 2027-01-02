//! The server feature's Rust glue: manifest/ACL/commands under the mock runtime, the host list
//! store round trip through the real commands, and the control client's address parsing.
use super::*;
use crate::features::ipc_tests::{request, test_context, with_main_window};
use crate::features::{install_features, Manifest};
use crate::plugin_secrets::{MemoryBackend, PluginSecrets};
use crate::test_port::CLOSED;
use crate::test_script::{write_program, Gate, HANG};
use serde_json::json;
use std::path::Path;
use tauri::test::{get_ipc_response, mock_builder, MockRuntime};
use tauri::{Listener, Manager};

fn manifest() -> Manifest {
    serde_json::from_str(include_str!("../feature.json")).unwrap()
}

/// The native dialog of a test app: yes to everything, until [`ask_in`] puts another one there.
struct Dialog(std::sync::Mutex<std::sync::Arc<dyn crate::secret_confirm::Confirm>>);

struct Yes;

impl crate::secret_confirm::Confirm for Yes {
    fn confirm(&self, _: &str, _: &str, _: &str) -> bool {
        true
    }
}

impl crate::secret_confirm::Confirm for Dialog {
    fn confirm(&self, title: &str, message: &str, yes: &str) -> bool {
        let now = self.0.lock().unwrap().clone();
        now.confirm(title, message, yes)
    }
}

fn manage_dialog(app: &tauri::App<MockRuntime>) {
    let dialog = std::sync::Arc::new(Dialog(std::sync::Mutex::new(std::sync::Arc::new(Yes))));
    app.manage(dialog.clone());
    app.manage(crate::commands::confirm::ConfirmPort(dialog));
}

fn app_with_secrets(
    backend: Box<dyn crate::plugin_secrets::SecretBackend>,
) -> tauri::App<MockRuntime> {
    let app = app_without_dialog(backend);
    manage_dialog(&app);
    app
}

fn app_without_dialog(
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

pub(super) fn app() -> tauri::App<MockRuntime> {
    app_with_secrets(Box::new(MemoryBackend::default()))
}

/// `app()` plus the managed app state the desktop adopt paths use (`AppState`).
pub(super) fn server_app() -> tauri::App<MockRuntime> {
    server_app_with(&[])
}

/// The same with other features beside it.
pub(super) fn server_app_with(
    others: &[&'static dyn crate::features::Feature],
) -> tauri::App<MockRuntime> {
    let features = [others, &[&Server]].concat();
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
            install_features(app.handle(), features, &settings);
            Ok(())
        })
        .build(context)
        .expect("the app builds");
    #[allow(deprecated)]
    app.run_iteration(|_, _| {});
    with_main_window(&app);
    app.manage(dir);
    manage_dialog(&app);
    app
}

/// `{host, token, pin}` stored as a pairing stores it, with the user's answer when it takes a known
/// server's place.
fn save_host_in(
    app: &tauri::AppHandle<MockRuntime>,
    args: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let host: store::HostRecord =
        serde_json::from_value(args["host"].clone()).map_err(|e| e.to_string())?;
    let secret = args["token"].as_str().zip(args["pin"].as_str());
    let pin = secret.map(|(_, pin)| pin);
    let (stop, agreed) = Default::default();
    let agreed =
        commands::agreed_identity(app, &host, pin, &stop, &agreed).map_err(|e| e.to_string())?;
    let saved = commands::save_host(app, host, secret, agreed.as_ref())?;
    Ok(serde_json::to_value(saved).unwrap())
}

fn save_host(
    app: &tauri::App<MockRuntime>,
    args: serde_json::Value,
) -> Result<serde_json::Value, String> {
    save_host_in(app.handle(), args)
}

static APP_DATA_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(super) fn app_lock() -> std::sync::MutexGuard<'static, ()> {
    APP_DATA_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) fn call(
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
    let added = save_host(
        &app,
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
        commands::server_image_for_release("v0.16.0-rc.1"),
        "ghcr.io/belphemur/writer-server:0.16.0-rc.1"
    );
    assert_eq!(
        commands::server_image_for_release("v0.16.0"),
        "ghcr.io/belphemur/writer-server:0.16.0"
    );
    assert_eq!(
        commands::server_image_for_release("0.16.0"),
        "ghcr.io/belphemur/writer-server:0.16.0"
    );
    // the release-ness comes from the build identity, never from the version string's shape
    for (version, release, expected) in [
        ("v0.16.0-rc.1", true, "0.16.0-rc.1"),
        ("v0.16.0", true, "0.16.0"),
        ("0.16.0", true, "0.16.0"),
        ("0.16.0+abc1234", false, "dev"),
        // a no-git dev build has no `+sha` and is still a dev build
        ("0.16.0", false, "dev"),
    ] {
        assert_eq!(
            commands::server_image_for_build(version, release),
            format!("{}:{expected}", commands::SERVER_IMAGE_PREFIX),
            "{version} release={release}"
        );
    }
    assert_eq!(
        commands::default_server_image(),
        commands::server_image_for_build(
            crate::version::build_version(),
            crate::version::is_release_build()
        )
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

/// Long enough for the first start of a script just written, on a loaded machine; the fakes that
/// must run into it sleep far longer.
pub(super) const TIMEOUT_CAP: std::time::Duration = std::time::Duration::from_secs(4);

/// The setup of the records of these tests, which their container is labelled with.
const SETUP: &str = "setup-1";

/// The fake `script` with the one thing every Docker does: a container keeps the label it was made
/// with ([`SETUP`] when it was there before), in each context apart. A script that answers for the
/// label itself is left as it is. It is read in here, not started: one program for each call.
fn labelled(script: &Path) -> std::path::PathBuf {
    if std::fs::read_to_string(script).unwrap().contains("Labels") {
        return script.to_path_buf();
    }
    let name = script.file_name().unwrap().to_string_lossy();
    fake_docker_in(
        script.parent().unwrap(),
        &format!("{name}-labelled"),
        &format!(
            r#"#!/bin/sh
label='{script}-label-'${{2##*/}}
case "$*" in
  *" run -d "*)
    before=
    for a in "$@"; do
      if [ "$before" = --label ]; then echo "${{a#*=}}" > "$label"; fi
      before=$a
    done;;
  *inspect*Labels*) if [ -e "$label" ]; then read -r made < "$label"; echo "$made"; else echo {SETUP}; fi; exit 0;;
esac
. '{script}'
"#,
            script = script.display()
        ),
    )
}

/// The removal of `id` as a yes runs it.
fn remove_now(
    data: &Path,
    secrets: &PluginSecrets,
    id: &str,
    delete_volumes: bool,
) -> Result<(), crate::error::AppError> {
    let host = store::find(data, id).unwrap().unwrap();
    let behind = commands::behind(&host)?;
    commands::remove_host_in(data, secrets, &host, delete_volumes, behind)
}

pub(super) struct DockerOverrideGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl DockerOverrideGuard {
    pub(super) fn new(script: &Path) -> Self {
        let lock = super::commands::DOCKER_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        Self::docker_is(script);
        Self { _lock: lock }
    }

    /// Another fake from here on.
    fn docker_is(script: &Path) {
        super::commands::set_docker_program_for_tests(Some(labelled(script)));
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

pub(super) fn record_with(
    id: &str,
    container: Option<&str>,
    data_volume: Option<&str>,
) -> store::HostRecord {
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
        run_shape: None,
        legacy_vault_volume: None,
        setup: container.map(|_| SETUP.to_string()),
    }
}

/// Gives a test record a named vault volume through its one source, `RunShape.vault_source`.
fn with_vault_volume(rec: &mut store::HostRecord, volume: &str) {
    rec.run_shape = Some(store::RunShape {
        vault_source: volume.into(),
        secrets_source: None,
        git_key: None,
        bind: "127.0.0.1".into(),
        port: 8443,
        image: "example.test/writer:1".into(),
    });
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
    let added = save_host(
        &app,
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
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let docker = dir.path().join("fake-docker");
    write_program(
        &docker,
        &format!(
            "#!/bin/sh\ncase $1 in --context) shift 2;; esac\nprintf '%s\\n' \"$*\" >> '{}'\nexit 7\n",
            log.display()
        ),
    );
    let _guard = DockerOverrideGuard::new(&docker);
    let (data, secrets) = temp_hosts();
    let rec = record_with("host-1", Some("writer-server"), None);
    store::store_host_secret(&secrets, &rec.host_id, "tok", "pin").unwrap();
    store::upsert(data.path(), rec).unwrap();
    let err = commands::stop_host_in(data.path(), &secrets, "host-1").unwrap_err();
    assert!(err.to_string().contains("could not be stopped"), "{err}");
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(logged.contains("stop -t 30 writer-server"), "{logged}");
    // the record and its secret are kept on failure
    assert_eq!(store::load(data.path()).unwrap().len(), 1);
    assert!(store::host_secret(&secrets, "h-host-1").unwrap().is_some());
}

/// M5: Stop/Remove are idempotent on a container or volume that goes while they run (the record is
/// removed all the same); a genuine Docker error still keeps the record and its secret.
#[test]
fn stop_and_remove_treat_a_missing_container_or_volume_as_success_and_keep_real_errors() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let docker = dir.path().join("fake-docker");
    write_program(
        &docker,
        &format!(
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
    );
    let _guard = DockerOverrideGuard::new(&docker);
    let (data, secrets) = temp_hosts();
    let mut rec = record_with("host-1", Some("writer-server"), Some("writer-data"));
    with_vault_volume(&mut rec, "writer-vault");
    store::store_host_secret(&secrets, &rec.host_id, "tok", "pin").unwrap();
    store::upsert(data.path(), rec).unwrap();
    commands::stop_host_in(data.path(), &secrets, "host-1").unwrap();
    remove_now(data.path(), &secrets, "host-1", true).unwrap();
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(logged.contains("stop -t 30 writer-server"), "{logged}");
    assert!(logged.contains("rm -f writer-server"), "{logged}");
    assert!(logged.contains("volume rm writer-data"), "{logged}");
    assert!(logged.contains("volume rm writer-vault"), "{logged}");
    assert!(store::load(data.path()).unwrap().is_empty());
    assert!(store::host_secret(&secrets, "h-host-1").unwrap().is_none());

    // a genuine Docker error is not swallowed and keeps the record and its secret
    let dir2 = tempfile::tempdir().unwrap();
    let docker2 = dir2.path().join("fake-docker");
    write_program(
        &docker2,
        "#!/bin/sh\ncase $1 in --context) shift 2;; esac\ncase \"$*\" in *\"volume rm\"*) echo 'Error response from daemon: conflict: volume is in use' >&2; exit 1;; *) exit 0;; esac\n",
    );
    DockerOverrideGuard::docker_is(&docker2);
    let (data2, secrets2) = temp_hosts();
    let mut rec2 = record_with("host-2", Some("writer-server"), Some("writer-data"));
    with_vault_volume(&mut rec2, "writer-vault");
    store::store_host_secret(&secrets2, &rec2.host_id, "tok", "pin").unwrap();
    store::upsert(data2.path(), rec2).unwrap();
    let err = remove_now(data2.path(), &secrets2, "host-2", true).unwrap_err();
    // each volume is tried, and those that are left are named
    for part in ["writer-data and writer-vault", "volume is in use"] {
        assert!(err.to_string().contains(part), "{err}");
    }
    assert_eq!(store::load(data2.path()).unwrap().len(), 1);
    assert!(store::host_secret(&secrets2, "h-host-2").unwrap().is_some());
}

#[test]
fn remove_without_docker_metadata_never_invokes_docker() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let docker = dir.path().join("fake-docker");
    write_program(
        &docker,
        &format!(
            "#!/bin/sh\ncase $1 in --context) shift 2;; esac\nprintf '%s\\n' \"$*\" >> '{}'\nexit 0\n",
            log.display()
        ),
    );
    let _guard = DockerOverrideGuard::new(&docker);
    let (data, secrets) = temp_hosts();
    let rec = record_with("host-2", None, None);
    store::store_host_secret(&secrets, &rec.host_id, "tok", "pin").unwrap();
    store::upsert(data.path(), rec).unwrap();
    remove_now(data.path(), &secrets, "host-2", true).unwrap();
    assert!(
        !log.exists(),
        "docker was never invoked for an unmanaged host"
    );
    assert!(store::load(data.path()).unwrap().is_empty());
    assert!(store::host_secret(&secrets, "h-host-2").unwrap().is_none());
}

#[test]
fn the_secrets_have_a_folder_or_a_volume_of_their_own_never_in_the_vault() {
    let target = |source: &str, vault: &str| {
        commands::secrets_target(Some(source.into()), vault, "writer-data")
    };
    assert_eq!(
        commands::secrets_target(None, "/srv/notes", "writer-data"),
        Ok(None)
    );
    assert_eq!(target("  ", "/srv/notes"), Ok(None));
    for source in ["/srv/secrets", "writer-secrets"] {
        assert_eq!(target(source, "/srv/notes"), Ok(Some(source.into())));
    }
    for (source, vault) in [
        ("/srv/notes", "/srv/notes"),
        ("/srv/notes/.keys", "/srv/notes"),
        ("/srv", "/srv/notes"),
        ("writer-vault", "writer-vault"),
        // the agents would see them in the data folder
        ("writer-data", "/srv/notes"),
        ("writer-data", "writer-vault"),
        ("/", "writer-vault"),
        ("/srv/a,b", "writer-vault"),
        ("not a volume", "writer-vault"),
    ] {
        assert!(target(source, vault).is_err(), "{source} beside {vault}");
    }
    let mut host = record_with("h", Some("writer-server"), Some("writer-data"));
    with_vault_volume(&mut host, "writer-vault");
    host.run_shape.as_mut().unwrap().secrets_source = Some("writer-secrets".into());
    assert_eq!(
        host.volumes(),
        ["writer-data", "writer-vault", "writer-secrets"]
    );
    host.run_shape.as_mut().unwrap().secrets_source = Some("/srv/secrets".into());
    assert_eq!(host.volumes(), ["writer-data", "writer-vault"]);
}

#[test]
fn docker_argv_builders_keep_the_host_user_volumes_port_and_hostname() {
    let shape = |secrets: Option<&str>| store::RunShape {
        vault_source: "/srv/vault".into(),
        secrets_source: secrets.map(str::to_string),
        git_key: secrets.map(|_| "/srv/keys/vault".to_string()),
        bind: "127.0.0.1".into(),
        port: 8443,
        image: "an-older:1".into(),
    };
    let args = |shape: &store::RunShape, zone: Option<&str>| {
        commands::ContainerRun {
            container: "writer-server",
            setup: "setup-1",
            data_volume: "writer-data",
            shape,
            image: "img:1",
            zone,
        }
        .args()
    };
    let run = args(&shape(None), Some("America/Montreal"));
    // with no place of their own the secrets are in the data volume
    assert!(!run.iter().any(|a| a.contains(commands::SECRETS_TARGET)));
    for (source, option) in [
        (
            "/srv/secrets",
            "type=bind,source=/srv/secrets,target=/data/pass",
        ),
        ("writer-secrets", "writer-secrets:/data/pass"),
    ] {
        let run = args(&shape(Some(source)), None);
        assert!(run.iter().any(|a| a == option), "{run:?}");
        // the image looks for a deploy key there, and changes nothing of it
        let key = "type=bind,source=/srv/keys/vault,target=/run/writer-mounts/git-key,readonly";
        assert!(run.windows(2).any(|a| a == ["--mount", key]), "{run:?}");
    }
    for (key, ok) in [
        ("/srv/keys/vault", true),
        ("keys/vault", false),
        ("/srv/a,b", false),
        ("/srv/vault/key", false),
        ("/srv/keys/../vault/key", false),
        ("/", false),
    ] {
        assert_eq!(
            commands::check_git_key(key, "/srv/vault").is_ok(),
            ok,
            "{key}"
        );
    }
    let start = include_str!(
        "../../../../../packaging/docker/rootfs/usr/local/lib/writer-server/common.sh"
    );
    assert!(start.contains(&format!("\nGIT_KEY={}\n", commands::GIT_KEY_TARGET)));
    assert_eq!(
        run[run.len() - 3..],
        ["-e", "TZ=America/Montreal", "img:1"],
        "the zone is an option of `docker run`, before the image"
    );
    let unknown = args(&shape(None), None);
    assert!(
        !unknown.iter().any(|a| a.starts_with("TZ=")),
        "an unreadable zone is left out: {unknown:?}"
    );
    for expected in [
        "run",
        "-d",
        "--name",
        "writer-server",
        "--label",
        "computer.writer.setup=setup-1",
        "--restart",
        "unless-stopped",
        "--hostname",
        "writer-server",
        "--stop-timeout",
        &commands::docker_stop_timeout_secs().to_string(),
        "--tmpfs",
        "/run:exec",
        "-p",
        "127.0.0.1:8443:8443",
        "-v",
        "writer-data:/data",
        "--mount",
        "type=bind,source=/srv/vault,target=/data/vault",
        "seccomp=/dev/stdin",
        "systempaths=unconfined",
        "apparmor=unconfined",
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
            "-e",
            "WRITER_PASS_PASSPHRASE=",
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
            "-e",
            "WRITER_PASS_PASSPHRASE=",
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

/// The compose file as `docker run` options, sorted: what the two ways to start a server share.
fn compose_run(text: &str) -> (Vec<String>, Vec<String>) {
    use yaml_rust2::{Yaml, YamlLoader};
    let doc = YamlLoader::load_from_str(text).unwrap().remove(0);
    let one = doc["services"]["writer"].as_hash().unwrap();
    let say = |y: &Yaml| match y {
        Yaml::String(s) => s.clone(),
        other => panic!("not a text: {other:?}"),
    };
    let list = |y: &Yaml| y.as_vec().unwrap().iter().map(say).collect::<Vec<_>>();
    let mut run = Vec::new();
    let mut more = Vec::new();
    for (key, value) in one {
        match key.as_str().unwrap() {
            "image" => run.push(say(value)),
            "container_name" => run.push(format!("--name {}", say(value))),
            "hostname" => run.push(format!("--hostname {}", say(value))),
            "restart" => run.push(format!("--restart {}", say(value))),
            "stop_grace_period" => run.push(format!(
                "--stop-timeout {}",
                say(value).trim_end_matches('s')
            )),
            "tmpfs" => run.extend(list(value).iter().map(|t| format!("--tmpfs {t}"))),
            "ports" => run.extend(list(value).iter().map(|p| format!("-p {p}"))),
            "volumes" => run.extend(value.as_vec().unwrap().iter().map(|v| match v {
                Yaml::String(volume) => format!("-v {volume}"),
                bind => {
                    assert_eq!(bind["type"].as_str(), Some("bind"));
                    assert_eq!(bind["bind"]["create_host_path"].as_bool(), Some(false));
                    let read_only = bind["read_only"].as_bool().unwrap_or(false);
                    let at = |k: &str| say(&bind[k]);
                    format!(
                        "--mount type=bind,source={},target={}{}",
                        at("source"),
                        at("target"),
                        if read_only { ",readonly" } else { "" }
                    )
                }
            })),
            "environment" => {
                for (name, value) in value.as_hash().unwrap() {
                    let line = format!("-e {}={}", say(name), say(value));
                    if name.as_str() == Some("TZ") {
                        run.push(line);
                    } else {
                        more.push(line);
                    }
                }
            }
            "security_opt" => run.extend(list(value).iter().map(|o| format!("--security-opt {o}"))),
            "secrets" => more.extend(list(value).iter().map(|s| format!("secret {s}"))),
            other => panic!("{other} is in compose.yaml and not in ContainerRun"),
        }
    }
    run.sort();
    more.sort();
    (run, more)
}

/// A server started by hand is the one the desktop makes: the compose file has every option of
/// `ContainerRun` and no other, but for those the desktop leaves to the user.
#[test]
fn the_compose_file_starts_the_container_the_desktop_makes() {
    let file = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../packaging/docker/compose.yaml"
    );
    let text = std::fs::read_to_string(file).unwrap();
    let desktop = |secrets: Option<&str>| {
        let args = commands::ContainerRun {
            container: "writer-server",
            setup: "by-hand",
            data_volume: commands::DATA_VOLUME,
            shape: &store::RunShape {
                vault_source: "/srv/vault".into(),
                secrets_source: secrets.map(str::to_string),
                git_key: secrets.map(|_| "/srv/git-key".to_string()),
                bind: "0.0.0.0".into(),
                port: 8443,
                image: String::new(),
            },
            image: "ghcr.io/belphemur/writer-server:latest",
            zone: Some("Etc/UTC"),
        }
        .args();
        assert_eq!(args[..2], ["run", "-d"]);
        let mut run: Vec<String> = Vec::new();
        let mut rest = args[2..].iter().peekable();
        while let Some(option) = rest.next() {
            match rest.peek() {
                Some(value) if option.starts_with('-') => {
                    run.push(format!("{option} {value}").replace("/srv/", "./"));
                    rest.next();
                }
                _ => run.push(option.clone()),
            }
        }
        // the desktop's mark on a container it made, which it takes away and updates by
        run.retain(|a| !a.starts_with("--label "));
        // the same file: a compose file names it, the app hands it over
        for option in &mut run {
            *option = option.replace("seccomp=/dev/stdin", "seccomp=./seccomp.json");
        }
        run.sort();
        run
    };
    assert_eq!(compose_run(&text), (desktop(None), Vec::new()));

    // the parts a user turns on are right too: each commented line that is YAML, as if it were not
    let on: String = text
        .lines()
        .map(|line| {
            let said = line.trim_start().strip_prefix('#').map(str::trim_start);
            let is_yaml = said.is_some_and(|s| {
                let key = s.split(':').next().unwrap_or("");
                let named = !key.is_empty()
                    && key
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "_-".contains(c));
                s.starts_with("- ")
                    || (named && (s.len() == key.len() + 1 || s[key.len()..].starts_with(": ")))
            });
            let line = if is_yaml {
                line.replacen("# ", "", 1)
            } else {
                line.to_string()
            };
            line + "\n"
        })
        .collect();
    let (run, more) = compose_run(&on);
    assert_eq!(run, desktop(Some("/srv/secrets")));
    assert_eq!(
        more,
        [
            "-e PGID=1000",
            "-e PUID=1000",
            "-e WRITER_PASS_PASSPHRASE_FILE=/run/secrets/writer-passphrase",
            "secret writer-passphrase",
        ]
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
    // its own Docker: without one it runs this computer's, or the fake of the test beside it
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let _docker = DockerOverrideGuard::new(&fake_docker_running(dir.path(), &log, ""));
    let _g = app_lock();
    let app = app();
    let invalid_host = |host: serde_json::Value| {
        save_host(&app, json!({"host": host, "token": "tok", "pin": "pin"}))
    };
    assert!(invalid_host(json!({"id": "", "name": "S", "address": "127.0.0.1:8443", "hostId": "h1", "deviceId": "d1"})).is_err());
    assert!(invalid_host(json!({"id": "h-1", "name": "", "address": "127.0.0.1:8443", "hostId": "h1", "deviceId": "d1"})).is_err());
    assert!(invalid_host(json!({"id": "h-1", "name": "S", "address": "not an address", "hostId": "h1", "deviceId": "d1"})).is_err());
    assert!(invalid_host(json!({"id": "h-1", "name": "S", "address": "127.0.0.1:8443", "hostId": "-bad", "deviceId": "d1"})).is_err());
    assert!(save_host(
        &app,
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
    assert!(!log.exists());
    // Start validates every Docker argument before it does anything with Docker: only the name of
    // the current context is read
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
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(logged.lines().all(|l| l == "context show"), "{logged}");
}

#[test]
fn start_and_pair_waits_for_health_and_cleans_up_a_failed_pair() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let counter = dir.path().join("health.count");
    let docker = dir.path().join("fake-docker");
    write_program(
        &docker,
        &format!(
            r#"#!/bin/sh
case $1 in --context) shift 2;; esac
echo "$*" >> '{log}'
if [ "$1 $2" = "image inspect" ]; then exit 0; fi
if [ "$1" = "run" ]; then exit 0; fi
if [ "$1" = "inspect" ]; then echo true; exit 0; fi
case "$*" in
  *"serve health"*)
    n=0; [ -e '{counter}' ] && read -r n < '{counter}'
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
    );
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
        .filter(|l| l.contains("exec --user writer-host:writer-agent -e WRITER_PASS_PASSPHRASE= writer-server writer serve health --data-dir /data/writer"))
        .count();
    assert!(health_calls >= 3, "health was polled until ready: {logged}");
    assert!(
        logged.contains("exec --user writer-host:writer-agent -e WRITER_PASS_PASSPHRASE= writer-server writer serve pair --data-dir /data/writer"),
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
        ("secrets.list", control::SHORT),
        ("secrets.put", control::SHORT),
        ("secrets.delete", control::SHORT),
        ("secrets.import", control::SECRETS_IMPORT),
        ("mcp.list", control::MCP_LIST),
        ("mcp.set", control::MCP_SET),
        ("mcp.auth.start", control::MCP_AUTH),
        ("mcp.auth.finish", control::MCP_AUTH),
        ("mcp.auth.cancel", control::MCP_AUTH_CANCEL),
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
        let id = crate::spawn_identity::tests_support::host_identity(&data);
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
    assert!(err.message.contains("did not answer in time"), "{err}");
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
        let id = crate::spawn_identity::tests_support::host_identity(&host_data);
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
            store::Place {
                context: None,
                container: Some("writer-server".into()),
                data_volume: Some("writer-data".into()),
                setup: Some(SETUP.into()),
                run_shape: None,
            },
            None,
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
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let docker = dir.path().join("fake-docker");
    write_program(
        &docker,
        &format!(
            "#!/bin/sh\ncase $1 in --context) shift 2;; esac\nprintf '%s\\n' \"$*\" >> '{}'\nexit 0\n",
            log.display()
        ),
    );
    let _guard = DockerOverrideGuard::new(&docker);
    let (data, secrets) = temp_hosts();
    let mut rec = record_with("host-1", Some("writer-server"), Some("writer-data"));
    with_vault_volume(&mut rec, "writer-vault");
    store::store_host_secret(&secrets, &rec.host_id, "tok", "pin").unwrap();
    store::upsert(data.path(), rec).unwrap();
    remove_now(data.path(), &secrets, "host-1", true).unwrap();
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(logged.contains("volume rm writer-data"), "{logged}");
    assert!(logged.contains("volume rm writer-vault"), "{logged}");
    assert!(logged.contains("rm -f writer-server"), "{logged}");
    assert!(store::load(data.path()).unwrap().is_empty());

    // a bind-mounted vault has no named vault volume to remove
    let log2 = dir.path().join("docker2.log");
    let docker2 = dir.path().join("fake-docker-2");
    write_program(
        &docker2,
        &format!(
            "#!/bin/sh\ncase $1 in --context) shift 2;; esac\nprintf '%s\\n' \"$*\" >> '{}'\nexit 0\n",
            log2.display()
        ),
    );
    let (data2, secrets2) = temp_hosts();
    let rec2 = record_with("host-2", Some("writer-server"), Some("writer-data"));
    store::store_host_secret(&secrets2, &rec2.host_id, "tok", "pin").unwrap();
    store::upsert(data2.path(), rec2).unwrap();
    // call with the second fake docker via the same static override
    DockerOverrideGuard::docker_is(&docker2);
    remove_now(data2.path(), &secrets2, "host-2", true).unwrap();
    let logged2 = std::fs::read_to_string(&log2).unwrap();
    assert!(logged2.contains("volume rm writer-data"), "{logged2}");
    assert!(!logged2.contains("writer-vault"), "{logged2}");
}

#[test]
fn failed_pair_captures_bounded_logs_before_cleanup_and_show_logs_reads_them() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let removed = dir.path().join("removed.marker");
    let docker = dir.path().join("fake-docker");
    write_program(
        &docker,
        &format!(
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
if [ "$1 $2" = "rm -f" ]; then : > '{removed}'; exit 0; fi
exit 0
"#,
            log = log.display(),
            removed = removed.display(),
        ),
    );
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
    // a host that is asked to stop started well: one that is killed counts as a crash, and two of
    // them put the next start in safe mode
    let stopped = logged.find("stop -t ").expect("stopped");
    let gone = logged.find("rm -f writer-server").expect("removed");
    assert!(stopped < gone, "{logged}");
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
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let docker = dir.path().join("fake-docker");
    write_program(
        &docker,
        &format!(
            r#"#!/bin/sh
case $1 in --context) shift 2;; esac
printf '%s\n' "$*" >> '{log}'
if [ "$1 $2" = "image inspect" ]; then exit 0; fi
if [ "$1" = "run" ]; then exit 0; fi
if [ "$1" = "inspect" ]; then echo true; exit 0; fi
case "$*" in
  *"serve health"*) sleep 30; exit 0;;
esac
if [ "$1" = "logs" ]; then echo "captured"; exit 0; fi
exit 0
"#,
            log = log.display()
        ),
    );
    let _guard = DockerOverrideGuard::with_timeout_cap(&docker, TIMEOUT_CAP);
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
        let id = crate::spawn_identity::tests_support::host_identity(&host_data);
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

    write_program(
        &docker,
        &format!(
            r#"#!/bin/sh
case $1 in --context) shift 2;; esac
printf '%s\n' "$*" >> '{log}'
if [ "$1 $2" = "image inspect" ]; then exit 0; fi
if [ "$1" = "run" ]; then
  if [ -e '{container}' ]; then
    echo 'docker: Error response from daemon: Conflict. The container name "/writer-server" is already in use' >&2
    exit 125
  fi
  : > '{container}'
  if [ -e '{fail_once}' ]; then
    rm -f '{fail_once}'
    echo 'docker: Error response from daemon: bind: address already in use' >&2
    exit 125
  fi
  : > '{run_succeeded}'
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
    );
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
    assert_eq!(
        record["runShape"],
        json!({"vaultSource": "writer-vault", "bind": "127.0.0.1", "port": 18445, "image": "test:1"})
    );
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
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let docker = dir.path().join("fake-docker");
    write_program(
        &docker,
        &format!(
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
    );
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
if [ "$1" = "run" ]; then sleep 30; exit 0; fi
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
    let _guard = DockerOverrideGuard::with_timeout_cap(&docker, TIMEOUT_CAP);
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
if [ "$1" = "run" ]; then : > '{container}'; exit 0; fi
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
        Some("the server image could not be pulled: pull access denied".to_string()),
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
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let container = dir.path().join("container.exists");
    let docker = dir.path().join("fake-docker");
    write_program(
        &docker,
        &format!(
            r#"#!/bin/sh
case $1 in --context) shift 2;; esac
printf '%s\n' "$*" >> '{log}'
if [ "$1 $2" = "image inspect" ]; then exit 0; fi
if [ "$1" = "ps" ]; then exit 0; fi
if [ "$1" = "run" ]; then
  : > '{container}'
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
    );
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
    let dir = tempfile::tempdir().unwrap();
    let docker = dir.path().join("fake-docker");
    write_program(
        &docker,
        r#"#!/bin/sh
case $1 in --context) shift 2;; esac
if [ "$1" = "logs" ]; then
  echo 'Error response from daemon: No such container: writer-server' >&2
  exit 1
fi
exit 0
"#,
    );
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
    assert!(!commands::capture_failed_logs(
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
    assert!(!commands::capture_failed_logs(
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

pub(super) fn fake_docker_in(dir: &Path, name: &str, script: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    write_program(&path, script);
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

/// P5-N10, P12-N7: setup shows what the container itself said, not only "did not become healthy".
#[test]
fn a_failed_start_shows_the_line_the_container_printed() {
    let entrypoint = "chgrp: Operation not permitted\nwriter-server: the vault folder is not writable by the server\n";
    assert_eq!(
        commands::start_reason(entrypoint).as_deref(),
        Some("the vault folder is not writable by the server")
    );
    let host = "writer serve 0.16.0 listening on 0.0.0.0:8443 (pair a desktop: writer serve pair --data-dir <dir>)\nwriter serve: the vault could not be opened: the file watcher could not start\n";
    assert_eq!(
        commands::start_reason(host).as_deref(),
        Some("the vault could not be opened: the file watcher could not start")
    );
    assert_eq!(
        commands::start_reason("writer serve: the vault is open\n"),
        None
    );
    assert_eq!(commands::start_reason("some other line\n"), None);
    let marked = "writer-server: bad \u{1b}[31mred\u{1b}[0m \u{202e}moc\u{200d}\n";
    let reason = commands::start_reason(marked).unwrap();
    assert_eq!(reason, "bad red moc");
    assert!(
        !reason
            .chars()
            .any(|c| c.is_control() || crate::plain_text::is_invisible(c)),
        "{reason:?}"
    );
}

/// P5-O3: the published image is x86_64 only: an ARM Linux Docker machine is told so before the
/// pull, and Docker Desktop (which emulates x86_64) is not stopped.
#[test]
fn start_says_the_image_is_x86_64_on_an_arm_linux_docker_before_the_pull() {
    for (info, refused) in [
        ("Debian GNU/Linux 12 (bookworm)|aarch64", true),
        ("Docker Desktop|aarch64", false),
        ("Ubuntu 24.04|x86_64", false),
        ("", false),
    ] {
        assert_eq!(
            commands::image_unsupported_on(info).is_some(),
            refused,
            "{info}"
        );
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
if [ "$1" = "info" ]; then echo '{info}'; exit 0; fi
if [ "$1" = "pull" ]; then exit 1; fi
exit 0
"#,
                log = log.display()
            ),
        );
        let _guard = DockerOverrideGuard::new(&docker);
        let _app_guard = app_lock();
        let app = app();
        let mut input = start_input("127.0.0.1:9");
        input["input"]["image"] = serde_json::Value::Null;
        let err = call(&app, "server_start_and_pair", input).unwrap_err();
        let logged = std::fs::read_to_string(&log).unwrap();
        assert_eq!(err.contains("is for x86_64"), refused, "{info}: {err}");
        assert_eq!(
            logged.lines().any(|l| l.starts_with("pull")),
            !refused,
            "{info}: {logged}"
        );
        let _ = store::set_failed_logs(&app.path().app_data_dir().unwrap(), None);
    }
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
if [ "$1" = "run" ]; then : > '{ran}'; echo 'docker: Error response from daemon: Conflict. The container name "/writer-server" is already in use' >&2; exit 125; fi
if [ "$1" = "logs" ]; then : > '{logs}'; echo 'live host logs'; exit 0; fi
if [ "$1 $2" = "rm -f" ]; then : > '{removed}'; exit 0; fi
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
if [ "$1" = "run" ]; then : > '{ran}'; exit 0; fi
if [ "$1" = "logs" ]; then echo 'live host logs'; exit 0; fi
if [ "$1 $2" = "rm -f" ]; then : > '{removed}'; exit 0; fi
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
    let mut input = start_input("127.0.0.1:9");
    input["input"]["name"] = json!("Studio two");
    let err = call(&app, "server_start_and_pair", input).unwrap_err();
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
    let mut input = start_input("127.0.0.1:9");
    input["input"]["name"] = json!("Studio two");
    let err = call(&app, "server_start_and_pair", input).unwrap_err();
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
if [ "$1" = "logs" ]; then : > '{logs}'; echo 'other container logs'; exit 0; fi
if [ "$1 $2" = "rm -f" ]; then : > '{removed}'; exit 0; fi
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
if [ "$1" = "ps" ]; then sleep 30; exit 0; fi
if [ "$1" = "run" ]; then : > '{ran}'; exit 0; fi
if [ "$1 $2" = "rm -f" ]; then : > '{removed}'; exit 0; fi
exit 0
"#,
            log = log.display(),
            ran = ran.display(),
            removed = removed.display(),
        ),
    );
    let _guard = DockerOverrideGuard::with_timeout_cap(&docker, TIMEOUT_CAP);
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
    let stored = store::failed_logs(&data, "writer-server", None)
        .unwrap()
        .expect("the probe error is stored for Show logs");
    assert!(stored.contains("did not answer in time"), "{stored}");
    let _ = store::set_failed_logs(&data, None);
}

#[test]
fn a_docker_run_timeout_still_captures_logs_and_removes_the_container() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let container = dir.path().join("container.exists");
    let docker = dir.path().join("fake-docker");
    write_program(
        &docker,
        &format!(
            r#"#!/bin/sh
case $1 in --context) shift 2;; esac
printf '%s\n' "$*" >> '{log}'
if [ "$1 $2" = "image inspect" ]; then exit 0; fi
if [ "$1" = "run" ]; then
  : > '{container}'
  sleep 30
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
    );
    let _guard = DockerOverrideGuard::with_timeout_cap(&docker, TIMEOUT_CAP);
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
if [ "$1" = "run" ]; then : > '{container}'; exit 0; fi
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
fn replacing_a_host_rolls_back_metadata_when_the_keychain_fails() {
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
    save_host(&app, json!({"host": host, "token": "tok1", "pin": "pin1"})).unwrap();
    *flaky.fail_set.lock() = Some("keychain locked".into());
    let renamed = json!({
        "id": "host-rollback",
        "name": "Renamed",
        "address": "127.0.0.1:8443",
        "hostId": "h-rollback",
        "deviceId": "d1"
    });
    let err = save_host(
        &app,
        json!({"host": renamed, "token": "tok2", "pin": "pin1"}),
    )
    .unwrap_err();
    assert!(err.contains("could not be stored in the keychain"), "{err}");
    *flaky.fail_set.lock() = None;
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
    save_host(&app, json!({"host": host, "token": "tok1", "pin": "pin1"})).unwrap();
    *flaky.fail.lock() = Some("keychain locked".into());
    let end = call(&app, "server_host_remove", json!({"id": "host-remove"})).unwrap();
    assert_eq!(end["end"], "failed", "{end}");
    let why = end["error"].as_str().unwrap();
    assert!(
        why.contains("could not be removed from the keychain"),
        "{why}"
    );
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

/// L14: unknown fields are refused on HostRecord/StartServerInput and a saved host is trimmed.
#[test]
fn host_record_and_start_input_refuse_unknown_fields_and_a_save_trims() {
    let _g = app_lock();
    let app = app();
    let added = save_host(
        &app,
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
    assert!(save_host(
        &app,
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
        features: crate::features::SHIPPED_HOST_PLAN
            .iter()
            .map(|id| id.to_string())
            .collect(),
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
        confinement: Some("confined (bubblewrap)".into()),
        python: Some("online and offline".into()),
        warning: Some("Time zone A/B is unknown here: times are in UTC.".into()),
        turn_running: Some(true),
    };
    let bytes = rmp_serde::to_vec_named(&reply).unwrap();
    let parsed: control::HostInfo = rmp_serde::from_slice(&bytes).unwrap();
    let json = serde_json::to_value(&parsed).unwrap();
    assert_eq!(json["hostId"], "host-id");
    assert_eq!(json["hostName"], "Host");
    assert_eq!(json["deviceId"], "device-id");
    assert_eq!(json["pairedDevices"], 2);
    assert_eq!(
        json["features"],
        serde_json::json!(crate::features::SHIPPED_HOST_PLAN)
    );
    assert_eq!(json["safeMode"], false);
    assert_eq!(json["confinement"], "confined (bubblewrap)");
    assert_eq!(json["python"], "online and offline");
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
    save_host(&app, json!({"host": host})).unwrap();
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

    // endless blanks after what may be a token, or more of one, are not all held back
    let blanks = " ".repeat(100_000);
    for (text, end) in [
        (format!("sk{blanks}"), "no"),
        (format!("sk-ant-oat01-whole\nmore{blanks}"), "text"),
    ] {
        let mut scanner = LoginStreamScanner::default();
        scanner.feed(&text);
        let rest = scanner.feed(end);
        assert!(rest.ends_with(end) && rest.len() < 5000, "{}", rest.len());
    }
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
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("fake-claude");
    write_program(
        &script,
        "#!/bin/sh\ncase $1 in --context) shift 2;; esac\nprintf 'Open https://example.test/device\\n'\nprintf '%4095s' '' | tr ' ' a\nprintf '\\303'\nsleep 0.3\nprintf '\\251\\n'\necho 'token: sk-ant-oat01-split-utf8-token'\n",
    );
    let _guard = ClaudeProgramGuard::new(&script);
    let app = app_with_login_host();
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
        json!({"id": LOGIN_HOST, "backend": "claude"}),
    )
    .unwrap();
    let _login_id = login_id.as_str().unwrap().to_string();
    assert!(
        wait_for(std::time::Duration::from_secs(30), || {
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

/// A paired server that is not there: a login starts, and its token cannot be delivered.
const LOGIN_HOST: &str = "host-login";

fn app_with_login_host() -> tauri::App<MockRuntime> {
    let app = app();
    let host = json!({
        "id": LOGIN_HOST, "name": "Studio", "address": "127.0.0.1:9", "hostId": "h-login", "deviceId": "d1"
    });
    save_host(
        &app,
        json!({"host": host, "token": "tok", "pin": "a".repeat(64)}),
    )
    .unwrap();
    app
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

pub(super) fn wait_for(timeout: std::time::Duration, mut check: impl FnMut() -> bool) -> bool {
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
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("typed.txt");
    let script = dir.path().join("fake-claude");
    write_program(
        &script,
        &format!(
            "#!/bin/sh\ncase $1 in --context) shift 2;; esac\necho 'Open https://example.test/device'\nIFS= read -r typed\nprintf 'typed:%s' \"$typed\" > '{}'\necho 'token: sk-ant-oat01-live-secret-token'\n",
            marker.display()
        ),
    );
    let _guard = ClaudeProgramGuard::new(&script);
    let app = app_with_login_host();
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
        json!({"id": LOGIN_HOST, "backend": "claude"}),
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
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("child.pid");
    let script = dir.path().join("fake-claude");
    write_program(
        &script,
        &format!(
            "#!/bin/sh\ncase $1 in --context) shift 2;; esac\necho 'Open https://example.test/device'\necho $$ > '{}'\nsleep 30\n",
            pid_file.display()
        ),
    );
    let _guard = ClaudeProgramGuard::new(&script);
    let app = app_with_login_host();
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
        json!({"id": LOGIN_HOST, "backend": "claude"}),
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

/// The token [`host_that_pairs`] gives.
fn issued_token() -> String {
    "a".repeat(64)
}

/// A host that pairs with the first desktop that asks, and closes: its address, its certificate's
/// pin, and the thread it runs on.
fn host_that_pairs() -> (String, String, std::thread::JoinHandle<()>) {
    let host_dir = tempfile::tempdir().unwrap();
    let identity = {
        let _g = crate::device::lock_globals();
        crate::device::identity_pinned(host_dir.path()).unwrap();
        crate::control::identity::load_or_create(host_dir.path()).unwrap()
    };
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let config = crate::control::tls::server_config(&identity.cert_der, &identity.key_der).unwrap();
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
                        token: issued_token(),
                        device_id: "host-device-1".into(),
                    },
                ),
            )
            .await
            .unwrap();
            // drop immediately: no host.info answer
        })
    });
    (addr, identity.pin, server)
}

/// A6: the host stores the paired device before it writes `PairIssued`, so a host that closes
/// right after `PairIssued` must still leave the desktop paired with the token stored.
#[test]
fn pairing_stores_the_host_and_token_even_if_the_host_closes_after_pair_issued() {
    let _g = app_lock();
    let app = app();
    let (addr, pin, server) = host_that_pairs();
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
    assert_eq!(secret.token, issued_token());
    assert_eq!(secret.pin, pin);
    let _ = data;
}

/// A server set up on another machine is one like any other: its container is labelled with the id
/// its record keeps, and the record says how it was made, so this desktop updates it.
#[test]
fn a_server_set_up_on_another_machine_knows_its_container_and_how_it_was_made() {
    let (addr, pin, server) = host_that_pairs();
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let host_id = PAIR_LINE.split(' ').next().unwrap();
    let docker = fake_docker_running(
        dir.path(),
        &log,
        &format!(
            r#"case "$*" in
  "context "*) echo ssh://me@studio; exit 0;;
  *"serve pair"*) echo '{host_id} {pin} PAIRCODE12345678'; exit 0;;
esac"#
        ),
    );
    let _guard = DockerOverrideGuard::new(&docker);
    let _app_guard = app_lock();
    let app = app();
    let mut input = start_input(&addr);
    input["input"]["context"] = json!("studio-box");
    input["input"]["image"] = json!(null);
    call(&app, "server_start_and_pair", input).unwrap();
    server.join().unwrap();
    let data = app.path().app_data_dir().unwrap();
    let hosts = store::load(&data).unwrap();
    let [host] = hosts.as_slice() else {
        panic!("{hosts:?}");
    };
    let setup = host.setup.as_deref().unwrap();
    let logged = std::fs::read_to_string(&log).unwrap();
    let run = logged.lines().find(|l| l.starts_with("run ")).unwrap();
    let label = format!("--label {}={setup} ", commands::SETUP_LABEL);
    assert!(run.contains(&label), "{run}");
    assert_eq!(host.context.as_deref(), Some("studio-box"));
    assert_eq!(
        commands::behind(host).unwrap(),
        super::questions::Behind::Own
    );
    assert!(super::update::update_info(host).managed);
    assert!(!store::is_unfinished_setup(&data, setup).unwrap());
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
        let id = crate::spawn_identity::tests_support::host_identity(&host_data);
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
    *flaky.fail_set.lock() = Some("keychain locked".into());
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
    *flaky.fail_set.lock() = None;
    assert!(err.contains("could not be stored in the keychain"), "{err}");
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
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let docker = dir.path().join("fake-docker");
    write_program(
        &docker,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit 0\n",
            log.display()
        ),
    );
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
    remove_now(data.path(), &secrets, "host-2", true).unwrap();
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
        let id = crate::spawn_identity::tests_support::host_identity(&data);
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
    let closed = CLOSED[0].parse().unwrap();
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

    let registry = std::sync::Arc::new(connections::ConnectionRegistry::new(
        crate::features::scope::Spawner::detached(),
    ));
    let asker = connections::DesktopAsk {
        app: app.handle().clone(),
        host_id: "host-1".into(),
        expected_device_id: "host-device-1".into(),
        registry: std::sync::Arc::downgrade(&registry),
    };
    store::ensure_host_for_tests(&data, "host-1");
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
    assert_eq!(refused["refusal"], "not-owner");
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

/// What the stub host does with an `ownership.give`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum GiveReply {
    Accept,
    /// It has no copy as new as the one it was sent, and does not take it.
    Refuse,
    /// Its own copy is as new, or newer.
    MovedOn,
    /// A refusal with no reason.
    Unexplained,
    /// It failed, and the connection stays up.
    Internal,
    /// The connection drops before any answer.
    Hangup,
}

impl GiveReply {
    fn wire(self) -> Result<rmpv::Value, crate::control::protocol::ControlError> {
        let reply = match self {
            GiveReply::Accept => json!({ "accepted": true }),
            GiveReply::Refuse => json!({ "accepted": false, "reason": "not-taken" }),
            GiveReply::MovedOn => json!({ "accepted": false, "reason": "moved-on" }),
            GiveReply::Unexplained | GiveReply::Hangup => json!({ "accepted": false }),
            GiveReply::Internal => {
                return Err(crate::control::protocol::ControlError::internal("no disk"))
            }
        };
        crate::ipc::protocol::to_wire(&reply).map_err(crate::control::protocol::ControlError::from)
    }
}

pub(super) struct ControlStub {
    pub(super) addr: std::net::SocketAddr,
    /// The answer to `host.info`, an empty one while there is none.
    pub(super) info: std::sync::Arc<std::sync::Mutex<Option<serde_json::Value>>>,
    /// Every connection is dropped while this file is not there.
    pub(super) up_with: std::sync::Arc<std::sync::Mutex<Option<std::path::PathBuf>>>,
    give: std::sync::Arc<std::sync::Mutex<GiveReply>>,
    /// The command it takes and never answers.
    unanswered: std::sync::Arc<std::sync::Mutex<Option<&'static str>>>,
    /// When set, `host.info` answers `unavailable` with this message.
    pub(super) info_error: std::sync::Arc<std::sync::Mutex<Option<&'static str>>>,
    pub(super) replies: std::sync::Arc<std::sync::Mutex<StubReplies>>,
    /// What happens elsewhere while the host is at a command, once.
    during: std::sync::Arc<std::sync::Mutex<Meanwhile>>,
    subscribes: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    pub(super) calls: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    pub(super) call_args: std::sync::Arc<std::sync::Mutex<Vec<(String, serde_json::Value)>>>,
    hellos: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    /// The commands it took, each with the token of the connection that brought it. (The last of
    /// `hellos` can be another connection's: the persistent one connects when it likes.)
    tokens: std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>>,
    pub(super) stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    join: Option<std::thread::JoinHandle<()>>,
}

type Meanwhile = std::collections::HashMap<&'static str, Box<dyn FnOnce() + Send>>;
/// What a command answers instead of the stub's own reply; `None`: the connection is closed.
type StubReplies = std::collections::HashMap<
    &'static str,
    Option<Result<serde_json::Value, crate::control::protocol::ControlError>>,
>;

impl ControlStub {
    pub(super) fn start(
        identity: &crate::control::identity::ControlIdentity,
        take_reply: Option<crate::control::protocol::OwnershipTakeReply>,
    ) -> Self {
        Self::start_losing(identity, take_reply, 0)
    }

    /// [`Self::start`], closing the connection instead of answering the first `lost` takes.
    fn start_losing(
        identity: &crate::control::identity::ControlIdentity,
        take_reply: Option<crate::control::protocol::OwnershipTakeReply>,
        lost: usize,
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
        let tokens = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let tokens_thread = std::sync::Arc::clone(&tokens);
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let give = std::sync::Arc::new(std::sync::Mutex::new(GiveReply::Accept));
        let give_thread = std::sync::Arc::clone(&give);
        let info = std::sync::Arc::new(std::sync::Mutex::new(None::<serde_json::Value>));
        let info_thread = std::sync::Arc::clone(&info);
        let up_with = std::sync::Arc::new(std::sync::Mutex::new(None::<std::path::PathBuf>));
        let up_with_thread = std::sync::Arc::clone(&up_with);
        let unanswered = std::sync::Arc::new(std::sync::Mutex::new(None::<&'static str>));
        let unanswered_thread = std::sync::Arc::clone(&unanswered);
        let info_error = std::sync::Arc::new(std::sync::Mutex::new(None::<&'static str>));
        let info_error_thread = std::sync::Arc::clone(&info_error);
        let replies = std::sync::Arc::new(std::sync::Mutex::new(StubReplies::new()));
        let replies_thread = std::sync::Arc::clone(&replies);
        let during = std::sync::Arc::new(std::sync::Mutex::new(Meanwhile::new()));
        let during_thread = std::sync::Arc::clone(&during);
        let subs_thread = std::sync::Arc::clone(&subscribes);
        let calls_thread = std::sync::Arc::clone(&calls);
        let call_args_thread = std::sync::Arc::clone(&call_args);
        let hellos_thread = std::sync::Arc::clone(&hellos);
        let lost = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(lost));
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
                    let up_with = up_with_thread.lock().unwrap().clone();
                    if up_with.is_some_and(|file| !file.exists()) {
                        continue;
                    }
                    // every connection on its own task: the persistent connection never keeps a
                    // one-shot call waiting
                    let acceptor = acceptor.clone();
                    let host_id = host_id.clone();
                    let take_reply = take_reply.clone();
                    let give_thread = std::sync::Arc::clone(&give_thread);
                    let info_thread = std::sync::Arc::clone(&info_thread);
                    let unanswered_thread = std::sync::Arc::clone(&unanswered_thread);
                    let info_error_thread = std::sync::Arc::clone(&info_error_thread);
                    let replies_thread = std::sync::Arc::clone(&replies_thread);
                    let during_thread = std::sync::Arc::clone(&during_thread);
                    let subs_thread = std::sync::Arc::clone(&subs_thread);
                    let calls_thread = std::sync::Arc::clone(&calls_thread);
                    let call_args_thread = std::sync::Arc::clone(&call_args_thread);
                    let hellos_thread = std::sync::Arc::clone(&hellos_thread);
                    let tokens_thread = std::sync::Arc::clone(&tokens_thread);
                    let lost = std::sync::Arc::clone(&lost);
                    let stop_thread = std::sync::Arc::clone(&stop_thread);
                    tokio::spawn(async move {
                        let Ok(Ok(tls)) = tokio::time::timeout(
                            std::time::Duration::from_secs(2),
                            acceptor.accept(stream),
                        )
                        .await
                        else {
                            return;
                        };
                        let (mut reader, mut writer) = tokio::io::split(tls);
                        let first = match crate::control::protocol::read_frame(
                            &mut reader,
                            crate::control::MAX_CONTROL_FRAME_BYTES,
                        )
                        .await
                        {
                            Ok(Some(frame)) => frame,
                            _ => return,
                        };
                        let crate::control::protocol::ControlFrame::Hello(hello) = first else {
                            return;
                        };
                        let token = hello.token.unwrap_or_default();
                        hellos_thread.lock().unwrap().push(token.clone());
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
                            return;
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
                                        crate::ipc::protocol::from_wire(args).unwrap();
                                    subs_thread.lock().unwrap().push(parsed.chat_id.clone());
                                    let snapshot =
                                        crate::ipc::protocol::to_wire(&serde_json::json!({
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
                                    tokens_thread
                                        .lock()
                                        .unwrap()
                                        .push((cmd.clone(), token.clone()));
                                    call_args_thread.lock().unwrap().push((
                                        cmd.clone(),
                                        crate::ipc::protocol::value_to_json(&args)
                                            .unwrap_or(serde_json::Value::Null),
                                    ));
                                    if *unanswered_thread.lock().unwrap() == Some(cmd.as_str()) {
                                        continue;
                                    }
                                    let give = *give_thread.lock().unwrap();
                                    if cmd == "ownership.give" && give == GiveReply::Hangup {
                                        return;
                                    }
                                    let lose = |n: usize| n.checked_sub(1);
                                    if cmd == "ownership.take"
                                        && lost
                                            .try_update(Ordering::SeqCst, Ordering::SeqCst, lose)
                                            .is_ok()
                                    {
                                        return;
                                    }
                                    let info_error = *info_error_thread.lock().unwrap();
                                    let meanwhile = during_thread.lock().unwrap().remove(&*cmd);
                                    if let Some(act) = meanwhile {
                                        act();
                                    }
                                    let reply = replies_thread.lock().unwrap().get(&*cmd).cloned();
                                    if matches!(reply, Some(None)) {
                                        return;
                                    }
                                    let outcome = if let Some(Some(reply)) = reply {
                                        reply.map(|r| crate::ipc::protocol::to_wire(&r).unwrap())
                                    } else if let (true, Some(why)) =
                                        (cmd == "host.info", info_error)
                                    {
                                        Err(crate::control::protocol::ControlError::unavailable(
                                            why,
                                        ))
                                    } else if cmd == "ownership.give" {
                                        give.wire()
                                    } else if cmd == "ownership.take" {
                                        match &take_reply {
                                            Some(reply) => crate::ipc::protocol::to_wire(reply)
                                                .map_err(
                                                    crate::control::protocol::ControlError::from,
                                                ),
                                            None => Err(
                                                crate::control::protocol::ControlError::bad_request(
                                                    "no take reply",
                                                ),
                                            ),
                                        }
                                    } else if let Some(info) = info_thread
                                        .lock()
                                        .unwrap()
                                        .as_ref()
                                        .filter(|_| cmd == "host.info")
                                    {
                                        crate::ipc::protocol::to_wire(info)
                                            .map_err(crate::control::protocol::ControlError::from)
                                    } else if cmd == "credentials.delete" {
                                        Ok(crate::ipc::protocol::to_wire(&serde_json::json!({
                                            "note": "Take the setting out by hand."
                                        }))
                                        .unwrap())
                                    } else if cmd == "secrets.import" {
                                        // a server that has nothing, and takes all
                                        let args = crate::ipc::protocol::value_to_json(&args);
                                        Ok(crate::ipc::protocol::to_wire(&serde_json::json!({
                                            "added": ["JIRA_TOKEN"], "replaced": [], "skipped": [],
                                            "readers": {"JIRA_TOKEN": "nobody"},
                                            "applied": args.unwrap()["apply"],
                                        }))
                                        .unwrap())
                                    } else if cmd == "secrets.list" {
                                        Ok(crate::ipc::protocol::to_wire(&serde_json::json!([
                                            {"name": "ASKED", "set": false, "waiting": true},
                                            {"name": "JIRA_TOKEN", "set": true, "waiting": false}
                                        ]))
                                        .unwrap())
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
                    });
                }
            });
        });
        Self {
            addr,
            info,
            up_with,
            give,
            unanswered,
            info_error,
            replies,
            during,
            subscribes,
            calls,
            call_args,
            hellos,
            tokens,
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

pub(super) fn server_registry(
    app: &tauri::App<MockRuntime>,
) -> Option<std::sync::Arc<connections::ConnectionRegistry>> {
    crate::features::state_of::<tauri::test::MockRuntime, connections::ConnectionRegistry>(
        app.handle(),
        "server",
    )
}

pub(super) fn stub_identity(dir: &Path) -> crate::control::identity::ControlIdentity {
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
    let old_addr = CLOSED[0];
    save_host(
        &app,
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
    let registry = server_registry(&app).expect("server registry");
    let old_client = registry.get("host-1").expect("connected as it was added");
    let stub = ControlStub::start(&identity, None);
    let updated = call(
        &app,
        "server_host_update",
        json!({"id": "host-1", "patch": {"address": stub.addr.to_string()}}),
    )
    .unwrap();
    assert_eq!(updated["address"], stub.addr.to_string());
    let new_client = registry
        .get("host-1")
        .expect("connected to the new address");
    assert!(
        !std::sync::Arc::ptr_eq(&old_client, &new_client),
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
    save_host(
        &app,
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
    save_host(
        &app,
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
        store::Place::default(),
        None,
    )
    .unwrap();
    call(
        &app,
        "server_follow_subscribe",
        json!({"hostId": host_id, "chatId": "chat-x", "afterSeq": null}),
    )
    .unwrap();
    let second = registry.get(&host_id).expect("second persistent client");
    assert!(!std::sync::Arc::ptr_eq(&old_client, &second));
    assert_eq!(stub.hellos.lock().unwrap().as_slice(), ["tok", "tok2"]);

    // saving the same host id again also drops the stale client
    save_host(
        &app,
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

/// P8R-N12: a client that ends with a followed chat says so once, under the id its window knows, so
/// the pane follows again on the next client; and an id is one subscription's for good, so the pane's
/// late unsubscribe never ends another's. Nothing is said when the feature stops.
#[test]
fn a_followed_chat_is_told_when_its_client_ends_and_ids_are_never_used_again() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let app = server_app();
    let told = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = told.clone();
    app.listen_any(connections::FOLLOW_RESYNC, move |event| {
        let said: serde_json::Value = serde_json::from_str(event.payload()).unwrap();
        assert_eq!(said["hostId"], "host-1");
        assert_eq!(said["snapshot"]["resync"], true);
        sink.lock()
            .unwrap()
            .push(said["subscriptionId"].as_u64().unwrap());
    });
    let host_dir = tempfile::tempdir().unwrap();
    let identity = stub_identity(host_dir.path());
    let old = ControlStub::start(&identity, None);
    add_host(&app, &identity, &old.addr.to_string());
    let follow = || {
        let args = json!({"hostId": "host-1", "chatId": "chat-x", "afterSeq": null});
        let reply = call(&app, "server_follow_subscribe", args).unwrap();
        reply["subscriptionId"].as_u64().unwrap()
    };
    let move_to = |stub: &ControlStub| {
        let patch = json!({"id": "host-1", "patch": {"address": stub.addr.to_string()}});
        call(&app, "server_host_update", patch).unwrap();
    };
    let first = follow();
    assert!(told.lock().unwrap().is_empty());
    let new = ControlStub::start(&identity, None);
    move_to(&new);
    assert_eq!(*told.lock().unwrap(), [first]);

    let second = follow();
    assert_ne!(first, second);
    // what the pane does with its old subscription, after it has a new one
    let stale = json!({"hostId": "host-1", "subscriptionId": first});
    call(&app, "server_follow_unsubscribe", stale).unwrap();
    move_to(&old);
    assert_eq!(*told.lock().unwrap(), [first, second], "still followed");

    follow();
    crate::features::stop_feature(app.handle(), "server", true);
    assert_eq!(told.lock().unwrap().len(), 2, "the feature is off");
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
    save_host(
        &app,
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

// ----- round 3: moving a chat, the connection at launch, setup and Docker -----

/// Opens a fresh vault in the `main` window.
fn open_vault(app: &tauri::App<MockRuntime>) -> (tempfile::TempDir, std::path::PathBuf) {
    let vault = tempfile::tempdir().unwrap();
    let root = vault.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("Projects/Demo")).unwrap();
    let state = app.state::<crate::state::AppState>();
    *state.get_or_create("main").workspace_root.write() = Some(root.clone());
    (vault, root)
}

/// Saves the fixture chat with no owner key: a chat from before ownership existed.
fn unowned_note(root: &Path) -> String {
    let note = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/agent-chat-notes/basic.md"),
    )
    .unwrap();
    let chat_id = crate::agent::chat_store::meta_from_text(&note)
        .unwrap()
        .unwrap()
        .chat_id;
    crate::agent::chat_store::save(root, &chat_id, &note, None).unwrap();
    chat_id
}

/// The fixture chat, owned by this desktop.
fn owned_note(app: &tauri::App<MockRuntime>, root: &Path) -> String {
    let chat_id = unowned_note(root);
    let device = crate::device::desktop_id(&app.path().app_data_dir().unwrap()).unwrap();
    crate::agent::chat_store::claim_if_unowned(
        root,
        &chat_id,
        &device,
        1_000,
        &crate::agent::chat_store::Quiet,
    )
    .unwrap();
    chat_id
}

/// Rewrites who owns the note, as a sync that brings another device's copy does.
fn set_owner(root: &Path, chat_id: &str, owner: &str, epoch: u32) {
    use crate::agent::chat_store;
    let path = chat_store::find(root, chat_id).unwrap().unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    let kept: Vec<_> = text
        .lines()
        .filter(|l| !l.starts_with("writer-chat-owner"))
        .collect();
    let owned = kept.join("\n").replacen(
        "writer-chat-title:",
        &format!("writer-chat-owner: {owner}\nwriter-chat-owner-epoch: {epoch}\nwriter-chat-owner-at: 1000\nwriter-chat-title:"),
        1,
    );
    std::fs::write(&path, owned + "\n").unwrap();
}

fn owner_of(root: &Path, chat_id: &str) -> Option<String> {
    crate::agent::chat_store::load(root, chat_id)
        .unwrap()
        .0
        .owner
}

fn add_host(
    app: &tauri::App<MockRuntime>,
    identity: &crate::control::identity::ControlIdentity,
    address: &str,
) {
    save_host(
        app,
        json!({
            "host": {
                "id": "host-1",
                "name": "Studio",
                "address": address,
                "hostId": identity.host_id,
                "deviceId": "host-device"
            },
            "token": "tok",
            "pin": identity.pin
        }),
    )
    .unwrap();
}

fn gives(stub: &ControlStub) -> usize {
    stub.calls
        .lock()
        .unwrap()
        .iter()
        .filter(|c| *c == "ownership.give")
        .count()
}

#[test]
fn an_unowned_chat_moves_to_the_host() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let app = server_app();
    let (_vault, root) = open_vault(&app);
    let chat_id = unowned_note(&root);
    assert_eq!(
        call(&app, "server_can_move_chat", json!({ "owner": null })).unwrap(),
        true
    );
    let outcome = connections::desktop_handoff_to_host_with(
        &app.handle().clone(),
        &chat_id,
        "host-device",
        None,
    )
    .expect("an unowned chat is claimed, then moved");
    assert_eq!(outcome.epoch, 2);
}

#[test]
fn a_configured_host_is_connected_without_any_command() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let app = server_app();
    let host_dir = tempfile::tempdir().unwrap();
    let identity = stub_identity(host_dir.path());
    let stub = ControlStub::start(&identity, None);
    add_host(&app, &identity, &stub.addr.to_string());
    let connected = wait_for(std::time::Duration::from_secs(5), || {
        !stub.hellos.lock().unwrap().is_empty()
    });
    server_registry(&app).unwrap().stop_all();
    assert!(connected, "no Hello after the host was added");
}

/// The launch path: the host is already stored when the feature starts, and so is a chat it was
/// given and never confirmed.
#[test]
fn a_stored_host_is_connected_when_the_feature_starts() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let host_dir = tempfile::tempdir().unwrap();
    let identity = stub_identity(host_dir.path());
    let stub = ControlStub::start(&identity, None);
    let dir = tempfile::tempdir().unwrap();
    let settings = crate::features::tests::settings_with(dir.path(), &[]);
    let appdata = dir.path().join("appdata");
    std::fs::create_dir_all(&appdata).unwrap();
    let mut context = test_context();
    context.config_mut().app.app_directories_override = Some(
        tauri::utils::config::AppDirectoriesOverride::Root(appdata.clone()),
    );
    let mut record = record_with("host-1", None, None);
    record.address = stub.addr.to_string();
    record.host_id = identity.host_id.clone();
    let host_device = record.device_id.clone();
    let pin = identity.pin.clone();
    let vault = tempfile::tempdir().unwrap();
    let root = vault.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("Projects/Demo")).unwrap();
    let chat_id = unowned_note(&root);
    set_owner(&root, &chat_id, &host_device, 2);
    let give = store::PendingGive {
        host: "host-1".into(),
        vault: root.clone(),
        chat_id,
        epoch: 2,
    };
    let mut app = mock_builder()
        .setup(move |app| {
            let secrets = PluginSecrets::new(Box::new(MemoryBackend::default()));
            let data = app.path().app_data_dir().unwrap();
            store::save_host_and_secret(&data, &secrets, record, Some(("tok", &pin)), None)
                .unwrap();
            store::add_pending_give(&data, give).unwrap();
            app.manage(secrets);
            app.manage(crate::state::AppState::new());
            install_features(app.handle(), vec![&Server], &settings);
            Ok(())
        })
        .build(context)
        .expect("the app builds");
    #[allow(deprecated)]
    app.run_iteration(|_, _| {});
    let connected = wait_for(std::time::Duration::from_secs(5), || {
        !stub.hellos.lock().unwrap().is_empty()
    });
    let data = app.path().app_data_dir().unwrap();
    let settled = wait_for(std::time::Duration::from_secs(5), || {
        store::pending_gives(&data, "host-1").unwrap().is_empty()
    });
    server_registry(&app).unwrap().stop_all();
    assert!(connected, "no Hello after the feature started");
    assert!(settled, "the give of the last run is still pending");
    assert_eq!(gives(&stub), 1);
}

/// The host cannot be reached: nothing is given away.
#[test]
fn moving_a_chat_to_an_offline_host_leaves_the_chat_here() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let app = server_app();
    let (_vault, root) = open_vault(&app);
    let chat_id = owned_note(&app, &root);
    let before = owner_of(&root, &chat_id);
    let host_dir = tempfile::tempdir().unwrap();
    let identity = stub_identity(host_dir.path());
    add_host(&app, &identity, CLOSED[0]);
    let began = std::time::Instant::now();
    let moved = call(
        &app,
        "server_move_chat_to_host",
        json!({ "hostId": "host-1", "chatId": chat_id }),
    );
    let waited = began.elapsed();
    server_registry(&app).unwrap().stop_all();
    let err = moved.unwrap_err();
    assert!(
        err.contains("offline") && err.contains("stays here"),
        "{err}"
    );
    assert_eq!(owner_of(&root, &chat_id), before);
    assert!(
        waited < std::time::Duration::from_secs(10),
        "the click waited {waited:?}"
    );
}

/// The host goes away between the check and the delivery: the note already names the host, so it
/// is handed over on the next connect.
#[test]
fn a_lost_give_is_sent_again_on_the_next_connect() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let app = server_app();
    let (_vault, root) = open_vault(&app);
    let chat_id = owned_note(&app, &root);
    let host_dir = tempfile::tempdir().unwrap();
    let identity = stub_identity(host_dir.path());
    let stub = ControlStub::start(&identity, None);
    *stub.give.lock().unwrap() = GiveReply::Hangup;
    add_host(&app, &identity, &stub.addr.to_string());
    let moved = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let sink = moved.clone();
    app.listen_any("server:chat-moved", move |e| {
        sink.lock().unwrap().push(e.payload().to_string());
    });
    let first = call(
        &app,
        "server_move_chat_to_host",
        json!({ "hostId": "host-1", "chatId": chat_id }),
    );
    assert_eq!(gives(&stub), 1);
    *stub.give.lock().unwrap() = GiveReply::Accept;
    let again = wait_for(std::time::Duration::from_secs(8), || gives(&stub) >= 2);
    let calls = stub.calls.lock().unwrap().clone();
    assert!(again, "calls: {calls:?}");
    let err = first.unwrap_err();
    assert!(err.contains("keeps trying"), "{err}");
    assert_eq!(owner_of(&root, &chat_id).as_deref(), Some("host-device"));
    assert_eq!(
        moved.lock().unwrap().len(),
        1,
        "the pane learns of the move"
    );
    let (_, on_disk) = crate::agent::chat_store::load(&root, &chat_id).unwrap();
    let last = stub.call_args.lock().unwrap().last().cloned().unwrap();
    assert_eq!(last.1["markdown"], on_disk);
    // acknowledged: nothing is left to send on a later connect
    let data = app.path().app_data_dir().unwrap();
    assert!(wait_for(std::time::Duration::from_secs(2), || {
        store::pending_gives(&data, "host-1").unwrap().is_empty()
    }));
    server_registry(&app).unwrap().stop_all();
}

/// A crash between the record of a give and the note naming the host: the chat was never given.
#[test]
fn a_recorded_give_whose_note_was_never_written_is_dropped() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let app = server_app();
    let (_vault, root) = open_vault(&app);
    let chat_id = owned_note(&app, &root);
    let data = app.path().app_data_dir().unwrap();
    let give = store::PendingGive {
        host: "host-1".into(),
        vault: root,
        chat_id,
        epoch: 2,
    };
    store::add_pending_give(&data, give).unwrap();
    let host_dir = tempfile::tempdir().unwrap();
    let identity = stub_identity(host_dir.path());
    let stub = ControlStub::start(&identity, None);
    add_host(&app, &identity, &stub.addr.to_string());
    let dropped = wait_for(std::time::Duration::from_secs(5), || {
        store::pending_gives(&data, "host-1").unwrap().is_empty()
    });
    server_registry(&app).unwrap().stop_all();
    assert!(dropped);
    assert_eq!(gives(&stub), 0, "the note is still this desktop's");
}

/// The host connects between the record of a give and the note naming it: the record must stay, or
/// the chat would never be sent.
#[test]
fn a_connect_while_a_chat_is_being_given_keeps_the_give() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let m = Moving::new(true);
    let give = store::PendingGive {
        host: "host-1".into(),
        vault: m.root.clone(),
        chat_id: m.chat_id.clone(),
        epoch: 2,
    };
    let registry = m.registry();
    let giving = registry.giving(&give).unwrap_or_else(|e| panic!("{e}"));
    store::add_pending_give(&m.data(), give).unwrap();
    registry.deliver_pending(m.app.handle(), "host-1");
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert_eq!(gives(&m.stub), 0, "the note is still this desktop's");
    assert_eq!(m.pending(), 1);
    // the note never named the host after all
    drop(giving);
    assert!(m.within(8, || m.pending() == 0));
    assert_eq!(gives(&m.stub), 0);
}

/// The host answers that it does not take the chat: the chat comes back, and the user is told.
#[test]
fn a_refused_give_brings_the_chat_back() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let app = server_app();
    let (_vault, root) = open_vault(&app);
    let chat_id = owned_note(&app, &root);
    let before = owner_of(&root, &chat_id);
    let host_dir = tempfile::tempdir().unwrap();
    let identity = stub_identity(host_dir.path());
    let stub = ControlStub::start(&identity, None);
    *stub.give.lock().unwrap() = GiveReply::Refuse;
    add_host(&app, &identity, &stub.addr.to_string());
    let moved = call(
        &app,
        "server_move_chat_to_host",
        json!({ "hostId": "host-1", "chatId": chat_id }),
    );
    server_registry(&app).unwrap().stop_all();
    let err = moved.unwrap_err();
    assert!(err.contains("stays here"), "{err}");
    assert_eq!(owner_of(&root, &chat_id), before);
    let data = app.path().app_data_dir().unwrap();
    assert!(store::pending_gives(&data, "host-1").unwrap().is_empty());
}

/// `/take` from the phone: the reply travels on the connection the question came from, so a
/// handoff answered there is sent again on the next connect too.
#[test]
fn a_chat_taken_from_the_phone_is_handed_over_on_the_next_connect() {
    use connection::AskHandler;
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let app = server_app();
    let (_vault, root) = open_vault(&app);
    let chat_id = owned_note(&app, &root);
    let host_dir = tempfile::tempdir().unwrap();
    let identity = stub_identity(host_dir.path());
    add_host(&app, &identity, CLOSED[0]);
    let ask = connections::DesktopAsk {
        app: app.handle().clone(),
        host_id: "host-1".into(),
        expected_device_id: "host-device".into(),
        registry: std::sync::Arc::downgrade(&server_registry(&app).unwrap()),
    };
    let reply = ask
        .answer(
            "ownership.request",
            json!({ "chatId": chat_id, "hostDeviceId": "host-device", "requester": "host" }),
        )
        .unwrap();
    assert_eq!(reply["accepted"], true);
    let stub = ControlStub::start(&identity, None);
    call(
        &app,
        "server_host_update",
        json!({"id": "host-1", "patch": {"address": stub.addr.to_string()}}),
    )
    .unwrap();
    let sent = wait_for(std::time::Duration::from_secs(8), || gives(&stub) == 1);
    server_registry(&app).unwrap().stop_all();
    assert!(sent, "calls: {:?}", stub.calls.lock().unwrap());
}

/// A fake `docker` whose container runs, with `rules` first.
fn fake_docker_running(dir: &Path, log: &Path, rules: &str) -> std::path::PathBuf {
    fake_docker_in(
        dir,
        "fake-docker",
        &format!(
            r#"#!/bin/sh
case $1 in --context) shift 2;; esac
printf '%s\n' "$*" >> '{log}'
{rules}
if [ "$1" = "inspect" ]; then echo true false 0; exit 0; fi
exit 0
"#,
            log = log.display()
        ),
    )
}

const PAIR_LINE: &str = "0123456789abcdef0123456789abcdef 0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef PAIRCODE12345678";

/// The first index scan of a large vault can take minutes: the server is paired meanwhile.
#[test]
fn a_vault_that_opens_slowly_is_still_paired() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let docker = fake_docker_running(
        dir.path(),
        &log,
        r#"case "$*" in
  *"serve health"*) echo 'writer serve health: the vault is not open yet: it is still being read' >&2; exit 1;;
esac"#,
    );
    let _guard = DockerOverrideGuard::new(&docker);
    let _app_guard = app_lock();
    let app = app();
    let _ = call(&app, "server_start_and_pair", start_input("127.0.0.1:9"));
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(logged.contains("serve pair"), "{logged}");
}

/// Before the host process is up (the entrypoint still changes a large vault's group) setup keeps
/// waiting, well past the 30 s it used to allow.
#[test]
fn setup_waits_for_the_host_process_while_the_container_runs() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let count = dir.path().join("count");
    let docker = fake_docker_running(
        dir.path(),
        &log,
        &format!(
            r#"case "$*" in
  *"serve health"*)
    n=0; [ -e '{count}' ] && read -r n < '{count}'
    n=$((n + 1)); echo "$n" > '{count}'
    if [ "$n" -ge 4 ]; then exit 0; fi
    echo 'writer serve health: no health record (is the host running?)' >&2; exit 1;;
  *"serve pair"*) echo '{PAIR_LINE}'; exit 0;;
esac"#,
            count = count.display()
        ),
    );
    let _guard = DockerOverrideGuard::new(&docker);
    let _app_guard = app_lock();
    let app = app();
    let err = call(&app, "server_start_and_pair", start_input("127.0.0.1:9")).unwrap_err();
    let logged = std::fs::read_to_string(&log).unwrap();
    let first_pair = logged.find("serve pair").expect("paired once it is up");
    assert_eq!(
        logged[..first_pair].matches("serve health").count(),
        4,
        "no pairing code is asked before the host process is up: {logged}"
    );
    // the server is up and still not reachable at the address: that is the answer
    assert!(err.contains("could not be reached"), "{err}");
    assert!(logged.contains("rm -f writer-server"), "{logged}");
}

/// A container that exits or keeps restarting fails at once.
#[test]
fn a_container_that_stops_while_starting_fails_at_once() {
    for state in ["false false 0", "true true 0", "true false 2"] {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("docker.log");
        let docker = fake_docker_running(
            dir.path(),
            &log,
            &format!(
                r#"if [ "$1" = "inspect" ]; then echo {state}; exit 0; fi
case "$*" in *"serve health"*) exit 1;; esac"#
            ),
        );
        let _guard = DockerOverrideGuard::new(&docker);
        let _app_guard = app_lock();
        let app = app();
        let began = std::time::Instant::now();
        let err = call(&app, "server_start_and_pair", start_input("127.0.0.1:9")).unwrap_err();
        assert!(
            began.elapsed() < std::time::Duration::from_secs(15),
            "{state}: {:?}",
            began.elapsed()
        );
        assert!(err.contains("stopped while starting"), "{state}: {err}");
    }
}

#[test]
fn a_failed_probe_or_pull_shows_dockers_own_reason() {
    let dir = tempfile::tempdir().unwrap();
    let down = fake_docker_in(
        dir.path(),
        "down",
        "#!/bin/sh\necho 'Cannot connect to the Docker daemon' >&2\nexit 1\n",
    );
    let full = fake_docker_in(dir.path(), "full", "#!/bin/sh\ncase $1 in --context) shift 2;; esac\nif [ \"$1 $2\" = 'image inspect' ]; then exit 1; fi\nif [ \"$1\" = pull ]; then echo 'no space left on device' >&2; exit 1; fi\nexit 0\n");
    for (docker, want) in [(&down, "Start Docker"), (&full, "no space left on device")] {
        let _guard = DockerOverrideGuard::new(docker);
        let _app_guard = app_lock();
        let app = app();
        let mut input = start_input("127.0.0.1:9");
        input["input"]["context"] = json!("default");
        let err = call(&app, "server_start_and_pair", input).unwrap_err();
        assert!(err.contains(want), "{err}");
        let shown = call(
            &app,
            "server_container_logs",
            json!({"container": "writer-server", "context": "default", "lines": 80}),
        )
        .unwrap();
        assert!(shown.as_str().unwrap().contains(want), "{shown}");
    }
}

#[test]
fn the_current_context_is_read_without_a_context_flag() {
    let dir = tempfile::tempdir().unwrap();
    let docker = fake_docker_in(
        dir.path(),
        "fake-docker",
        "#!/bin/sh\nif [ \"$1\" = --context ]; then echo \"$2\"; else echo desk-local; fi\n",
    );
    let _guard = DockerOverrideGuard::new(&docker);
    assert_eq!(commands::resolve_current_context().unwrap(), "desk-local");
}

/// An empty list would offer only `default`, possibly another machine than the user works on.
#[test]
fn a_failed_context_list_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let docker = fake_docker_in(
        dir.path(),
        "fake-docker",
        "#!/bin/sh\necho 'config.json: permission denied' >&2\nexit 1\n",
    );
    let _guard = DockerOverrideGuard::new(&docker);
    let _app_guard = app_lock();
    let app = app();
    let err = call(&app, "server_docker_info", json!({})).unwrap_err();
    assert!(err.contains("permission denied"), "{err}");
    assert!(commands::resolve_current_context().is_err());
}

#[test]
fn a_vault_path_below_a_system_root_or_with_dot_dot_is_refused() {
    for bad in [
        "/etc/ssh",
        "/usr/local",
        "/var/lib",
        "/home/a/../../etc",
        "/srv/../etc",
        "/home/u/notes/..",
        "/var/home/u",
        "/System/Volumes/Data/Users/u",
        "/private/etc",
        "/private/etc/ssh",
        "/lib64/x",
        "/root/.ssh",
        "/home/u/.ssh",
        "/home/u/.ssh/keys",
        "/tmp",
        "/mnt",
        "/srv",
        "/media",
        "/data",
        "/Volumes",
        "/var/lib/docker",
        "/var/lib/docker/volumes",
    ] {
        assert!(
            commands::vault_target(Some(bad.into()), None).is_err(),
            "{bad}"
        );
    }
    for good in [
        "/srv/vault",
        "/opt/notes",
        "/var/lib/writer/vault",
        "/home/a/notes",
        "/var/home/a/notes",
        "/Users/a/notes",
        "/System/Volumes/Data/Users/a/notes",
        "/run/media/a/disk/notes",
        "/mnt/nas/notes",
        "/Volumes/Disk/notes",
        "/root/notes",
        "/home/a/notes..old",
    ] {
        assert!(
            commands::vault_target(Some(good.into()), None).is_ok(),
            "{good}"
        );
    }
}

#[test]
fn a_path_docker_cannot_mount_says_what_to_write() {
    for bad in ["~/Notes", "notes"] {
        let err = commands::vault_target(Some(bad.into()), None).unwrap_err();
        assert!(err.contains("full path"), "{bad}: {err}");
    }
    for bad in ["/home/u/a,b", "/home/u/a\"b"] {
        let err = commands::vault_target(Some(bad.into()), None).unwrap_err();
        assert!(err.contains("comma or a quote"), "{bad}: {err}");
    }
}

/// A record and a container from before contexts were recorded and containers labelled; `script` is
/// what Docker answers.
fn old_record(
    script: &str,
) -> (
    tempfile::TempDir,
    tempfile::TempDir,
    PluginSecrets,
    DockerOverrideGuard,
    std::path::PathBuf,
) {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let docker = fake_docker_in(
        dir.path(),
        "fake-docker",
        &format!(
            "#!/bin/sh\n# (no Labels here)\nprintf '%s\\n' \"$*\" >> '{}'\n{script}\n",
            log.display()
        ),
    );
    let guard = DockerOverrideGuard::new(&docker);
    let (data, secrets) = temp_hosts();
    let mut rec = record_with("old", Some("writer-server"), Some("writer-data"));
    rec.context = None;
    rec.setup = None;
    store::store_host_secret(&secrets, &rec.host_id, "tok", "pin").unwrap();
    store::upsert(data.path(), rec).unwrap();
    (dir, data, secrets, guard, log)
}

/// Nothing shows that the container and the volumes are an old record's own: Remove takes the entry
/// alone, says so, and Docker only looks. Stop still works, and says when the context was a guess.
#[test]
fn only_the_entry_of_an_old_record_is_removed() {
    for (script, stops) in [
        ("exit 0", true),
        (
            "echo 'Error: No such container: writer-server' >&2; exit 1",
            false,
        ),
    ] {
        let (_dir, data, secrets, _guard, log) = old_record(script);
        let host = store::find(data.path(), "old").unwrap().unwrap();
        assert_eq!(
            commands::behind(&host).unwrap(),
            questions::Behind::Unknown,
            "{script}"
        );
        let stopped = commands::stop_host_in(data.path(), &secrets, "old");
        assert_eq!(stopped.is_ok(), stops, "{stopped:?}");
        if let Err(e) = stopped {
            assert!(e.to_string().contains("was not recorded"), "{e}");
        }
        std::fs::remove_file(&log).unwrap();
        remove_now(data.path(), &secrets, "old", true).unwrap();
        assert!(store::find(data.path(), "old").unwrap().is_none());
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(logged.lines().all(|l| l.contains(" inspect ")), "{logged}");
    }
}

#[test]
fn a_colour_coded_token_is_still_found() {
    assert_eq!(
        commands::claude_token_from_stdout("\u{1b}[32msk-ant-oat01-abc123\u{1b}[0m\n"),
        Some("sk-ant-oat01-abc123".into())
    );
}

/// Runs one login over `script` and returns the shown text and the finish event.
fn run_fake_login(script: &str) -> (String, serde_json::Value) {
    let dir = tempfile::tempdir().unwrap();
    let program = fake_docker_in(dir.path(), "fake-claude", script);
    let _guard = ClaudeProgramGuard::new(&program);
    let app = app_with_login_host();
    let shown = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let finished = std::sync::Arc::new(std::sync::Mutex::new(None::<serde_json::Value>));
    let window = app.get_webview_window("main").unwrap();
    let sink = shown.clone();
    window.listen("server:login-output", move |e| {
        let v: serde_json::Value = serde_json::from_str(e.payload()).unwrap();
        sink.lock().unwrap().push_str(v["text"].as_str().unwrap());
    });
    let sink = finished.clone();
    window.listen("server:login-finished", move |e| {
        *sink.lock().unwrap() = Some(serde_json::from_str(e.payload()).unwrap());
    });
    call(
        &app,
        "server_login_start",
        json!({"id": LOGIN_HOST, "backend": "claude"}),
    )
    .unwrap();
    assert!(
        wait_for(std::time::Duration::from_secs(20), || finished
            .lock()
            .unwrap()
            .is_some()),
        "the login finished"
    );
    let shown = shown.lock().unwrap().clone();
    let done = finished.lock().unwrap().clone().unwrap();
    (shown, done)
}

/// The sign-in CLI gets a terminal, wide enough that a token is never wrapped.
#[test]
fn the_login_command_runs_in_a_wide_terminal() {
    let (shown, _) = run_fake_login(
        "#!/bin/sh\ntest -t 0 || { echo 'stdin is no terminal'; exit 3; }\ntest -t 1 || { echo 'stdout is no terminal'; exit 3; }\necho \"size $(stty size)\"\n",
    );
    let width: u32 = shown
        .split("size ")
        .nth(1)
        .and_then(|s| s.split_whitespace().nth(1))
        .and_then(|w| w.parse().ok())
        .unwrap_or_else(|| panic!("{shown}"));
    assert!(width >= 1000, "{shown}");
}

/// Colour codes, also split across writes, hide no token, and none reaches the dialog.
#[test]
fn a_coloured_login_forwards_the_token_and_shows_plain_text() {
    let (shown, done) = run_fake_login(
        "#!/bin/sh\nprintf '\\033[1mYour token\\033[0m: \\033[3'\nsleep 0.2\nprintf '2msk-ant-oat01-abc'\nsleep 0.2\nprintf '123\\033[0m\\n'\n",
    );
    assert!(shown.contains("Your token: [redacted]"), "{shown:?}");
    assert!(
        !shown.contains('\u{1b}') && !shown.contains("abc"),
        "{shown:?}"
    );
    let err = done["error"].as_str().unwrap();
    assert!(!err.contains("no sk-ant-"), "{err}");
}

// ----- round 3, second pass: every give is delivered, every refusal leaves an owner -----

/// The fixture chat on this desktop, and a stub host that is configured and connected.
struct Moving {
    app: tauri::App<MockRuntime>,
    root: std::path::PathBuf,
    chat_id: String,
    stub: ControlStub,
    /// The chats the panes were told have come back.
    returned: std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
    _dirs: [tempfile::TempDir; 2],
}

impl Moving {
    fn new(owned: bool) -> Self {
        let app = server_app();
        let (vault, root) = open_vault(&app);
        let chat_id = if owned {
            owned_note(&app, &root)
        } else {
            unowned_note(&root)
        };
        let host_dir = tempfile::tempdir().unwrap();
        let identity = stub_identity(host_dir.path());
        let stub = ControlStub::start(&identity, None);
        add_host(&app, &identity, &stub.addr.to_string());
        let returned = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = returned.clone();
        app.listen_any("server:chat-returned", move |e| {
            sink.lock()
                .unwrap()
                .push(serde_json::from_str(e.payload()).unwrap());
        });
        let moving = Self {
            app,
            root,
            chat_id,
            stub,
            returned,
            _dirs: [vault, host_dir],
        };
        assert!(moving.within(5, || moving.registry().is_connected("host-1")));
        // the run started by the connection finds nothing to send, and ends
        std::thread::sleep(std::time::Duration::from_millis(300));
        moving
    }

    fn registry(&self) -> std::sync::Arc<connections::ConnectionRegistry> {
        server_registry(&self.app).unwrap()
    }

    fn within(&self, secs: u64, check: impl FnMut() -> bool) -> bool {
        wait_for(std::time::Duration::from_secs(secs), check)
    }

    fn host_answers(&self, give: GiveReply) {
        *self.stub.give.lock().unwrap() = give;
    }

    fn device(&self) -> String {
        crate::device::desktop_id(&self.data()).unwrap()
    }

    fn data(&self) -> std::path::PathBuf {
        self.app.path().app_data_dir().unwrap()
    }

    fn pending(&self) -> usize {
        store::pending_gives(&self.data(), "host-1").unwrap().len()
    }

    fn waiting(&self) -> store::WaitingChats {
        let found = store::find_with_waiting(&self.data(), "host-1").unwrap();
        found.unwrap().1
    }

    fn move_to_host(&self) -> Result<serde_json::Value, String> {
        call(
            &self.app,
            "server_move_chat_to_host",
            json!({ "hostId": "host-1", "chatId": self.chat_id }),
        )
    }

    /// `/take` from the phone. The reply is dropped, as a closed connection drops it.
    fn take_from_phone(&self) {
        use connection::AskHandler;
        let reply = connections::DesktopAsk {
            app: self.app.handle().clone(),
            host_id: "host-1".into(),
            expected_device_id: "host-device".into(),
            registry: std::sync::Arc::downgrade(&self.registry()),
        }
        .answer(
            "ownership.request",
            json!({ "chatId": self.chat_id, "hostDeviceId": "host-device", "requester": "host" }),
        )
        .unwrap();
        assert_eq!(reply["accepted"], true);
    }

    fn meta(&self) -> crate::agent::chat_store::ChatMeta {
        let (_, text) = crate::agent::chat_store::load(&self.root, &self.chat_id).unwrap();
        crate::agent::chat_store::meta_from_text(&text)
            .unwrap()
            .unwrap()
    }
}

impl Drop for Moving {
    fn drop(&mut self) {
        if let Some(registry) = server_registry(&self.app) {
            registry.stop_all();
        }
    }
}

/// The connection came back while the chat was summarized: it is up when the note names the host,
/// and the reply went out on the dead one.
#[test]
fn a_take_answered_while_connected_is_delivered_without_a_new_connect() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let m = Moving::new(true);
    m.take_from_phone();
    assert!(
        m.within(10, || gives(&m.stub) == 1 && m.pending() == 0),
        "sent {} times, {} pending",
        gives(&m.stub),
        m.pending()
    );
    assert_eq!(
        m.stub.hellos.lock().unwrap().len(),
        1,
        "the same connection"
    );
    assert_eq!(m.meta().owner.as_deref(), Some("host-device"));
}

/// The host failed and did not go away: no connect will follow, so the chat is sent again here.
#[test]
fn a_move_the_host_failed_is_sent_again_while_connected() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let m = Moving::new(true);
    m.host_answers(GiveReply::Internal);
    let err = m.move_to_host().unwrap_err();
    assert!(!err.contains("is back"), "the server is there: {err}");
    m.host_answers(GiveReply::Accept);
    assert!(
        m.within(15, || gives(&m.stub) >= 2 && m.pending() == 0),
        "sent {} times, {} pending",
        gives(&m.stub),
        m.pending()
    );
    assert_eq!(m.meta().owner.as_deref(), Some("host-device"));
}

/// No answer first, then the host does not take the chat: this desktop has it again, under a new
/// epoch, and the pane is told.
#[test]
fn a_retry_the_host_does_not_take_brings_the_chat_back() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let m = Moving::new(true);
    m.host_answers(GiveReply::Hangup);
    m.move_to_host().unwrap_err();
    m.host_answers(GiveReply::Refuse);
    assert!(
        m.within(25, || m.pending() == 0),
        "calls: {:?}",
        m.stub.calls.lock().unwrap()
    );
    let meta = m.meta();
    assert_eq!(meta.owner, Some(m.device()));
    assert_eq!(
        meta.owner_epoch,
        Some(3),
        "one more than the host was given"
    );
    assert!(m.within(2, || m.returned.lock().unwrap().len() == 1));
    let told = m.returned.lock().unwrap()[0].clone();
    assert_eq!(told["chatId"], m.chat_id);
    assert!(
        told["message"].as_str().unwrap().contains("did not take"),
        "{told}"
    );
}

/// The host has the chat, or went on with it: it stays the host's, and nobody is alarmed.
#[test]
fn a_retry_the_host_already_went_on_with_leaves_the_chat_there() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    for answer in [GiveReply::MovedOn, GiveReply::Unexplained] {
        let m = Moving::new(true);
        m.host_answers(GiveReply::Hangup);
        m.move_to_host().unwrap_err();
        m.host_answers(answer);
        assert!(m.within(25, || m.pending() == 0));
        assert_eq!(m.meta().owner.as_deref(), Some("host-device"));
        assert!(m.returned.lock().unwrap().is_empty());
    }
}

/// The same answers to the move itself: taking the chat back would leave two owners.
#[test]
fn a_move_the_host_already_went_on_with_leaves_the_chat_there() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    for (answer, says) in [
        (GiveReply::MovedOn, "already has this chat"),
        (GiveReply::Unexplained, "may already have it"),
    ] {
        let m = Moving::new(true);
        m.host_answers(answer);
        let err = m.move_to_host().unwrap_err();
        assert!(err.contains(says) && !err.contains("stays here"), "{err}");
        assert_eq!(m.meta().owner.as_deref(), Some("host-device"));
        assert_eq!(m.meta().owner_epoch, Some(2), "as the host was given it");
        assert_eq!(m.pending(), 0);
        assert!(m.returned.lock().unwrap().is_empty());
        assert_eq!(gives(&m.stub), 1, "it is not sent again");
    }
}

/// A declined move leaves the chat here under a newer epoch than the host was sent, with the
/// session it had, and the pane learns the new owner keys.
#[test]
fn a_declined_move_takes_the_chat_back_at_a_newer_epoch() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    for owned in [true, false] {
        let m = Moving::new(owned);
        let before = m.meta();
        m.host_answers(GiveReply::Refuse);
        let err = m.move_to_host().unwrap_err();
        assert!(err.contains("stays here"), "{err}");
        let after = m.meta();
        assert_eq!(after.owner, Some(m.device()), "owned: {owned}");
        assert_eq!(after.owner_epoch, Some(3), "owned: {owned}");
        assert_eq!(after.session_id, before.session_id);
        assert_eq!(m.pending(), 0);
        assert!(m.within(2, || m.returned.lock().unwrap().len() == 1));
    }
}

/// The handoff itself fails (here a device id no note may name as owner).
#[test]
fn a_failed_handoff_leaves_the_note_as_it_was() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let app = server_app();
    let (_vault, root) = open_vault(&app);
    for owned in [false, true] {
        let chat_id = if owned {
            owned_note(&app, &root)
        } else {
            unowned_note(&root)
        };
        let before = crate::agent::chat_store::load(&root, &chat_id).unwrap().1;
        connections::desktop_handoff_to_host_with(
            &app.handle().clone(),
            &chat_id,
            "host_device",
            None,
        )
        .unwrap_err();
        let after = crate::agent::chat_store::load(&root, &chat_id).unwrap().1;
        assert_eq!(after, before, "owned: {owned}");
        let data = app.path().app_data_dir().unwrap();
        assert!(store::pending_gives(&data, "host-1").unwrap().is_empty());
    }
}

/// The summary takes minutes: the chat goes only as it was when the summary began. Another device
/// that took it meanwhile keeps it, an unowned one too; the pane's own claim of it is no change.
#[test]
fn a_chat_that_changed_hands_during_the_summary_is_not_handed_off() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let app = server_app();
    let data = app.path().app_data_dir().unwrap();
    let device = crate::device::desktop_id(&data).unwrap();
    for (owned, taker, epoch, moves) in [
        (true, "other-device", 2, false),
        (true, device.as_str(), 2, false),
        (false, "other-device", 1, false),
        (false, device.as_str(), 1, true),
    ] {
        let (_vault, root) = open_vault(&app);
        let chat_id = if owned {
            owned_note(&app, &root)
        } else {
            unowned_note(&root)
        };
        let asked = std::cell::Cell::new(0);
        // the second question comes after the summary
        let may_go = || {
            asked.set(asked.get() + 1);
            if asked.get() == 2 {
                set_owner(&root, &chat_id, taker, epoch);
            }
            Ok(())
        };
        let registry =
            connections::ConnectionRegistry::new(crate::features::scope::Spawner::detached());
        store::ensure_host_for_tests(&data, "host-1");
        let done = connections::desktop_handoff_to_host(
            app.handle(),
            &registry,
            connections::HandoffTo {
                chat_id: &chat_id,
                host_id: "host-1",
                device_id: "host-device",
                sessions: None,
                may_go: &may_go,
            },
        );
        let case = format!("owned: {owned}, taken by {taker}");
        assert_eq!(asked.get(), 2, "{case}");
        assert_eq!(done.is_ok(), moves, "{case}");
        let owner = if moves { "host-device" } else { taker };
        assert_eq!(owner_of(&root, &chat_id).as_deref(), Some(owner), "{case}");
        let pending = store::pending_gives(&data, "host-1").unwrap();
        assert_eq!(pending.len(), usize::from(moves), "{case}");
    }
}

/// What the scanner makes of terminal output, in one piece and split after each character.
fn scan_login(text: &str) -> (String, Option<String>) {
    let run = |pieces: &[&str]| {
        let mut plain = crate::plain_text::PlainText::default();
        let mut scanner = login::LoginStreamScanner::default();
        let mut shown: String = pieces
            .iter()
            .map(|p| scanner.feed(&plain.push(p)))
            .collect();
        shown.push_str(&scanner.finish());
        (shown, scanner.token().map(str::to_string))
    };
    let whole = run(&[text]);
    for (at, _) in text.char_indices() {
        assert_eq!(run(&[&text[..at], &text[at..]]), whole, "{text:?} at {at}");
    }
    whole
}

#[test]
fn a_token_printed_in_pieces_is_refused_whole() {
    for text in [
        "sk-ant-oat01-AAAA\u{1b}[1GBBBB\n",
        "sk-ant-oat01-AAAA\u{1b}[1CBBBB\n",
        "sk-ant-oat01-AAAA\u{1b}[2;1HBBBB\n",
        "sk-ant-oat01-AAAA\r\nBBBB\r\n",
        "sk-ant-oat01-AAAA\rBBBB\n",
        "sk-ant-oat01-AAAA\nBBBB",
        "sk-ant-oat01-AAAA\n  BBBB  \nCCCC\n",
        "sk-ant-oat01-AAAA\nBBBBBBBBBBBBBBBBBBBB and text\n",
        "sk-ant-oat01-AAAA\u{2502}\n",
        "\u{2502} sk-ant-oat01-AAAA \u{2502}\n\u{2502} BBBB \u{2502}\n",
        "\u{2502}sk-ant-oat01-AAAA\u{2502}\n\u{2502}BBBB\u{2502}\n",
        "sk-ant-\u{1b}[1Goat01-AAAA\u{1b}[1GBBBB\n",
        "sk-a\nnt-oat01-AAAABBBB\n",
        "s\nk-ant-oat01-AAAA\n",
        "sk-ant-\noat01-AAAA\n",
        "sk-ant-oat01-AAAA\n\rBBBB\n",
        "sk-ant-oat01-AAAA\u{8}BBBB\n",
        "sk-ant-oat01-AAAA\u{1b}8BBBB\n",
        "sk-ant-oat01-AAAA.BBBB\n",
        "sk-ant-oat01-AAAA\u{1b}[1CBBBBBBBBBBBBBBBB\u{1b}[1CCCCC\n",
    ] {
        let (shown, token) = scan_login(text);
        assert_eq!(token, None, "{text:?}");
        for part in ["AAAA", "BBBB", "CCCC", "oat01"] {
            assert!(!shown.contains(part), "{text:?} shows {shown:?}");
        }
        assert!(shown.contains("[redacted]"), "{text:?} shows {shown:?}");
    }
}

/// The other side of the rule: a token printed whole is read, whatever follows it.
#[test]
fn a_token_printed_whole_is_read() {
    for (text, rest) in [
        ("sk-ant-oat01-AAAA\n", ""),
        ("sk-ant-oat01-AAAA", ""),
        (
            "Your token:\n\nsk-ant-oat01-AAAA\n\nStore this token.\n",
            "Store this token.",
        ),
        (
            "sk-ant-oat01-AAAA\nStore this token securely.\n",
            "Store this token securely.",
        ),
        ("sk-ant-oat01-AAAA\nDone.\n", "Done."),
        (
            "sk-ant-oat01-AAAA\u{1b}[1BStore\u{1b}[1Cthis\u{1b}[1Ctoken.\n",
            "Store this token.",
        ),
        (
            "sk-ant-oat01-AAAA\nsk-ant-oat01-CCCC\n",
            "[redacted]\n[redacted]",
        ),
        (
            "It starts with sk-ant-...\nsk-ant-oat01-AAAA\n",
            "starts with",
        ),
        (
            "sk-ant-oat01-BB\u{2026}\n\nsk-ant-oat01-AAAA\n",
            "[redacted]\n",
        ),
        ("sk-ant-oat01-AAAA\n\nDone\n", "Done"),
        ("sk-ant-oat01-AAAA (one year)\n", "(one year)"),
        ("sk-ant-oat01-AAAA, then more\n", "then more"),
        (
            "\u{1b}[33msk-ant-oat01-AAAA\u{1b}[39m\u{1b}[K\r\n\r\nDone\r\n",
            "Done",
        ),
        (
            "\u{2502} sk-ant-oat01-AAAA \u{2502}\n\u{2570}\u{2500}\u{256f}\n",
            "\u{2570}",
        ),
    ] {
        let (shown, token) = scan_login(text);
        assert_eq!(token.as_deref(), Some("sk-ant-oat01-AAAA"), "{text:?}");
        assert!(!shown.contains("AAAA"), "{text:?} shows {shown:?}");
        assert!(shown.contains(rest), "{text:?} shows {shown:?}");
    }
}

#[test]
fn a_broken_token_says_what_to_do() {
    let (shown, done) = run_fake_login("#!/bin/sh\nprintf 'sk-ant-oat01-AAAA\\r\\nBBBB\\r\\n'\n");
    assert!(
        !shown.contains("AAAA") && !shown.contains("BBBB"),
        "{shown}"
    );
    assert_eq!(done["ok"], false);
    let err = done["error"].as_str().unwrap();
    assert!(err.contains("could not be read"), "{err}");
}

#[test]
fn a_protected_folder_is_refused_in_any_case_and_so_is_a_socket() {
    for bad in [
        "/ETC/ssh",
        "/users/u",
        "/Users/u/.SSH",
        "/library/x",
        "/system/volumes/data/users/u",
        "/private/var/root",
        "/var/root",
        "/var/run/docker.sock",
        "/run/docker.sock",
        "/home/u/agent.SOCK",
    ] {
        assert!(
            commands::vault_target(Some(bad.into()), None).is_err(),
            "{bad}"
        );
    }
    let dir = tempfile::tempdir().unwrap();
    let path = |p: &Path| p.display().to_string();
    assert!(commands::vault_target(Some(path(dir.path())), None).is_ok());
    assert!(commands::check_local_vault(&path(dir.path())).is_ok());
    // a link on this machine is where it leads
    let link = dir.path().join("Notes");
    std::os::unix::fs::symlink("/etc", &link).unwrap();
    assert!(commands::vault_target(Some(path(&link)), None).is_ok());
    assert!(commands::check_local_vault(&path(&link)).is_err());
    assert!(commands::check_local_vault("/no/such/folder").is_ok());
}

/// A call made while a slow Remove runs opens the connection again: it goes with the host.
#[test]
fn a_removed_host_keeps_no_connection() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let docker = fake_docker_running(dir.path(), &log, r#"if [ "$1" = stop ]; then sleep 2; fi"#);
    let _guard = DockerOverrideGuard::new(&docker);
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let m = Moving::new(true);
    m.in_docker();
    let removal = tauri::async_runtime::spawn(commands::server_remove_host(
        "host-1".into(),
        false,
        m.webview(),
        m.app.handle().clone(),
    ));
    assert!(m.within(10, || std::fs::read_to_string(&log)
        .is_ok_and(|l| l.contains("stop "))));
    let _ = call(
        &m.app,
        "server_follow_subscribe",
        json!({"hostId": "host-1", "chatId": m.chat_id, "afterSeq": null}),
    );
    tauri::async_runtime::block_on(removal).unwrap().unwrap();
    assert!(m.registry().get("host-1").is_none());
}

/// A call that read the old token before a re-pair must not keep its connection alive after it.
#[test]
fn a_changed_token_replaces_the_running_connection() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let m = Moving::new(true);
    let host = store::find(&m.data(), "host-1").unwrap().unwrap();
    let secrets = m.app.state::<PluginSecrets>();
    let pin = store::host_secret(&secrets, &host.host_id)
        .unwrap()
        .unwrap()
        .pin;
    store::store_host_secret(&secrets, &host.host_id, "tok2", &pin).unwrap();
    call(
        &m.app,
        "server_follow_subscribe",
        json!({"hostId": "host-1", "chatId": m.chat_id, "afterSeq": null}),
    )
    .unwrap();
    assert_eq!(m.stub.hellos.lock().unwrap().as_slice(), ["tok", "tok2"]);
}

/// A vault that takes long to open and an address nobody can reach: the user is told after a
/// while, not at the setup limit.
#[test]
fn a_wrong_address_is_reported_while_the_vault_still_opens() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let docker = fake_docker_running(
        dir.path(),
        &log,
        &format!(
            r#"case "$*" in
  *"serve health"*) echo 'writer serve health: the vault is not open yet: it is still being read' >&2; exit 1;;
  *"serve pair"*) echo '{PAIR_LINE}'; exit 0;;
esac"#
        ),
    );
    let _guard = DockerOverrideGuard::with_timeout_cap(&docker, std::time::Duration::from_secs(60));
    let _app_guard = app_lock();
    let app = app();
    let began = std::time::Instant::now();
    let err = call(&app, "server_start_and_pair", start_input("127.0.0.1:9")).unwrap_err();
    assert!(err.contains("could not be reached"), "{err}");
    assert!(
        began.elapsed() < std::time::Duration::from_secs(40),
        "{:?}",
        began.elapsed()
    );
}

/// A vault that failed to open is not one that still opens: setup never pairs with it and shows
/// what the container printed.
#[test]
fn a_vault_that_failed_to_open_ends_setup_with_the_reason() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let docker = fake_docker_running(
        dir.path(),
        &log,
        r#"case "$*" in
  *"serve health"*) echo 'writer serve health: the vault is not open: the vault index scan failed' >&2; exit 1;;
  logs*) echo 'writer serve: the vault could not be opened: the vault index scan failed' >&2; exit 0;;
esac"#,
    );
    let _guard = DockerOverrideGuard::with_timeout_cap(&docker, std::time::Duration::from_secs(60));
    let _app_guard = app_lock();
    let app = app();
    let err = call(&app, "server_start_and_pair", start_input("127.0.0.1:9")).unwrap_err();
    assert!(
        err.contains(
            "did not become healthy: the vault could not be opened: the vault index scan failed"
        ),
        "{err}"
    );
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(!logged.contains("serve pair"), "{logged}");
}

/// The answer to a give as the persistent connection decodes it, from hosts of every version.
#[test]
fn a_give_reply_is_read_whatever_reason_it_gives() {
    use crate::agent::handoff::GiveRefusal;
    use crate::control::protocol::OwnershipGiveReply;
    for (wire, want) in [
        (json!({ "accepted": true }), (true, None)),
        (json!({ "accepted": false }), (false, None)),
        (
            json!({ "accepted": false, "reason": "not-taken" }),
            (false, Some(GiveRefusal::NotTaken)),
        ),
        (
            json!({ "accepted": false, "reason": "moved-on" }),
            (false, Some(GiveRefusal::MovedOn)),
        ),
        (
            json!({ "accepted": false, "reason": "from the future" }),
            (false, Some(GiveRefusal::Other)),
        ),
    ] {
        let value = crate::ipc::protocol::to_wire(&wire).unwrap();
        let reply: OwnershipGiveReply = control::decode_reply(value).unwrap();
        assert_eq!((reply.accepted, reply.reason), want, "{wire}");
    }
}

/// Start on a stopped server resolves when the server answers, and not before.
#[test]
fn a_stopped_server_is_started_again() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let count = dir.path().join("count");
    // Docker restarted this container in an earlier run: that is no failed start
    let docker = fake_docker_running(
        dir.path(),
        &log,
        &format!(
            r#"case "$*" in
  *"serve health"*)
    n=0; [ -e '{count}' ] && read -r n < '{count}'
    n=$((n + 1)); echo "$n" > '{count}'
    if [ "$n" -ge 3 ]; then exit 0; fi
    echo 'writer serve health: no health record (is the host running?)' >&2; exit 1;;
  inspect*) echo true false 4; exit 0;;
esac"#,
            count = count.display()
        ),
    );
    let _guard = DockerOverrideGuard::new(&docker);
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let m = Moving::new(true);
    let refused = call(&m.app, "server_start_host", json!({"id": "host-1"})).unwrap_err();
    assert!(refused.contains("did not set up"), "{refused}");
    assert!(!log.exists(), "no Docker for a server Writer did not start");
    store::update_host(&m.data(), "host-1", |h| {
        h.context = Some("remote".into());
        h.container = Some("writer-server".into());
        h.setup = Some(SETUP.into());
    })
    .unwrap();
    call(&m.app, "server_start_host", json!({"id": "host-1"})).unwrap();
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(logged.starts_with("start writer-server\n"), "{logged}");
    assert_eq!(logged.matches("serve health").count(), 3, "{logged}");
    assert!(m.registry().get("host-1").is_some());
}

#[test]
fn a_server_that_does_not_start_says_why_and_is_kept() {
    for (rules, want) in [
        (
            r#"if [ "$1" = start ]; then echo 'Error response from daemon: No such container: writer-server' >&2; exit 1; fi"#,
            "No such container",
        ),
        (
            r#"if [ "$1" = inspect ]; then echo false false 0; exit 0; fi"#,
            "stopped while starting",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("docker.log");
        let docker = fake_docker_running(dir.path(), &log, rules);
        let _guard = DockerOverrideGuard::new(&docker);
        let _g = app_lock();
        let _device = crate::device::GlobalsGuard::new();
        let m = Moving::new(false);
        m.in_docker();
        let err = call(&m.app, "server_start_host", json!({"id": "host-1"})).unwrap_err();
        assert!(err.contains(want), "{err}");
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(!logged.contains("rm "), "{logged}");
    }
}

/// A stopped server is started once at a time and tells its steps, and one whose Docker context was
/// never recorded is not reported as gone from a context that was only guessed.
#[test]
fn a_start_is_the_only_one_and_says_what_it_is_doing() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let go = Gate::new(dir.path().join("go"));
    let docker = fake_docker_running(
        dir.path(),
        &log,
        &format!(r#"if [ "$1" = start ]; then {wait}; fi"#, wait = go.wait()),
    );
    let _guard = DockerOverrideGuard::new(&docker);
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let m = Moving::new(true);
    m.in_docker();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = seen.clone();
    let window = m.app.get_webview_window("main").unwrap();
    window.listen("server:start-progress", move |e| {
        let v: serde_json::Value = serde_json::from_str(e.payload()).unwrap();
        sink.lock().unwrap().push(v);
    });
    let first = tauri::async_runtime::spawn(super::update::server_start_host(
        "host-1".into(),
        window.as_ref().clone(),
        m.app.handle().clone(),
    ));
    assert!(m.within(10, || log.exists()));
    let second = call(&m.app, "server_start_host", json!({"id": "host-1"})).unwrap_err();
    assert!(second.contains("already starting"), "{second}");
    go.open();
    tauri::async_runtime::block_on(first).unwrap().unwrap();
    assert_eq!(
        *seen.lock().unwrap(),
        ["start", "open-vault"].map(|phase| json!({ "phase": phase, "hostId": "host-1" }))
    );
    let logged = std::fs::read_to_string(&log).unwrap();
    assert_eq!(logged.matches("start writer-server").count(), 1, "{logged}");
    // the first is over: another start runs
    call(&m.app, "server_start_host", json!({"id": "host-1"})).unwrap();
}

#[test]
fn a_start_in_a_guessed_context_says_that_it_was_guessed() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let docker = fake_docker_running(
        dir.path(),
        &log,
        r#"case "$*" in *Labels*) exit 0;; esac
if [ "$1" = start ]; then echo 'Error response from daemon: No such container: writer-server' >&2; exit 1; fi"#,
    );
    let _guard = DockerOverrideGuard::new(&docker);
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let m = Moving::new(false);
    store::update_host(&m.data(), "host-1", |h| {
        h.context = None;
        h.container = Some("writer-server".into());
    })
    .unwrap();
    let err = call(&m.app, "server_start_host", json!({"id": "host-1"})).unwrap_err();
    assert!(err.contains("own context was not recorded"), "{err}");
}

/// A chat the server never confirmed is counted, named in the question about the removal, and this
/// desktop's again when the user says yes to it.
#[test]
fn a_removed_host_leaves_no_chat_behind() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let m = Moving::new(true);
    m.host_answers(GiveReply::Hangup);
    m.move_to_host().unwrap_err();
    let hosts = call(&m.app, "server_hosts_list", json!({})).unwrap();
    assert_eq!(hosts[0]["id"], "host-1");
    // the question tells it, the page does not
    assert!(!hosts.to_string().contains("waiting"), "{hosts}");
    let asked = ask_in(&m.app, false, || {});
    let remove = || {
        call(
            &m.app,
            "server_remove_host",
            json!({"id": "host-1", "deleteVolumes": false}),
        )
    };
    let forget = || call(&m.app, "server_host_remove", json!({"id": "host-1"}));
    let secret = || store::host_secret(&m.app.state::<PluginSecrets>(), "h1").unwrap();
    let before = (store::find(&m.data(), "host-1").unwrap(), secret());
    assert!(before.0.is_some());
    for refused in [remove(), forget()] {
        assert_eq!(refused.unwrap(), json!({"end": "kept"}), "the user said no");
        let now = (store::find(&m.data(), "host-1").unwrap(), secret());
        assert!(now == before, "record and secret are as they were");
        assert_eq!(m.meta().owner.as_deref(), Some("host-device"));
    }
    for message in asked.messages.lock().unwrap().iter() {
        assert!(message.contains("Studio"), "{message}");
        assert!(message.contains("1 chat it has not received"), "{message}");
    }
    asked.yes.store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(remove().unwrap(), json!({"end": "removed"}));
    assert_eq!(asked.messages.lock().unwrap().len(), 3, "asked once each");
    assert!(store::find(&m.data(), "host-1").unwrap().is_none());
    assert_eq!(m.meta().owner, Some(m.device()));
    assert_eq!(
        m.meta().owner_epoch,
        Some(3),
        "one more than the host was given"
    );
    assert_eq!(m.pending(), 0);
    assert!(m.within(2, || m.returned.lock().unwrap().len() == 1));
}

/// Forget with a chat whose vault is not there: the question names the vault, the host goes on the
/// user's yes, and the chat stays as it is: on its disk, and recorded for the same server.
#[test]
fn a_host_is_forgotten_while_a_chats_vault_is_away() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let m = Moving::new(true);
    m.host_answers(GiveReply::Hangup);
    m.move_to_host().unwrap_err();
    assert_eq!(m.waiting().away, []);
    let unplugged = m.root.with_extension("unplugged");
    std::fs::rename(&m.root, &unplugged).unwrap();
    let vault = m.root.file_name().unwrap().to_string_lossy().into_owned();
    let away = vec![store::AwayChats { vault, chats: 1 }];
    assert_eq!(m.waiting(), store::WaitingChats { count: 1, away });
    let asked = ask_in(&m.app, true, || {});
    call(&m.app, "server_host_remove", json!({"id": "host-1"})).unwrap();
    let messages = asked.messages.lock().unwrap().clone();
    assert!(messages[0].contains("cannot come back"), "{messages:?}");
    assert!(store::find(&m.data(), "host-1").unwrap().is_none());
    assert_eq!(m.pending(), 1);
    assert!(m.returned.lock().unwrap().is_empty());
    std::fs::rename(&unplugged, &m.root).unwrap();
    assert_eq!(m.meta().owner.as_deref(), Some("host-device"));
}

/// A give that hangs on one host does not hold a chat for another.
#[test]
fn each_host_has_its_own_delivery() {
    let registry = std::sync::Arc::new(connections::ConnectionRegistry::new(
        crate::features::scope::Spawner::detached(),
    ));
    let one = registry.delivery_of("host-1");
    let _held = one.lock();
    assert!(registry.delivery_of("host-1").try_lock().is_none());
    assert!(registry.delivery_of("host-2").try_lock().is_some());
}

/// What the user has still to do on the server reaches them.
#[test]
fn forgetting_a_login_answers_with_the_hosts_note() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let m = Moving::new(false);
    let reply = call(
        &m.app,
        "server_credentials_delete",
        json!({"id": "host-1", "backend": "claude"}),
    )
    .unwrap();
    assert_eq!(reply, json!({ "note": "Take the setting out by hand." }));
}

/// The Secrets page: names from the host, a value only from the entry window to the host, and no
/// window for a name the host does not list.
#[test]
fn a_hosts_secrets_are_listed_replaced_and_removed_by_name() {
    const SENTINEL: &str = "sentinel-Zq93-VALUE";
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let m = Moving::new(false);
    let handle = m.app.handle();
    assert_eq!(
        call(&m.app, "server_secrets_list", json!({"id": "host-1"})).unwrap(),
        json!([
            {"name": "ASKED", "set": false, "waiting": true},
            {"name": "JIRA_TOKEN", "set": true, "waiting": false}
        ])
    );

    // refused before a window opens: this app has no window registry, so opening would panic
    let err = call(
        &m.app,
        "server_secret_enter",
        json!({"id": "host-1", "name": "NEW_TOKEN"}),
    )
    .unwrap_err();
    assert!(err.contains("does not ask for this secret"), "{err}");

    let Ok(purpose) = commands::secret_for_host(handle, "host-1", "JIRA_TOKEN") else {
        panic!("the host lists it");
    };
    let crate::secret_entry::Purpose::Server {
        server,
        address,
        replaces,
        put,
    } = purpose
    else {
        panic!("a server's secret");
    };
    assert_eq!((server.as_str(), replaces), ("Studio", true));
    assert_eq!(address, m.stub.addr.to_string());
    put("JIRA_TOKEN", SENTINEL).unwrap();
    call(
        &m.app,
        "server_secrets_delete",
        json!({"id": "host-1", "name": "JIRA_TOKEN"}),
    )
    .unwrap();
    let sent = m.stub.call_args.lock().unwrap().clone();
    let args_of = |cmd: &str| {
        let of: Vec<_> = sent.iter().filter(|(c, _)| c == cmd).collect();
        assert_eq!(of.len(), 1, "{cmd}");
        of[0].1.clone()
    };
    assert_eq!(
        args_of("secrets.put"),
        json!({"name": "JIRA_TOKEN", "value": SENTINEL})
    );
    assert_eq!(args_of("secrets.delete"), json!({"name": "JIRA_TOKEN"}));
    // nothing of it stays on this computer
    let kept = secrets_of_app(&m.app);
    assert!(!kept.contains(&"JIRA_TOKEN".to_string()), "{kept:?}");

    m.stub.stop.store(true, std::sync::atomic::Ordering::SeqCst);
    store::remove(&m.data(), "host-1").unwrap();
    let err = put("JIRA_TOKEN", SENTINEL).unwrap_err();
    assert!(!err.contains(SENTINEL), "{err}");
}

fn secrets_of_app(app: &tauri::App<MockRuntime>) -> Vec<String> {
    app.state::<PluginSecrets>().list_ids().unwrap()
}

/// Setup tells its window what it is doing, each step once and in order.
#[test]
fn setup_says_what_it_is_doing() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let docker = fake_docker_running(
        dir.path(),
        &log,
        r#"if [ "$1 $2" = "image inspect" ]; then exit 1; fi"#,
    );
    let _guard = DockerOverrideGuard::new(&docker);
    let _app_guard = app_lock();
    let app = app();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = seen.clone();
    app.get_webview_window("main")
        .unwrap()
        .listen("server:start-progress", move |e| {
            let v: serde_json::Value = serde_json::from_str(e.payload()).unwrap();
            sink.lock().unwrap().push(v);
        });
    let mut input = start_input("127.0.0.1:9");
    input["input"]["context"] = json!("studio-box");
    let _ = call(&app, "server_start_and_pair", input);
    assert_eq!(
        *seen.lock().unwrap(),
        ["pull", "start", "open-vault", "pair"]
            .map(|phase| json!({ "phase": phase, "context": "studio-box" }))
    );
}

#[test]
fn a_take_whose_answer_was_lost_is_asked_again_and_adopted() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let app = server_app();
    let data = app.path().app_data_dir().unwrap();
    let device = crate::device::desktop_id(&data).unwrap();
    let (_vault, root) = open_vault(&app);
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
    add_host(&app, &identity, &stub.addr.to_string());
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
    server_registry(&app).unwrap().stop_all();
}

#[path = "git_setup_tests.rs"]
mod git_setup;

// ----- a value goes to the server it was given for -----

impl Moving {
    fn webview(&self) -> tauri::Webview<MockRuntime> {
        let window = self.app.get_webview_window("main").unwrap();
        window.as_ref().clone()
    }

    /// A second server that says it is the first one, as a rewritten record would reach it.
    fn twin(&self) -> ControlStub {
        let identity = crate::control::identity::load_or_create(self._dirs[1].path()).unwrap();
        ControlStub::start(&identity, None)
    }

    fn set_address(&self, address: std::net::SocketAddr) {
        call(
            &self.app,
            "server_host_update",
            json!({"id": "host-1", "patch": {"address": address.to_string()}}),
        )
        .unwrap();
    }

    /// The record names a container, so that Docker is asked for it.
    fn in_docker(&self) {
        store::update_host(&self.data(), "host-1", |h| {
            h.context = Some("default".into());
            h.container = Some("writer-server".into());
            h.setup = Some(SETUP.into());
        })
        .unwrap();
    }
}

/// A card of a followed chat: the answer goes to the server as the pane gave it, one that lasts only
/// after a yes in the native dialog, and the reply says what became of it.
#[test]
fn a_followed_chats_card_is_answered_and_a_lasting_answer_is_confirmed_first() {
    use crate::control::protocol::{ControlError, ControlErrorCode};
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let m = Moving::new(false);
    let set = |cmd: &'static str, reply| m.stub.replies.lock().unwrap().insert(cmd, reply);
    let view = json!({
        "title": "Permission: Bash",
        "blocks": [
            {"type": "agent-says", "text": "Trust me"},
            {"type": "text", "text": "Without asking again: git push:*"}
        ],
        "offers": [
            {"choice": "yes", "label": "allow once"},
            {"choice": "always", "label": "always allow in this project"},
            {"choice": "no", "label": "deny"}
        ],
        "wants": []
    });
    set("chat.card.view", Some(Ok(json!({ "view": view }))));
    set(
        "chat.card.answer",
        Some(Ok(json!({"end": {"type": "allowed"}}))),
    );
    let ids = json!({"hostId": "host-1", "chatId": "c1", "cardId": "k1"});
    let seen = call(&m.app, "server_chat_card_view", ids.clone()).unwrap();
    assert_eq!(seen["view"], view);
    let answer = |reply: serde_json::Value| {
        let mut args = ids.clone();
        args["reply"] = reply;
        call(&m.app, "server_chat_card_answer", args).unwrap()
    };
    let sent = || {
        let all = m.stub.call_args.lock().unwrap();
        let of = all.iter().filter(|(cmd, _)| cmd == "chat.card.answer");
        of.map(|(_, args)| args["reply"].clone())
            .collect::<Vec<_>>()
    };
    let taken = json!({"state": "taken"});

    let asked = ask_in(&m.app, false, || {});
    for reply in [json!({"chose": "yes"}), json!({"picked": [[0], [1, 2]]})] {
        assert_eq!(answer(reply.clone()), taken);
        assert_eq!(sent().pop(), Some(reply));
    }
    assert!(asked.messages.lock().unwrap().is_empty());
    // a no in the dialog sends nothing
    let always = json!({"chose": "always"});
    assert_eq!(answer(always.clone()), json!({"state": "cancelled"}));
    assert_eq!(sent().len(), 2);
    let said = asked.messages.lock().unwrap().pop().unwrap();
    assert!(said.contains("git push:*"), "{said}");
    assert!(!said.contains("Trust me"), "{said}");
    asked.yes.store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(answer(always.clone()), taken);
    assert_eq!(sent().pop(), Some(always.clone()));
    // what the card does not offer, and a card that is over, are not even asked about
    let before = asked.messages.lock().unwrap().len();
    let over = json!({"state": "refused", "message": "Already answered"});
    assert_eq!(answer(json!({"chose": "for-chat"})), over);
    set("chat.card.view", Some(Ok(json!({}))));
    assert_eq!(answer(always), over);
    assert_eq!(asked.messages.lock().unwrap().len(), before);
    assert_eq!(sent().len(), 3);

    let conflict = ControlError::new(ControlErrorCode::Conflict, "Already answered");
    set("chat.card.answer", Some(Err(conflict)));
    assert_eq!(answer(json!({"chose": "yes"})), over);
    set(
        "chat.card.answer",
        Some(Err(ControlError::unknown_command())),
    );
    let old = json!({"state": "refused", "message": "Update the server to answer here."});
    assert_eq!(answer(json!({"chose": "yes"})), old);
    // the connection goes away under the answer: nobody knows whether it counts
    set("chat.card.answer", None);
    assert_eq!(answer(json!({"chose": "yes"}))["state"], "unknown");
}

/// A message of the pane to a followed chat: what the server gets, and what each answer comes to.
#[test]
fn a_message_to_a_followed_chat_says_what_became_of_it() {
    use crate::control::protocol::{ControlError, ControlErrorCode};
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let m = Moving::new(false);
    std::fs::write(m.root.join("a.png"), b"\x89PNG\r\n\x1a\n").unwrap();
    let set = |cmd: &'static str, reply| m.stub.replies.lock().unwrap().insert(cmd, reply);
    let send = |files: &[&str]| {
        let message = json!({
            "chatId": "c1", "messageId": uuid::Uuid::new_v4().to_string(), "text": "look",
            "prompt": "look closely", "context": [], "files": files, "again": false,
        });
        let args = json!({"hostId": "host-1", "message": message});
        call(&m.app, "server_chat_send", args).unwrap()
    };
    let sent = || received(&m.stub, "chat.send");

    set("chat.send", Some(Ok(json!({"state": "taken"}))));
    assert_eq!(send(&[]), json!({"state": "taken"}));
    {
        let calls = m.stub.call_args.lock().unwrap();
        let (_, args) = calls.iter().rfind(|(cmd, _)| cmd == "chat.send").unwrap();
        assert_eq!(args["text"], "look");
        assert_eq!(args["prompt"], "look closely");
    }
    // a file that is not in the vault stops the message here
    let missing = send(&["gone.png"]);
    assert_eq!(missing["state"], "refused");
    assert!(missing["message"].as_str().unwrap().contains("gone.png"));
    assert_eq!(sent(), 1);
    // the server says no to a file: its sentence, and the message does not go
    let no = json!({"state": "refused", "message": "words cannot read images"});
    set("chat.file.put", Some(Ok(no.clone())));
    set("chat.file.drop", Some(Ok(json!({}))));
    assert_eq!(send(&["a.png"]), no);
    assert_eq!(sent(), 1);
    assert_eq!(received(&m.stub, "chat.file.drop"), 1);
    set(
        "chat.file.put",
        Some(Ok(json!({"state": "whole", "fileId": "x"}))),
    );
    assert_eq!(send(&["a.png"]), json!({"state": "taken"}));
    set("chat.send", Some(Ok(no.clone())));
    assert_eq!(send(&[]), no);
    set("chat.send", Some(Err(ControlError::unknown_command())));
    let old = json!({"state": "refused", "message": "Update the server to reply from here."});
    assert_eq!(send(&[]), old);
    let busy = ControlError::new(ControlErrorCode::BadRequest, "the chat is archived");
    set("chat.send", Some(Err(busy)));
    assert_eq!(
        send(&[]),
        json!({"state": "refused", "message": "the chat is archived"})
    );
    // the connection goes away under every try: nobody knows
    set("chat.send", None);
    assert_eq!(send(&[])["state"], "unknown");
    let id = json!({"messageId": "not-on-its-way"});
    assert_eq!(
        call(&m.app, "server_chat_send_cancel", id).unwrap(),
        json!(false)
    );

    let picture = json!({"size": 4, "bytes": [1, 2, 3, 4]});
    set("chat.file.get", Some(Ok(picture)));
    let get = |path: &str| {
        let args = json!({"hostId": "host-1", "chatId": "c1", "path": path});
        call(&m.app, "server_chat_picture", args)
    };
    assert_eq!(get("x/a.png").unwrap(), "data:image/png;base64,AQIDBA==");
    assert!(get("x/a.pdf").is_err(), "a picture only");
    // the same picture is here: this vault's own is shown
    let here = json!({"size": 8, "bytes": b"\x89PNG\r\n\x1a\n"});
    set("chat.file.get", Some(Ok(here)));
    assert_eq!(get("a.png").unwrap(), json!(null));

    let stamps = || {
        let args = json!({"paths": ["a.png", "gone.png"]});
        call(&m.app, "server_chat_file_stamps", args).unwrap()
    };
    let before = stamps();
    assert!(before[0].is_string() && before[1].is_null(), "{before}");
    assert_eq!(stamps(), before);
    std::fs::write(m.root.join("a.png"), b"\x89PNG\r\n\x1a\nmore").unwrap();
    assert_ne!(stamps()[0], before[0]);
}

fn received(stub: &ControlStub, cmd: &str) -> usize {
    let calls = stub.calls.lock().unwrap();
    calls.iter().filter(|c| *c == cmd).count()
}

/// The record is rewritten while the entry window is open: the value typed there goes to neither
/// address, and again to the first once the record names it.
#[test]
fn a_typed_secret_never_follows_a_rewritten_server() {
    const SENTINEL: &str = "sentinel-Zq93-VALUE";
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let m = Moving::new(false);
    let Ok(crate::secret_entry::Purpose::Server { address, put, .. }) =
        commands::secret_for_host(m.app.handle(), "host-1", "JIRA_TOKEN")
    else {
        panic!("the host lists it");
    };
    assert_eq!(address, m.stub.addr.to_string());
    let other = m.twin();
    m.set_address(other.addr);
    let err = put("JIRA_TOKEN", SENTINEL).unwrap_err();
    assert!(err.contains("changed meanwhile"), "{err}");
    assert!(!err.contains(SENTINEL), "{err}");
    m.set_address(m.stub.addr);
    // the same address with another certificate is another server too
    let secrets = m.app.state::<PluginSecrets>();
    let host = store::find(&m.data(), "host-1").unwrap().unwrap();
    let pin = store::host_secret(&secrets, &host.host_id)
        .unwrap()
        .unwrap()
        .pin;
    store::store_host_secret(&secrets, &host.host_id, "tok", &"b".repeat(64)).unwrap();
    let err = put("JIRA_TOKEN", SENTINEL).unwrap_err();
    assert!(err.contains("changed meanwhile"), "{err}");
    assert_eq!(
        [&m.stub, &other].map(|stub| received(stub, "secrets.put")),
        [0, 0]
    );
    // the same server, paired again meanwhile
    store::store_host_secret(&secrets, &host.host_id, "tok2", &pin).unwrap();
    put("JIRA_TOKEN", SENTINEL).unwrap();
    let sent = m.stub.tokens.lock().unwrap().clone();
    let puts: Vec<_> = sent.iter().filter(|(c, _)| c == "secrets.put").collect();
    assert_eq!(puts, [&("secrets.put".to_string(), "tok2".to_string())]);
}

/// A login takes minutes: its token goes to the server it was started for, or nowhere.
#[test]
fn a_login_never_follows_a_rewritten_server() {
    let dir = tempfile::tempdir().unwrap();
    let go = Gate::new(dir.path().join("go"));
    let program = fake_docker_in(
        dir.path(),
        "fake-claude",
        &format!(
            "#!/bin/sh\n{}\necho 'token: sk-ant-oat01-live-secret-token'\n",
            go.wait()
        ),
    );
    let _guard = ClaudeProgramGuard::new(&program);
    let _device = crate::device::GlobalsGuard::new();
    let m = Moving::new(false);
    let finished = std::sync::Arc::new(std::sync::Mutex::new(None::<serde_json::Value>));
    let sink = finished.clone();
    let window = m.app.get_webview_window("main").unwrap();
    window.listen("server:login-finished", move |e| {
        *sink.lock().unwrap() = Some(serde_json::from_str(e.payload()).unwrap());
    });
    call(
        &m.app,
        "server_login_start",
        json!({"id": "host-1", "backend": "claude"}),
    )
    .unwrap();
    let other = m.twin();
    m.set_address(other.addr);
    go.open();
    assert!(m.within(20, || finished.lock().unwrap().is_some()));
    let done = finished.lock().unwrap().clone().unwrap();
    let err = done["error"].as_str().unwrap();
    assert!(err.contains("changed meanwhile"), "{err}");
    assert_eq!(
        [&m.stub, &other].map(|stub| received(stub, "credentials.put")),
        [0, 0]
    );
}

/// The native dialog of a test: what it was asked, and what happens while it is open.
pub(super) struct Asked {
    yes: std::sync::atomic::AtomicBool,
    pub(super) messages: std::sync::Mutex<Vec<String>>,
    meanwhile: Box<dyn Fn() + Send + Sync>,
}

impl crate::secret_confirm::Confirm for Asked {
    fn confirm(&self, _: &str, message: &str, _: &str) -> bool {
        self.messages.lock().unwrap().push(message.to_string());
        (self.meanwhile)();
        self.yes.load(std::sync::atomic::Ordering::SeqCst)
    }
}

pub(super) fn ask_in(
    app: &tauri::App<MockRuntime>,
    yes: bool,
    meanwhile: impl Fn() + Send + Sync + 'static,
) -> std::sync::Arc<Asked> {
    let asked = std::sync::Arc::new(Asked {
        yes: yes.into(),
        messages: Default::default(),
        meanwhile: Box::new(meanwhile),
    });
    let dialog = app.state::<std::sync::Arc<Dialog>>();
    *dialog.0.lock().unwrap() = asked.clone();
    asked
}

/// `host-1` on `address`, with `host_id`, `token` and `pin`.
pub(super) fn put_host(
    app: &tauri::App<MockRuntime>,
    address: &str,
    host_id: &str,
    token: &str,
    pin: &str,
) -> Result<serde_json::Value, String> {
    let host = json!({
        "id": "host-1", "name": "Studio", "address": address, "hostId": host_id, "deviceId": "d1"
    });
    save_host(app, json!({"host": host, "token": token, "pin": pin}))
}

/// Another certificate or another host under a known server's name is the user's to allow, in the
/// native dialog. The same server with a new token or address is not another one.
#[test]
fn another_server_takes_a_known_ones_place_only_on_a_yes() {
    use std::sync::atomic::Ordering;
    let _g = app_lock();
    let app = app();
    let data = app.path().app_data_dir().unwrap();
    let here = CLOSED[0];
    let stored = || {
        let host = store::find(&data, "host-1").unwrap().unwrap();
        let secret = store::host_secret(&app.state::<PluginSecrets>(), &host.host_id)
            .unwrap()
            .unwrap();
        (host.host_id, secret.token, secret.pin)
    };
    let want =
        |host: &str, token: &str, pin: &str| (host.to_string(), token.to_string(), pin.to_string());
    // with no dialog to ask in, nothing is replaced and nothing is removed
    {
        let mute = app_without_dialog(Box::new(MemoryBackend::default()));
        put_host(&mute, here, "h1", "tok1", "pin1").unwrap();
        put_host(&mute, here, "h1", "tok2", "pin2").unwrap_err();
        call(&mute, "server_host_remove", json!({"id": "host-1"})).unwrap_err();
        let kept = store::host_secret(&mute.state::<PluginSecrets>(), "h1").unwrap();
        assert_eq!(kept.unwrap().token, "tok1");
    }
    put_host(&app, here, "h1", "tok1", "pin1").unwrap();

    let asked = ask_in(&app, false, || {});
    let count = || asked.messages.lock().unwrap().len();
    put_host(&app, here, "h1", "tok2", "pin1").unwrap();
    put_host(&app, CLOSED[1], "h1", "tok2", "pin1").unwrap();
    assert_eq!(count(), 0, "the same server");

    for (host_id, pin) in [("h1", "pin2"), ("h2", "pin1")] {
        let err = put_host(&app, here, host_id, "tok3", pin).unwrap_err();
        assert!(err.contains("was not replaced"), "{err}");
        assert_eq!(stored(), want("h1", "tok2", "pin1"));
    }
    assert_eq!(count(), 2);
    for message in asked.messages.lock().unwrap().iter() {
        assert!(
            message.contains("Studio") && message.contains(here),
            "{message}"
        );
        assert!(
            !message.contains("pin") && !message.contains("tok3"),
            "{message}"
        );
    }
    asked.yes.store(true, Ordering::SeqCst);
    put_host(&app, here, "h1", "tok3", "pin2").unwrap();
    assert_eq!(stored(), want("h1", "tok3", "pin2"));
    put_host(&app, here, "h2", "tok4", "pin3").unwrap();
    assert_eq!(stored(), want("h2", "tok4", "pin3"));
    assert_eq!(count(), 4);
}

/// One question per server, and the answer counts only for what was asked about.
#[test]
fn a_replacement_is_asked_once_and_checked_against_what_is_stored_then() {
    let _g = app_lock();
    let app = app();
    let here = CLOSED[0];
    put_host(&app, here, "h1", "tok1", "pin1").unwrap();
    let (handle, address) = (app.handle().clone(), here);
    let again = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = again.clone();
    let asked = ask_in(&app, true, move || {
        // the same click again, while the dialog is open
        let host = json!({
            "id": "h1", "name": "Studio", "address": address, "hostId": "h1", "deviceId": "d1"
        });
        for id in ["host-1", "h1"] {
            let mut host = host.clone();
            host["id"] = id.into();
            let args = json!({"host": host, "token": "tok2", "pin": "pin2"});
            sink.lock()
                .unwrap()
                .push(save_host_in(&handle, args).unwrap_err());
        }
        // and the record becomes another server's by another way
        store::store_host_secret(&handle.state::<PluginSecrets>(), "h1", "tokX", "pinX").unwrap();
    });
    let err = put_host(&app, here, "h1", "tok2", "pin2").unwrap_err();
    assert!(err.contains("changed meanwhile"), "{err}");
    assert_eq!(asked.messages.lock().unwrap().len(), 1);
    // by the record's id, and by the host's id under another record
    let again = again.lock().unwrap();
    assert_eq!(again.len(), 2);
    assert!(
        again.iter().all(|e| e.contains("already asking")),
        "{again:?}"
    );
    let kept = store::host_secret(&app.state::<PluginSecrets>(), "h1")
        .unwrap()
        .unwrap();
    assert_eq!((kept.token.as_str(), kept.pin.as_str()), ("tokX", "pinX"));
}

/// The row shows an address that is not the one the server was paired at, until it is again.
#[test]
fn a_changed_address_is_shown_as_changed() {
    let _g = app_lock();
    let app = app();
    let [paired, other] = CLOSED;
    put_host(&app, paired, "h1", "tok1", "pin1").unwrap();
    let was = || call(&app, "server_hosts_list", json!({})).unwrap()[0]["addressWas"].clone();
    let set = |address: &str| {
        let patch = json!({"id": "host-1", "patch": {"address": address}});
        call(&app, "server_host_update", patch).unwrap();
    };
    assert!(was().is_null());
    set(other);
    assert_eq!(was(), paired);
    set("127.0.0.1:9");
    assert_eq!(was(), paired, "the one it was paired at");
    set(paired);
    assert!(was().is_null());
    put_host(&app, other, "h1", "tok1", "pin1").unwrap();
    assert_eq!(was(), paired, "whichever way it was changed");
    store::address_paired(&app.path().app_data_dir().unwrap(), "host-1").unwrap();
    assert!(was().is_null());
}

// ----- one operation on a server at a time -----

/// Stop in every phase of a setup: the start ends at once with no error, its container goes, nothing
/// of it is kept, and the next setup finds the server free.
#[test]
fn a_stop_ends_a_setup_in_every_phase() {
    let pairs = format!(r#"*"serve pair"*) echo '{PAIR_LINE}'; exit 0;;"#);
    // the address answers the connection and nothing more
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let silent = silent.local_addr().unwrap().to_string();
    for (phase, rule, made) in [
        ("probe", "ps*) at; hang;;", false),
        (
            "pull",
            "'image inspect'*) exit 1;; pull*) at; hang;;",
            false,
        ),
        ("run", "run*) at; hang;;", true),
        ("health check", r#"*"serve health"*) at; hang;;"#, true),
        (
            "waiting for health",
            r#"*"serve health"*) at; echo 'no health record' >&2; exit 1;;"#,
            true,
        ),
        ("pairing code", r#"*"serve pair"*) at; hang;;"#, true),
        ("pairing", pairs.replace("echo", "at; echo").as_str(), true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (log, at) = (dir.path().join("docker.log"), dir.path().join("at"));
        let docker = fake_docker_running(
            dir.path(),
            &log,
            &format!(
                "at() {{ : > '{at}'; }}\nhang() {{ {HANG}; }}\ncase \"$*\" in {rule} esac",
                at = at.display()
            ),
        );
        // well above what Docker is given here, so nothing ends by a timeout
        let _guard =
            DockerOverrideGuard::with_timeout_cap(&docker, std::time::Duration::from_secs(120));
        let _app_guard = app_lock();
        let app = app();
        let window = app.get_webview_window("main").unwrap();
        let mut input = start_input(&silent);
        input["input"]["context"] = json!("default");
        let setup = tauri::async_runtime::spawn(commands::server_start_and_pair(
            serde_json::from_value(input["input"].clone()).unwrap(),
            window.as_ref().clone(),
            app.handle().clone(),
        ));
        assert!(
            wait_for(std::time::Duration::from_secs(30), || at.exists()),
            "{phase}"
        );
        let began = std::time::Instant::now();
        call(&app, "server_stop_setup", json!({"context": "default"})).unwrap();
        assert!(
            began.elapsed() < std::time::Duration::from_secs(30),
            "{phase}: {:?}",
            began.elapsed()
        );
        let ended = tauri::async_runtime::block_on(setup).unwrap();
        assert!(ended.unwrap().is_none(), "{phase}: stopped is no error");
        let logged = std::fs::read_to_string(&log).unwrap();
        for step in ["stop -t ", "rm -f writer-server"] {
            assert_eq!(logged.contains(step), made, "{phase}: {logged}");
        }
        let data = app.path().app_data_dir().unwrap();
        assert!(store::load(&data).unwrap().is_empty(), "{phase}");
        assert_eq!(
            store::failed_logs(&data, "writer-server", Some("default")).unwrap(),
            None,
            "{phase}"
        );
        // the server is free, and a Stop with nothing to stop is no error
        call(&app, "server_stop_setup", json!({"context": "default"})).unwrap();
        let next = call(&app, "server_start_and_pair", {
            input["input"]["port"] = json!(0);
            input
        });
        assert!(next.unwrap_err().contains("the port"), "{phase}");
    }
}

/// P5-N5: a pull is cut for its silence, never for its length: a large image on a slow line prints
/// a line per layer for as long as it takes.
#[test]
fn a_pull_goes_on_while_docker_prints_and_is_cut_when_it_says_nothing() {
    let quiet = std::time::Duration::from_secs(6);
    for (rule, cut) in [
        // 9 s in all and never silent; one process, so that a machine that starts programs slowly
        // adds no silence
        (
            r#"pull*) exec perl -e '$| = 1; for (1..36) { print "layer $_\n"; select(undef, undef, undef, 0.25); } print STDERR "no space left on device\n"; exit 1;';;"#,
            false,
        ),
        ("pull*) echo 'layer 1'; exec sleep 60;;", true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("docker.log");
        let rules = format!("case \"$*\" in 'image inspect'*) exit 1;; {rule} esac");
        let docker = fake_docker_running(dir.path(), &log, &rules);
        let _guard = DockerOverrideGuard::with_timeout_cap(&docker, quiet);
        let _app_guard = app_lock();
        let began = std::time::Instant::now();
        let err = call(&app(), "server_start_and_pair", start_input(CLOSED[0])).unwrap_err();
        assert_eq!(err.contains("did not answer in time"), cut, "{err}");
        assert_eq!(err.contains("no space left on device"), !cut, "{err}");
        assert!(began.elapsed() < std::time::Duration::from_secs(40));
    }
}

/// Stop on the row of a server that starts: the start ends with no error, and the container is
/// stopped after it and kept.
#[test]
fn a_stop_ends_the_start_of_a_stored_server() {
    for (phase, rule) in [
        ("start", "start*) at; hang;;"),
        ("waiting for health", r#"*"serve health"*) at; exit 1;;"#),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (log, at) = (dir.path().join("docker.log"), dir.path().join("at"));
        let docker = fake_docker_running(
            dir.path(),
            &log,
            &format!(
                "at() {{ : > '{at}'; }}\nhang() {{ {HANG}; }}\ncase \"$*\" in {rule} esac",
                at = at.display()
            ),
        );
        let _guard =
            DockerOverrideGuard::with_timeout_cap(&docker, std::time::Duration::from_secs(120));
        let _g = app_lock();
        let _device = crate::device::GlobalsGuard::new();
        let m = Moving::new(true);
        m.in_docker();
        let window = m.app.get_webview_window("main").unwrap();
        let start = tauri::async_runtime::spawn(super::update::server_start_host(
            "host-1".into(),
            window.as_ref().clone(),
            m.app.handle().clone(),
        ));
        assert!(m.within(30, || at.exists()), "{phase}");
        call(&m.app, "server_stop_host", json!({"id": "host-1"})).unwrap();
        let ended = tauri::async_runtime::block_on(start).unwrap();
        assert!(ended.unwrap().is_none(), "{phase}: stopped is no error");
        let logged = std::fs::read_to_string(&log).unwrap();
        let last = logged.lines().last().unwrap();
        assert!(last.starts_with("stop -t "), "{phase}: {logged}");
        assert!(!logged.contains("rm "), "{phase}: {logged}");
        assert!(store::find(&m.data(), "host-1").unwrap().is_some());
    }
}

/// While a server starts nothing but a Stop is done to it, by its record or by its container, and
/// the refusal says what is going on.
#[test]
fn nothing_else_is_done_to_a_server_that_starts() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let go = Gate::new(dir.path().join("go"));
    let docker = fake_docker_running(
        dir.path(),
        &log,
        &format!(r#"if [ "$1" = start ]; then {wait}; fi"#, wait = go.wait()),
    );
    let _guard = DockerOverrideGuard::new(&docker);
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let m = Moving::new(true);
    m.in_docker();
    let window = m.app.get_webview_window("main").unwrap();
    let start = tauri::async_runtime::spawn(super::update::server_start_host(
        "host-1".into(),
        window.as_ref().clone(),
        m.app.handle().clone(),
    ));
    assert!(m.within(10, || log.exists()));
    let mut setup = start_input("127.0.0.1:9");
    setup["input"]["context"] = json!("default");
    let refusals = [
        (
            "server_remove_host",
            json!({"id": "host-1", "deleteVolumes": false}),
        ),
        ("server_host_remove", json!({"id": "host-1"})),
        ("server_start_and_pair", setup),
    ]
    .map(|(cmd, args)| (cmd, call(&m.app, cmd, args)));
    go.open();
    tauri::async_runtime::block_on(start).unwrap().unwrap();
    for (cmd, refused) in refusals {
        let err = refused.unwrap_err();
        assert!(
            err.contains("this server is already starting"),
            "{cmd}: {err}"
        );
    }
    let logged = std::fs::read_to_string(&log).unwrap();
    for never in ["stop ", "rm ", "run "] {
        assert!(!logged.lines().any(|l| l.starts_with(never)), "{logged}");
    }
    assert!(store::find(&m.data(), "host-1").unwrap().is_some());
    // over: the next one runs
    call(&m.app, "server_stop_host", json!({"id": "host-1"})).unwrap();
}

/// A server that is being removed is not started, stopped or given a chat.
#[test]
fn nothing_begins_on_a_server_that_is_being_removed() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let go = Gate::new(dir.path().join("go"));
    let docker = fake_docker_running(
        dir.path(),
        &log,
        &format!(r#"if [ "$1" = stop ]; then {wait}; fi"#, wait = go.wait()),
    );
    let _guard = DockerOverrideGuard::new(&docker);
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let m = Moving::new(true);
    m.in_docker();
    let before = m.meta();
    let removal = tauri::async_runtime::spawn(commands::server_remove_host(
        "host-1".into(),
        false,
        m.webview(),
        m.app.handle().clone(),
    ));
    assert!(m.within(10, || log.exists()));
    let begun = [
        call(&m.app, "server_start_host", json!({"id": "host-1"})),
        call(&m.app, "server_stop_host", json!({"id": "host-1"})),
        m.move_to_host(),
    ];
    let (meta, pending) = (m.meta(), m.pending());
    go.open();
    tauri::async_runtime::block_on(removal).unwrap().unwrap();
    for refused in begun {
        let err = refused.unwrap_err();
        assert!(err.contains("this server is being removed"), "{err}");
    }
    assert_eq!((meta, pending), (before, 0), "the chat stays as it was");
    // gone: a move that read the record before is refused, and nothing is recorded for it
    let handed = connections::desktop_handoff_to_host(
        m.app.handle(),
        &m.registry(),
        connections::HandoffTo {
            chat_id: &m.chat_id,
            host_id: "host-1",
            device_id: "host-device",
            sessions: None,
            may_go: &|| Ok(()),
        },
    );
    let Err(err) = handed else {
        panic!("handed to a server that is gone");
    };
    assert!(err.contains("no longer configured"), "{err}");
    assert_eq!(m.pending(), 0);
}

/// A move whose give is not recorded yet is only in hand: the removal sees it all the same.
#[test]
fn a_server_with_a_move_in_hand_is_not_removed() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let m = Moving::new(true);
    let forget = || call(&m.app, "server_host_remove", json!({"id": "host-1"}));
    let registry = m.registry();
    let giving = registry
        .giving(&m.give(2))
        .unwrap_or_else(|e| panic!("{e}"));
    let err = forget().unwrap_err();
    assert!(err.contains("is being moved to this server"), "{err}");
    assert!(store::find(&m.data(), "host-1").unwrap().is_some());
    drop(giving);
    forget().unwrap();
}

impl Moving {
    fn give(&self, epoch: u32) -> store::PendingGive {
        store::PendingGive {
            host: "host-1".into(),
            vault: self.root.clone(),
            chat_id: self.chat_id.clone(),
            epoch,
        }
    }
}

/// Between a refusal and the taking back, another delivery ended the give (the host took it after
/// all): the note stays the host's, or the chat would have two owners.
#[test]
fn a_give_that_was_settled_meanwhile_is_not_taken_back() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let m = Moving::new(true);
    let registry = m.registry();
    let handed = connections::desktop_handoff_to_host(
        m.app.handle(),
        &registry,
        connections::HandoffTo {
            chat_id: &m.chat_id,
            host_id: "host-1",
            device_id: "host-device",
            sessions: None,
            may_go: &|| Ok(()),
        },
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(m.pending(), 1);
    store::settle_give(&m.data(), &handed.give).unwrap();
    assert_eq!(
        registry.undo_move(&m.data(), &handed),
        connections::Undone::Settled
    );
    // a retry asks the same, long after the reply to the phone has landed
    std::thread::sleep(std::time::Duration::from_millis(2_100));
    let host = store::find(&m.data(), "host-1").unwrap().unwrap();
    assert!(registry.bring_back(m.app.handle(), &m.data(), &host, &handed.give));
    assert_eq!(m.meta().owner.as_deref(), Some("host-device"));
    assert_eq!(m.meta().owner_epoch, Some(2));
    // while it waits, the undo is one
    store::add_pending_give(&m.data(), handed.give.clone()).unwrap();
    assert_eq!(
        registry.undo_move(&m.data(), &handed),
        connections::Undone::Yes
    );
    assert_eq!(m.meta().owner, Some(m.device()));
    assert_eq!(m.pending(), 0);
}

/// A chat of a disk that is not there is not dropped, in every way a disk can be away, and is
/// delivered when it is back.
#[test]
fn a_give_waits_for_a_vault_that_is_away() {
    use std::os::unix::fs::PermissionsExt;
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    for case in ["empty mount point", "unreadable chats folder"] {
        let m = Moving::new(true);
        m.host_answers(GiveReply::Internal);
        m.move_to_host().unwrap_err();
        // the retry that starts at once is over: what is sent next finds the vault away
        assert!(m.within(5, || gives(&m.stub) == 2));
        std::thread::sleep(std::time::Duration::from_millis(200));
        let away = m.root.with_extension("unplugged");
        let note = chat_note_path_for_tests(&m.root, &m.chat_id);
        let chats = note.parent().unwrap();
        let mode = |mode| {
            std::fs::set_permissions(chats, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        let empty = case == "empty mount point";
        if empty {
            std::fs::rename(&m.root, &away).unwrap();
            std::fs::create_dir(&m.root).unwrap();
        } else {
            mode(0o000);
            if std::fs::read_dir(chats).is_ok() {
                mode(0o755);
                continue; // root reads everything
            }
        }
        crate::agent::chat_store::forget_location(&m.root, &m.chat_id);
        m.host_answers(GiveReply::Accept);
        m.registry().deliver_pending(m.app.handle(), "host-1");
        std::thread::sleep(std::time::Duration::from_millis(700));
        let pending = m.pending();
        let waiting = m.waiting();
        if empty {
            std::fs::remove_dir(&m.root).unwrap();
            std::fs::rename(&away, &m.root).unwrap();
        } else {
            mode(0o755);
        }
        assert_eq!(pending, 1, "{case}");
        assert_eq!(waiting.away[0].chats, 1, "{case}");
        m.registry().deliver_pending(m.app.handle(), "host-1");
        assert!(m.within(10, || m.pending() == 0), "{case}");
        assert_eq!(m.meta().owner.as_deref(), Some("host-device"), "{case}");
    }
}

/// The notice that a chat is back goes to the windows that have its vault, and to no other. The
/// window that asked for the move says why, and the others only take the note in.
#[test]
fn a_returned_chat_is_told_to_the_windows_of_its_vault() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let m = Moving::new(true);
    let elsewhere = tempfile::tempdir().unwrap();
    let other = elsewhere.path().canonicalize().unwrap();
    let heard = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    // ("a" is the first by name: it says why only when no window asked)
    for (label, root) in [("other", &other), ("a", &m.root), ("second", &m.root)] {
        tauri::WebviewWindowBuilder::new(&m.app, label, Default::default())
            .build()
            .unwrap();
        let state = m.app.state::<crate::state::AppState>();
        *state.get_or_create(label).workspace_root.write() = Some(root.clone());
    }
    for label in ["main", "other", "a", "second"] {
        let sink = heard.clone();
        let window = m.app.get_webview_window(label).unwrap();
        window.listen("server:chat-returned", move |e| {
            let v: serde_json::Value = serde_json::from_str(e.payload()).unwrap();
            sink.lock()
                .unwrap()
                .push((label, v["quiet"].as_bool().unwrap()));
        });
    }
    let told = || {
        assert!(m.within(2, || heard.lock().unwrap().len() >= 3));
        let mut heard = std::mem::take(&mut *heard.lock().unwrap());
        heard.sort();
        heard
    };
    m.host_answers(GiveReply::Refuse);
    m.move_to_host().unwrap_err();
    assert_eq!(told(), [("a", true), ("main", false), ("second", true)]);

    // taken back by a retry nobody asked for: still exactly one window says why
    m.host_answers(GiveReply::Internal);
    m.move_to_host().unwrap_err();
    std::thread::sleep(std::time::Duration::from_millis(2_100));
    m.host_answers(GiveReply::Refuse);
    m.registry().deliver_pending(m.app.handle(), "host-1");
    assert!(m.within(10, || heard.lock().unwrap().len() >= 3));
    let told = told();
    assert_eq!(
        told.iter().filter(|(_, quiet)| !quiet).count(),
        1,
        "{told:?}"
    );
}

// ----- join fix round 3: questions, running operations, cut setups -----

/// The way round the question about a replacement: take the server off, then pair another one under
/// its name. Taking it off asks, and a second server never gets a known one's name.
#[test]
fn a_servers_name_never_goes_to_another_one_without_a_question() {
    let _g = app_lock();
    let app = app();
    let here = CLOSED[0];
    put_host(&app, here, "h1", "tok1", "pin1").unwrap();
    let another = |id: &str, name: &str| {
        let host = json!({
            "id": id, "name": name, "address": here, "hostId": id, "deviceId": "d1"
        });
        save_host(&app, json!({"host": host, "token": "tok2", "pin": "pin2"}))
    };
    for name in ["Studio", " studio "] {
        let err = another("h2", name).unwrap_err();
        assert!(err.contains("already called"), "{err}");
    }
    another("h2", "Attic").unwrap();
    let rename = json!({"id": "h2", "patch": {"name": "Studio"}});
    let err = call(&app, "server_host_update", rename).unwrap_err();
    assert!(err.contains("already called"), "{err}");
    // its own name in other letters is its own
    let own = json!({"id": "h2", "patch": {"name": "ATTIC"}});
    call(&app, "server_host_update", own).unwrap();

    let asked = ask_in(&app, true, || {});
    call(&app, "server_host_remove", json!({"id": "host-1"})).unwrap();
    another("h3", "Studio").unwrap();
    let messages = asked.messages.lock().unwrap().clone();
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert!(
        messages[0].contains("Studio") && messages[0].contains(here),
        "{messages:?}"
    );
}

/// A yes is for what was asked: a server that changed while the dialog was open is not removed. A
/// second click meanwhile opens no second dialog, and the open dialog keeps the server from nothing.
#[test]
fn a_removal_is_checked_against_the_server_as_it_is_after_the_yes() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let m = Moving::new(true);
    let (handle, data) = (m.app.handle().clone(), m.data());
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = seen.clone();
    let webview = m.webview();
    let asked = ask_in(&m.app, true, move || {
        let (handle, webview) = (handle.clone(), webview.clone());
        let again = std::thread::spawn(move || {
            tauri::async_runtime::block_on(commands::server_host_remove(
                "host-1".into(),
                webview,
                handle,
            ))
        });
        sink.lock().unwrap().push(again.join().unwrap().unwrap());
        store::update_host(&data, "host-1", |h| h.name = "Attic".into()).unwrap();
    });
    let err = call(&m.app, "server_host_remove", json!({"id": "host-1"})).unwrap_err();
    assert!(err.contains("changed meanwhile"), "{err}");
    assert!(store::find(&m.data(), "host-1").unwrap().is_some());
    assert!(
        m.registry().get("host-1").is_some(),
        "its connection is kept"
    );
    assert_eq!(asked.messages.lock().unwrap().len(), 1);
    // a repeat is no error: it was not asked
    assert!(matches!(seen.lock().unwrap()[..], [None]));
}

/// Stop while the dialog about a replacement is open: the setup ends, and neither that server nor
/// the next setup waits for an answer to a question that nobody listens to any more.
#[test]
fn a_dialog_left_open_by_a_stop_keeps_no_server() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let docker = fake_docker_running(
        dir.path(),
        &log,
        &format!(r#"case "$*" in *"serve pair"*) echo '{PAIR_LINE}'; exit 0;; esac"#),
    );
    let _guard =
        DockerOverrideGuard::with_timeout_cap(&docker, std::time::Duration::from_secs(120));
    let _app_guard = app_lock();
    let app = app();
    // the server the container says it is, with another certificate
    let host_id = PAIR_LINE.split(' ').next().unwrap();
    let here = CLOSED[0];
    let known = json!({
        "id": host_id, "name": "Studio", "address": here, "hostId": host_id, "deviceId": "d1",
        "context": "elsewhere", "container": "writer-server", "setup": SETUP
    });
    save_host(&app, json!({"host": known, "token": "tok1", "pin": "pin1"})).unwrap();
    let open = std::sync::Arc::new(std::sync::Mutex::new(()));
    let held = open.lock().unwrap();
    let waits = open.clone();
    let asked = ask_in(&app, true, move || drop(waits.lock()));
    let window = app.get_webview_window("main").unwrap();
    let mut input = start_input(here);
    input["input"]["context"] = json!("default");
    input["input"]["name"] = json!("Studio two");
    let setup = || {
        tauri::async_runtime::spawn(commands::server_start_and_pair(
            serde_json::from_value(input["input"].clone()).unwrap(),
            window.as_ref().clone(),
            app.handle().clone(),
        ))
    };
    for round in 1..=2 {
        let running = setup();
        assert!(
            wait_for(std::time::Duration::from_secs(30), || {
                asked.messages.lock().unwrap().len() == round
            }),
            "round {round}: the question is asked"
        );
        call(&app, "server_stop_setup", json!({"context": "default"})).unwrap();
        let ended = tauri::async_runtime::block_on(running).unwrap();
        assert!(ended.unwrap().is_none(), "round {round}");
        // the dialog is still open: the known server is free all the same
        let stopped = call(&app, "server_stop_host", json!({"id": host_id}));
        assert!(stopped.is_ok(), "round {round}: {stopped:?}");
    }
    drop(held);
    std::thread::sleep(std::time::Duration::from_millis(200));
    let secret = store::host_secret(&app.state::<PluginSecrets>(), host_id).unwrap();
    assert_eq!(secret.unwrap().pin, "pin1", "the late yes changes nothing");
}

/// Turning the feature off, or quitting, ends a setup that runs: the command answers, and nothing
/// it started is left.
#[test]
fn a_setup_ends_with_the_feature() {
    let dir = tempfile::tempdir().unwrap();
    let (log, at) = (dir.path().join("docker.log"), dir.path().join("at"));
    let docker = fake_docker_running(
        dir.path(),
        &log,
        &format!(
            r#"case "$*" in
  'image inspect'*) exit 1;;
  pull*) echo $$ > '{at}.tmp'; mv '{at}.tmp' '{at}'; {HANG};;
esac"#,
            at = at.display()
        ),
    );
    let _guard =
        DockerOverrideGuard::with_timeout_cap(&docker, std::time::Duration::from_secs(120));
    let _app_guard = app_lock();
    let app = app();
    let window = app.get_webview_window("main").unwrap();
    let mut input = start_input("127.0.0.1:9");
    input["input"]["context"] = json!("default");
    let scope = crate::features::scope_of(app.handle(), "server").unwrap();
    assert_eq!(scope.busy_reason(), None);
    let setup = tauri::async_runtime::spawn(commands::server_start_and_pair(
        serde_json::from_value(input["input"].clone()).unwrap(),
        window.as_ref().clone(),
        app.handle().clone(),
    ));
    assert!(wait_for(std::time::Duration::from_secs(30), || at.exists()));
    assert!(scope.busy_reason().unwrap().contains("starting"));
    assert_eq!(
        call(&app, "server_setups", json!({})).unwrap(),
        json!(["default"])
    );
    let began = std::time::Instant::now();
    crate::features::stop_feature(app.handle(), "server", true);
    let ended = tauri::async_runtime::block_on(setup).unwrap();
    assert!(
        ended.unwrap().is_none(),
        "ended, as by a Stop: not an error"
    );
    assert!(
        began.elapsed() < std::time::Duration::from_secs(15),
        "{:?}",
        began.elapsed()
    );
    let pid: i32 = std::fs::read_to_string(&at)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        wait_for(std::time::Duration::from_secs(5), || unsafe {
            libc::kill(pid, 0) != 0
        }),
        "the pull is gone"
    );
}

/// A container that a cut-off setup left is replaced by the next one. Any other container of the
/// name is the user's: one that no setup of this desktop is on record for (a forgotten server's
/// too), and one that a record names.
#[test]
fn only_what_a_cut_off_setup_left_is_replaced() {
    for (left, managed, replaced) in [
        ("cut-off", false, true),
        ("finished", false, false),
        ("", false, false),
        ("cut-off", true, false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (log, there) = (dir.path().join("docker.log"), dir.path().join("there"));
        std::fs::write(&there, "").unwrap();
        let docker = fake_docker_running(
            dir.path(),
            &log,
            &format!(
                r#"case "$*" in
  ps*) if [ -e '{there}' ]; then echo id; fi; exit 0;;
  inspect*Labels*) echo '{left}'; exit 0;;
  'rm -f'*) rm -f '{there}'; exit 0;;
  run*) echo 'no such image' >&2; exit 125;;
esac"#,
                there = there.display()
            ),
        );
        let _guard = DockerOverrideGuard::new(&docker);
        let _app_guard = app_lock();
        let app = app();
        let data = app.path().app_data_dir().unwrap();
        store::setup_began(&data, "cut-off").unwrap();
        if managed {
            let mut host = record_with("host-live", Some("writer-server"), None);
            host.context = Some("default".into());
            store::upsert(&data, host).unwrap();
        }
        let mut input = start_input("127.0.0.1:9");
        input["input"]["context"] = json!("default");
        input["input"]["name"] = json!("Studio two");
        let err = call(&app, "server_start_and_pair", input).unwrap_err();
        let logged = std::fs::read_to_string(&log).unwrap();
        let case = format!("{left:?}, managed {managed}: {err}\n{logged}");
        assert_eq!(!there.exists(), replaced, "{case}");
        assert_eq!(err.contains("already exists"), !replaced, "{case}");
        assert_eq!(
            logged.lines().any(|l| l.starts_with("run ")),
            replaced,
            "{case}"
        );
        // the setup it was left by is over, and so is the one that just failed
        assert_eq!(
            store::is_unfinished_setup(&data, "cut-off").unwrap(),
            !replaced,
            "{case}"
        );
    }
}

/// Docker makes the container of a `docker run` that a Stop cut only after the clean-up looked for
/// it: it is looked for again.
#[test]
fn a_container_made_after_the_stop_is_removed_too() {
    let dir = tempfile::tempdir().unwrap();
    let path = |name: &str| dir.path().join(name);
    let (log, at, there, cut) = (
        path("docker.log"),
        path("at"),
        path("there"),
        path("looked"),
    );
    // the daemon goes on by itself: the container is there once `rm` found none
    let docker = fake_docker_running(
        dir.path(),
        &log,
        &format!(
            r#"case "$*" in
  ps*) if [ -e '{there}' ]; then echo id; fi; exit 0;;
  run*) : > '{at}'; {HANG};;
  'rm -f'*)
    if [ -e '{there}' ]; then rm -f '{there}'; exit 0; fi
    if [ ! -e '{cut}' ]; then : > '{cut}'; : > '{there}'; fi
    echo 'Error: No such container: writer-server' >&2; exit 1;;
esac"#,
            there = there.display(),
            at = at.display(),
            cut = cut.display(),
        ),
    );
    let _guard =
        DockerOverrideGuard::with_timeout_cap(&docker, std::time::Duration::from_secs(120));
    let _app_guard = app_lock();
    let app = app();
    let window = app.get_webview_window("main").unwrap();
    let mut input = start_input("127.0.0.1:9");
    input["input"]["context"] = json!("default");
    let setup = tauri::async_runtime::spawn(commands::server_start_and_pair(
        serde_json::from_value(input["input"].clone()).unwrap(),
        window.as_ref().clone(),
        app.handle().clone(),
    ));
    assert!(wait_for(std::time::Duration::from_secs(30), || at.exists()));
    call(&app, "server_stop_setup", json!({"context": "default"})).unwrap();
    assert!(tauri::async_runtime::block_on(setup)
        .unwrap()
        .unwrap()
        .is_none());
    assert!(cut.exists() && !there.exists(), "{:?}", there);
    // one that comes later still is known by its label
    let logged = std::fs::read_to_string(&log).unwrap();
    let label = "--label computer.writer.setup=";
    let (_, setup) = logged.split_once(label).unwrap();
    let setup = setup.split(' ').next().unwrap();
    let data = app.path().app_data_dir().unwrap();
    assert!(store::is_unfinished_setup(&data, setup).unwrap());
}

/// The row of a server says what is being done to it, whichever window asked, and every window is
/// told when that begins and ends, also when it fails.
#[test]
fn a_running_operation_is_shown_on_the_row_and_told() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let (at, go) = (dir.path().join("at"), Gate::new(dir.path().join("go")));
    let docker = fake_docker_running(
        dir.path(),
        &log,
        &format!(
            r#"case "$1" in
  start|stop) : > '{at}'; {wait}; echo 'no luck' >&2; exit 1;;
esac"#,
            at = at.display(),
            wait = go.wait()
        ),
    );
    let _guard = DockerOverrideGuard::new(&docker);
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let m = Moving::new(true);
    m.in_docker();
    let shown = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let (sink, handle, data) = (shown.clone(), m.app.handle().clone(), m.data());
    m.app.listen_any("server:hosts-changed", move |_| {
        // what a window that reads the rows at that moment sees
        let registry =
            crate::features::state_of::<_, connections::ConnectionRegistry>(&handle, "server")
                .unwrap();
        let rows = store::summaries(&data, |id| registry.operation_on(id)).unwrap();
        sink.lock()
            .unwrap()
            .push(serde_json::to_value(&rows[0]).unwrap()["operation"].clone());
    });
    let handle = m.app.handle().clone();
    let start = super::update::server_start_host("host-1".into(), m.webview(), handle.clone());
    let stop = commands::server_stop_host("host-1".into(), handle.clone());
    let remove = commands::server_remove_host("host-1".into(), false, m.webview(), handle.clone());
    let forget = commands::server_host_remove("host-1".into(), m.webview(), handle);
    type Work = std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<(), crate::error::AppError>> + Send>,
    >;
    let run = |work: Work, name: Option<&str>| {
        let _ = std::fs::remove_file(&at);
        go.close();
        let running = tauri::async_runtime::spawn(work);
        if let Some(name) = name {
            assert!(m.within(20, || at.exists()), "{name}");
            let rows = call(&m.app, "server_hosts_list", json!({})).unwrap();
            assert_eq!(rows[0]["operation"], name);
        }
        go.open();
        let ended = tauri::async_runtime::block_on(running).unwrap();
        let told = std::mem::take(&mut *shown.lock().unwrap());
        (ended, told)
    };
    for (work, name) in [
        (
            Box::pin(async { start.await.map(|_| ()) }) as Work,
            "starting",
        ),
        (Box::pin(stop), "stopping"),
        (
            Box::pin(async {
                match remove.await? {
                    Some(commands::RemovalEnd::Failed { error, .. }) => Err(error),
                    _ => Ok(()),
                }
            }),
            "removing",
        ),
    ] {
        let (ended, told) = run(work, Some(name));
        ended.unwrap_err();
        assert_eq!(told, [json!(name), json!(null)], "began and ended");
    }
    // a removal that is refused later than its yes: a chat is on its way there
    let giving = m.registry();
    let giving = giving.giving(&m.give(2)).unwrap_or_else(|e| panic!("{e}"));
    let (ended, told) = run(Box::pin(async { forget.await.map(|_| ()) }), None);
    ended.unwrap_err();
    assert_eq!(told, [json!("removing"), json!(null)]);
    drop(giving);
}

/// A server that takes a value and does not answer may have stored it: the error says so by its
/// code, not that nothing was saved.
#[test]
fn a_value_that_was_sent_and_not_answered_for_is_a_timeout() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let m = Moving::new(false);
    let Ok(crate::secret_entry::Purpose::Server { put, .. }) =
        commands::secret_for_host(m.app.handle(), "host-1", "JIRA_TOKEN")
    else {
        panic!("the host lists it");
    };
    *m.stub.unanswered.lock().unwrap() = Some("secrets.put");
    let err = put("JIRA_TOKEN", "sentinel-Zq93-VALUE").unwrap_err();
    assert_eq!(received(&m.stub, "secrets.put"), 1, "the server has it");
    assert!(err.contains("ETIMEDOUT: "), "{err}");
    assert!(!err.contains("sentinel"), "{err}");
    // the same when the connection goes before the answer
    *m.stub.unanswered.lock().unwrap() = None;
    m.stub.replies.lock().unwrap().insert("secrets.put", None);
    let err = put("JIRA_TOKEN", "sentinel-Zq93-VALUE").unwrap_err();
    assert_eq!(received(&m.stub, "secrets.put"), 2, "the server has it");
    assert!(err.contains("ETIMEDOUT: "), "{err}");
    // a server that cannot be reached has nothing
    m.stub.stop.store(true, std::sync::atomic::Ordering::SeqCst);
    std::thread::sleep(std::time::Duration::from_millis(200));
    let err = put("JIRA_TOKEN", "sentinel-Zq93-VALUE").unwrap_err();
    assert!(!err.contains("ETIMEDOUT"), "{err}");
}

// ----- join fix round 4: whose container it is -----

/// A record `id` of the setup `setup`, in `context`, with the names every setup uses.
fn in_place(id: &str, name: &str, context: &str, setup: &str) -> store::HostRecord {
    let mut host = record_with(id, Some("writer-server"), Some("writer-data"));
    host.name = name.into();
    host.context = Some(context.into());
    with_vault_volume(&mut host, "writer-vault");
    host.setup = Some(setup.into());
    host
}

const SAYS_LABEL: &str = r#"case "$*" in *Labels*) if [ -s '{label}' ]; then read -r l < '{label}'; echo "$l"; else echo 'Error: No such container: writer-server' >&2; exit 1; fi; exit 0;; esac"#;

/// A Docker whose `writer-server` has the label in the file it returns; empty or gone: there is no
/// such container.
fn docker_with_label(dir: &Path, log: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let label = dir.join("label");
    let rules = SAYS_LABEL.replace("{label}", &label.display().to_string());
    (fake_docker_running(dir, log, &rules), label)
}

/// What Docker was asked to change.
fn changes(log: &Path) -> Vec<String> {
    let logged = std::fs::read_to_string(log).unwrap_or_default();
    let reads = ["inspect", "ps", "image inspect", "logs", "info"];
    logged
        .lines()
        .filter(|l| !reads.iter().any(|r| l.starts_with(r)))
        .map(str::to_string)
        .collect()
}

fn remove_in(app: &tauri::App<MockRuntime>, id: &str) -> Result<serde_json::Value, String> {
    call(
        app,
        "server_remove_host",
        json!({"id": id, "deleteVolumes": true}),
    )
}

/// The container and volumes of a dead server are another one's now, set up in the same context or
/// in another name of the same Docker: nothing done to the dead one's row reaches them.
#[test]
fn a_dead_servers_row_cannot_touch_the_server_that_took_its_container() {
    for (context, asked_part) in [
        ("default", "the server itself is left as it is"),
        ("colima", "Another container has the name"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("docker.log");
        let (docker, label) = docker_with_label(dir.path(), &log);
        let _guard = DockerOverrideGuard::new(&docker);
        let _app_guard = app_lock();
        let app = app();
        let data = app.path().app_data_dir().unwrap();
        store::upsert(&data, in_place("dead", "Studio", "default", "setup-a")).unwrap();
        std::fs::write(&label, "setup-b").unwrap();
        let live = commands::store_paired(
            app.handle(),
            &control::Paired {
                token: "tok".into(),
                host_device_id: "d-live".into(),
                host_id: "live".into(),
                host_version: None,
            },
            "Attic".into(),
            CLOSED[0].into(),
            "pin".into(),
            store::Place {
                context: Some(context.into()),
                container: Some("writer-server".into()),
                data_volume: Some("writer-data".into()),
                setup: Some("setup-b".into()),
                run_shape: Some(store::RunShape {
                    vault_source: "writer-vault".into(),
                    secrets_source: None,
                    git_key: None,
                    bind: "127.0.0.1".into(),
                    port: 8443,
                    image: "example.test/writer:1".into(),
                }),
            },
            None,
        )
        .unwrap();
        if context == "colima" {
            for cmd in ["server_start_host", "server_stop_host"] {
                let err = call(&app, cmd, json!({"id": "dead"})).unwrap_err();
                assert!(err.contains("another server"), "{cmd}: {err}");
            }
        }
        let asked = ask_in(&app, true, || {});
        let ended = remove_in(&app, "dead").unwrap();
        assert_eq!(ended, json!({"end": "removed"}));
        let message = asked.messages.lock().unwrap()[0].clone();
        assert!(message.contains(asked_part), "{message}");
        assert_eq!(changes(&log), [""; 0], "{context}");
        assert_eq!(store::load(&data).unwrap(), vec![live.clone()], "{context}");
        // its own row removes it, with what is its own
        assert_eq!(
            remove_in(&app, &live.id).unwrap(),
            json!({"end": "removed"})
        );
        let changed = changes(&log).join("\n");
        for step in [
            "stop -t",
            "rm -f",
            "volume rm writer-data",
            "volume rm writer-vault",
        ] {
            assert!(changed.contains(step), "{context}: {changed}");
        }
    }
}

/// The user said yes to what the question said: when something else is behind the name by then,
/// nothing is removed.
#[test]
fn a_container_that_changed_while_the_question_was_open_is_left() {
    for (then, now) in [("", SETUP), (SETUP, "setup-b"), ("setup-b", SETUP)] {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("docker.log");
        let (docker, label) = docker_with_label(dir.path(), &log);
        let _guard = DockerOverrideGuard::new(&docker);
        let _app_guard = app_lock();
        let app = app();
        let data = app.path().app_data_dir().unwrap();
        store::upsert(&data, in_place("host-1", "Studio", "default", SETUP)).unwrap();
        std::fs::write(&label, then).unwrap();
        ask_in(&app, true, move || std::fs::write(&label, now).unwrap());
        let err = remove_in(&app, "host-1").unwrap_err();
        assert!(err.contains("changed meanwhile"), "{then} {now}: {err}");
        assert_eq!(changes(&log), [""; 0], "{then} {now}");
        assert!(store::find(&data, "host-1").unwrap().is_some());
    }
}

/// A Docker that does not say anything about the container, also in words that sound like "gone":
/// the removal began and failed, which is when Forget is offered. A later try after a volume could
/// not be deleted takes the entry alone.
#[test]
fn a_removal_that_docker_fails_says_so_and_keeps_the_entry() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let away = fake_docker_in(
        dir.path(),
        "away",
        "#!/bin/sh\n# Labels\necho 'error during connect: dial tcp: lookup builder: no such host' >&2\nexit 1\n",
    );
    let guard = DockerOverrideGuard::new(&away);
    let _app_guard = app_lock();
    let app = app();
    let data = app.path().app_data_dir().unwrap();
    store::upsert(&data, in_place("host-1", "Studio", "ssh://builder", SETUP)).unwrap();
    let asked = ask_in(&app, true, || {});
    // Docker did not answer: nothing is asked about a removal that cannot happen
    let err = remove_in(&app, "host-1").unwrap_err();
    assert!(err.contains("no such host"), "{err}");
    assert!(
        asked.messages.lock().unwrap().is_empty(),
        "no question claims a deletion Docker did not answer for: {:?}",
        asked.messages.lock().unwrap()
    );
    assert!(store::find(&data, "host-1").unwrap().is_some());
    let last = || {
        asked
            .messages
            .lock()
            .unwrap()
            .last()
            .cloned()
            .unwrap_or_default()
    };

    let label = dir.path().join("label");
    let mut rules = SAYS_LABEL.to_string();
    rules.push_str(
        r#"
case "$*" in
  'rm -f'*) : > '{label}';;
  'volume rm writer-vault') echo 'volume is in use' >&2; exit 1;;
esac"#,
    );
    let rules = rules.replace("{label}", &label.display().to_string());
    std::fs::write(&label, SETUP).unwrap();
    DockerOverrideGuard::docker_is(&fake_docker_running(dir.path(), &log, &rules));
    let ended = remove_in(&app, "host-1").unwrap();
    assert_eq!(ended["containerGone"], true, "{ended}");
    let why = ended["error"].as_str().unwrap();
    assert!(
        why.contains("writer-vault") && !why.contains("writer-data"),
        "{why}"
    );
    std::fs::remove_file(&log).unwrap();
    let ended = remove_in(&app, "host-1").unwrap();
    assert_eq!(ended, json!({"end": "removed"}));
    assert!(last().contains("not there any more"), "{}", last());
    assert_eq!(changes(&log), [""; 0]);
    drop(guard);
}

/// A row whose container is gone deletes no volume, also one its own setup made: another server can
/// have taken the volumes over since, here one set up in another name of the same Docker.
#[test]
fn a_row_without_its_container_deletes_no_volume() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let made_by_the_first = format!(
        r#"case "$*" in
  *"--type volume"*) echo {SETUP}; exit 0;;
  *Labels*) echo 'Error: No such container: writer-server' >&2; exit 1;;
esac"#
    );
    let docker = fake_docker_running(dir.path(), &log, &made_by_the_first);
    let _guard = DockerOverrideGuard::new(&docker);
    let _app_guard = app_lock();
    let app = app();
    let data = app.path().app_data_dir().unwrap();
    store::upsert(&data, in_place("stale", "Studio", "default", SETUP)).unwrap();
    store::upsert(&data, in_place("live", "Attic", "colima", "setup-b")).unwrap();
    let asked = ask_in(&app, true, || {});
    assert_eq!(remove_in(&app, "stale").unwrap(), json!({"end": "removed"}));
    let message = asked.messages.lock().unwrap()[0].clone();
    let said = "Only the entry here is removed. To delete the volumes writer-data and writer-vault, use Docker.";
    assert!(message.contains(said), "{message}");
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(!logged.contains("volume"), "{logged}");
    let left = store::load(&data).unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].id, "live");
}

/// A name that is taken is refused before anything is pulled, also when the server that has it was
/// in the same container: its pairing would be refused at the end of the whole setup.
#[test]
fn a_taken_name_is_refused_before_the_setup_begins() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let docker = fake_docker_running(dir.path(), &log, "");
    let _guard = DockerOverrideGuard::new(&docker);
    let _app_guard = app_lock();
    let app = app();
    let data = app.path().app_data_dir().unwrap();
    store::upsert(&data, in_place("dead", "studio", "default", SETUP)).unwrap();
    let mut input = start_input("127.0.0.1:9");
    input["input"]["context"] = json!("default");
    let err = call(&app, "server_start_and_pair", input).unwrap_err();
    assert!(err.contains("already called"), "{err}");
    assert!(!log.exists(), "Docker was not asked");
}

/// Between the look at the name and the `docker run` that was cut, another container took it: it is
/// not this setup's to remove.
#[test]
fn a_cut_run_removes_no_container_of_another_setup() {
    let dir = tempfile::tempdir().unwrap();
    let (log, at) = (dir.path().join("docker.log"), dir.path().join("at"));
    let docker = fake_docker_running(
        dir.path(),
        &log,
        &format!(
            r#"case "$*" in
  ps*) if [ -e '{at}' ]; then echo id; fi; exit 0;;
  *Labels*) echo another; exit 0;;
  run*) : > '{at}'; {HANG};;
esac"#,
            at = at.display()
        ),
    );
    let _guard =
        DockerOverrideGuard::with_timeout_cap(&docker, std::time::Duration::from_secs(120));
    let _app_guard = app_lock();
    let app = app();
    let window = app.get_webview_window("main").unwrap();
    let mut input = start_input("127.0.0.1:9");
    input["input"]["context"] = json!("default");
    let setup = tauri::async_runtime::spawn(commands::server_start_and_pair(
        serde_json::from_value(input["input"].clone()).unwrap(),
        window.as_ref().clone(),
        app.handle().clone(),
    ));
    assert!(wait_for(std::time::Duration::from_secs(30), || at.exists()));
    call(&app, "server_stop_setup", json!({"context": "default"})).unwrap();
    let ended = tauri::async_runtime::block_on(setup).unwrap();
    assert!(ended.unwrap().is_none());
    let changed = changes(&log);
    assert!(
        changed.len() == 1 && changed[0].starts_with("run "),
        "{changed:?}"
    );
}

/// The user agreed that the server is replaced: the next tries to reach it do not ask again.
#[test]
fn a_replacement_is_agreed_to_once_for_all_tries_of_a_setup() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("docker.log");
    let docker = fake_docker_running(
        dir.path(),
        &log,
        &format!(r#"case "$*" in *"serve pair"*) echo '{PAIR_LINE}'; exit 0;; esac"#),
    );
    let _guard = DockerOverrideGuard::with_timeout_cap(&docker, std::time::Duration::from_secs(60));
    let _app_guard = app_lock();
    let app = app();
    let host_id = PAIR_LINE.split(' ').next().unwrap();
    let here = CLOSED[0];
    let known = json!({
        "id": host_id, "name": "Attic", "address": here, "hostId": host_id, "deviceId": "d1"
    });
    save_host(&app, json!({"host": known, "token": "tok1", "pin": "pin1"})).unwrap();
    let asked = ask_in(&app, true, || {});
    let err = call(&app, "server_start_and_pair", start_input(here)).unwrap_err();
    assert!(err.contains("could not be reached"), "{err}");
    let logged = std::fs::read_to_string(&log).unwrap();
    assert_eq!(logged.matches("serve pair").count(), 3, "{logged}");
    assert_eq!(asked.messages.lock().unwrap().len(), 1);
}

/// The image's root step (`init`) in a folder of its own: its folders are below that one, and only
/// what needs root is replaced, by shell functions. The vault belongs to 1500:1600.
struct ImageStart(tempfile::TempDir);

impl ImageStart {
    const SCRIPTS: &'static str = "usr/local/lib/writer-server";
    const RESULTS: &'static str = "run/s6-linux-init-container-results";

    fn new() -> Self {
        let root = Self(tempfile::tempdir().unwrap());
        for dir in [
            Self::SCRIPTS,
            "etc",
            "run/s6/container_environment",
            "run/writer-server/env",
            "data/pass",
            "proc/self",
        ] {
            std::fs::create_dir_all(root.at(dir)).unwrap();
        }
        root.mounts(&[]);
        let from = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../packaging/docker/rootfs")
            .join(Self::SCRIPTS);
        for name in ["init", "finish", "common.sh", "environment"] {
            let mut text = std::fs::read_to_string(from.join(name)).unwrap();
            let moved = [
                "/command",
                "/run",
                "/data",
                "/etc/passwd",
                "/etc/group",
                "/usr/local/lib",
                "/proc/self",
            ];
            for path in moved {
                text = text.replace(path, &format!("%ROOT%{path}"));
            }
            let text = text.replace("%ROOT%", root.0.path().to_str().unwrap());
            std::fs::write(root.at(Self::SCRIPTS).join(name), text).unwrap();
        }
        std::fs::write(
            root.at("etc/passwd"),
            "root:x:0:0::/root:/bin/sh\nmail:x:8:8::/:\n",
        )
        .unwrap();
        std::fs::write(root.at("etc/group"), "root:x:0:\nmail:x:8:\n").unwrap();
        root
    }

    fn at(&self, path: &str) -> std::path::PathBuf {
        self.0.path().join(path)
    }

    /// What the kernel says is mounted: the device, the folder of it, and where in the container.
    fn mounts(&self, mounts: &[(&str, &str, &str)]) {
        let line = |(device, from, at): &(&str, &str, &str)| {
            // with no slash at the end, also for the root
            let at: std::path::PathBuf = self.at(at).components().collect();
            format!("1 1 {device} {from} {} rw - ext4 /dev/a rw\n", at.display())
        };
        let text: String = mounts.iter().map(line).collect();
        std::fs::write(self.at("proc/self/mountinfo"), text).unwrap();
    }

    /// `docker run -e`.
    #[cfg(target_os = "linux")]
    fn given(&self, name: &str, value: &str) {
        std::fs::write(self.at("run/s6/container_environment").join(name), value).unwrap();
    }

    /// Runs `init`. With `fail` nothing is done at all (hundreds of runs, and a program is slow to
    /// start on macOS), and the calls whose number is in it fail. Returns whether it ended well, what
    /// it printed, and the calls.
    fn run(&self, fail: Option<&[usize]>) -> (bool, Vec<String>, Vec<String>) {
        const COUNT: &str = r#"_newline="
"
count() {
  _n=0
  [ ! -e "$RUN/n" ] || read -r _n < "$RUN/n"
  _n=$((_n + 1))
  echo "$_n" > "$RUN/n"
  _line="$*"
  echo "${_line%%"$_newline"*}" >> "$RUN/calls"
  case "$FAIL" in *" $_n "*) return 1;; esac
}
chown() { count chown "$@"; }
stat() { count stat "$@" && case "$2" in %u) echo 1500;; *) echo 1600;; esac; }
"#;
        const NOTHING: &str = r#"for _name in mkdir chmod rm mv find install setpriv; do
  eval "$_name() { count $_name \"\$@\"; }"
done
mktemp() { count mktemp "$@" && echo "$RUN/draft"; }
cat() { :; }
grep() { :; }
head() { :; }
base64() { :; }
"#;
        const AS_THE_TESTER: &str = r#"for _name in mkdir chmod rm mv ln mktemp; do
  eval "$_name() { count $_name \"\$@\" && command $_name \"\$@\"; }"
done
find() {
  count find "$@"
  case " $* " in *" -exec "*) ;; *) command find "$@";; esac
}
install() {
  count install "$@"
  for _dir; do case "$_dir" in /*) command mkdir -p "$_dir";; esac; done
}
setpriv() {
  count setpriv "$@"
  while case "$1" in --*) true;; *) false;; esac; do shift; done
  "$@"
}
"#;
        let fakes = format!(
            "{COUNT}{}",
            if fail.is_some() {
                NOTHING
            } else {
                AS_THE_TESTER
            }
        );
        let fail = fail.unwrap_or_default();
        let run = tempfile::tempdir().unwrap();
        let fail: Vec<_> = fail.iter().map(|n| format!(" {n} ")).collect();
        let out = std::process::Command::new("/bin/sh")
            .args(["-c", &format!("{fakes}. \"$1\"\n"), "init"])
            .arg(self.at(Self::SCRIPTS).join("init"))
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("RUN", run.path())
            .env("FAIL", fail.concat())
            .output()
            .unwrap();
        let lines = |text: &str| text.lines().map(str::to_string).collect::<Vec<_>>();
        let calls = std::fs::read_to_string(run.path().join("calls")).unwrap();
        (
            out.status.success(),
            lines(&String::from_utf8_lossy(&out.stderr)),
            lines(&calls),
        )
    }

    /// The first start, and the key and the secret its services then make.
    #[cfg(target_os = "linux")]
    fn with_secrets() -> Self {
        let root = Self::new();
        let (ok, said, _) = root.run(None);
        assert!(ok, "{said:?}");
        let keys = root.at("data/pass/gnupg/private-keys-v1.d");
        std::fs::create_dir_all(&keys).unwrap();
        std::fs::write(keys.join("a.key"), "key").unwrap();
        std::fs::write(root.at("data/pass/store/a.gpg"), "secret").unwrap();
        std::fs::remove_file(root.at("data/pass/.unfinished")).unwrap();
        root
    }
}

/// Whatever step of the image's start fails, its last line is a reason the desktop shows.
#[test]
fn a_container_that_cannot_start_always_says_why() {
    let (ok, said, steps) = ImageStart::new().run(Some(&[]));
    assert!(ok && said.is_empty(), "{said:?}");
    let mut refused = 0;
    for (at, step) in steps.iter().enumerate() {
        let (ok, said, _) = ImageStart::new().run(Some(&[at + 1]));
        if ok {
            // the one step a mount may refuse
            assert!(
                step.starts_with("find") && step.contains("/data/vault"),
                "{step}: {said:?}"
            );
            continue;
        }
        refused += 1;
        let reason = commands::start_reason(&said.join("\n"));
        assert!(reason.is_some(), "{step}: {said:?}");
        let lines = said.iter().filter(|l| l.starts_with("writer-server: "));
        assert_eq!(lines.count(), 1, "{step}: {said:?}");
    }
    assert!(refused > 20, "{refused}");
    // a vault that cannot be given to the server's user, who cannot write in it either
    let vault = |s: &String| s.starts_with("find") && s.contains("/data/vault");
    let take = steps.iter().position(vault).unwrap() + 1;
    let (ok, said, _) = ImageStart::new().run(Some(&[take, take + 1]));
    assert!(!ok);
    assert!(
        said.last().unwrap().contains("not writable by the server"),
        "{said:?}"
    );
}

/// The secrets are kept from the agents by the name of their folder, so no other mount may show them.
#[test]
fn a_start_refuses_secrets_that_are_also_in_the_vault_or_the_data_folder() {
    let start = |data: &str, vault: &str, secrets: (&str, &str)| {
        let root = ImageStart::new();
        root.mounts(&[
            ("8:1", "/", "etc"),
            ("8:1", data, "data"),
            ("8:1", vault, "data/vault"),
            (secrets.0, secrets.1, "data/pass"),
        ]);
        let (ok, said, _) = root.run(Some(&[]));
        assert_eq!(ok, said.is_empty(), "{said:?}");
        assert!(ok || said[0].contains("a volume of their own"), "{said:?}");
        ok
    };
    let (data, vault) = ("/volumes/writer-data/_data", "/srv/notes");
    for secrets in [
        ("8:1", "/srv/secrets"),
        ("8:1", "/srv/notes-secrets"),
        ("8:1", "/volumes/writer-data/_data/pass"),
        // the same path on another disk
        ("8:2", "/srv/notes"),
    ] {
        assert!(start(data, vault, secrets), "{secrets:?}");
    }
    for from in [
        data,
        vault,
        "/srv/notes/.keys",
        "/srv",
        "/",
        "/volumes/writer-data/_data/agents/home",
    ] {
        assert!(!start(data, vault, ("8:1", from)), "{from}");
    }
    assert!(ImageStart::new().run(Some(&[])).0, "no mount of their own");

    // whatever is mounted below the vault or the data folder, with a mount of the secrets or without
    let start = |mounts: &[(&str, &str, &str)]| {
        let root = ImageStart::new();
        root.mounts(mounts);
        let (ok, said, _) = root.run(Some(&[]));
        assert!(ok || said[0].contains("a volume of their own"), "{said:?}");
        ok
    };
    let base = [
        ("0:9", "/", ""),
        ("8:1", data, "data"),
        ("8:1", vault, "data/vault"),
    ];
    let own = ("8:1", "/srv/secrets", "data/pass");
    let inner = ("8:3", "/keys", "data/pass/gnupg");
    for more in [
        vec![],
        vec![own, ("8:1", "/srv/other", "data/vault/other")],
        vec![own, ("8:2", "/srv/secrets", "data/vault/other")],
        vec![own, inner],
        vec![("8:1", "/srv/other", "data/agents/other")],
    ] {
        assert!(start(&[&base[..], &more].concat()), "{more:?}");
    }
    for more in [
        vec![own, ("8:1", "/srv/secrets", "data/vault/deep/keys")],
        vec![own, ("8:1", "/srv/secrets/store", "data/agents/home/x")],
        vec![own, ("8:1", "/srv", "data/vault/all")],
        vec![own, inner, ("8:3", "/", "data/vault/disk")],
        // no mount of their own: they are in the data folder's
        vec![("8:1", data, "data/vault/data")],
        vec![("8:1", "/volumes/writer-data/_data/pass", "data/vault/p")],
    ] {
        assert!(!start(&[&base[..], &more].concat()), "{more:?}");
    }
    assert!(
        !start(&[("0:9", "/", ""), ("0:9", "/", "data/vault")]),
        "a container with no data volume"
    );
}

/// The server keeps one connection to its secrets for its life. When the bus or the store behind it ends,
/// the container stops and says so, and Docker starts it again; before the server is up, and after it
/// ended, s6 does what it always did.
#[test]
fn a_secret_store_that_ends_under_a_running_server_stops_the_container() {
    let finish = |up: bool, why: &[&str], refused: bool| {
        let root = ImageStart::new();
        for dir in ["command", "run/s6/basedir/bin", ImageStart::RESULTS] {
            std::fs::create_dir_all(root.at(dir)).unwrap();
        }
        write_program(
            &root.at("command/s6-svstat"),
            &format!("#!/bin/sh\necho {up}\n"),
        );
        write_program(&root.at("run/s6/basedir/bin/halt"), "#!/bin/sh\n");
        if refused {
            std::fs::write(root.at("run/writer-server/refused"), "").unwrap();
        }
        let out = std::process::Command::new("/bin/sh")
            .arg(root.at(ImageStart::SCRIPTS).join("finish"))
            .args(why)
            .env_clear()
            .output()
            .unwrap();
        let code = std::fs::read_to_string(root.at(ImageStart::RESULTS).join("exitcode"));
        (
            out.status.code().unwrap(),
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
            code.ok().map(|c| c.trim().to_string()),
        )
    };
    let (why, one) = (["the secret store ended"], Some("1".to_string()));
    let said = format!("writer-server: {}", why[0]);
    assert_eq!(finish(true, &why, false), (125, said, one.clone()));
    assert_eq!(finish(false, &why, false), (0, String::new(), None));
    // the key's agent: it is found again at its next start
    assert_eq!(finish(true, &[], false), (0, String::new(), None));
    // the reason was said already
    assert_eq!(finish(true, &why, true), (125, String::new(), one));
}

/// The user, the variables and the passphrase a start leaves, and a second start that keeps them. On
/// Linux, whose tools the script is written for.
#[cfg(target_os = "linux")]
#[test]
fn a_start_makes_the_servers_user_and_keeps_its_secrets() {
    let root = ImageStart::with_secrets();
    let read = |path: &str| std::fs::read_to_string(root.at(path)).unwrap();
    let passwd = read("etc/passwd");
    let users: Vec<_> = passwd
        .lines()
        .map(|l| l.split(':').take(4).collect::<Vec<_>>().join(":"))
        .collect();
    assert_eq!(
        users,
        [
            "root:x:0:0",
            "writer-agent:x:1500:1600",
            "writer-host:x:1500:1600",
            "mail:x:8:8"
        ]
    );
    let made = read("data/pass/passphrase");
    assert!(made.len() > 40, "{}", made.len());
    assert_eq!(read("run/writer-server/passphrase"), made.trim_end());

    root.given("TZ", "Etc/UTC");
    root.given("ANTHROPIC_API_KEY", "not for the server");
    let (ok, said, _) = root.run(None);
    assert!(ok && said.is_empty(), "{said:?}");
    assert_eq!(read("data/pass/passphrase"), made);
    assert_eq!(read("data/pass/store/a.gpg"), "secret");
    assert_eq!(read("run/writer-server/env/TZ"), "Etc/UTC");
    assert!(!root.at("run/writer-server/env/ANTHROPIC_API_KEY").exists());
    assert_eq!(read("etc/passwd"), passwd, "the accounts are written once");

    // PUID and PGID come before the owner; a variable of the user's before what was made here
    root.given("PUID", "2000");
    root.given("PGID", "2001");
    root.given("WRITER_PASS_PASSPHRASE", "from-a-variable");
    let (ok, said, _) = root.run(None);
    assert!(ok, "{said:?}");
    assert!(read("etc/passwd").contains("writer-host:x:2000:2001:"));
    assert_eq!(read("run/writer-server/passphrase"), "from-a-variable");
    assert!(!root
        .at("run/s6/container_environment/WRITER_PASS_PASSPHRASE")
        .exists());
    // and a file before both
    std::fs::write(root.at("phrase"), "from-a-file\n").unwrap();
    root.given("WRITER_PASS_PASSPHRASE", "from-a-variable");
    root.given(
        "WRITER_PASS_PASSPHRASE_FILE",
        root.at("phrase").to_str().unwrap(),
    );
    let (ok, said, _) = root.run(None);
    assert!(ok, "{said:?}");
    assert_eq!(read("run/writer-server/passphrase"), "from-a-file");
}

/// A secrets folder that is not whole stops the start and is left as it is.
#[cfg(target_os = "linux")]
#[test]
fn a_start_refuses_secrets_it_cannot_open_and_changes_nothing() {
    type Break = fn(&ImageStart);
    let cases: [(&str, Break); 8] = [
        ("a store and not its key", |r| {
            std::fs::rename(r.at("data/pass/gnupg"), r.at("away")).unwrap()
        }),
        ("a key (gnupg) and no store", |r| {
            std::fs::rename(r.at("data/pass/store"), r.at("away")).unwrap()
        }),
        ("the passphrase of the secrets is missing", |r| {
            std::fs::remove_file(r.at("data/pass/passphrase")).unwrap()
        }),
        ("the passphrase of the secrets is a link", |r| {
            let made = r.at("data/pass/passphrase");
            std::fs::rename(&made, r.at("away")).unwrap();
            std::os::unix::fs::symlink(r.at("away"), made).unwrap();
        }),
        ("cannot be read", |r| {
            r.given("WRITER_PASS_PASSPHRASE_FILE", "/nowhere/phrase")
        }),
        ("PUID must be the number", |r| r.given("PUID", "0")),
        ("PUID must be the number", |r| r.given("PUID", "me")),
        ("PGID must be the number", |r| r.given("PGID", "007")),
    ];
    for (reason, broken) in cases {
        let root = ImageStart::with_secrets();
        broken(&root);
        let (ok, said, _) = root.run(None);
        assert!(!ok, "{reason}");
        assert_eq!(said.len(), 1, "{reason}: {said:?}");
        assert!(
            said[0].starts_with("writer-server: ") && said[0].contains(reason),
            "{said:?}"
        );
        assert!(root.at("run/writer-server/refused").exists(), "{reason}");
        assert!(!root.at("data/pass/.unfinished").exists(), "{reason}");
        for kept in [
            "data/pass/store/a.gpg",
            "data/pass/gnupg/private-keys-v1.d/a.key",
        ] {
            let moved = root.at("away").join(
                Path::new(kept)
                    .strip_prefix("data/pass")
                    .unwrap()
                    .iter()
                    .skip(1)
                    .collect::<std::path::PathBuf>(),
            );
            assert!(root.at(kept).exists() || moved.exists(), "{reason}: {kept}");
        }
    }
}
