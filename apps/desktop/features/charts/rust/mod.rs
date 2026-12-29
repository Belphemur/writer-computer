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
//! - `cli.rs`: the six `writer chart:*` commands; `ipc.rs`: the two of them the window answers
//!   (`chart:preview`, `chart:export`), over the socket;
//! - `commands.rs`: `plugin:charts|chart_table` (typed through `bindings.rs`), answering `wire.rs`,
//!   and `chart_new`;
//! - the `writer-charts` agent skill (`../skills/`), contributed to the managed skills.
//!
//! Each contribution honours the kill switch itself: the command's plugin (`features::contain`),
//! the CLI's gate (`cli::feature_off`), the socket's `feature_off`, the file kind's gate
//! (`Gate::Feature`) and `managed_skills::sync_except`.

mod bindings;
mod chart_file;
mod cli;
mod commands;
mod extract;
mod ipc;
mod link_rewrite;
mod pipeline;
mod series;
mod source;
mod table;
mod wire;

use crate::cli::registry::CommandSpec;
use crate::features::{Feature, InvokeHandler, TauriFeature};
use crate::index::kinds::FileKind;
use crate::ipc::IpcCommand;
use crate::managed_skills::{BundledFile, BundledSkill};
use tauri::Runtime;

pub struct Charts;

static SKILLS: &[BundledSkill] = &[BundledSkill {
    name: "writer-charts",
    query: false,
    cli_route: false,
    files: &[BundledFile {
        rel: "SKILL.md",
        content: include_str!("../skills/writer-charts/SKILL.md"),
    }],
}];

impl Feature for Charts {
    fn manifest_source(&self) -> &'static str {
        include_str!("../feature.json")
    }

    fn cli_commands(&self) -> &'static [CommandSpec] {
        cli::COMMANDS
    }

    fn file_kinds(&self) -> &'static [FileKind] {
        &extract::KINDS
    }

    fn ipc_commands(&self) -> &'static [IpcCommand] {
        ipc::COMMANDS
    }

    fn skills(&self) -> &'static [BundledSkill] {
        SKILLS
    }
}

impl<R: Runtime> TauriFeature<R> for Charts {
    /// `plugin:charts|*`; the list is `bindings::builder`.
    fn invoke_handler(&self) -> Option<InvokeHandler<R>> {
        Some(Box::new(bindings::builder::<R>().invoke_handler()))
    }
}

#[cfg(test)]
mod tests;
