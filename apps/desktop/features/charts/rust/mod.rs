//! The Rust half of the built-in feature `charts` (ADR 2026-12-21 "chart data in `.chart` files,
//! rendered with ECharts, fed by a base view or a note's table", spec `SPECs/charts-spec.md`).
//! All but `commands.rs` and `bindings.rs` is Tauri-free, so the `writer` CLI and the app share it:
//!
//! - `chart_file.rs`: the `.chart` YAML model, the one owner of its keys, and its validation;
//! - `source.rs`: the source registry (a base's view, a note's table) into `table.rs`, the one
//!   table model, and `series.rs`, what a chart draws from it (grouping, aggregation, sort);
//! - `pipeline.rs`: from the file to what it draws, the one road of the commands and the view;
//! - `extract.rs`: the `chart` file kind and its link (its `source`); `link_rewrite.rs`: how a
//!   rename rewrites that link;
//! - `cli.rs`: the four `writer chart:*` commands;
//! - `commands.rs`: `plugin:charts|chart_table` (typed through `bindings.rs`), answering `wire.rs`.
//!
//! Each contribution honours the kill switch itself: the command's plugin (`features::contain`),
//! the CLI's gate (`cli::feature_off`) and the file kind's gate (`Gate::Feature`).

mod bindings;
mod chart_file;
mod cli;
mod commands;
mod extract;
mod link_rewrite;
mod pipeline;
mod series;
mod source;
mod table;
mod wire;

use crate::cli::registry::CommandSpec;
use crate::features::{Feature, InvokeHandler};
use crate::index::kinds::FileKind;
use tauri::Runtime;

pub struct Charts;

impl<R: Runtime> Feature<R> for Charts {
    fn manifest_source(&self) -> &'static str {
        include_str!("../feature.json")
    }

    /// `plugin:charts|chart_table`; the list is `bindings::builder`.
    fn invoke_handler(&self) -> Option<InvokeHandler<R>> {
        Some(Box::new(bindings::builder::<R>().invoke_handler()))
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
