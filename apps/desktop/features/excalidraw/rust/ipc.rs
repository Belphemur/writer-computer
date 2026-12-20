//! `excalidraw:export` and `excalidraw:preview` over the CLI-to-app socket (ADR 2026-11-18,
//! points 6 and 7; the socket is the ADR `2026-11-18-let-the-writer-cli-talk-to-the-running-app-
//! over-a-local-authenticated-socket`). Both ask the window to draw the drawing with Excalidraw's
//! own export (the one web handler, `web/render.ts`, topic `excalidraw:render`) and differ only in
//! where the image goes: `export` writes `<name>.svg` or `<name>.png` beside the drawing in the
//! vault, `preview` writes a PNG (or SVG) to the OS temp folder, outside the vault, for an agent to
//! look at. The window hands the image to this half (not to the CLI) and the CLI is answered with
//! one path only: vault-relative for `export`, absolute for `preview`. Never logged.

use super::previews;
use crate::ipc::protocol::IpcError;
use crate::ipc::registry::{boxed, Adapted, Call, CommandDescriptor, IpcCommand, Rpc, VaultRule};
use crate::ipc::BoxFuture;
use crate::vault_ops;
use base64::Engine;
use serde::{Deserialize, Deserializer, Serialize};
use std::time::{Duration, SystemTime};

/// Rendering a large drawing off-screen can take a while.
const RENDER_TIMEOUT: Duration = Duration::from_secs(20);
const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";
pub const MIN_SCALE: f64 = 0.5;
pub const MAX_SCALE: f64 = 4.0;

fn opt_f64<'de, D>(deserializer: D) -> Result<Option<f64>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Number {
        F(f64),
        I(i64),
        U(u64),
    }
    Ok(
        Option::<Number>::deserialize(deserializer)?.map(|n| match n {
            Number::F(f) => f,
            Number::I(i) => i as f64,
            Number::U(u) => u as f64,
        }),
    )
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenderArgs {
    pub path: String,
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default, deserialize_with = "opt_f64")]
    pub scale: Option<f64>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RenderReply {
    pub path: String,
}

pub struct Export;
pub struct Preview;

impl Rpc for Export {
    type Args = RenderArgs;
    type Reply = RenderReply;

    fn name(&self) -> &'static str {
        "excalidraw:export"
    }

    fn call(
        &self,
        call: Call,
        args: RenderArgs,
    ) -> BoxFuture<'static, Result<RenderReply, IpcError>> {
        // `export` was an SVG before it could be a PNG: that stays its default
        boxed(async move { render(call, args, Destination::Vault, Format::Svg).await })
    }
}

impl Rpc for Preview {
    type Args = RenderArgs;
    type Reply = RenderReply;

    fn name(&self) -> &'static str {
        "excalidraw:preview"
    }

    fn call(
        &self,
        call: Call,
        args: RenderArgs,
    ) -> BoxFuture<'static, Result<RenderReply, IpcError>> {
        boxed(async move {
            render(
                call,
                args,
                Destination::Temp(std::env::temp_dir()),
                Format::Png,
            )
            .await
        })
    }
}

enum Destination {
    /// Beside the drawing; the answer is the vault-relative path.
    Vault,
    /// Under this directory's `writer-previews/`; the answer is the absolute path.
    Temp(std::path::PathBuf),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Png,
    Svg,
}

impl Format {
    fn parse(given: Option<&str>, default: Format) -> Result<Format, IpcError> {
        match given {
            None => Ok(default),
            Some("png") => Ok(Format::Png),
            Some("svg") => Ok(Format::Svg),
            Some(_) => Err(IpcError::invalid_args("format is png or svg")),
        }
    }

    fn ext(self) -> &'static str {
        match self {
            Format::Png => "png",
            Format::Svg => "svg",
        }
    }
}

/// The scale of a PNG: a number in [`MIN_SCALE`, `MAX_SCALE`] (default 1).
fn scale_of(scale: Option<f64>, format: Format) -> Result<f64, IpcError> {
    let Some(v) = scale else {
        return Ok(1.0);
    };
    if format == Format::Svg {
        return Err(IpcError::invalid_args("scale applies to png"));
    }
    (MIN_SCALE..=MAX_SCALE)
        .contains(&v)
        .then_some(v)
        .ok_or_else(|| {
            IpcError::invalid_args(format!("scale is a number from {MIN_SCALE} to {MAX_SCALE}"))
        })
}

