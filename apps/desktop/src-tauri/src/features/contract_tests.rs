//! The contract between a feature's manifest, its code, its capability and its settings.
//!
//! `build.rs` turns `feature.json` into ACL permissions, but nothing at compile time ties the
//! manifest to the `#[tauri::command]` functions: a command missing from the manifest is "not
//! allowed" at runtime, a manifest command missing from the handler is "not found". This test is
//! the only guard, so it is mandatory for every registered feature. (The end-to-end IPC/ACL test
//! under Tauri's mock runtime needs the `tauri` `test` feature and is pending approval.)

use super::{fixture, registry, tauri_registry, Feature, Manifest};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use tauri::plugin::Plugin;
use tauri::Wry;

const WINDOWS: [&str; 2] = ["main", "w-*"];

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// `word_count_for_text` -> `allow-word-count-for-text` (how tauri-build names permissions).
fn allow_permission(id: &str, command: &str) -> String {
    format!("{id}:allow-{}", command.replace('_', "-"))
}

/// Names of the `#[tauri::command]` functions in a file, or in every `.rs` file under a folder.
fn scan_commands(path: &Path) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if path.is_dir() {
        for entry in std::fs::read_dir(path).unwrap().flatten() {
            out.extend(scan_commands(&entry.path()));
        }
    } else if path.extension().is_some_and(|e| e == "rs") {
        let src = std::fs::read_to_string(path).unwrap();
        let mut lines = src.lines();
        while let Some(line) = lines.next() {
            if line.trim() != "#[tauri::command]" {
                continue;
            }
            let sig = lines
                .by_ref()
                .map(str::trim)
                .find(|l| !l.starts_with("#[") && !l.starts_with("///"))
                .unwrap_or_default();
            if let Some(rest) = sig.split("fn ").nth(1) {
                out.insert(rest.split(['(', '<']).next().unwrap().trim().to_string());
            }
        }
    }
    out
}

fn valid_event_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || "-/:_".contains(c))
}

const HOOKS: [&str; 5] = [
    "start",
    "stop",
    "onWorkspaceOpen",
    "onWorkspaceClose",
    "onExit",
];

fn check_events(m: &Manifest) -> Result<(), String> {
    let id = &m.id;
    for hook in &m.rust.hooks {
        if !HOOKS.contains(&hook.as_str()) {
            return Err(format!(
                "{id}: unknown hook {hook:?}, expected one of {HOOKS:?}"
            ));
        }
    }
    for event in &m.rust.events {
        if !event.starts_with(&format!("{id}:")) || !valid_event_name(event) {
            return Err(format!(
                "{id}: event {event:?} must be \"{id}:<name>\" (no dots)"
            ));
        }
    }
    Ok(())
}

/// Manifest vs the plugin's name, the commands in the source and the capability.
fn check_feature(
    m: &Manifest,
    plugin_name: &str,
    declared: &BTreeSet<String>,
    capability: &Value,
) -> Result<(), String> {
    let id = &m.id;
    if plugin_name != id {
        return Err(format!("{id}: plugin is named {plugin_name:?}, not the id"));
    }
    let listed: BTreeSet<String> = m.rust.commands.iter().cloned().collect();
    if &listed != declared {
        return Err(format!(
            "{id}: feature.json rust.commands {listed:?} != #[tauri::command] fns {declared:?}"
        ));
    }
    check_events(m)?;
    if capability["identifier"] != json!(format!("feature-{id}")) {
        return Err(format!("{id}: capability identifier must be feature-{id}"));
    }
    if capability["windows"] != json!(WINDOWS) {
        return Err(format!(
            "{id}: capability windows must be exactly {WINDOWS:?}"
        ));
    }
    let perms: BTreeSet<&str> = capability["permissions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if !perms.contains(format!("{id}:default").as_str()) {
        for cmd in &m.rust.commands {
            let p = allow_permission(id, cmd);
            if !perms.contains(p.as_str()) {
                return Err(format!("{id}: capability lacks {p}"));
            }
        }
    }
    Ok(())
}

/// The generated kill switch of a feature: it lives in `shared/settings.schema.json`, verbatim.
fn kill_switch(m: &Manifest) -> Value {
    json!({
        "key": m.enabled_key(),
        "label": m.name,
        "description": format!("Turns the {} feature on or off.", m.name),
        "category": "Features",
        "type": "boolean",
        "default": m.enabled_by_default,
        "scope": "global",
    })
}

/// `contributes.secrets`: every key is `features.<id>.<name>` (`name` lowercase letters, digits and
/// dashes), no key repeats and every entry has a label.
fn check_secret_declarations(m: &Manifest) -> Result<(), String> {
    let id = &m.id;
    let prefix = format!("features.{id}.");
    let mut seen = BTreeSet::new();
    for s in &m.contributes.secrets {
        let name = s.key.strip_prefix(&prefix).ok_or(format!(
            "{id}: secret {:?} must start with \"{prefix}\"",
            s.key
        ))?;
        let valid = !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if !valid {
            return Err(format!(
                "{id}: secret {:?} needs a name of lowercase letters, digits and dashes",
                s.key
            ));
        }
        if s.label.trim().is_empty() {
            return Err(format!("{id}: secret {:?} has no label", s.key));
        }
        if !seen.insert(&s.key) {
            return Err(format!("{id}: duplicate secret {:?}", s.key));
        }
    }
    Ok(())
}

/// The id lists of `contributes` (`docks`, `sidebarPanels`, `sidebarActions`, `statusItems`,
/// `menus.<surface>`): every id starts with `<feature id>.` and no id repeats within a list.
fn check_contribution_ids(m: &Manifest) -> Result<(), String> {
    let id = &m.id;
    let prefix = format!("{id}.");
    for (point, ids) in m.contributes.id_lists() {
        let mut seen = BTreeSet::new();
        for entry in ids {
            if !entry.starts_with(&prefix) || entry.len() == prefix.len() {
                return Err(format!(
                    "{id}: {point} id {entry:?} must start with \"{prefix}\""
                ));
            }
            if !seen.insert(entry) {
                return Err(format!("{id}: duplicate {point} id {entry:?}"));
            }
        }
    }
    Ok(())
}

