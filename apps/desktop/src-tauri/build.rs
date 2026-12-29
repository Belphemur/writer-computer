use std::{fs, path::Path};

// the nesting rule of `parent`, shared with the contract test (ADR 2026-12-02)
#[path = "src/features/nesting.rs"]
mod nesting;

// the secret-entry window's plugin and commands, shared with `commands::secret_entry`
#[path = "src/commands/secret_entry_manifest.rs"]
mod secret_entry_manifest;

/// Built-in features (SPECs/builtin-plugins-spec.md): `apps/desktop/features/<id>/feature.json` names the
/// feature and its `rust.commands`; each becomes an inlined Tauri plugin so its commands get
/// `<id>:allow-<command>` permissions and are called as `plugin:<id>|<command>`. The capability
/// that grants them lives in `capabilities/features/<id>.json`: tauri-build's default pattern
/// (`./capabilities/**/*`) already picks it up, so there is no capability code here.
/// Every `apps/desktop/features/<id>/feature.json`, sorted; empty without a features folder.
fn manifest_paths() -> Vec<std::path::PathBuf> {
    let dir = Path::new("../features");
    println!("cargo::rerun-if-changed={}", dir.display());
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut manifests: Vec<_> = entries
        .flatten()
        .map(|e| e.path().join("feature.json"))
        .filter(|p| p.is_file())
        .collect();
    manifests.sort();
    manifests
}

/// `$OUT_DIR/feature_manifests.rs`: every manifest, `include_str!`ed, for `features::secrets`
/// (a TypeScript-only feature has no registry entry, so its declared secrets are read from here).
fn write_manifest_list() {
    let items: String = manifest_paths()
        .iter()
        .map(|p| format!("    include_str!({:?}),\n", p.canonicalize().unwrap()))
        .collect();
    let out = Path::new(&std::env::var("OUT_DIR").unwrap()).join("feature_manifests.rs");
    fs::write(
        out,
        format!("pub const FEATURE_MANIFESTS: &[&str] = &[\n{items}];\n"),
    )
    .unwrap();
}

/// Refuses a manifest whose `parent` is unknown, nested deeper than one level or its own parent.
fn check_nesting() {
    let pairs: Vec<(String, Option<String>)> = manifest_paths()
        .iter()
        .map(|path| {
            let raw = fs::read_to_string(path).unwrap();
            let m: serde_json::Value = serde_json::from_str(&raw)
                .unwrap_or_else(|e| panic!("{}: not valid JSON: {e}", path.display()));
            (
                m["id"].as_str().expect("feature.json: id").to_owned(),
                m["parent"].as_str().map(str::to_owned),
            )
        })
        .collect();
    if let Err(e) = nesting::check(&pairs) {
        panic!("feature.json: {e}");
    }
}

fn features(attrs: tauri_build::Attributes) -> tauri_build::Attributes {
    manifest_paths().into_iter().fold(attrs, |attrs, path| {
        println!("cargo::rerun-if-changed={}", path.display());
        let raw = fs::read_to_string(&path).unwrap();
        let m: serde_json::Value = serde_json::from_str(&raw)
            .unwrap_or_else(|e| panic!("{}: not valid JSON: {e}", path.display()));
        // The build script is short-lived: leaking gives the `&'static` the API asks for.
        let leak = |s: &str| -> &'static str { Box::leak(s.to_owned().into_boxed_str()) };
        let id = leak(m["id"].as_str().expect("feature.json: id"));
        let commands: Vec<&'static str> = m["rust"]["commands"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|c| leak(c.as_str().expect("command name")))
                    .collect()
            })
            .unwrap_or_default();
        // A TypeScript-only feature (no Rust commands) has no plugin and no permissions.
        if commands.is_empty() {
            return attrs;
        }
        attrs.plugin(
            id,
            tauri_build::InlinedPlugin::new()
                .commands(Box::leak(commands.into_boxed_slice()))
                .default_permission(tauri_build::DefaultPermissionRule::AllowAllCommands),
        )
    })
}

/// Emits `WRITER_BUILD_COMMIT` (`git rev-parse --short=7 HEAD`) for `version::build_version`, which
/// stamps a dev build as `<package version>+<sha>`. A checkout without git (a tarball) emits
/// nothing and the build states the plain package version.
fn emit_git_sha() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .current_dir(manifest)
            .args(args)
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
            .filter(|out| !out.is_empty())
    };
    // A commit moves the branch ref; the build script reruns when HEAD or a ref changes.
    for spec in ["HEAD", "refs/heads", "packed-refs"] {
        if let Some(path) = git(&["rev-parse", "--git-path", spec]) {
            let path = manifest.join(path);
            if path.exists() {
                println!("cargo::rerun-if-changed={}", path.display());
            }
        }
    }
    if let Some(sha) = git(&["rev-parse", "--short=7", "HEAD"]) {
        println!("cargo::rustc-env=WRITER_BUILD_COMMIT={sha}");
    }
}

fn main() {
    // `telemetry.rs` reads these with `option_env!`. Cargo tracks that through
    // dep-info for the crate itself; declaring them here as well makes the
    // dependency explicit and covers the build script's own outputs.
    println!("cargo::rerun-if-env-changed=WRITER_POSTHOG_KEY");
    println!("cargo::rerun-if-env-changed=WRITER_POSTHOG_HOST");
    println!("cargo::rerun-if-env-changed=WRITER_BUILD_VERSION");

    emit_git_sha();
    check_nesting();
    write_manifest_list();
    // The secret-entry window's commands are a plugin of their own, so that only its capability
    // (`capabilities/secret-entry.json`) grants them: the main windows' capabilities do not.
    let attrs = features(tauri_build::Attributes::new()).plugin(
        secret_entry_manifest::PLUGIN,
        tauri_build::InlinedPlugin::new()
            .commands(secret_entry_manifest::COMMANDS)
            .default_permission(tauri_build::DefaultPermissionRule::AllowAllCommands),
    );
    tauri_build::try_build(attrs).unwrap();
}
