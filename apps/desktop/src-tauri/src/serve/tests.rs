//! `ServeHost` / `ServeIpcHost` port tests and the `src/serve/` source boundary.

use super::*;
use crate::config::{ConfigValue, Settings};
use crate::features::host::Host as FeatureHost;
use crate::features::runtime::{Boot, Features};
use crate::features::scope::FeatureScope;
use crate::features::HostKind;
use crate::ipc::protocol::ErrorCode;
use crate::ipc::Host as IpcHost;
use std::sync::Arc;

struct Probe;
impl crate::features::Feature for Probe {
    fn manifest_source(&self) -> &'static str {
        r#"{"id":"probe","name":"Probe","host":true,"enabledByDefault":true}"#
    }
    fn start(
        &self,
        _host: &dyn crate::features::host::Host,
        _scope: &FeatureScope,
    ) -> Result<(), String> {
        Ok(())
    }
}
static PROBE: Probe = Probe;

fn host_dirs() -> (tempfile::TempDir, tempfile::TempDir, std::path::PathBuf) {
    let data = tempfile::tempdir().unwrap();
    let vault = tempfile::tempdir().unwrap();
    let root = vault.path().canonicalize().unwrap();
    (data, vault, root)
}

#[test]
fn serve_host_is_both_ports_and_reads_host_kind_settings_and_state() {
    let (data, _vault, root) = host_dirs();
    // A pre-existing id made on another host name is kept by the host (pinned identity).
    let kept_id = "host-id-1";
    std::fs::write(
        data.path().join("device-id"),
        format!(
            "{kept_id}\nnot-{}\n",
            crate::device::hostname().unwrap_or_default()
        ),
    )
    .unwrap();
    let settings = Settings::new_with_schema(data.path().to_path_buf(), HostKind::Host).unwrap();
    let identity = crate::spawn_identity::tests_support::identity_for_current_user(data.path());
    let host = ServeHost::with_spawn_identity_for_tests(
        data.path().to_path_buf(),
        root.clone(),
        settings,
        None,
        Some(identity),
    )
    .unwrap();
    assert_eq!(
        crate::device::existing_id(data.path()).as_deref(),
        Some(kept_id)
    );

    assert_eq!(host.data_dir_path(), data.path());
    assert_eq!(host.vault_root(), root);
    assert_eq!(
        FeatureHost::app_data_dir(&host),
        Some(data.path().to_path_buf())
    );
    assert_eq!(IpcHost::data_dir(&host), Some(data.path().to_path_buf()));

    // The host's settings layer is readable through the port and through `with_settings`.
    assert_eq!(
        FeatureHost::global_setting(&host, "diagnostics.log-level"),
        Some(ConfigValue::String("info".into()))
    );
    host.with_settings(|s| {
        assert_eq!(
            s.get_global_or_default("diagnostics.log-level"),
            Some(&ConfigValue::String("info".into()))
        );
    })
    .unwrap();

    // No vault is open until the workspace seam opens it; the host owns the per-label state and
    // index registry.
    assert_eq!(FeatureHost::workspace_root(&host, SERVE_LABEL), None);
    assert!(FeatureHost::open_windows(&host).is_empty());
    assert!(IpcHost::open_vaults(&host).is_empty());
    assert!(FeatureHost::ensure_workspace_state(&host, SERVE_LABEL).is_some());
    assert!(FeatureHost::index_registry(&host).is_some());
    assert_eq!(
        FeatureHost::skills_bundle_home(&host),
        Some(
            crate::spawn_identity::tests_support::identity_for_current_user(data.path()).skills_dir
        )
    );
    assert!(!data.path().join("agent-skills").exists());
    assert!(FeatureHost::secrets(&host).is_none());

    // Opening the vault transitions the same host-owned state.
    let state = FeatureHost::ensure_workspace_state(&host, SERVE_LABEL).unwrap();
    let _ = state.transition_to_workspace(root.clone());
    assert_eq!(
        FeatureHost::workspace_root(&host, SERVE_LABEL),
        Some(root.clone())
    );
    assert_eq!(
        FeatureHost::open_windows(&host),
        vec![(SERVE_LABEL.to_string(), root.clone())]
    );
    assert_eq!(IpcHost::open_vaults(&host), vec![root]);
}

#[test]
fn serve_host_wires_the_runtime_liveness_panic_and_window_refusals() {
    let (data, _vault, root) = host_dirs();
    let settings = Settings::new_with_schema(data.path().to_path_buf(), HostKind::Host).unwrap();
    let host = ServeHost::new(data.path().to_path_buf(), root, settings).unwrap();
    assert!(!IpcHost::feature_live(&host, "probe"));
    assert!(IpcHost::points(&host).is_none());

    let features = Arc::new(Features::new(Boot::none(), vec![&PROBE], HostKind::Host));
    host.set_features(Arc::clone(&features));
    assert!(IpcHost::points(&host).is_some());
    crate::features::lifecycle::start_feature(&features, &host, &PROBE).unwrap();
    assert!(IpcHost::feature_live(&host, "probe"));

    IpcHost::command_panicked(&host, Some("probe"));
    assert!(features.is_failed("probe"));
    assert!(!IpcHost::feature_live(&host, "probe"));

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let root_path = std::env::temp_dir();
    let err = rt
        .block_on(IpcHost::open_vault_window(&host, &root_path, false))
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Unavailable);
    let err = rt
        .block_on(IpcHost::ask_window(
            &host,
            &root_path,
            "any",
            serde_json::json!({}),
        ))
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Unavailable);
}

#[test]
fn serve_host_with_a_secret_store_answers_it_on_both_ports() {
    let (data, _vault, root) = host_dirs();
    let settings = Settings::new_with_schema(data.path().to_path_buf(), HostKind::Host).unwrap();
    let store = crate::plugin_secrets::PluginSecrets::new(Box::new(
        crate::plugin_secrets::MemoryBackend::default(),
    ));
    let host = ServeHost::with_secrets(data.path().to_path_buf(), root, settings, store).unwrap();
    assert!(FeatureHost::secrets(&host).is_some());
    assert!(IpcHost::secrets(&host).is_some());
}