const FRAGMENT_FIELDS: [&str; 6] = ["key", "label", "description", "category", "type", "default"];

/// A feature's settings fragment: every key starts with `<id>.`, every entry has the fields the
/// settings UI needs, no key repeats. (This replaces the hand count of the agent's keys.)
fn fragment_entries(m: &Manifest, fragment: &str) -> Result<Vec<Value>, String> {
    let id = &m.id;
    let v: Value = serde_json::from_str(fragment).map_err(|e| format!("{id}: fragment: {e}"))?;
    let list = v["settings"]
        .as_array()
        .ok_or(format!("{id}: fragment has no settings array"))?;
    let mut seen = BTreeSet::new();
    for e in list {
        let key = e["key"]
            .as_str()
            .ok_or(format!("{id}: entry without key"))?;
        let namespace = m.settings_namespace.as_deref().unwrap_or(id);
        if !key.starts_with(&format!("{namespace}.")) {
            return Err(format!("{id}: key {key} must start with \"{namespace}.\""));
        }
        for field in FRAGMENT_FIELDS {
            if e.get(field).is_none() {
                return Err(format!("{id}: {key} has no {field}"));
            }
        }
        if !seen.insert(key.to_string()) {
            return Err(format!("{id}: duplicate key {key}"));
        }
    }
    Ok(list.clone())
}

/// What a feature adds to the settings schema: the generated kill switch plus its fragment.
fn schema_entries(m: &Manifest, fragment: Option<&str>) -> Result<Vec<Value>, String> {
    let mut entries = vec![kill_switch(m)];
    if let Some(raw) = fragment {
        entries.extend(fragment_entries(m, raw)?);
    }
    Ok(entries)
}

