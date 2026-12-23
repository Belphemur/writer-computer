//! The image commands of the features whose files are drawn by the window: a drawing's or a chart's
//! `export` and `preview`. One [`Render`] is one socket command; a feature declares what its files
//! are ([`Pictures`]), where the image goes ([`Destination`]) and the format it starts from, and
//! everything else is here: the arguments and their bounds, the path's confinement, asking the
//! window (the feature's one web handler, `Pictures::topic`), checking that the answer is the image
//! it claims, and the write.
//!
//! The window hands the image to this half, not to the CLI, which is answered with one path only:
//! vault-relative beside the file, absolute in the previews folder (`crate::previews`). Neither a
//! path nor contents are ever logged. The CLI half is `cli::cmd_render`.

use super::{boxed, BoxFuture, Call, CommandDescriptor, ErrorCode, IpcError, Rpc, VaultRule};
use crate::{previews, vault_ops};
use base64::Engine;
use serde::{Deserialize, Deserializer, Serialize};
use std::time::{Duration, SystemTime};

/// Rendering a large file off-screen can take a while.
const RENDER_TIMEOUT: Duration = Duration::from_secs(20);
const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";
pub const MIN_SCALE: f64 = 0.5;
pub const MAX_SCALE: f64 = 4.0;
/// The largest image taken from a window, as it is sent (base64 for a PNG).
pub const MAX_IMAGE_CHARS: usize = 64 * 1024 * 1024;

/// A number of the wire: a client may send `2` for `2.0`.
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

/// The files a feature draws.
pub struct Pictures {
    /// What one is called in a message: "a drawing".
    pub noun: &'static str,
    /// Their suffixes, lowercase, the longest first; the image is named by what is before it.
    pub suffixes: &'static [&'static str],
    /// The window handler that draws one (`contributes.ipcRequests`).
    pub topic: &'static str,
}

impl Pictures {
    /// `Dir/Arch` of `Dir/Arch.excalidraw.md`; `None` for a file that is not one of these.
    fn stem<'a>(&self, rel: &'a str) -> Option<&'a str> {
        let lower = rel.to_ascii_lowercase();
        let suffix = self.suffixes.iter().find(|s| lower.ends_with(*s))?;
        Some(&rel[..rel.len() - suffix.len()])
    }
}

/// Where the image goes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Destination {
    /// Beside the file, replacing the last image of that name.
    Replace,
    /// Beside the file; an image that is there is never replaced.
    Create,
    /// The previews folder, outside the vault.
    Preview,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Png,
    Svg,
}

impl Format {
    pub fn parse(given: &str) -> Option<Format> {
        [Format::Png, Format::Svg]
            .into_iter()
            .find(|f| f.ext() == given)
    }

    fn ext(self) -> &'static str {
        match self {
            Format::Png => "png",
            Format::Svg => "svg",
        }
    }
}

/// One image command of a feature.
pub struct Render {
    pub name: &'static str,
    pub pictures: &'static Pictures,
    pub to: Destination,
    /// The format of a call that names none.
    pub format: Format,
}

/// The descriptor of an image command of `feature`.
pub const fn descriptor(feature: &'static str) -> CommandDescriptor {
    CommandDescriptor {
        vault: VaultRule::MustBeOpen,
        timeout: RENDER_TIMEOUT,
        feature: Some(feature),
        tools: &[],
    }
}

impl Rpc for Render {
    type Args = RenderArgs;
    type Reply = RenderReply;

    fn name(&self) -> &'static str {
        self.name
    }

    fn call(
        &self,
        call: Call,
        args: RenderArgs,
    ) -> BoxFuture<'static, Result<RenderReply, IpcError>> {
        boxed(render(call, args, self.pictures, self.to, self.format))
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

fn already_exists(rel: &str) -> IpcError {
    IpcError::new(
        ErrorCode::InvalidPath,
        format!("{rel} already exists; move or delete it first"),
    )
}

/// Runs `work` on the blocking pool (it touches the disk).
async fn on_disk<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, IpcError> + Send + 'static,
) -> Result<T, IpcError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| IpcError::new(ErrorCode::Internal, "the write did not finish"))?
}

async fn render(
    call: Call,
    args: RenderArgs,
    pictures: &'static Pictures,
    to: Destination,
    default: Format,
) -> Result<RenderReply, IpcError> {
    let format = match args.format.as_deref() {
        None => default,
        Some(given) => {
            Format::parse(given).ok_or_else(|| IpcError::invalid_args("format is png or svg"))?
        }
    };
    let scale = scale_of(args.scale, format)?;
    let file = call.confine_existing(&args.path, true).await?;
    let stem = pictures
        .stem(&file.rel)
        .ok_or_else(|| IpcError::invalid_args(format!("{} is not {}", file.rel, pictures.noun)))?
        .to_string();
    let root = call.vault()?.root.clone();
    let image = format!("{stem}.{}", format.ext());
    // told before the window draws; the write below is what decides
    let target = match to {
        Destination::Preview => None,
        Destination::Create | Destination::Replace => {
            let (root, rel) = (root.clone(), image.clone());
            let target = on_disk(move || Ok(vault_ops::confine(&root, &rel)?)).await?;
            if to == Destination::Create && target.abs.exists() {
                return Err(already_exists(&image));
            }
            Some(target)
        }
    };
    let answer = call
        .host
        .ask_window(
            &root,
            pictures.topic,
            serde_json::json!({ "path": file.abs.to_string_lossy(), "format": format.ext(), "scale": scale }),
        )
        .await?;
    let path = on_disk(move || {
        let bytes = image_of(&answer, format)?;
        match target {
            None => {
                let name = stem.rsplit('/').next().unwrap_or_default();
                let base = std::env::temp_dir();
                previews::save(&base, name, format.ext(), &bytes, SystemTime::now())
                    .map(|p| p.to_string_lossy().into_owned())
                    .map_err(|_| IpcError::new(ErrorCode::Internal, "could not write the preview"))
            }
            Some(target) => {
                if to == Destination::Replace {
                    vault_ops::write_bytes(&target.abs, &bytes)?;
                } else if !vault_ops::create_bytes(&target.abs, &bytes)? {
                    return Err(already_exists(&image));
                }
                Ok(image)
            }
        }
    })
    .await?;
    Ok(RenderReply { path })
}

/// The image bytes from the window's answer `{ format, data }`: base64 for a PNG, markup for an
/// SVG. Anything that is not what it says it is, is an error rather than a file.
fn image_of(answer: &serde_json::Value, format: Format) -> Result<Vec<u8>, IpcError> {
    let bad = || {
        IpcError::new(
            ErrorCode::Internal,
            "the window did not answer with the image",
        )
    };
    let data = answer
        .get("data")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(bad)?;
    if data.len() > MAX_IMAGE_CHARS {
        return Err(IpcError::new(
            ErrorCode::TooLarge,
            format!(
                "the image is larger than {} MB",
                MAX_IMAGE_CHARS / 1024 / 1024
            ),
        ));
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_image_above_the_bound_is_refused() {
        let mut svg = "<svg>".to_string();
        svg.push_str(&" ".repeat(MAX_IMAGE_CHARS - svg.len()));
        let answer = serde_json::json!({ "data": svg });
        assert!(image_of(&answer, Format::Svg).is_ok());
        svg.push(' ');
        let answer = serde_json::json!({ "data": svg });
        let err = image_of(&answer, Format::Svg).unwrap_err();
        assert_eq!(err.code, ErrorCode::TooLarge);
    }
}