#[test]
fn serve_host_refuses_a_data_dir_where_it_cannot_store_its_identity() {
    let (data, _vault, root) = host_dirs();
    std::fs::create_dir_all(data.path().join(crate::device::ID_FILE)).unwrap();
    let settings = Settings::new_with_schema(data.path().to_path_buf(), HostKind::Host).unwrap();
    let err = ServeHost::new(data.path().to_path_buf(), root, settings)
        .unwrap_err()
        .to_string();
    assert!(err.contains("host identity could not be stored"), "{err}");
    assert!(err.contains("device-id:"), "the cause is kept: {err}");
    assert!(!err.contains("(other)"), "{err}");
    assert!(
        err.to_ascii_lowercase().contains("directory"),
        "the OS cause is kept: {err}"
    );
    assert!(
        !err.contains(data.path().to_string_lossy().as_ref()),
        "no path in the error: {err}"
    );
}

#[test]
fn prepare_data_dir_refuses_non_plain_control_and_logs_children() {
    let root = tempfile::tempdir().unwrap();
    let vault = root.path().join("vault");
    std::fs::create_dir_all(&vault).unwrap();
    let vault = vault.canonicalize().unwrap();
    for child in ["control", "logs"] {
        let data = root.path().join(format!("data-{child}"));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join(child), b"x").unwrap();
        let err = crate::serve::cli::prepare_data_dir(&vault, &data).unwrap_err();
        assert!(err.contains("not a plain directory"), "{child}: {err}");
        assert!(
            !err.contains(data.to_string_lossy().as_ref()),
            "{child}: no path in the error: {err}"
        );
        assert_eq!(std::fs::read(data.join(child)).unwrap(), b"x");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{symlink, PermissionsExt};
        for child in ["control", "logs"] {
            let data = root.path().join(format!("link-{child}"));
            let outside = root.path().join(format!("outside-{child}"));
            std::fs::create_dir_all(&data).unwrap();
            std::fs::create_dir_all(&outside).unwrap();
            std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o755)).unwrap();
            symlink(&outside, data.join(child)).unwrap();
            let err = crate::serve::cli::prepare_data_dir(&vault, &data).unwrap_err();
            assert!(err.contains("not a plain directory"), "{child}: {err}");
            assert!(
                !err.contains(data.to_string_lossy().as_ref()),
                "{child}: no path in the error: {err}"
            );
            assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
            let mode = std::fs::metadata(&outside).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o755, "{child}: the target was not chmodded");
        }
    }
}

/// P12-N11: a data folder that is a link to a bigger disk pairs like it serves.
#[cfg(unix)]
#[test]
fn pair_accepts_a_linked_data_dir() {
    let _g = crate::device::GlobalsGuard::new();
    let root = tempfile::tempdir().unwrap();
    let real = root.path().join("real");
    let link = root.path().join("link");
    std::fs::create_dir(&real).unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let direct = crate::serve::cli::pair_line(&real).unwrap();
    let linked = crate::serve::cli::pair_line(&link).unwrap();
    assert_eq!(direct.split(' ').next(), linked.split(' ').next());
    // the folders inside stay as strict as before
    std::fs::rename(real.join("control"), root.path().join("control")).unwrap();
    std::os::unix::fs::symlink(root.path().join("control"), real.join("control")).unwrap();
    let err = crate::serve::cli::pair_line(&link).unwrap_err();
    assert!(err.contains("not a plain directory"), "{err}");
}

#[test]
fn prepare_data_dir_refuses_the_vault_and_a_symlink_inside_it_without_creating_or_chmodding() {
    let root = tempfile::tempdir().unwrap();
    let vault = root.path().join("vault");
    let outside = root.path().join("outside");
    std::fs::create_dir_all(&vault).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let vault = vault.canonicalize().unwrap();

    // The vault itself, a path inside it and the vault's parent are refused before any creation.
    for bad in [
        vault.clone(),
        vault.join("data"),
        root.path().canonicalize().unwrap(),
    ] {
        let err = crate::serve::cli::prepare_data_dir(&vault, &bad).unwrap_err();
        assert!(err.contains("outside the vault"), "{bad:?}: {err}");
    }
    assert!(!vault.join("data").exists());

    // A synced symlink inside the vault pointing at an outside dir redirects nothing: both the
    // link and a path below it are refused, the target stays empty and its mode untouched.
    #[cfg(unix)]
    {
        use std::os::unix::fs::{symlink, PermissionsExt};
        std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o755)).unwrap();
        symlink(&outside, vault.join("data")).unwrap();
        for bad in [vault.join("data"), vault.join("data").join("nested")] {
            let err = crate::serve::cli::prepare_data_dir(&vault, &bad).unwrap_err();
            assert!(err.contains("outside the vault"), "{bad:?}: {err}");
        }
        assert_eq!(
            std::fs::read_dir(&outside).unwrap().count(),
            0,
            "nothing created in the symlink's target"
        );
        let mode = std::fs::metadata(&outside).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755, "the target was not chmodded");
    }

    // A data dir outside the vault is created and returned canonical.
    let good = root.path().join("data");
    let canonical = crate::serve::cli::prepare_data_dir(&vault, &good).unwrap();
    assert_eq!(canonical, good.canonicalize().unwrap());
    assert!(canonical.is_dir());
}

/// Recursively collect the Rust sources under `dir` (a future `serve/<sub>/*.rs` is covered).
fn rust_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

fn boundary_files() -> Vec<std::path::PathBuf> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/serve");
    let mut files = Vec::new();
    rust_files(&dir, &mut files);
    files.sort();
    assert!(!files.is_empty(), "the serve directory is scanned");
    files
}

#[test]
fn serve_host_debug_never_prints_its_paths() {
    let (data, _vault, root) = host_dirs();
    let settings = Settings::new_with_schema(data.path().to_path_buf(), HostKind::Host).unwrap();
    let host = ServeHost::new(data.path().to_path_buf(), root.clone(), settings).unwrap();
    let text = format!("{:?}", host);
    let data_str = data.path().to_string_lossy();
    let root_str = root.to_string_lossy();
    assert!(!text.contains(data_str.as_ref()), "{text}");
    assert!(!text.contains(root_str.as_ref()), "{text}");
    assert!(
        text.contains("<data>") && text.contains("<vault>"),
        "{text}"
    );
}