/// A fragment's entries are merged at runtime (`config::settings_schema`): none may also sit in
/// the shared file (one source), all must be in the merged schema, and no key repeats there.
fn check_fragment_merged(
    shared: &Value,
    own: &[Value],
    merged_keys: &[String],
) -> Result<(), String> {
    for e in own {
        let key = e["key"].as_str().unwrap();
        if shared["settings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["key"] == e["key"])
        {
            return Err(format!("{key} is in both its fragment and the shared file"));
        }
        match merged_keys.iter().filter(|k| *k == key).count() {
            1 => {}
            0 => return Err(format!("{key} is not in the merged schema")),
            _ => return Err(format!("{key} is defined twice in the merged schema")),
        }
    }
    Ok(())
}

/// The kill switch must be in `shared/settings.schema.json`, verbatim. Fails with the JSON to add.
fn check_schema(shared: &Value, wanted: &[Value]) -> Result<(), String> {
    let have = shared["settings"].as_array().unwrap();
    for entry in wanted {
        match have.iter().find(|h| h["key"] == entry["key"]) {
            None => {
                return Err(format!(
                    "shared/settings.schema.json lacks {}; add:\n{}",
                    entry["key"],
                    serde_json::to_string_pretty(entry).unwrap()
                ))
            }
            Some(h) if h != entry => {
                return Err(format!(
                    "{} drifted from its feature fragment: {h} != {entry}",
                    entry["key"]
                ))
            }
            Some(_) => {}
        }
    }
    Ok(())
}

fn shared_schema() -> Value {
    let path = crate_dir().join("../shared/settings.schema.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// A JSON text that refuses a key written twice in one object, at any depth. `Value` and a
/// typed struct that skips a field keep the last duplicate silently (a doubled `menus` shipped
/// that way), so every file the contract reads goes through this first.
struct Strict;

impl<'de> serde::Deserialize<'de> for Strict {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::{self, MapAccess, SeqAccess, Visitor};
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Strict;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_bool<E>(self, _: bool) -> Result<Strict, E> {
                Ok(Strict)
            }
            fn visit_i64<E>(self, _: i64) -> Result<Strict, E> {
                Ok(Strict)
            }
            fn visit_u64<E>(self, _: u64) -> Result<Strict, E> {
                Ok(Strict)
            }
            fn visit_f64<E>(self, _: f64) -> Result<Strict, E> {
                Ok(Strict)
            }
            fn visit_str<E>(self, _: &str) -> Result<Strict, E> {
                Ok(Strict)
            }
            fn visit_unit<E>(self) -> Result<Strict, E> {
                Ok(Strict)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Strict, A::Error> {
                while a.next_element::<Strict>()?.is_some() {}
                Ok(Strict)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Strict, A::Error> {
                let mut seen = BTreeSet::new();
                while let Some(key) = a.next_key::<String>()? {
                    if !seen.insert(key.clone()) {
                        return Err(de::Error::custom(format!("duplicate key `{key}`")));
                    }
                    a.next_value::<Strict>()?;
                }
                Ok(Strict)
            }
        }
        d.deserialize_any(V)
    }
}

/// Parses JSON text, refusing a duplicate key anywhere first, then into `T`.
fn parse<T: serde::de::DeserializeOwned>(raw: &str) -> Result<T, serde_json::Error> {
    serde_json::from_str::<Strict>(raw)?;
    serde_json::from_str(raw)
}

/// The one reader of the JSON files the contract checks: `Value` for the loose checks,
/// `Manifest` for the typed ones (the runtime parse, `secrets::all_manifests`).
fn read<T: serde::de::DeserializeOwned>(path: &Path) -> T {
    let raw = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    parse(&raw).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn read_json(path: &Path) -> Value {
    read(path)
}

fn read_manifest(path: &Path) -> Manifest {
    read(path)
}

fn fixture_dir() -> PathBuf {
    crate_dir().join("tests/fixtures/features/fixture-hello")
}

fn fixture_def() -> &'static dyn Feature {
    fixture::registry().remove(0)
}

fn fixture_checks(
    m: &Manifest,
    declared: &BTreeSet<String>,
    capability: &Value,
) -> Result<(), String> {
    check_feature(
        m,
        super::plugin_of(&m.id, fixture::handler::<Wry>()).name(),
        declared,
        capability,
    )
}

/// A feature's settings namespace and the keys of its fragment.
type Namespaced = (String, String, Vec<String>);

/// Namespaces are the one thing that keeps two features' settings apart: no two features share one,
/// and a feature's key never sits in another feature's namespace. A namespace may nest in another
/// (`agent.opencode` inside `agent`: the declared `settingsNamespace`), and then the key belongs
/// to the more specific one: the outer feature must not use it.
fn check_namespaces(features: &[Namespaced]) -> Result<(), String> {
    for (i, (a, ns_a, _)) in features.iter().enumerate() {
        if let Some((b, _, _)) = features[i + 1..].iter().find(|(_, ns_b, _)| ns_b == ns_a) {
            return Err(format!("{a} and {b} share the settings namespace {ns_a:?}"));
        }
    }
    for (id, ns, keys) in features {
        for key in keys {
            for (other, other_ns, _) in features {
                let inner = format!("{other_ns}.");
                if other != id && other_ns.len() > ns.len() && key.starts_with(&inner) {
                    return Err(format!(
                        "{id}: key {key} falls in the namespace of {other} ({other_ns})"
                    ));
                }
            }
        }
    }
    Ok(())
}

/// The keys of the merged schema view for `features` (`config::schema_of`), for one host kind.
fn schema_keys(features: &[&'static dyn Feature], host_kind: super::HostKind) -> Vec<String> {
    crate::config::schema_of(features, host_kind)
        .into_iter()
        .map(|d| d.key)
        .collect()
}

/// A feature's fragment must be merged exactly in the schema views of the hosts that run it
/// (`HostKind::runs_feature`): a `hostOnly` feature or a child of a `hostOnly` parent is in the
/// host view only when the host runs it and never in the desktop view; a desktop feature's
/// fragment is in the desktop view and not in the host view. Returns the fragment's keys.
fn check_fragment_views(
    shared: &Value,
    m: &Manifest,
    own: &[Value],
    desktop_keys: &[String],
    host_keys: &[String],
    all: &[Manifest],
) -> Result<Vec<String>, String> {
    let keys: Vec<String> = own
        .iter()
        .filter_map(|e| e["key"].as_str().map(String::from))
        .collect();
    for (host_kind, view) in [
        (super::HostKind::Desktop, ("desktop", desktop_keys)),
        (super::HostKind::Host, ("host", host_keys)),
    ] {
        let (name, view) = view;
        if host_kind.runs_feature(m, all) {
            check_fragment_merged(shared, own, view)?;
        } else if let Some(leaked) = keys.iter().find(|k| view.contains(k)) {
            return Err(format!(
                "{}: fragment key {leaked} leaked into the {name} schema",
                m.id
            ));
        }
    }
    Ok(keys)
}

#[test]
fn every_registered_feature_matches_its_folder_capability_and_settings() {
    let defs = registry();
    let tauri = tauri_registry::<Wry>();
    let features_dir = crate_dir().join("../features");
    let shared = shared_schema();
    let all = super::manifests_of(defs);
    let desktop_keys = schema_keys(defs, super::HostKind::Desktop);
    let host_keys = schema_keys(defs, super::HostKind::Host);
    let mut ids = BTreeSet::new();
    let mut namespaces: Vec<Namespaced> = Vec::new();
    for def in defs {
        let m = def.manifest().expect("feature.json parses");
        super::check_host_flags(&m).unwrap();
        assert!(ids.insert(m.id.clone()), "duplicate feature id {}", m.id);
        let dir = features_dir.join(&m.id);
        assert_eq!(read_json(&dir.join("feature.json"))["id"], json!(m.id));
        // A feature with hooks or events but no commands has no plugin and no ACL.
        let plugin = tauri
            .iter()
            .copied()
            .find(|f| f.manifest().is_ok_and(|fm| fm.id == m.id))
            .and_then(|f| f.invoke_handler())
            .map(|h| super::plugin_of(&m.id, h));
        assert_eq!(
            plugin.is_some(),
            !m.rust.commands.is_empty(),
            "{}: a plugin exists exactly when feature.json lists commands",
            m.id
        );
        let declared = scan_commands(&dir.join("rust"));
        match &plugin {
            Some(plugin) => {
                let capability =
                    read_json(&crate_dir().join(format!("capabilities/features/{}.json", m.id)));
                check_feature(&m, plugin.name(), &declared, &capability).unwrap();
            }
            None => {
                assert!(
                    declared.is_empty(),
                    "{}: commands without a manifest entry",
                    m.id
                );
                check_events(&m).unwrap();
            }
        }
        check_schema(&shared, &[kill_switch(&m)]).unwrap();
        check_secret_declarations(&m).unwrap();
        let mut keys = Vec::new();
        if let Some(raw) = def.settings_source() {
            let own = fragment_entries(&m, raw).unwrap();
            keys =
                check_fragment_views(&shared, &m, &own, &desktop_keys, &host_keys, &all).unwrap();
        }
        namespaces.push((
            m.id.clone(),
            m.settings_namespace.clone().unwrap_or_else(|| m.id.clone()),
            keys,
        ));
    }
    check_namespaces(&namespaces).unwrap();
    // A feature folder without a registry entry would silently get ACL but no plugin, unless it has
    // no Rust half (a TypeScript-only feature): then it has no plugin to register and only its
    // kill switch has to be in the shared schema.
    let mut web_only = BTreeSet::new();
    for entry in std::fs::read_dir(&features_dir)
        .into_iter()
        .flatten()
        .flatten()
    {
        if entry.path().join("feature.json").is_file() {
            let id = read_json(&entry.path().join("feature.json"))["id"]
                .as_str()
                .unwrap()
                .to_string();
            let m = read_manifest(&entry.path().join("feature.json"));
            super::check_host_flags(&m).unwrap();
            if !m.has_rust() && !ids.contains(&id) {
                assert!(
                    !entry.path().join("settings.schema.json").exists(),
                    "{id}: a settings fragment needs a registry entry (Rust merges it)"
                );
                check_schema(&shared, &[kill_switch(&m)]).unwrap();
                web_only.insert(id);
                continue;
            }
            assert!(
                ids.contains(&id),
                "{id} has a folder but no entry in features::registry"
            );
        }
    }
    // Every `features.<id>.enabled` key in the shared file belongs to a registered feature.
    for e in shared["settings"].as_array().unwrap() {
        let key = e["key"].as_str().unwrap();
        if let Some(id) = key
            .strip_prefix("features.")
            .and_then(|k| k.strip_suffix(".enabled"))
        {
            assert!(
                ids.contains(id) || web_only.contains(id),
                "{key} is in the shared schema but {id} is not registered"
            );
        }
    }
}

/// The host-flag contract (SPECs/server-mode-spec.md 2.2): the desktop and host plans follow
/// `host`/`hostOnly`, and a `hostOnly` fixture that ships a settings fragment passes the same
/// schema-view checks as a registered feature.
#[test]
fn the_plans_follow_the_host_flags_and_a_host_only_fixture_passes_the_schema_contract() {
    let dir = tempfile::tempdir().unwrap();
    let settings = super::tests::settings_with(dir.path(), &[]);
    let ids = |kind: super::HostKind| -> Vec<String> {
        super::plan(registry(), &settings, kind)
            .into_iter()
            .map(|f| f.manifest().unwrap().id)
            .collect()
    };
    let desktop = ids(super::HostKind::Desktop);
    for id in ["agent", "git", "skills", "python", "opencode"] {
        assert!(
            desktop.contains(&id.to_string()),
            "{id} missing from desktop plan"
        );
    }
    for f in registry() {
        let m = f.manifest().unwrap();
        if m.host_only {
            assert!(
                !desktop.contains(&m.id),
                "{}: a hostOnly feature is planned on the desktop",
                m.id
            );
        }
    }
    // The flag itself, not only the plan: one on a feature that is off by default, or on a child of
    // a parent that does not run there, changes no plan and still has to be meant.
    let mut flagged: Vec<String> = registry()
        .iter()
        .map(|f| f.manifest().unwrap())
        .filter(|m| m.host)
        .map(|m| m.id)
        .collect();
    flagged.sort();
    let mut meant = [super::SHIPPED_HOST_PLAN, &["gateway"]].concat();
    meant.sort_unstable();
    assert_eq!(flagged, meant);
    // Beside the plan, one shipped manifest says `host: true`: the host-only `gateway`, whose switch
    // is off by default.
    let host = ids(super::HostKind::Host);
    assert_eq!(host, super::SHIPPED_HOST_PLAN);
    // With the gateway switch on, the host plans it last and the desktop still skips it.
    let gateway_on = super::tests::settings_with(dir.path(), &[("features.gateway.enabled", true)]);
    let host_on: Vec<String> = super::plan(registry(), &gateway_on, super::HostKind::Host)
        .into_iter()
        .map(|f| f.manifest().unwrap().id)
        .collect();
    assert!(
        host_on.contains(&"gateway".to_string()),
        "the gateway is a host feature: {host_on:?}"
    );
    assert_eq!(host_on.last().map(String::as_str), Some("gateway"));
    let desktop_on: Vec<String> = super::plan(registry(), &gateway_on, super::HostKind::Desktop)
        .into_iter()
        .map(|f| f.manifest().unwrap().id)
        .collect();
    assert!(
        !desktop_on.contains(&"gateway".to_string()),
        "a hostOnly feature never loads on the desktop"
    );
    let all: Vec<Manifest> = registry().iter().map(|f| f.manifest().unwrap()).collect();
    let python = all.iter().find(|m| m.id == "python").unwrap();
    let agent = all.iter().find(|m| m.id == "agent").unwrap();
    let code_files = all.iter().find(|m| m.id == "code-files").unwrap();
    assert!(python.host && agent.host && python.parent.as_deref() == Some("agent"));
    assert!(code_files.host && code_files.parent.is_none());
    assert!(super::HostKind::Host.runs_feature(python, &all));
    // a child goes where its parent goes: with the parent's flag gone it is not run
    let mut without: Vec<Manifest> = registry().iter().map(|f| f.manifest().unwrap()).collect();
    without.iter_mut().find(|m| m.id == "agent").unwrap().host = false;
    assert!(!super::HostKind::Host.runs_feature(python, &without));
    assert!(super::HostKind::Host.runs_feature(code_files, &all));
    for m in &all {
        let expected =
            super::HostKind::Host.runs_feature(m, &all) && super::is_enabled(&settings, m);
        assert_eq!(
            host.contains(&m.id),
            expected,
            "{}: host plan disagrees with host flags and switch",
            m.id
        );
    }
    // a `host: true` child whose parent is not host-flagged is not planned on the host
    let with_child: Vec<&'static dyn Feature> =
        vec![&fixture::FixtureHello, &fixture::FixtureHostChild];
    let child_plan: Vec<String> = super::plan(&with_child, &settings, super::HostKind::Host)
        .into_iter()
        .map(|f| f.manifest().unwrap().id)
        .collect();
    assert!(child_plan.is_empty(), "{child_plan:?}");

    // a desktop-visible child of a hostOnly parent is not run on the desktop either: the same
    // fixture pair the TS `desktopManifests` test pins
    let pair = [
        fixture::FixtureHostOnlyParent.manifest().unwrap(),
        fixture::FixtureDesktopChild.manifest().unwrap(),
        fixture::FixtureHello.manifest().unwrap(),
    ];
    assert!(
        !super::HostKind::Desktop.runs_feature(&pair[1], &pair),
        "a desktop child of a hostOnly parent must not run on the desktop"
    );
    assert!(super::HostKind::Desktop.runs_feature(&pair[2], &pair));

    let shared = shared_schema();
    let defs: Vec<&'static dyn Feature> = vec![&fixture::FixtureHostOnly];
    let all = super::manifests_of(&defs);
    let desktop_keys = schema_keys(&defs, super::HostKind::Desktop);
    let host_keys = schema_keys(&defs, super::HostKind::Host);
    let m = defs[0].manifest().unwrap();
    super::check_host_flags(&m).unwrap();
    let own = fragment_entries(&m, fixture::HOST_ONLY_SETTINGS).unwrap();
    let keys = check_fragment_views(&shared, &m, &own, &desktop_keys, &host_keys, &all).unwrap();
    assert_eq!(keys, ["fixture-host-only.mode"]);
    assert!(host_keys.contains(&keys[0]));
    assert!(!desktop_keys.contains(&keys[0]));
    // The same check refuses a hostOnly fragment that leaks into the desktop schema.
    let err = check_fragment_views(&shared, &m, &own, &host_keys, &host_keys, &all).unwrap_err();
    assert!(err.contains("leaked into the desktop schema"), "{err}");
}

/// The production schema builder (`config::schema_of` → `features::settings_fragments_of`) runs the
/// one host-kind rule: the fixture list's `hostOnly` fragment is in the host view only, a desktop
/// child of the `hostOnly` parent has no key in either view, and the desktop fixture's fragment
/// stays out of the host view.
#[test]
fn the_schema_builder_keeps_host_only_fragments_and_their_children_out_of_desktop() {
    let features: Vec<&'static dyn Feature> = vec![
        &fixture::FixtureHostOnlyParent,
        &fixture::FixtureDesktopChild,
        &fixture::FixtureHostOnly,
        &fixture::FixtureHello,
    ];
    let all = super::manifests_of(&features);
    let shared = shared_schema();
    let desktop_keys = schema_keys(&features, super::HostKind::Desktop);
    let host_keys = schema_keys(&features, super::HostKind::Host);
    assert!(desktop_keys.contains(&"fixture-hello.greeting".to_string()));
    assert!(!desktop_keys.contains(&"fixture-host-only.mode".to_string()));
    assert!(!desktop_keys.contains(&"fixture-desktop-child.mode".to_string()));
    assert!(host_keys.contains(&"fixture-host-only.mode".to_string()));
    assert!(!host_keys.contains(&"fixture-hello.greeting".to_string()));
    assert!(!host_keys.contains(&"fixture-desktop-child.mode".to_string()));
    for (def, settings) in [
        (
            &fixture::FixtureHostOnly as &'static dyn Feature,
            fixture::HOST_ONLY_SETTINGS,
        ),
        (
            &fixture::FixtureDesktopChild as &'static dyn Feature,
            fixture::DESKTOP_CHILD_SETTINGS,
        ),
    ] {
        let m = def.manifest().unwrap();
        super::check_host_flags(&m).unwrap();
        let own = fragment_entries(&m, settings).unwrap();
        check_fragment_views(&shared, &m, &own, &desktop_keys, &host_keys, &all).unwrap();
    }
}

#[test]
fn every_feature_names_its_file_kinds_in_the_manifest_and_gates_only_its_own() {
    use crate::index::kinds::Gate;
    for def in registry() {
        let m = def.manifest().expect("feature.json parses");
        let declared: Vec<&str> = def.file_kinds().iter().map(|k| k.id).collect();
        assert_eq!(
            m.rust.file_kinds, declared,
            "{}: feature.json rust.fileKinds != Feature::file_kinds",
            m.id
        );
        for kind in def.file_kinds() {
            // a feature's switch lists its own kinds; another feature's kind is not its to gate
            if let Gate::Feature(id) = kind.listed_by {
                assert_eq!(id, m.id, "{}: kind {} is gated by {id}", m.id, kind.id);
            }
            assert!(
                crate::index::kinds::by_id(kind.id).is_some(),
                "{}: kind {} is not in the registry",
                m.id,
                kind.id
            );
        }
    }
}

#[test]
fn the_fixture_feature_satisfies_the_contract() {
    let def = fixture_def();
    let m = def.manifest().unwrap();
    let declared = scan_commands(&crate_dir().join("src/features/fixture.rs"));
    assert_eq!(
        declared,
        ["hello_greet", "hello_shout"].map(String::from).into()
    );
    let cap = read_json(&fixture_dir().join("capability.json"));
    fixture_checks(&m, &declared, &cap).unwrap();
}

#[test]
fn a_stale_manifest_or_capability_fails_the_contract() {
    let def = fixture_def();
    let m = def.manifest().unwrap();
    let declared = scan_commands(&crate_dir().join("src/features/fixture.rs"));
    let cap = read_json(&fixture_dir().join("capability.json"));

    let mut extra = declared.clone();
    extra.insert("added_but_not_in_manifest".into());
    assert!(fixture_checks(&m, &extra, &cap)
        .unwrap_err()
        .contains("rust.commands"));

    let mut hooked = m.clone();
    hooked.rust.hooks = vec!["onSomethingElse".into()];
    assert!(fixture_checks(&hooked, &declared, &cap)
        .unwrap_err()
        .contains("unknown hook"));

    let mut dotted = m.clone();
    dotted.rust.events = vec!["fixture-hello.greeted".into()];
    assert!(fixture_checks(&dotted, &declared, &cap)
        .unwrap_err()
        .contains("no dots"));

    let mut wide = cap.clone();
    wide["windows"] = json!(["*"]);
    assert!(fixture_checks(&m, &declared, &wide)
        .unwrap_err()
        .contains("windows"));

    let mut partial = cap.clone();
    partial["permissions"] = json!(["fixture-hello:allow-hello-greet"]);
    assert!(fixture_checks(&m, &declared, &partial)
        .unwrap_err()
        .contains("fixture-hello:allow-hello-shout"));
    partial["permissions"] = json!([
        "fixture-hello:allow-hello-greet",
        "fixture-hello:allow-hello-shout"
    ]);
    fixture_checks(&m, &declared, &partial).unwrap();
}

#[test]
fn the_kill_switch_must_be_in_the_shared_schema_verbatim_or_the_test_fails() {
    let m = fixture_def().manifest().unwrap();
    let wanted = schema_entries(&m, fixture_def().settings_source()).unwrap();
    assert_eq!(wanted[0]["key"], "features.fixture-hello.enabled");
    assert_eq!(wanted[1]["key"], "fixture-hello.greeting");

    let mut shared = json!({ "settings": [] });
    let err = check_schema(&shared, &wanted[..1]).unwrap_err();
    assert!(err.contains("features.fixture-hello.enabled") && err.contains("add:"));

    shared["settings"] = json!(wanted[..1]);
    check_schema(&shared, &wanted[..1]).unwrap();
    shared["settings"][0]["default"] = json!(false);
    assert!(check_schema(&shared, &wanted[..1])
        .unwrap_err()
        .contains("drifted"));
}

#[test]
fn a_fragment_entry_must_be_merged_once_and_not_sit_in_the_shared_file() {
    let m = fixture_def().manifest().unwrap();
    let own = fragment_entries(&m, fixture::SETTINGS).unwrap();
    let keys = vec!["fixture-hello.greeting".to_string()];
    let empty = json!({ "settings": [] });
    check_fragment_merged(&empty, &own, &keys).unwrap();
    assert!(check_fragment_merged(&empty, &own, &[])
        .unwrap_err()
        .contains("not in the merged"));
    let twice = vec![keys[0].clone(), keys[0].clone()];
    assert!(check_fragment_merged(&empty, &own, &twice)
        .unwrap_err()
        .contains("twice"));
    let shared = json!({ "settings": own });
    assert!(check_fragment_merged(&shared, &own, &keys)
        .unwrap_err()
        .contains("both"));
}

#[test]
fn a_fragment_entry_without_a_label_or_default_is_rejected() {
    let m = fixture_def().manifest().unwrap();
    let bad = r#"{"settings":[{"key":"fixture-hello.x","type":"string"}]}"#;
    assert!(fragment_entries(&m, bad).unwrap_err().contains("has no"));
}

#[test]
fn a_fragment_key_outside_the_feature_prefix_is_rejected() {
    let m = fixture_def().manifest().unwrap();
    let bad = r#"{"settings":[{"key":"editor.font-size"}]}"#;
    assert!(fragment_entries(&m, bad)
        .unwrap_err()
        .contains("must start with"));
}

#[test]
fn the_fixture_enabled_default_comes_from_the_manifest() {
    let dir = tempfile::tempdir().unwrap();
    let s = super::tests::settings_with(dir.path(), &[]);
    let m = fixture_def().manifest().unwrap();
    assert!(super::is_enabled(&s, &m));
}

#[test]
fn the_fixture_commands_work_through_the_plain_function_path() {
    use tauri::async_runtime::block_on;
    assert_eq!(
        block_on(fixture::hello_greet("a".into())).unwrap(),
        "hello a"
    );
    assert_eq!(
        block_on(fixture::hello_shout("a".into())).unwrap(),
        "HELLO A"
    );
}

fn secret_manifest(secrets: Value) -> Manifest {
    serde_json::from_value(
        json!({ "id": "demo", "name": "Demo", "contributes": { "secrets": secrets } }),
    )
    .unwrap()
}

#[test]
fn every_shipped_manifest_declares_well_formed_secrets() {
    // Every folder, Rust or TypeScript-only, and the test-only fixture that declares one.
    let shipped: Vec<Manifest> = std::fs::read_dir(crate_dir().join("../features"))
        .unwrap()
        .flatten()
        .filter(|e| e.path().join("feature.json").is_file())
        .map(|e| read_manifest(&e.path().join("feature.json")))
        .collect();
    assert!(!shipped.is_empty());
    for m in shipped {
        check_secret_declarations(&m).unwrap();
        check_contribution_ids(&m).unwrap();
    }
    let fixture =
        read_manifest(&crate_dir().join("tests/fixtures/features/fixture-secrets/feature.json"));
    assert_eq!(fixture.contributes.secrets.len(), 1);
    check_secret_declarations(&fixture).unwrap();
}

#[test]
fn a_secret_key_must_be_namespaced_unique_and_labelled() {
    let ok = json!({ "key": "features.demo.token", "label": "Token", "description": "d" });
    check_secret_declarations(&secret_manifest(json!([ok]))).unwrap();

    let wrong_prefix = json!([{ "key": "demo.token", "label": "Token" }]);
    assert!(check_secret_declarations(&secret_manifest(wrong_prefix))
        .unwrap_err()
        .contains("must start with"));
    let other_feature = json!([{ "key": "features.other.token", "label": "Token" }]);
    assert!(check_secret_declarations(&secret_manifest(other_feature))
        .unwrap_err()
        .contains("must start with"));
    let bad_name = json!([{ "key": "features.demo.Bad_Name", "label": "Token" }]);
    assert!(check_secret_declarations(&secret_manifest(bad_name))
        .unwrap_err()
        .contains("lowercase"));
    let empty_name = json!([{ "key": "features.demo.", "label": "Token" }]);
    assert!(check_secret_declarations(&secret_manifest(empty_name)).is_err());
    let no_label = json!([{ "key": "features.demo.token", "label": " " }]);
    assert!(check_secret_declarations(&secret_manifest(no_label))
        .unwrap_err()
        .contains("no label"));
    assert!(check_secret_declarations(&secret_manifest(json!([ok, ok])))
        .unwrap_err()
        .contains("duplicate"));
}

fn contribution_manifest(contributes: Value) -> Manifest {
    serde_json::from_value(json!({ "id": "demo", "name": "Demo", "contributes": contributes }))
        .unwrap()
}

#[test]
fn the_sidebar_fixture_declares_every_new_contribution_point() {
    let fixture =
        read_manifest(&crate_dir().join("../tests/fixtures/features/fixture-sidebar/feature.json"));
    check_contribution_ids(&fixture).unwrap();
    let c = &fixture.contributes;
    assert_eq!(c.sidebar_panels.len(), 2);
    assert_eq!(c.sidebar_actions.len(), 1);
    assert_eq!(c.status_items.len(), 1);
    assert_eq!(
        c.menus.keys().map(String::as_str).collect::<Vec<_>>(),
        ["sidebar-bulk", "sidebar-file", "sidebar-folder"]
    );
}

#[test]
fn a_contribution_id_must_be_namespaced_and_unique() {
    let ok = json!({
        "docks": ["demo.dock"],
        "sidebarPanels": ["demo.panel"],
        "sidebarActions": ["demo.action"],
        "statusItems": ["demo.status"],
        "menus": { "sidebar-file": ["demo.menu"], "sidebar-folder": ["demo.menu"] }
    });
    check_contribution_ids(&contribution_manifest(ok)).unwrap();

    for point in ["docks", "sidebarPanels", "sidebarActions", "statusItems"] {
        let wrong = contribution_manifest(json!({ point: ["other.thing"] }));
        assert!(check_contribution_ids(&wrong)
            .unwrap_err()
            .contains("must start with"));
        let bare = contribution_manifest(json!({ point: ["demo."] }));
        assert!(check_contribution_ids(&bare).is_err());
        let twice = contribution_manifest(json!({ point: ["demo.a", "demo.a"] }));
        assert!(check_contribution_ids(&twice)
            .unwrap_err()
            .contains("duplicate"));
    }
    let menu = contribution_manifest(json!({ "menus": { "sidebar-bulk": ["x.y"] } }));
    assert!(check_contribution_ids(&menu)
        .unwrap_err()
        .contains("menus.sidebar-bulk"));
}

/// What a feature's socket commands must look like (`Feature::ipc_commands`): named `<id>:<name>`
/// so two features and the core never share a name, and tied to the feature's own switch.
fn check_ipc_commands(def: &dyn Feature) -> Result<(), String> {
    let m = def.manifest().map_err(|e| e.to_string())?;
    let core: Vec<&str> = crate::ipc::commands::CORE
        .iter()
        .map(|c| c.name())
        .collect();
    for c in def.ipc_commands() {
        if !c.name().starts_with(&format!("{}:", m.id)) {
            return Err(format!(
                "ipc command {} must be named {}:<name>",
                c.name(),
                m.id
            ));
        }
        if c.feature != Some(m.id.as_str()) {
            return Err(format!(
                "ipc command {} must name its feature {}",
                c.name(),
                m.id
            ));
        }
        if core.contains(&c.name()) {
            return Err(format!("ipc command {} replaces a core command", c.name()));
        }
    }
    Ok(())
}

#[test]
fn every_feature_socket_command_is_namespaced_unique_and_tied_to_its_feature() {
    let mut seen = BTreeSet::new();
    for def in registry().iter().copied().chain(fixture::registry()) {
        check_ipc_commands(def).unwrap();
        for c in def.ipc_commands() {
            assert!(seen.insert(c.name()), "duplicate ipc command {}", c.name());
        }
    }
    assert!(
        seen.contains("fixture-hello:greet"),
        "the fixture contributes one"
    );
}

#[test]
fn a_socket_command_that_is_not_namespaced_or_names_another_feature_fails_the_contract() {
    use crate::ipc::{boxed, IpcCommand, VaultRule};
    use std::time::Duration;
    struct Bad(&'static [IpcCommand]);
    impl Feature for Bad {
        fn manifest_source(&self) -> &'static str {
            r#"{"id":"bad","name":"Bad"}"#
        }
        fn ipc_commands(&self) -> &'static [IpcCommand] {
            self.0
        }
    }
    struct Named {
        name: &'static str,
    }
    impl crate::ipc::Rpc for Named {
        type Args = ();
        type Reply = ();
        fn name(&self) -> &'static str {
            self.name
        }
        fn call(
            &self,
            _: crate::ipc::Call,
            _: (),
        ) -> crate::ipc::BoxFuture<'static, Result<(), crate::ipc::IpcError>> {
            boxed(async { Ok(()) })
        }
    }
    macro_rules! one_command {
        ($ep:ident, $arr:ident, $name:literal, $feature:expr) => {
            static $ep: crate::ipc::Adapted<Named> = crate::ipc::Adapted::new(
                Named { name: $name },
                crate::ipc::CommandDescriptor {
                    vault: VaultRule::Optional,
                    timeout: Duration::from_secs(5),
                    feature: $feature,
                    tools: &[],
                },
            );
            static $arr: &[IpcCommand] = &[IpcCommand { endpoint: &$ep }];
        };
    }
    one_command!(GOOD_EP, GOOD, "bad:ok", Some("bad"));
    one_command!(NOT_NAMESPACED_EP, NOT_NAMESPACED, "export", Some("bad"));
    one_command!(OTHER_FEATURE_EP, OTHER_FEATURE, "bad:x", Some("other"));
    one_command!(NO_FEATURE_EP, NO_FEATURE, "bad:y", None);
    one_command!(CORE_NAME_EP, CORE_NAME, "status", Some("bad"));
    assert!(check_ipc_commands(&Bad(GOOD)).is_ok());
    for bad in [NOT_NAMESPACED, OTHER_FEATURE, NO_FEATURE, CORE_NAME] {
        assert!(check_ipc_commands(&Bad(bad)).is_err());
    }
}

