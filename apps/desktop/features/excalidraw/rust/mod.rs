//! The Rust half of the built-in feature `excalidraw` (ADR 2026-11-18 "draw natively with a
//! built-in Excalidraw feature compatible with Obsidian drawings", spec
//! `SPECs/excalidraw-spec.md`). All the logic that does not need the canvas lives here, Tauri-free but
//! for `commands.rs` and `bindings.rs`, so the `writer` CLI and the app share it:
//!
//! - `lz.rs`, `excalidraw_md.rs`: the codec of `.excalidraw.md` and `.excalidraw` (twin of the
//!   editor's TypeScript codec, both held to `shared/excalidraw-fixtures/`);
//! - `layout.rs`, `elements.rs`: the compact spec to elements (ids, sizes, bound text, arrow
//!   bindings, layered layout), reading a drawing back as a spec, and validation;
//! - `cli.rs`: the `writer excalidraw:*` commands; `ipc.rs`: `excalidraw:export` and
//!   `excalidraw:preview`, the socket commands, answered by the window;
//! - `commands.rs`: `plugin:excalidraw|drawing_new` ("New drawing"), typed through `bindings.rs`;
//! - the `writer-excalidraw` (commands) and `writer-diagram` (workflow) agent skills (`../skills/`),
//!   contributed to the managed skills.
//!
//! The feature has no event and no hook. Each contribution honours the kill switch itself: the
//! command's plugin (`features::contain`), `cli::feature_off`, the socket's `feature_off` and
//! `managed_skills::sync_except`.

mod bindings;
mod cli;
mod commands;
mod elements;
mod excalidraw_md;
mod extract;
mod ipc;
mod layout;
mod link_rewrite;
mod lint;
mod lz;

use crate::cli::registry::CommandSpec;
use crate::features::{Feature, InvokeHandler, TauriFeature};
use crate::index::kinds::FileKind;
use crate::ipc::IpcCommand;
use crate::managed_skills::{BundledFile, BundledSkill};
use tauri::Runtime;

pub struct Excalidraw;

static SKILLS: &[BundledSkill] = &[
    BundledSkill {
        name: "writer-excalidraw",
        query: false,
        cli_route: false,
        files: &[
            BundledFile {
                rel: "SKILL.md",
                content: include_str!("../skills/writer-excalidraw/SKILL.md"),
            },
            BundledFile {
                rel: "references/examples.md",
                content: include_str!("../skills/writer-excalidraw/references/examples.md"),
            },
        ],
    },
    BundledSkill {
        name: "writer-diagram",
        query: false,
        cli_route: false,
        files: &[BundledFile {
            rel: "SKILL.md",
            content: include_str!("../skills/writer-diagram/SKILL.md"),
        }],
    },
];

impl Feature for Excalidraw {
    fn manifest_source(&self) -> &'static str {
        include_str!("../feature.json")
    }

    fn settings_source(&self) -> Option<&'static str> {
        Some(include_str!("../settings.schema.json"))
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

impl<R: Runtime> TauriFeature<R> for Excalidraw {
    /// `plugin:excalidraw|*`; the list is `bindings::builder`.
    fn invoke_handler(&self) -> Option<InvokeHandler<R>> {
        Some(Box::new(bindings::builder::<R>().invoke_handler()))
    }
}

#[cfg(test)]
mod tests;
