//! The Rust half of the built-in feature `heading-colors` (spec `SPECs/heading-colors-spec.md`).
//!
//! The behaviour is TypeScript-only (the CSS ramp and the settings sync in `../web/`); this half
//! exists so the feature is registered and its `settings.schema.json` fragment is merged into
//! the schema by `config::settings_schema` — the contract test lets a fragment exist only for a
//! registered feature. Nothing here runs: no commands, no hooks, no state.

use tauri::Runtime;

use super::Feature;

pub struct HeadingColors;

impl<R: Runtime> Feature<R> for HeadingColors {
    fn manifest_source(&self) -> &'static str {
        include_str!("../feature.json")
    }

    fn settings_source(&self) -> Option<&'static str> {
        Some(include_str!("../settings.schema.json"))
    }
}