#[test]
fn settings_namespaces_never_overlap_and_no_key_sits_in_another_features_namespace() {
    let feature = |id: &str, ns: &str, keys: &[&str]| -> Namespaced {
        (
            id.into(),
            ns.into(),
            keys.iter().map(|k| k.to_string()).collect(),
        )
    };
    // a nested namespace is fine while the outer feature keeps off it
    check_namespaces(&[
        feature("agent", "agent", &["agent.claude.model", "agent.memory"]),
        feature("opencode", "agent.opencode", &["agent.opencode.model"]),
        feature("git", "git", &["git.enabled"]),
    ])
    .unwrap();
    // the same namespace twice
    let twice = check_namespaces(&[feature("a", "x", &[]), feature("b", "x", &[])]);
    assert!(twice.unwrap_err().contains("share the settings namespace"));
    // the outer feature uses a key of the inner one's namespace
    let inside = check_namespaces(&[
        feature("agent", "agent", &["agent.opencode.model"]),
        feature("opencode", "agent.opencode", &[]),
    ]);
    assert!(inside.unwrap_err().contains("falls in the namespace"));
}

#[test]
fn a_key_written_twice_in_a_manifest_fails_at_any_depth() {
    let ok = r#"{"id":"a","contributes":{"commands":[],"menus":{"x":["a"]}}}"#;
    assert!(parse::<Value>(ok).is_ok());
    for bad in [
        r#"{"id":"a","contributes":{"commands":[],"commands":[]}}"#,
        r#"{"id":"a","contributes":{"menus":{"x":["a"],"x":["b"]}}}"#,
        r#"{"id":"a","contributes":{"menus":{"x":["a"]},"menus":{}}}"#,
        r#"{"id":"a","contributes":{"keybindings":[{"k":1,"k":2}]}}"#,
    ] {
        let e = parse::<Value>(bad).unwrap_err().to_string();
        assert!(e.contains("duplicate key"), "{bad}: {e}");
    }
}

