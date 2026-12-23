//! The Tauri commands of the web half: a chart's data, whose work is `pipeline` (the road of
//! `chart:data` too), and a new chart. This file owns the per-window plumbing: the workspace index, path confinement and
//! `commands::blocking`.

use super::chart_file::{ChartFile, Problem, SUFFIX};
use super::pipeline;
use super::source::SourceEnv;
use super::wire::ChartTable;
use crate::bases::context::Clock;
use crate::commands::blocking;
use crate::commands::fs::numbered;
use crate::commands::index::{ensure_ready, system_clock, window_index};
use crate::commands::vault_edit::op_err;
use crate::error::AppError;
use crate::index::Index;
use crate::vault_ops;
use std::path::Path;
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

/// "New chart": a chart named `Chart` (`Chart 2`, `Chart 3`… while one is there) in `folder`
/// (vault-relative, empty for the vault itself). The answer is its vault-relative path.
#[tauri::command]
pub async fn chart_new<R: Runtime>(
    folder: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<String, AppError> {
    blocking(move || {
        let (_, index) = window_index(&app, &webview)?;
        new_in(index.root(), &folder)
    })
    .await
}

pub(super) fn new_in(root: &Path, folder: &str) -> Result<String, AppError> {
    let folder = folder.trim_end_matches('/');
    let text = ChartFile::starter().to_yaml();
    for n in 1.. {
        let name = format!("{}{SUFFIX}", numbered("Chart", n));
        let rel = match folder {
            "" => name,
            folder => format!("{folder}/{name}"),
        };
        let c = vault_ops::confine(root, &rel).map_err(op_err)?;
        // the folder the user pointed at: one that is gone is told, never made again
        if !c.abs.parent().is_some_and(Path::is_dir) {
            return Err(AppError::NotFound(folder.to_string()));
        }
        if vault_ops::create_bytes(&c.abs, text.as_bytes()).map_err(op_err)? {
            return Ok(rel);
        }
    }
    unreachable!("a name is free before the numbers end")
}