/// `Dir/Arch.excalidraw.md` and `Dir/Arch.excalidraw` both give the stem `Dir/Arch`.
fn stem_of(rel: &str) -> &str {
    let lower = rel.to_ascii_lowercase();
    let cut = [".excalidraw.md", ".excalidraw"]
        .iter()
        .find(|s| lower.ends_with(*s))
        .map_or(0, |s| s.len());
    &rel[..rel.len() - cut]
}

async fn render(
    call: Call,
    args: RenderArgs,
    to: Destination,
    default: Format,
) -> Result<RenderReply, IpcError> {
    let format = Format::parse(args.format.as_deref(), default)?;
    let scale = scale_of(args.scale, format)?;
    let file = call.confine_existing(&args.path, true).await?;
    if super::excalidraw_md::format_of(&file.rel).is_none() {
        return Err(IpcError::invalid_args(format!(
            "{} is not a drawing",
            file.rel
        )));
    }
    let root = call.vault()?.root.clone();
    let answer = call
        .host
        .ask_window(
            &root,
            "excalidraw:render",
            serde_json::json!({ "path": file.abs.to_string_lossy(), "format": format.ext(), "scale": scale }),
        )
        .await?;
    let bytes = image_of(&answer, format)?;
    let stem = stem_of(&file.rel).to_string();
    let beside = format!("{}.{}", stem_of(&file.abs.to_string_lossy()), format.ext());
    let rel = tokio::task::spawn_blocking(move || -> Result<String, IpcError> {
        match to {
            Destination::Vault => {
                vault_ops::write_bytes(std::path::Path::new(&beside), &bytes)?;
                Ok(format!("{stem}.{}", format.ext()))
            }
            Destination::Temp(base) => {
                let name = stem.rsplit('/').next().unwrap_or("drawing");
                previews::save(&base, name, format.ext(), &bytes, SystemTime::now())
                    .map(|p| p.to_string_lossy().into_owned())
                    .map_err(|_| {
                        IpcError::new(
                            crate::ipc::ErrorCode::Internal,
                            "could not write the preview",
                        )
                    })
            }
        }
    })
    .await
    .map_err(|_| IpcError::new(crate::ipc::ErrorCode::Internal, "the write did not finish"))??;
    Ok(RenderReply { path: rel })
}

/// The image bytes from the window's answer `{ format, data }`: base64 for a PNG, markup for an
/// SVG. Anything that is not what it says it is, is an error rather than a file.
fn image_of(answer: &serde_json::Value, format: Format) -> Result<Vec<u8>, IpcError> {
    let bad = || {
        IpcError::new(
            crate::ipc::ErrorCode::Internal,
            "the window did not answer with the image",
        )
    };
    let data = answer
        .get("data")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(bad)?;
    match format {
        Format::Png => {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(data)
                .map_err(|_| bad())?;
            bytes
                .starts_with(PNG_MAGIC)
                .then_some(bytes)
                .ok_or_else(bad)
        }
        Format::Svg => data
            .trim_start()
            .starts_with("<svg")
            .then(|| data.as_bytes().to_vec())
            .ok_or_else(bad),
    }
}

static EXPORT: Adapted<Export> = Adapted::new(
    Export,
    CommandDescriptor {
        vault: VaultRule::MustBeOpen,
        timeout: RENDER_TIMEOUT,
        feature: Some("excalidraw"),
        tools: &[],
    },
);

static PREVIEW: Adapted<Preview> = Adapted::new(
    Preview,
    CommandDescriptor {
        vault: VaultRule::MustBeOpen,
        timeout: RENDER_TIMEOUT,
        feature: Some("excalidraw"),
        tools: &[],
    },
);

pub static COMMANDS: &[IpcCommand] = &[
    IpcCommand { endpoint: &EXPORT },
    IpcCommand { endpoint: &PREVIEW },
];
