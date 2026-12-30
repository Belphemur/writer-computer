//! The typed setting readers of `features::host` over a real [`ServeHost`]: what a blank, an unset
//! and a wrongly typed value read as, and that a vault never decides an app setting. (The desktop's
//! host: `features::lifecycle_tests`.)

use super::*;
use crate::config::{ConfigValue, Settings};
use crate::features::{host_list, host_number, host_text, Host, HostKind};
use std::time::{Duration, Instant};

const TEXT: &str = "agent.opencode.binary-path";
const LIST: &str = "agent.opencode.disabled-providers";
const NUMBER: &str = "agent.max-concurrent-chats";

fn text(v: &str) -> ConfigValue {
    ConfigValue::String(v.into())
}

fn list(v: &[&str]) -> ConfigValue {
    ConfigValue::List(strings(v))
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

/// A host over a data folder and a vault, each with the config file given.
fn served(global: &str, vault_config: &str) -> (ServeHost, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let (data, vault) = (dir.path().join("writer"), dir.path().join("vault"));
    std::fs::create_dir_all(&data).unwrap();
    std::fs::create_dir_all(vault.join(".writer")).unwrap();
    std::fs::write(data.join("config"), global).unwrap();
    std::fs::write(vault.join(".writer/config"), vault_config).unwrap();
    let root = vault.canonicalize().unwrap();
    let mut settings = Settings::new_with_schema(data.clone(), HostKind::Host).unwrap();
    settings.load_workspace(&root);
    let host = ServeHost::new(data, root, settings).unwrap();
    (host, dir)
}

#[test]
fn a_setting_written_through_the_host_reads_back_as_its_type() {
    let (host, _dir) = served("", "");
    let read = |key| {
        (
            host_text(&host, SERVE_LABEL, key),
            host_list(&host, SERVE_LABEL, key),
            host_number(&host, SERVE_LABEL, key),
        )
    };
    let none = || (None, Vec::new(), None);
    for (value, wanted) in [
        (text(""), none()),
        (text("  "), none()),
        (
            text(" /opt/x "),
            (Some("/opt/x".into()), strings(&["/opt/x"]), None),
        ),
        (list(&["a", "b"]), (None, strings(&["a", "b"]), None)),
        (list(&[]), none()),
        (ConfigValue::Number(3.0), (None, Vec::new(), Some(3.0))),
        (ConfigValue::Bool(true), none()),
    ] {
        // the reader decides, not the key: each value under a text, a list and a number setting
        for key in [TEXT, LIST, NUMBER] {
            host.write_global_setting(key, value.clone()).unwrap();
            assert_eq!(read(key), wanted, "{key} = {value:?}");
        }
    }
    assert_eq!(host_text(&host, "other", TEXT), None, "no such window");
}

/// `agent.*` belongs to a feature this host does not run (its schema has none of it): the gateway
/// still reads it, with the default of the feature's own schema and one line as a list of one.
#[test]
fn a_setting_of_a_feature_the_host_does_not_run_has_its_schema_default() {
    let (host, _dir) = served(&format!("{LIST} = acme\n"), "");
    assert_eq!(host_number(&host, SERVE_LABEL, NUMBER), Some(4.0));
    let tools = host_list(&host, SERVE_LABEL, "agent.allowed-tools");
    assert!(tools.contains(&"Bash(writer bases)".to_string()));
    assert_eq!(host_list(&host, SERVE_LABEL, LIST), ["acme"]);
    assert_eq!(host_text(&host, SERVE_LABEL, "agent.no-such"), None);
}

/// The agent writes the vault, so the vault's own config must not name the program the host runs:
/// a `scope: global` key is global whether or not this host runs its feature.
#[test]
fn the_vaults_config_never_decides_an_app_setting() {
    let vault = format!("{TEXT} = /vault/evil\n{LIST} = evil\n{NUMBER} = 9\n");
    let (host, _dir) = served("", &vault);
    assert_eq!(host_text(&host, SERVE_LABEL, TEXT), None);
    assert!(host_list(&host, SERVE_LABEL, LIST).is_empty());
    assert_eq!(host_number(&host, SERVE_LABEL, NUMBER), Some(4.0));
    let (host, _dir) = served(&format!("{TEXT} = /opt/x\n"), &vault);
    assert_eq!(
        host_text(&host, SERVE_LABEL, TEXT).as_deref(),
        Some("/opt/x")
    );
}

/// With no settings nothing says what is switched off: the host does not start.
#[test]
fn a_host_with_no_settings_does_not_start_its_features() {
    let (host, _dir) = served("", "");
    let window = Host::workspace_state(&host, SERVE_LABEL).unwrap();
    *window.settings.write() = None;
    let err = host.start_features(crate::features::Boot::none()).err();
    assert_eq!(err.as_deref(), Some("the host settings are not loaded"));
    let features = Host::features(&host).unwrap();
    assert!(crate::features::lifecycle::started_ids(&features).is_empty());
}

/// A host that cannot give its agents the settings does not start either, and a change it cannot
/// give them leaves no older copy to follow.
#[cfg(unix)]
#[test]
fn a_copy_of_the_settings_that_cannot_be_written_is_an_error() {
    let _icons = crate::icons::TEST_SWITCH.lock();
    let _device = crate::device::GlobalsGuard::new();
    let (host, _dir) = served("", "");
    let copy = Host::settings_snapshot(&host).unwrap();
    host.write_global_setting("tasks.inbox", text("A.md"))
        .unwrap();
    std::fs::remove_file(&copy).unwrap();
    std::fs::create_dir_all(copy.join("in-the-way")).unwrap();
    let err = host.write_global_setting("tasks.inbox", text("B.md"));
    assert!(err.unwrap_err().contains("for the agents"));
    assert_eq!(
        host_text(&host, SERVE_LABEL, "tasks.inbox").as_deref(),
        Some("B.md")
    );
    assert!(host.start_features(crate::features::Boot::none()).is_err());
}

/// The folder for what a child only reads is there once the features are composed, under the
/// container's identity only.
#[cfg(unix)]
#[test]
fn the_composed_host_has_the_agents_shared_folder() {
    use std::os::unix::fs::PermissionsExt;
    let _icons = crate::icons::TEST_SWITCH.lock();
    let _device = crate::device::GlobalsGuard::new();
    let _kind = crate::features::HostGuard::host();
    for container in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let (data, vault) = (dir.path().join("writer"), dir.path().join("vault"));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&vault).unwrap();
        let identity = container
            .then(|| crate::spawn_identity::tests_support::identity_for_current_user(&data));
        let settings = Settings::new_with_schema(data.clone(), HostKind::Host).unwrap();
        let host = ServeHost::with_spawn_identity_for_tests(data, vault, settings, None, identity)
            .unwrap();
        host.start_features(crate::features::Boot::none()).unwrap();
        let shared = dir.path().join("agents/shared");
        assert_eq!(
            Host::spawn_identity(&host).map(|i| i.shared_dir),
            container.then(|| shared.clone())
        );
        let mode = std::fs::metadata(&shared).map(|m| m.permissions().mode() & 0o7777);
        assert_eq!(mode.ok(), container.then_some(0o750));
        crate::features::lifecycle::exit_until(&host, Instant::now() + Duration::from_secs(20));
    }
}
