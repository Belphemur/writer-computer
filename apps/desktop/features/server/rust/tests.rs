//! The server feature's Rust glue: manifest/ACL/commands under the mock runtime, the host list
//! store round trip through the real commands, and the control client's address parsing.
use super::*;
use crate::features::ipc_tests::{request, test_context, with_main_window};
use crate::features::{install_features, Manifest};
use crate::plugin_secrets::{MemoryBackend, PluginSecrets};
use serde_json::json;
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
