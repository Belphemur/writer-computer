//! `charts:export` and `charts:preview`, the socket commands behind `chart:export` and
//! `chart:preview` (named by the feature's id, as every feature's). Both ask the window to draw the
//! chart with the renderer of its tab (the one web handler, `web/render.ts`, topic `charts:render`);
//! `export` writes `<name>.svg` or `<name>.png` beside the chart, over a file only with `overwrite`,
//! `preview` a PNG (or SVG) outside the vault. The command itself is core's (`ipc::render`).

use super::chart_file::SUFFIX;
use crate::ipc::render::{descriptor, Destination, Format, Pictures, Render};
use crate::ipc::{Adapted, IpcCommand};

pub const EXPORT_NAME: &str = "charts:export";
pub const PREVIEW_NAME: &str = "charts:preview";

static CHARTS: Pictures = Pictures {
    noun: "a chart",
    suffixes: &[SUFFIX],
    topic: "charts:render",
};

static EXPORT: Adapted<Render> = Adapted::new(
    Render {
        name: EXPORT_NAME,
        pictures: &CHARTS,
        to: Destination::Create,
        format: Format::Svg,
    },
    descriptor("charts"),
);

static PREVIEW: Adapted<Render> = Adapted::new(
    Render {
        name: PREVIEW_NAME,
        pictures: &CHARTS,
        to: Destination::Preview,
        format: Format::Png,
    },
    descriptor("charts"),
);

pub static COMMANDS: &[IpcCommand] = &[
    IpcCommand { endpoint: &EXPORT },
    IpcCommand { endpoint: &PREVIEW },
];