fn pairs(list: &[(&str, Option<&str>)]) -> Vec<(String, Option<String>)> {
    list.iter()
        .map(|(id, p)| (id.to_string(), p.map(str::to_string)))
        .collect()
}

#[test]
fn every_shipped_manifest_nests_under_an_existing_parent_one_level_deep() {
    let dir = crate_dir().join("../features");
    let mut found = Vec::new();
    for entry in std::fs::read_dir(&dir).unwrap().flatten() {
        let path = entry.path().join("feature.json");
        if path.is_file() {
            let m = read_json(&path);
            found.push((
                m["id"].as_str().unwrap().to_string(),
                m["parent"].as_str().map(str::to_string),
            ));
        }
    }
    super::nesting::check(&found).unwrap();
    // the first user, and the manifest field the build and the registry both read
    assert!(found.contains(&("python".into(), Some("agent".into()))));
    let python: Manifest = read_manifest(&dir.join("python/feature.json"));
    assert_eq!(python.parent.as_deref(), Some("agent"));
}

#[test]
fn an_unknown_parent_a_two_level_chain_or_a_cycle_fails_the_contract() {
    use super::nesting::check;
    assert!(check(&pairs(&[("a", None), ("b", Some("a"))])).is_ok());
    // two children of one parent are fine
    assert!(check(&pairs(&[("a", None), ("b", Some("a")), ("c", Some("a"))])).is_ok());
    let unknown = check(&pairs(&[("b", Some("ghost"))])).unwrap_err();
    assert!(unknown.contains("ghost is not a feature"), "{unknown}");
    let deep = check(&pairs(&[("a", None), ("b", Some("a")), ("c", Some("b"))])).unwrap_err();
    assert!(deep.contains("one level deep"), "{deep}");
    let cycle = check(&pairs(&[("a", Some("b")), ("b", Some("a"))])).unwrap_err();
    assert!(cycle.contains("one level deep"), "{cycle}");
    let own = check(&pairs(&[("a", Some("a"))])).unwrap_err();
    assert!(own.contains("its own parent"), "{own}");
}