#[test]
fn close_host_stops_the_index_and_clears_the_workspace_state() {
    let (data, _vault, root) = host_dirs();
    let settings = Settings::new_with_schema(data.path().to_path_buf(), HostKind::Host).unwrap();
    let host = ServeHost::new(data.path().to_path_buf(), root.clone(), settings).unwrap();
    let features = Arc::new(Features::new(Boot::none(), Vec::new(), HostKind::Host));
    host.set_features(features);
    crate::workspace::open_host(&host, SERVE_LABEL, &root).unwrap();

    let registry = FeatureHost::index_registry(&host).unwrap();
    let index = {
        let start = std::time::Instant::now();
        loop {
            if let Some(entry) = registry.entries_lock().lock().get(SERVE_LABEL) {
                break Arc::clone(&entry.index);
            }
            assert!(
                start.elapsed() < std::time::Duration::from_secs(15),
                "the vault index was opened"
            );
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    };
    let state = FeatureHost::workspace_state(&host, SERVE_LABEL).unwrap();
    assert_eq!(
        state.workspace_snapshot().map(|(r, _)| r),
        Some(root.clone())
    );

    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    crate::workspace::close_host(&host, SERVE_LABEL, &root, crate::close::Limit::until(until));

    assert!(
        registry.entries_lock().lock().get(SERVE_LABEL).is_none(),
        "no serve index entry remains"
    );
    assert!(
        state.workspace_snapshot().is_none(),
        "the workspace snapshot is cleared"
    );
    assert!(index.is_closed(), "the index writer closed");
}

#[test]
fn serve_never_names_a_tauri_type() {
    let forbidden = [
        concat!("tau", "ri::"),
        concat!("App", "Handle"),
        concat!("W", "ry"),
    ];
    for path in boundary_files() {
        let name = path
            .strip_prefix(env!("CARGO_MANIFEST_DIR"))
            .unwrap_or(&path);
        let source = std::fs::read_to_string(&path).unwrap();
        for word in forbidden {
            assert!(!source.contains(word), "{}: names {word}", name.display());
        }
    }
}

/// The M1 feature-id scan over `src/serve/`'s production files: `serve/` never asks for a
/// feature by a literal id (the shared `ipc::chat` / `features` helpers do).
#[test]
fn serve_never_names_a_feature_id_literally() {
    for path in boundary_files() {
        let file = path.file_name().unwrap().to_string_lossy();
        if file == "tests.rs" || file.ends_with("_tests.rs") {
            continue;
        }
        let source = std::fs::read_to_string(&path).unwrap();
        let found = crate::features::core_names_no_feature_tests::literal_feature_calls(&source);
        assert!(
            found.is_empty(),
            "{} names a feature id: {found:?}",
            path.display()
        );
        // and the wider module scan: `crate::features::<id>::` is a feature module import
        for id in crate::features::registry()
            .iter()
            .filter_map(|f| f.manifest().ok().map(|m| m.id))
        {
            let needle = format!("crate::features::{id}::");
            assert!(
                !source.contains(&needle),
                "{} reaches into a feature module: {needle}",
                path.display()
            );
        }
    }
}

#[test]
fn the_recursive_scan_finds_a_nested_serve_source() {
    let dir = tempfile::tempdir().unwrap();
    let nested = dir.path().join("control").join("deep");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(dir.path().join("top.rs"), "").unwrap();
    std::fs::write(nested.join("nested.rs"), "").unwrap();
    let mut files = Vec::new();
    rust_files(dir.path(), &mut files);
    assert_eq!(files.len(), 2, "{files:?}");
    assert!(files.iter().any(|p| p.ends_with("control/deep/nested.rs")));
}

#[test]
fn serve_cli_parses_flags_subcommands_and_honest_help() {
    use crate::serve::cli::{parse, Mode, DEFAULT_LISTEN};
    let os = |v: &[&str]| -> Vec<std::ffi::OsString> {
        v.iter().map(std::ffi::OsString::from).collect()
    };
    let cwd = std::path::Path::new("/work");
    match parse(&os(&["--vault", "v", "--data-dir", "d"]), cwd).unwrap() {
        Mode::Serve(o) => {
            assert_eq!(o.vault, std::path::PathBuf::from("/work/v"));
            assert_eq!(o.data_dir, std::path::PathBuf::from("/work/d"));
            assert_eq!(o.listen.to_string(), DEFAULT_LISTEN);
        }
        other => panic!("{other:?}"),
    }
    match parse(
        &os(&[
            "--listen=0.0.0.0:9000",
            "--data-dir=/data/writer",
            "--vault",
            "/data/vault",
        ]),
        cwd,
    )
    .unwrap()
    {
        Mode::Serve(o) => {
            assert_eq!(o.vault, std::path::PathBuf::from("/data/vault"));
            assert_eq!(o.data_dir, std::path::PathBuf::from("/data/writer"));
            assert_eq!(o.listen.to_string(), "0.0.0.0:9000");
        }
        other => panic!("{other:?}"),
    }
    match parse(&os(&["health", "--data-dir", "/d"]), cwd).unwrap() {
        Mode::Health { data_dir } => assert_eq!(data_dir, std::path::PathBuf::from("/d")),
        other => panic!("{other:?}"),
    }
    match parse(&os(&["pair", "--data-dir=/d"]), cwd).unwrap() {
        Mode::Pair { data_dir } => assert_eq!(data_dir, std::path::PathBuf::from("/d")),
        other => panic!("{other:?}"),
    }
    assert_eq!(parse(&os(&["--help"]), cwd).unwrap(), Mode::Help);
    assert_eq!(parse(&os(&["health", "--help"]), cwd).unwrap(), Mode::Help);
    assert!(parse(&os(&["--vault", "v"]), cwd).is_err());
    assert!(parse(
        &os(&["--vault", "v", "--data-dir", "d", "--bogus", "x"]),
        cwd
    )
    .is_err());
    assert!(parse(&os(&["health", "--vault", "v", "--data-dir", "d"]), cwd).is_err());
    assert!(parse(
        &os(&["--vault", "v", "--data-dir", "d", "--listen", "nope"]),
        cwd
    )
    .is_err());
    let empty_data = parse(&os(&["--vault", "v", "--data-dir="]), cwd).unwrap_err();
    assert!(
        empty_data.contains("--data-dir needs a value"),
        "{empty_data}"
    );
    let empty_vault = parse(&os(&["--vault=", "--data-dir", "d"]), cwd).unwrap_err();
    assert!(
        empty_vault.contains("--vault needs a value"),
        "{empty_vault}"
    );
    assert!(parse(&os(&["--vault", "", "--data-dir", "d"]), cwd).is_err());
    assert!(parse(&os(&["--vault", "v", "--data-dir", ""]), cwd).is_err());
    assert!(parse(&os(&["health", "--data-dir", ""]), cwd).is_err());
    assert!(crate::serve::cli::USAGE.contains("--vault"));
    assert!(crate::serve::cli::USAGE.contains("control channel"));
    assert!(!crate::serve::cli::USAGE.contains("Not available yet"));
}

/// The headless host applies the core file-visibility policy through the one lifecycle: the
/// `code-files` feature is host-runnable, its fragment is in the host settings schema, and
/// `apply_settings_host` + `install_roots` publish the settings (or notes-only when off).
#[test]
fn host_settings_drive_the_code_files_policy() {
    let _icons = crate::icons::TEST_SWITCH.lock();

    let (data, _vault, root) = host_dirs();
    let mut settings =
        Settings::new_with_schema(data.path().to_path_buf(), HostKind::Host).unwrap();
    settings
        .set_global("files.show-images", ConfigValue::Bool(false))
        .unwrap();
    settings
        .set_global("files.show-pdfs", ConfigValue::Bool(false))
        .unwrap();
    settings
        .set_global(
            "code-files.extensions",
            ConfigValue::List(vec!["rs".into(), "toml".into()]),
        )
        .unwrap();
    settings
        .set_global(
            "code-files.ignored-folders",
            ConfigValue::List(vec!["gen".into()]),
        )
        .unwrap();

    crate::code_files::with_policy_for_test(crate::code_files::Policy::default(), || {
        let host = ServeHost::new(data.path().to_path_buf(), root.clone(), settings).unwrap();
        let features = Arc::new(Features::new(
            Boot::none(),
            crate::features::registry().to_vec(),
            HostKind::Host,
        ));
        host.set_features(Arc::clone(&features));
        host.with_settings(|s| {
            crate::features::apply_settings_host(s);
            crate::features::install_roots(&host, &features, s);
        })
        .unwrap();

        let policy = crate::code_files::with_policy(|p| p.clone());
        assert!(policy.code, "the code-files feature runs on the host");
        assert!(
            !policy.show_images,
            "files.show-images=false is applied on the host"
        );
        assert!(
            !policy.show_pdfs,
            "files.show-pdfs=false is applied on the host"
        );
        assert_eq!(policy.extensions.len(), 2, "{:?}", policy.extensions);
        assert!(policy.extensions.contains("rs") && policy.extensions.contains("toml"));
        assert!(policy.ignored_folders.contains("gen"));
        assert!(!policy.ignored_folders.contains("dist"));
    });

    // With `features.code-files.enabled = false` the host runs the notes-only policy, keeping the
    // two core listing settings from the same settings layer.
    let (data, _vault, root) = host_dirs();
    let mut settings =
        Settings::new_with_schema(data.path().to_path_buf(), HostKind::Host).unwrap();
    settings
        .set_global("features.code-files.enabled", ConfigValue::Bool(false))
        .unwrap();
    settings
        .set_global("files.show-images", ConfigValue::Bool(false))
        .unwrap();

    crate::code_files::with_policy_for_test(crate::code_files::Policy::default(), || {
        let host = ServeHost::new(data.path().to_path_buf(), root.clone(), settings).unwrap();
        let features = Arc::new(Features::new(
            Boot::none(),
            crate::features::registry().to_vec(),
            HostKind::Host,
        ));
        host.set_features(Arc::clone(&features));
        host.with_settings(|s| {
            crate::features::apply_settings_host(s);
            crate::features::install_roots(&host, &features, s);
        })
        .unwrap();

        let policy = crate::code_files::with_policy(|p| p.clone());
        assert!(
            !policy.code,
            "features.code-files.enabled=false leaves the notes-only policy"
        );
        assert!(!policy.show_agent_folders);
        assert!(policy.extensions.is_empty());
        assert!(policy.ignored_folders.is_empty());
        assert!(
            !policy.show_images,
            "the core listing switch still follows the setting"
        );
        assert!(policy.show_pdfs);
    });
}

#[test]
fn serve_pair_prints_identity_pin_and_a_single_use_code_and_replaces_old_codes() {
    let _g = crate::device::GlobalsGuard::new();
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("host-data");
    // pair before the first serve generates the identity idempotently
    let line = crate::serve::cli::pair_line(&data).unwrap();
    let fields: Vec<&str> = line.split(' ').collect();
    assert_eq!(fields.len(), 3, "the pair line has three fields");
    let (host_id, pin, code) = (fields[0], fields[1], fields[2]);
    assert_eq!(host_id.len(), 32);
    assert!(host_id
        .chars()
        .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)));
    assert_eq!(pin.len(), 64);
    assert!(pin
        .chars()
        .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)));
    assert_eq!(code.len(), 17, "the pairing code has the grouped length");
    assert_eq!(&code[8..9], "-");
    assert!(code
        .chars()
        .filter(|c| *c != '-')
        .all(|c| c.is_ascii_uppercase() || ('2'..='7').contains(&c)));
    let identity = crate::control::identity::load(&data).unwrap();
    assert_eq!(identity.host_id, host_id);
    assert_eq!(identity.pin, pin);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&data).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        let pairing_mode = std::fs::metadata(crate::control::pairing::pairing_path(&data))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(pairing_mode, 0o600);
    }
    let raw: serde_json::Value = serde_json::from_slice(
        &std::fs::read(crate::control::pairing::pairing_path(&data)).unwrap(),
    )
    .unwrap();
    let obj = raw.as_object().unwrap();
    assert_eq!(obj.len(), 2, "pairing.json holds only hash + expiry");
    assert_eq!(
        obj["hash"].as_str().unwrap(),
        crate::control::pairing::hash_code(code).unwrap()
    );
    assert!(obj["expiresAt"].as_u64().is_some());

    // running pair again replaces the code: the first one is invalidated
    let second = crate::serve::cli::pair_line(&data).unwrap();
    let fields2: Vec<&str> = second.split(' ').collect();
    assert_eq!(fields2.len(), 3);
    assert_eq!(fields2[0], host_id);
    assert_eq!(fields2[1], pin, "the identity is never rotated");
    assert_ne!(fields2[2], code);
    let now = crate::features::recovery::now_ms();
    assert!(crate::control::pairing::verify_and_consume(&data, code, now).is_err());
    assert!(crate::control::pairing::verify_and_consume(&data, fields2[2], now).is_ok());
}

