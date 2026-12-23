//! `project:archive` and `project:unarchive`: the CLI front end of the one `agent::project::archive`
//! (ADR "archive agent projects by moving their folder"). Like every CLI write it goes straight to
//! the files; there are no chat sessions to check here, so an app chat running in the project is
//! the user's to stop first.

use super::args::Args;
use super::registry::CommandSpec;
use super::{CliError, Ctx};
use crate::agent::project::{self, ProjectError};

fn fail(e: ProjectError) -> CliError {
    CliError::Fail(e.to_string())
}

fn run(ctx: &Ctx, args: &Args, archived: bool) -> Result<String, CliError> {
    let root = ctx.root()?;
    let path = args.require("path")?;
    // the app's setting, read from the global config file (the CLI has no settings layer)
    let setting = crate::archive::cli_setting(ctx.env.data_dir().ok().as_deref());
    let folder = crate::archive::resolve(root, setting.as_deref()).map_err(|e| fail(e.into()))?;
    let from = ctx.confine(path)?.rel;
    let device = ctx
        .env
        .app_data_dir
        .as_deref()
        .and_then(crate::device::existing_id);
    let moved = project::archive(
        root,
        Some(&**ctx.index()?),
        path,
        archived,
        &folder,
        project::now_ms(),
        device.as_deref(),
    )
    .map_err(fail)?;
    let verb = if archived { "Archived" } else { "Unarchived" };
    Ok(if moved.info.path == from {
        format!("{verb} {from}\n")
    } else {
        format!("{verb} {from} -> {}\n", moved.info.path)
    })
}

pub fn project_archive(ctx: &Ctx, args: &Args, _: &CommandSpec) -> Result<String, CliError> {
    run(ctx, args, true)
}

pub fn project_unarchive(ctx: &Ctx, args: &Args, _: &CommandSpec) -> Result<String, CliError> {
    run(ctx, args, false)
}
