//! `excalidraw:export` and `excalidraw:preview` over the CLI-to-app socket (ADR 2026-11-18,
//! points 6 and 7). Both ask the window to draw the drawing with Excalidraw's own export (the one
//! web handler, `web/render.ts`, topic `excalidraw:render`) and differ only in where the image
//! goes: `export` writes `<name>.svg` or `<name>.png` beside the drawing in the vault, `preview`
//! writes a PNG (or SVG) to the OS temp folder, for an agent to look at. The command itself is
//! core's (`ipc::render`).

use super::excalidraw_md::SUFFIXES;
use crate::ipc::render::{descriptor, Destination, Format, Pictures, Render};
use crate::ipc::{Adapted, IpcCommand};

static DRAWINGS: Pictures = Pictures {
    noun: "a drawing",
    suffixes: SUFFIXES,
    topic: "excalidraw:render",
};

static EXPORT: Adapted<Render> = Adapted::new(
    Render {
        name: "excalidraw:export",
        pictures: &DRAWINGS,
        to: Destination::Replace,
        // `export` was an SVG before it could be a PNG: that stays its default
        format: Format::Svg,
    },
    descriptor("excalidraw"),
);

static PREVIEW: Adapted<Render> = Adapted::new(
    Render {
        name: "excalidraw:preview",
        pictures: &DRAWINGS,
        to: Destination::Preview,
        format: Format::Png,
    },
    descriptor("excalidraw"),
);

pub static COMMANDS: &[IpcCommand] = &[
    IpcCommand { endpoint: &EXPORT },
    IpcCommand { endpoint: &PREVIEW },
];
