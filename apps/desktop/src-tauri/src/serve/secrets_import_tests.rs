//! `secrets.import` on the real host (`control/secrets_import.rs`).

use super::feature_tests::Served;
use crate::plugin_secrets::SecretValues;
use crate::secret_export::{seal_cheaply, Password};
use serde_json::{json, Value};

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
    // `s.control` is a call of this desktop
    crate::control::devices::add(&s.data, "desk-1", "Desk", "a-token", 1).unwrap();
    let args = |apply: bool, agreed: &Value| json!({"file": file, "password": password, "apply": apply, "agreed": agreed});
    let import = |apply, agreed: &Value| s.control("secrets.import", args(apply, agreed)).unwrap();
    let plan = import(false, &json!({}));
    assert_eq!(plan["added"], json!(["API_KEY"]));
    let agreed = &plan["readers"];
    assert_eq!(import(true, &json!({})), plan, "nobody agreed to it");
    // the agent, with all it would take to import it
    let full = args(true, agreed);
    for name in ["secrets.import", "secrets_import", "secret_import"] {
        let refused = s.call(name, full.clone()).unwrap_err();
        assert_eq!(refused, format!("unknown tool: {name}"));
    }
    let moves = |name: &String| name.contains("import") || name.contains("export");
    assert_eq!(s.tools().into_iter().find(moves), None);
    let line: Vec<String> = ["file", "password", "apply", "agreed"]
        .map(|key| {
            format!(
                "{key}={}",
                full[key].as_str().map_or(full[key].to_string(), Into::into)
            )
        })
        .into();
    for command in ["secrets.import", "secrets:import", "secret:import"] {
        let mut words = vec![command];
        words.extend(line.iter().map(String::as_str));
        let refused = s.shell(&words).stderr;
        let unknown = format!("unknown command \"{command}\"");
        assert!(refused.contains(&unknown), "{refused}");
    }
    assert!(store.list_ids().unwrap().is_empty());
    let done = import(true, agreed);
    assert_eq!(
        (&done["added"], &done["applied"]),
        (&plan["added"], &json!(true))
    );
    let names = ["API_KEY".to_string()];
    let consumer = &crate::pysandbox::secrets::CONSUMER;
    let found = store
        .values_for(consumer, Some("/any/project"), &names)
        .unwrap();
    assert_eq!(found.values.0["API_KEY"], SENTINEL);
    let own = store.feature_get("features.git.token").unwrap();
    assert_eq!(own.as_deref(), Some("own-token"));
}