#[test]
fn serve_pair_applies_host_settings_before_generating_the_identity() {
    let _g = crate::device::GlobalsGuard::new();
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("host-data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("config"), "workspace.device-name = My Server\n").unwrap();
    let line = crate::serve::cli::pair_line(&data).unwrap();
    assert_eq!(line.split(' ').count(), 3, "the pair line has three fields");
    let identity = crate::control::identity::load(&data).unwrap();
    assert_eq!(identity.name, "My Server");
    // Without a configured name the host name fallback still applies.
    let plain_dir = tempfile::tempdir().unwrap();
    let plain = plain_dir.path().join("host-data");
    crate::serve::cli::pair_line(&plain).unwrap();
    let plain_identity = crate::control::identity::load(&plain).unwrap();
    assert_eq!(plain_identity.name, crate::device::name_from(""));
}

#[test]
fn serve_pair_restores_the_device_globals_after_the_guarded_block() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("host-data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("config"), "workspace.device-name = My Server\n").unwrap();
    {
        let _g = crate::device::GlobalsGuard::new();
        crate::serve::cli::pair_line(&data).unwrap();
        assert!(crate::device::host_mode());
        assert_eq!(crate::device::name(), "My Server");
    }
    let _g = crate::device::lock_globals();
    assert!(!crate::device::host_mode(), "host mode is restored on exit");
    assert_eq!(
        crate::device::name(),
        crate::device::name_from(""),
        "the configured name is cleared on exit"
    );
}

#[test]
fn serve_pair_fails_without_writing_when_the_data_dir_is_unusable() {
    let _g = crate::device::GlobalsGuard::new();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("not-a-directory");
    std::fs::write(&file, b"keep").unwrap();
    assert!(crate::serve::cli::pair_line(&file).is_err());
    assert_eq!(std::fs::read(&file).unwrap(), b"keep");
    assert!(!file.join("control").exists());
}

#[test]
fn serve_health_probe_maps_wildcards_and_fails_on_a_closed_port() {
    use crate::serve::health::{probe_addr, probe_listener};
    let wildcard_v4: std::net::SocketAddr = "0.0.0.0:8443".parse().unwrap();
    let probe = probe_addr(&wildcard_v4.to_string()).unwrap();
    assert_eq!(probe.ip().to_string(), "127.0.0.1");
    let wildcard_v6: std::net::SocketAddr = "[::]:8443".parse().unwrap();
    let probe = probe_addr(&wildcard_v6.to_string()).unwrap();
    assert_eq!(probe.ip().to_string(), "::1");
    assert!(probe_addr("not-an-address").is_err());
    let listener = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    assert!(probe_listener(&addr).is_ok());
    drop(listener);
    assert!(probe_listener(&addr).is_err());
}

/// The mandatory §5.4 probe test: after `credentials.put` stores the Claude OAuth token in the
/// host's secret store, the host's `CredentialsPort` injects `CLAUDE_CODE_OAUTH_TOKEN` into the
/// `claude auth status` probe child and `host.info`'s agent status reflects it; the desktop probe
/// (empty injected env) still env-clears, and nothing is written to the process environment.
#[test]
fn host_credentials_port_injects_the_stored_claude_token_into_the_auth_probe() {
    use crate::control::commands::{CredentialsPutArgs, CredentialsPutCmd};
    use crate::control::protocol::SecretWire;
    use crate::ipc::registry::{Call, Origin, Rpc};
    use crate::spawn_identity::tests_support::{
        host_identity_dirs, host_test_tempdir, identity_for_current_user,
    };
    use std::os::unix::fs::PermissionsExt;

    let tmp = host_test_tempdir();
    let data = tmp.path().join("writer");
    std::fs::create_dir_all(&data).unwrap();
    let vault = tempfile::tempdir().unwrap();
    let root = vault.path().canonicalize().unwrap();
    let settings = Settings::new_with_schema(data.clone(), HostKind::Host).unwrap();
    let store = crate::plugin_secrets::PluginSecrets::new(Box::new(
        crate::serve::secrets::FileBackend::new(data.join(crate::serve::secrets::SECRETS_FILE)),
    ));
    let host = ServeHost::with_secrets(data.clone(), root.clone(), settings, store).unwrap();
    let identity = identity_for_current_user(&data);
    host_identity_dirs(&identity).unwrap();
    let sentinel = "sk-ant-sentinel-claude-oauth-p5-Zq93";
    let fake = identity.bin_dir.join("claude");
    std::fs::write(
        &fake,
        format!(
            "#!/bin/sh\nif [ \"$1 $2 $3\" = \"auth status --json\" ]; then\n  if [ \"$CLAUDE_CODE_OAUTH_TOKEN\" = \"{sentinel}\" ]; then\n    echo '{{\"loggedIn\":true,\"authMethod\":\"apiKey\"}}'\n  else\n    echo '{{\"loggedIn\":false,\"authMethod\":\"none\"}}'\n  fi\n  exit 0\nfi\necho '2.1.325 (Claude Code)'\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();

    // credentials.put through the control command Rpc on this ServeHost.
    let control_host = std::sync::Arc::new(crate::control::commands::ControlHost::new(
        std::sync::Arc::new(host.clone()),
        data.clone(),
        root.clone(),
        Vec::new(),
    ));
    let endpoint = crate::control::commands::find("credentials.put").unwrap();
    let ctx = crate::control::commands::control_ctx(&control_host, root.clone(), endpoint);
    let call = Call::from_ctx(
        ctx,
        rmpv::Value::Nil,
        Origin::Control {
            device_id: "dev-test".into(),
        },
    );
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(CredentialsPutCmd.call(
        call,
        CredentialsPutArgs {
            backend: "claude".into(),
            kind: "oauth-token".into(),
            value: SecretWire::new(sentinel),
        },
    ))
    .unwrap();

    // The host port reads the stored token; the probe child sees it in its explicit env.
    let injected = host.credentials_port().injected_env_for("claude");
    assert_eq!(
        injected,
        vec![("CLAUDE_CODE_OAUTH_TOKEN".to_string(), sentinel.to_string())]
    );
    let spawner = crate::serve::agents::host_spawner(Some(&identity));
    let host_auth = crate::agent::binary::probe_auth(&spawner, &fake, &injected);
    assert_eq!(host_auth.authenticated, Some(true));
    // host.info's agent status reflects the stored login (through the same seam).
    let statuses =
        crate::serve::agents::statuses(Some(&identity), host.secrets_shared().as_deref(), None);
    let claude = statuses.iter().find(|s| s.backend == "claude").unwrap();
    assert!(claude.installed);
    assert_eq!(claude.ok, Some(true));
    // The desktop probe with empty injected vars still sees no credential (env_clear + filtered
    // process env), and the injected var never leaked into this process.
    let desktop =
        crate::agent::binary::probe_auth(&crate::features::scope::Spawner::detached(), &fake, &[]);
    assert_eq!(desktop.authenticated, Some(false));
    assert!(std::env::var("CLAUDE_CODE_OAUTH_TOKEN").is_err());
}

/// §5.3/§5.4: backend discovery (`find`/`detect`) uses the host program dirs (`/data/agents/bin`
/// equivalent) and probes/models receive the host credential injection when the `CredentialsPort`
/// has it; the desktop spawner does not see the host dirs and `&[]` stays empty.
#[test]
fn host_backend_ops_discover_with_the_host_identity_and_pass_injected_credentials() {
    use crate::spawn_identity::tests_support::{
        host_identity_dirs, host_test_tempdir, identity_for_current_user,
    };
    use std::os::unix::fs::PermissionsExt;

    let tmp = host_test_tempdir();
    let data = tmp.path().join("writer");
    std::fs::create_dir_all(&data).unwrap();
    let identity = identity_for_current_user(&data);
    host_identity_dirs(&identity).unwrap();
    let sentinel = "sentinel-p5-h2-oauth";
    let token_log = tmp.path().join("token.log");
    let answer = tmp.path().join("answer.json");
    std::fs::write(
        &answer,
        serde_json::json!({"type":"control_response","response":{
            "subtype":"success","request_id":"models","response":{
                "models":[{"value":"opus","displayName":"Opus 5.5"}]}}})
        .to_string(),
    )
    .unwrap();
    let fake = identity.bin_dir.join("claude");
    std::fs::write(
        &fake,
        format!(
            r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo '2.1.325 (Claude Code)'; exit 0; fi
if [ "$1" = "auth" ]; then
  if [ "$CLAUDE_CODE_OAUTH_TOKEN" = "{sentinel}" ]; then
    echo '{{"loggedIn":true,"authMethod":"apiKey"}}'
  else
    echo '{{"loggedIn":false,"authMethod":"none"}}'
  fi
  exit 0
fi
printf '%s' "${{CLAUDE_CODE_OAUTH_TOKEN:-absent}}" > "{log}"
read line
cat "{answer}"
"#,
            log = token_log.display(),
            answer = answer.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();

    let store = crate::plugin_secrets::PluginSecrets::new(Box::new(
        crate::serve::secrets::FileBackend::new(tmp.path().join("secrets.json")),
    ));
    store
        .feature_set(crate::control::commands::CREDENTIAL_CLAUDE_KEY, sentinel)
        .unwrap();
    let port = crate::serve::agents::HostCredentials::new(Some(std::sync::Arc::new(store)));
    let injected = crate::agent::ports::CredentialsPort::injected_env_for(&port, "claude");
    assert_eq!(
        injected,
        vec![("CLAUDE_CODE_OAUTH_TOKEN".to_string(), sentinel.to_string())]
    );

    let host = crate::serve::agents::host_spawner(Some(&identity));
    let desktop = crate::features::scope::Spawner::detached();
    let ops = crate::agent::backend::claude().ops();
    // discovery: the host identity finds the fake in identity.bin_dir; the desktop spawner does
    // not look in the temp host bin dir
    assert_eq!(ops.find(&host, None), Some(fake.clone()));
    assert_ne!(ops.find(&desktop, None), Some(fake.clone()));
    let info = ops.detect(&host, None, &injected);
    assert!(info.found);
    assert_eq!(info.path.as_deref(), Some(fake.to_string_lossy().as_ref()));
    assert_eq!(info.version.as_deref(), Some("2.1.325"));
    assert_eq!(
        info.authenticated,
        Some(true),
        "the injected token reached the probe"
    );
    // no injection: the same host program sees no credential
    let none = ops.detect(&host, None, &[]);
    assert_eq!(none.authenticated, Some(false));
    // models probe: the injected token reaches the child
    let models = ops.models(&host, &fake, &injected).unwrap();
    assert_eq!(models[0].id, "opus");
    assert_eq!(std::fs::read_to_string(&token_log).unwrap(), sentinel);
    let _ = std::fs::remove_file(&token_log);
    let _ = ops.models(&host, &fake, &[]).unwrap();
    assert_eq!(std::fs::read_to_string(&token_log).unwrap(), "absent");
    assert!(std::env::var("CLAUDE_CODE_OAUTH_TOKEN").is_err());
}

/// Always runnable: the host spawner and scopes carry the identity; the desktop carry none.
#[test]
fn host_spawner_and_scopes_carry_the_identity_while_desktop_does_not() {
    let identity = crate::spawn_identity::tests_support::identity_for_current_user(
        std::path::Path::new("/data/writer"),
    );
    let host = crate::serve::agents::host_spawner(Some(&identity));
    assert_eq!(host.identity().as_deref(), Some(&identity));
    assert!(crate::features::scope::Spawner::detached()
        .identity()
        .is_none());
    let scope = crate::features::scope::FeatureScope::new("probe", None)
        .with_spawn_identity(Some(std::sync::Arc::new(identity.clone())));
    assert_eq!(scope.spawner().identity().as_deref(), Some(&identity));
    let plain = crate::features::scope::FeatureScope::new("probe", None);
    assert!(plain.spawner().identity().is_none());
}

/// §5.3/§5.4 host identity: every spawn seam runs as uid/gid 1000 with every capability set
/// cleared: Claude's stdio `ProcManager`, the scope `Spawner::process` (OpenCode's server),
/// `process_run` / the Python sandbox, a probe capture, and the `agents.install`/`auth import`
/// runners.
#[cfg(target_os = "linux")]
#[test]
fn host_spawn_seams_run_as_writer_agent_with_cleared_capabilities() {
    use crate::spawn_identity::tests_support::{
        host_identity_dirs, host_test_tempdir, skip_unless_host_ids,
    };
    use std::os::unix::fs::PermissionsExt;
    if !skip_unless_host_ids("host_spawn_seams_run_as_writer_agent_with_cleared_capabilities") {
        return;
    }
    let tmp = host_test_tempdir();
    let data = tmp.path().join("writer");
    std::fs::create_dir_all(&data).unwrap();
    let identity = crate::spawn_identity::SpawnIdentity::for_host_data_dir(&data);
    host_identity_dirs(&identity).unwrap();
    let probe = tmp.path().join("probe.sh");
    std::fs::write(
        &probe,
        "#!/bin/sh\necho \"uid=$(id -u) gid=$(id -g)\"\ngrep -E '^Cap(Eff|Prm|Inh|Amb):' /proc/self/status\n",
    )
    .unwrap();
    std::fs::set_permissions(&probe, std::fs::Permissions::from_mode(0o755)).unwrap();
    let check = |text: &str, seam: &str| {
        assert!(text.contains("uid=1000 gid=1000"), "{seam}: {text}");
        for cap in crate::spawn_identity::CLEARED_CAPABILITY_SETS {
            assert_eq!(
                crate::spawn_identity::capability_value(text, cap).as_deref(),
                Some("0000000000000000"),
                "{seam}: {cap}: {text}"
            );
        }
    };

    // Spawner::process (the scope seam used by OpenCode's server) and process_run.
    let scope = crate::features::scope::FeatureScope::new("host-seam", None)
        .with_spawn_identity(Some(std::sync::Arc::new(identity.clone())));
    let spawner = scope.spawner();
    let mut cmd = std::process::Command::new(&probe);
    cmd.stdout(std::process::Stdio::piped());
    let mut child = spawner.process(&mut cmd).unwrap();
    let mut stdout = String::new();
    use std::io::Read as _;
    child
        .take_stdout()
        .unwrap()
        .read_to_string(&mut stdout)
        .unwrap();
    let _ = child.wait();
    check(&stdout, "Spawner::process");

    // process_run / pysandbox runner.
    let opts = crate::process_run::RunOptions::new(std::time::Duration::from_secs(10));
    let mut cmd = std::process::Command::new(&probe);
    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let out = crate::process_run::run(&spawner, cmd, &opts).unwrap();
    check(&out.stdout, "process_run");

    // probe capture (agent/binary.rs explicit builder).
    let captured = crate::agent::binary::run_capture(
        &spawner,
        &probe,
        &[],
        tmp.path(),
        None,
        std::time::Duration::from_secs(10),
        16 * 1024,
        &[],
    )
    .unwrap();
    check(&captured.1, "probe capture");

    // Claude stdio ProcManager.
    let procs =
        crate::plugin_proc::ProcManager::with_identity(Some(std::sync::Arc::new(identity.clone())));
    let prepared = crate::plugin_proc::Prepared {
        program: probe.clone(),
        args: Vec::new(),
        cwd: tmp.path().to_path_buf(),
        env: Vec::new(),
        stdin_pipe: false,
        inherit_env: false,
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let events = std::sync::Arc::new(move |ev: crate::plugin_proc::ProcEvent| {
        let _ = tx.send(ev);
        true
    });
    let label = "host-seam";
    let root = tmp.path();
    procs
        .spawn(label, root, "agent", &prepared, events)
        .unwrap();
    let mut text = String::new();
    while let Ok(ev) = rx.recv_timeout(std::time::Duration::from_secs(10)) {
        if let crate::plugin_proc::ProcEvent::Stdout { data_base64 } = &ev {
            use base64::Engine as _;
            text.push_str(&String::from_utf8_lossy(
                &base64::engine::general_purpose::STANDARD
                    .decode(data_base64)
                    .unwrap(),
            ));
        }
        if matches!(
            ev,
            crate::plugin_proc::ProcEvent::Exit { .. }
                | crate::plugin_proc::ProcEvent::Error { .. }
        ) {
            break;
        }
    }
    check(&text, "ProcManager::spawn (Claude stdio)");

    // agents.install / agents.update / opencode auth import runners.
    let log = tmp.path().join("runner.log");
    let bin = identity.bin_dir.join("claude");
    std::fs::write(
        &bin,
        format!(
            "#!/bin/sh\nif [ \"$1\" = install ]; then\n  echo \"uid=$(id -u) gid=$(id -g)\" > '{}'\n  grep -E '^Cap(Eff|Prm|Inh|Amb):' /proc/self/status >> '{}'\n  cp \"$0\" \"$0.new\" && printf '\\n# updated\\n' >> \"$0.new\" && chmod 0755 \"$0.new\" && mv \"$0.new\" \"$0\"\n  exit 0\nfi\necho '2.1.325 (Claude Code)'\n",
            log.display(),
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    crate::serve::agents::install_or_update(Some(&identity), None, "claude", true).unwrap();
    check(
        &std::fs::read_to_string(&log).unwrap(),
        "agents.install/update",
    );

    let olog = tmp.path().join("import.log");
    let opencode = identity.bin_dir.join("opencode");
    std::fs::write(
        &opencode,
        format!(
            "#!/bin/sh\nif [ \"$1 $2\" = \"auth import\" ]; then\n  echo \"uid=$(id -u) gid=$(id -g)\" > '{}'\n  grep -E '^Cap(Eff|Prm|Inh|Amb):' /proc/self/status >> '{}'\n  cat >/dev/null\n  exit 0\nfi\necho '2.6.4'\n",
            olog.display(),
            olog.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&opencode, std::fs::Permissions::from_mode(0o755)).unwrap();
    let store = crate::plugin_secrets::PluginSecrets::new(Box::new(
        crate::plugin_secrets::MemoryBackend::default(),
    ));
    crate::serve::agents::import_opencode_auth(Some(&identity), &store, "{}").unwrap();
    check(
        &std::fs::read_to_string(&olog).unwrap(),
        "opencode auth import",
    );
}

/// The host shell gate from `ServeHost`: `/data/writer` (or the temp data dir) is protected and
/// read-only commands there are denied, while `~/notes/x.md` under the agent HOME is allowed.
#[test]
fn serve_host_gate_source_protects_the_data_dir_and_uses_the_agent_home() {
    use crate::agent::shell_gate::{Decision, ShellGate};
    let (data, _vault, root) = host_dirs();
    let settings = Settings::new_with_schema(data.path().to_path_buf(), HostKind::Host).unwrap();
    let identity = crate::spawn_identity::tests_support::identity_for_current_user(data.path());
    let host = ServeHost::with_spawn_identity_for_tests(
        data.path().to_path_buf(),
        root.clone(),
        settings,
        None,
        Some(identity),
    )
    .unwrap();
    let gate = ShellGate::new(
        host.gate_source(),
        root.clone(),
        root.clone(),
        false,
        Vec::new(),
    );
    let data_str = data.path().to_string_lossy().into_owned();
    assert!(matches!(
        gate.decide(&format!("cat {data_str}/secrets.json")),
        Decision::Deny { .. }
    ));
    assert!(matches!(
        gate.decide(&format!("cat {data_str}/control/tls/key.pem")),
        Decision::Deny { .. }
    ));
    // `cd data && cat writer/secrets.json` resolves into the data dir.
    let parent = data.path().parent().unwrap().to_string_lossy().into_owned();
    let leaf = data
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(matches!(
        gate.decide(&format!("cd {parent} && cat {leaf}/secrets.json")),
        Decision::Deny { .. }
    ));
    // `~/notes/x.md` is the agent child's HOME, not the data dir: allowed as read-only.
    assert_eq!(gate.decide("cat ~/notes/x.md"), Decision::Allow);
}

/// M7: a bare-machine `ServeHost` resolves no identity, so its spawner runs a probe with the
/// caller's identity (no setresuid attempt), while its gate still protects the host data dir
/// (§5.4 has no container-only qualifier) and keeps `~/...` and `writer help` allowed.
#[test]
fn bare_serve_host_spawns_probes_with_the_callers_identity() {
    let (data, _vault, root) = host_dirs();
    let settings = Settings::new_with_schema(data.path().to_path_buf(), HostKind::Host).unwrap();
    let host = ServeHost::with_spawn_identity_for_tests(
        data.path().to_path_buf(),
        root.clone(),
        settings,
        None,
        None,
    )
    .unwrap();
    let identity = FeatureHost::spawn_identity(&host);
    assert!(identity.is_none(), "bare host has no container identity");
    assert!(FeatureHost::skills_bundle_home(&host).is_none());
    let spawner = crate::serve::agents::host_spawner(identity.as_ref());
    assert!(spawner.identity().is_none());
    let probe = data.path().join("probe.sh");
    std::fs::write(&probe, "#!/bin/sh\nprintf '%s' \"$(id -u)\"\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&probe, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut cmd = std::process::Command::new(&probe);
    cmd.stdout(std::process::Stdio::piped());
    let mut child = spawner.process(&mut cmd).unwrap();
    let mut out = String::new();
    use std::io::Read as _;
    child
        .take_stdout()
        .unwrap()
        .read_to_string(&mut out)
        .unwrap();
    let _ = child.wait();
    let expected = {
        #[cfg(unix)]
        {
            unsafe { libc::geteuid() }.to_string()
        }
        #[cfg(not(unix))]
        {
            String::new()
        }
    };
    assert_eq!(out, expected, "the probe kept the caller's uid");

    use crate::agent::shell_gate::{Decision, ShellGate};
    let gate = ShellGate::new(
        host.gate_source(),
        root.clone(),
        root.clone(),
        false,
        Vec::new(),
    );
    let data_str = data.path().to_string_lossy().into_owned();
    assert!(matches!(
        gate.decide(&format!("cat {data_str}/secrets.json")),
        Decision::Deny { .. }
    ));
    assert!(matches!(
        gate.decide(&format!("cat {data_str}/control/tls/key.pem")),
        Decision::Deny { .. }
    ));
    assert_eq!(gate.decide("cat ~/notes/x.md"), Decision::Allow);
    assert_eq!(gate.decide("writer help"), Decision::Allow);
}

#[test]
fn one_host_per_data_dir_is_enforced_by_an_exclusive_lock() {
    let dir = tempfile::tempdir().unwrap();
    let first = super::cli::lock_data_dir(dir.path()).unwrap();
    let err = super::cli::lock_data_dir(dir.path()).unwrap_err();
    assert!(err.contains("another writer serve"), "{err}");
    drop(first);
    let second = super::cli::lock_data_dir(dir.path()).unwrap();
    drop(second);
}
