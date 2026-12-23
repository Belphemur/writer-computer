//! The Tauri wrapper of the chart's data. The work is `pipeline` (the road of `chart:data` too);
//! this file owns the per-window plumbing: the workspace index, path confinement and
//! `commands::blocking`.

use super::chart_file::{Problem, SUFFIX};
use super::pipeline;
use super::source::SourceEnv;
use super::wire::ChartTable;
use crate::bases::context::Clock;
use crate::commands::blocking;
use crate::commands::index::{ensure_ready, system_clock, window_index};
use crate::commands::vault_edit::op_err;
use crate::error::AppError;
use crate::index::Index;
use crate::vault_ops;
use std::sync::Arc;
use tauri::Runtime;

/// What the chart at `path` (vault-relative) draws, or its problems. An error is about the call (no
/// vault, a path outside it or that is no chart, no such file), never about the chart.
#[tauri::command]
pub async fn chart_table<R: Runtime>(
    path: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<ChartTable, AppError> {
    blocking(move || {
        let (_, index) = window_index(&app, &webview)?;
        ensure_ready(&index)?;
        table_of(&index, &system_clock()?, &path)
    })
    .await
}

pub(super) fn table_of(
    index: &Arc<Index>,
    clock: &dyn Clock,
    path: &str,
) -> Result<ChartTable, AppError> {
    let c = vault_ops::confine(index.root(), path).map_err(op_err)?;
    if !c.rel.to_lowercase().ends_with(SUFFIX) {
        return Err(AppError::InvalidPath(format!(
            "{} is not a {SUFFIX} file",
            c.rel
        )));
    }
    if !c.abs.is_file() {
        return Err(AppError::NotFound(c.rel));
    }
    let env = SourceEnv {
        root: index.root(),
        index,
        clock,
        from: &c.rel,
    };
    let checked = match pipeline::load(&c.abs) {
        Ok((file, _)) => pipeline::validate(&env, &file, Vec::new()),
        Err(m) => Err(vec![Problem::new("file", m)]),
    };
    Ok(checked.into())
}
