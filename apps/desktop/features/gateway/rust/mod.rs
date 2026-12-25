//! The built-in `gateway` feature (SPECs/server-mode-spec.md §6): the host-only Matrix gateway.
//!
//! Layout: [`core`] is the pure, Tauri-free mapping (`GatewayTransport` seam, commands, policy,
//! rendering, state, pairing); [`matrix`] is the only module importing `matrix_sdk`; this file is
//! the `Feature` glue and drives the two on the host's scope. No desktop UI exists and the
//! feature registers no Tauri commands: `gateway.*` control commands reach it through the
//! registry hooks in [`crate::features`].

pub mod core;
pub mod matrix;

use crate::config::Settings;
use crate::features::scope::FeatureScope;
use crate::features::{Feature, Host};
use std::path::Path;

pub struct Gateway;

impl Feature for Gateway {
    fn manifest_source(&self) -> &'static str {
        include_str!("../feature.json")
    }

    fn settings_source(&self) -> Option<&'static str> {
        Some(include_str!("../settings.schema.json"))
    }

    fn start(&self, _host: &dyn Host, _scope: &FeatureScope) -> Result<(), String> {
        Ok(())
    }

    fn stop(&self, _host: &dyn Host) {}

    fn on_workspace_open(&self, _host: &dyn Host, _label: &str, _root: &Path) {}

    fn on_workspace_close(&self, _host: &dyn Host, _label: &str) {}

    fn on_exit(&self, _host: &dyn Host) {}

    fn off(&self) {}

    fn apply_settings(&self, _settings: &Settings) {}
}

#[cfg(test)]
mod boundary_tests {
    use std::path::{Path, PathBuf};

    fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                rust_files(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }

    fn gateway_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../features/gateway/rust")
            .canonicalize()
            .unwrap()
    }

    /// The production code without comments or test modules.
    fn production_code(text: &str) -> String {
        let base = text.split("#[cfg(test)]").next().unwrap_or(text);
        base.lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// `matrix_sdk` stays inside `matrix/`: the core and the feature glue name no Matrix type.
    #[test]
    fn only_the_matrix_module_imports_matrix_sdk() {
        let root = gateway_root();
        let mut files = Vec::new();
        rust_files(&root, &mut files);
        let matrix = root.join("matrix");
        for file in files {
            let rel = file.strip_prefix(&root).unwrap();
            let text = std::fs::read_to_string(&file).unwrap();
            let production = production_code(&text);
            if file.starts_with(&matrix) {
                continue;
            }
            for needle in ["matrix_sdk", "matrix-sdk"] {
                assert!(
                    !production.contains(needle),
                    "{} names {needle}: only features/gateway/rust/matrix/ may import matrix_sdk",
                    rel.display()
                );
            }
        }
    }

    /// The core is Tauri-free: no Tauri type, handle or runtime named in `core/`.
    #[test]
    fn the_core_never_imports_tauri() {
        let root = gateway_root().join("core");
        let mut files = Vec::new();
        rust_files(&root, &mut files);
        assert!(!files.is_empty());
        for file in files {
            let text = std::fs::read_to_string(&file).unwrap();
            let production = production_code(&text);
            for needle in ["tauri::", "AppHandle", "tauri::Runtime", "Wry"] {
                assert!(
                    !production.contains(needle),
                    "{} names {needle}: the gateway core must stay Tauri-free",
                    file.display()
                );
            }
        }
    }
}
