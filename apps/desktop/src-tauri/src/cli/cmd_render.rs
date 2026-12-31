//! The CLI half of a feature's image commands (`ipc::render`): the arguments they share and
//! the one call to the running app, which answers with the path of the image.

use super::args::Args;
use super::cmd_app::call_app_typed;
use super::registry::{p, ParamSpec};
use super::{CliError, Ctx, Env};
use crate::features::HostKind;
use crate::ipc::render::{Format, RenderArgs, RenderReply};

pub const FORMAT: ParamSpec = p(
    "format",
    "png or svg (default svg for export, png for preview)",
);
pub const SCALE: ParamSpec = p("scale", "PNG scale, 0.5 to 4 (default 1)");

pub const OVERWRITE: (&str, &str) = ("overwrite", "replace the image that is there");

/// The gate (`CommandSpec::gate`) of every command that draws: a window does the drawing, and a
/// Writer server has none.
pub fn needs_window(env: &Env) -> Option<String> {
    (env.host == HostKind::Host)
        .then(|| "a Writer server has no window to draw it in; run it on the desktop".into())
}

/// Asks the running app for the image of the file at `rel` through the socket command `command`
/// and prints the path it answers with.
pub fn render(ctx: &Ctx, args: &Args, command: &str, rel: String) -> Result<String, CliError> {
    let format = match args.get("format") {
        Some(f) if Format::parse(f).is_some() => Some(f.to_string()),
        Some(_) => return Err(CliError::Usage("format= is png or svg".into())),
        None => None,
    };
    let scale = match args.get("scale") {
        Some(s) => Some(
            s.parse::<f64>()
                .map_err(|_| CliError::Usage("scale= is a number from 0.5 to 4".into()))?,
        ),
        None => None,
    };
    let call = RenderArgs {
        path: rel,
        format,
        scale,
        overwrite: args.flag(OVERWRITE.0),
    };
    let reply: RenderReply = call_app_typed(ctx, command, Some(ctx.root()?), call)?;
    Ok(format!("{}\n", reply.path))
}
