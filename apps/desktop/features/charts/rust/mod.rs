//! The Rust half of the built-in feature `charts` (ADR 2026-12-21 "chart data in `.chart` files,
//! rendered with ECharts, fed by a base view or a note's table", spec `SPECs/charts-spec.md`).
//! Everything here is Tauri-free, so the `writer` CLI and the app share it:
//!
//! - `chart_file.rs`: the `.chart` YAML model, the one owner of its keys, and its validation;
//! - `source.rs`: the source registry (a base's view, a note's table) into `table.rs`, the one
//!   table model, and `series.rs`, what a chart draws from it (grouping, aggregation, sort);
//! - `extract.rs`: the `chart` file kind and its link (its `source`); `link_rewrite.rs`: how a
//!   rename rewrites that link;
//! - `cli.rs`: the four `writer chart:*` commands.
//!
//! Phase 2 of 4: no Tauri command, event or hook yet, so no plugin and no capability file. Each
//! contribution honours the kill switch itself: the CLI's gate (`cli::feature_off`) and the file
//! kind's gate (`Gate::Feature`).

mod chart_file;
mod cli;
mod extract;
mod link_rewrite;
mod series;
mod source;
mod table;

use crate::cli::registry::CommandSpec;
use crate::features::Feature;
use crate::index::kinds::FileKind;
use tauri::Runtime;

pub struct Charts;

impl<R: Runtime> Feature<R> for Charts {
    fn manifest_source(&self) -> &'static str {
        include_str!("../feature.json")
    }

    fn cli_commands(&self) -> &'static [CommandSpec] {
        cli::COMMANDS
    }

    fn file_kinds(&self) -> &'static [FileKind] {
        &extract::KINDS
    }
}

#[cfg(test)]
mod tests;