#[test]
fn every_parent_comes_before_its_children_in_the_registry() {
    let manifests: Vec<Manifest> = registry().iter().map(|f| f.manifest().unwrap()).collect();
    for (i, m) in manifests.iter().enumerate() {
        if let Some(parent) = &m.parent {
            let at = manifests.iter().position(|p| &p.id == parent);
            assert!(
                at.is_some_and(|at| at < i),
                "{}: parent {parent} must be registered before it (start order)",
                m.id
            );
        }
    }
}

/// The shipped host-only gateway fragment, its schema defaults/bounds and its round trip through
/// the host settings path (SPECs/server-mode-spec.md §8).
#[test]
fn gateway_host_only_fragment_schema_defaults_and_bounds_are_contract_pinned() {
    use super::HostKind;
    use crate::config::{ConfigValue, Settings};

    let gateway = registry()
        .iter()
        .copied()
        .find(|f| f.manifest().is_ok_and(|m| m.id == "gateway"))
        .expect("gateway feature is registered");
    let manifest = gateway.manifest().unwrap();
    assert!(manifest.host && manifest.host_only);
    let fragment = gateway
        .settings_source()
        .expect("gateway ships a settings fragment");
    assert_eq!(
        fragment,
        include_str!("../../../features/gateway/settings.schema.json")
    );
    assert!(super::settings_fragments_of(registry(), HostKind::Host).contains(&fragment));
    assert!(!super::settings_fragments_of(registry(), HostKind::Desktop).contains(&fragment));

    let desktop = crate::config::settings_schema();
    assert!(
        desktop.iter().all(|d| !d.key.starts_with("gateway.")),
        "no gateway key leaks into the desktop schema"
    );
    let host = crate::config::settings_schema_with(HostKind::Host);
    let timeout = host
        .iter()
        .find(|d| d.key == "gateway.approval-timeout")
        .expect("host schema carries the gateway timeout");
    assert_eq!(timeout.default, ConfigValue::Number(300.0));
    assert_eq!(timeout.min, Some(10.0));
    assert_eq!(timeout.max, Some(3600.0));
    let approvals = host
        .iter()
        .find(|d| d.key == "gateway.command-approvals")
        .expect("host schema carries command approvals");
    assert_eq!(approvals.default, ConfigValue::Bool(false));

    let dir = tempfile::tempdir().unwrap();
    let settings = Settings::new_with_schema(dir.path().to_path_buf(), HostKind::Host).unwrap();
    assert_eq!(
        settings.get_global_or_default("gateway.command-approvals"),
        Some(&ConfigValue::Bool(false))
    );
    assert_eq!(
        settings.get_global_or_default("gateway.approval-timeout"),
        Some(&ConfigValue::Number(300.0))
    );

    let data = tempfile::tempdir().unwrap();
    let vault = tempfile::tempdir().unwrap();
    let root = vault.path().canonicalize().unwrap();
    let host_settings =
        Settings::new_with_schema(data.path().to_path_buf(), HostKind::Host).unwrap();
    let serve_host =
        crate::serve::ServeHost::new(data.path().to_path_buf(), root, host_settings).unwrap();
    assert_eq!(
        crate::features::host::Host::global_setting(&serve_host, "gateway.command-approvals"),
        Some(ConfigValue::Bool(false))
    );
    crate::features::host::Host::write_global_setting(
        &serve_host,
        "gateway.command-approvals",
        ConfigValue::Bool(true),
    )
    .unwrap();
    assert_eq!(
        crate::features::host::Host::global_setting(&serve_host, "gateway.command-approvals"),
        Some(ConfigValue::Bool(true))
    );

    // non-vacuity: a desktop view carrying the gateway key fails the exclusion assertion
    let all: Vec<Manifest> = registry().iter().map(|f| f.manifest().unwrap()).collect();
    let own = fragment_entries(&manifest, fragment).unwrap();
    let host_keys: Vec<String> = host.iter().map(|d| d.key.clone()).collect();
    let desktop_with_leak: Vec<String> = desktop
        .iter()
        .map(|d| d.key.clone())
        .chain(std::iter::once("gateway.homeserver".to_string()))
        .collect();
    let err = check_fragment_views(
        &shared_schema(),
        &manifest,
        &own,
        &desktop_with_leak,
        &host_keys,
        &all,
    )
    .unwrap_err();
    assert!(err.contains("leaked into the desktop schema"), "{err}");
}
