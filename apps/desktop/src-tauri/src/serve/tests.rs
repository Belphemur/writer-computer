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
    let host = ServeHost::new(data.path().to_path_buf(), root.clone(), settings).unwrap();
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
    assert_eq!(FeatureHost::skills_bundle_home(&host), None);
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
    assert_eq!(fields.len(), 3, "{line}");
    let (host_id, pin, code) = (fields[0], fields[1], fields[2]);
    assert_eq!(host_id.len(), 32);
    assert!(host_id
        .chars()
        .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)));
    assert_eq!(pin.len(), 64);
    assert!(pin
        .chars()
        .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)));
    assert_eq!(code.len(), 17, "{code}");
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
    assert_eq!(obj.len(), 2, "pairing.json holds only hash + expiry: {raw}");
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
    assert_eq!(line.split(' ').count(), 3, "{line}");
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
