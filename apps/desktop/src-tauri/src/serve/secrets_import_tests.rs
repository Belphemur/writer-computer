//! `secrets.import` on the real host (`control/secrets_import.rs`).

use super::feature_tests::Served;
use crate::cli::EXIT_OK;
use crate::plugin_secrets::SecretValues;
use crate::secret_export::{seal_cheaply, Password};
use serde_json::json;

const SENTINEL: &str = "sentinel-Hv58-import";

/// The host's agent has what was imported, in any project; the host's own secrets are neither
/// touched nor named; and the agent has no way of its own to import one.
#[test]
fn a_host_imports_for_its_agent_and_only_from_the_channel() {
    let s = Served::new();
    let store = crate::ipc::host::Host::secrets(&s.host).unwrap();
    store
        .feature_set("features.git.token", "own-token")
        .unwrap();
    let password = "a password of twelve";
    let secrets = SecretValues([("API_KEY".to_string(), SENTINEL.to_string())].into());
    let file = seal_cheaply(&secrets, &Password::typed(password));
    let import = |apply: bool| {
        let args = json!({"file": file, "password": password, "apply": apply});
        s.control("secrets.import", args).unwrap()
    };
    let want = |applied: bool| {
        json!({
            "added": ["API_KEY"], "replaced": [], "skipped": [], "readers": {}, "applied": applied,
        })
    };
    assert_eq!(import(false), want(false));
    for name in ["secrets.import", "secrets_import", "secret_import"] {
        assert!(s.call(name, json!({"apply": true})).is_err(), "{name}");
    }
    for command in ["secrets.import", "secrets:import", "secret:import"] {
        assert_ne!(s.shell(&[command]).code, EXIT_OK, "{command}");
    }
    assert!(store.list_ids().unwrap().is_empty());
    assert_eq!(import(true), want(true));
    let names = ["API_KEY".to_string()];
    let consumer = &crate::pysandbox::secrets::CONSUMER;
    let found = store
        .values_for(consumer, Some("/any/project"), &names)
        .unwrap();
    assert_eq!(found.values.0["API_KEY"], SENTINEL);
    let own = store.feature_get("features.git.token").unwrap();
    assert_eq!(own.as_deref(), Some("own-token"));
}
