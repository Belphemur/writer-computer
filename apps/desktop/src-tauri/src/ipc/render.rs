//! The image commands of the features whose files are drawn by the window: a drawing's or a chart's
//! `export` and `preview`. One [`Render`] is one socket command; a feature declares what its files
//! are ([`Pictures`]), where the image goes ([`Destination`]) and the format it starts from, and
//! everything else is here: the arguments and their bounds, the path's confinement, asking the
//! window (the feature's one web handler, `Pictures::topic`), checking that the answer starts as a
//! file of its format does, and the write.
//!
//! The window hands the image to this half, not to the CLI, which is answered with one path only:
//! vault-relative beside the file, absolute in the previews folder (`crate::previews`). Neither a
//! path nor contents are ever logged. The CLI half is `cli::cmd_render`.

use super::{boxed, BoxFuture, Call, CommandDescriptor, ErrorCode, IpcError, Rpc, VaultRule};
use crate::{previews, vault_ops, vault_writes};
use base64::Engine;
use serde::{Deserialize, Deserializer, Serialize};
use std::path::{Path, PathBuf};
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
    /// Replace the image that is there ([`Destination::Create`] alone).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub overwrite: bool,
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
    /// Beside the file; an image that is there is replaced only when the call says `overwrite`.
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
#[derive(Clone, Copy)]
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
        boxed(render(call, args, *self))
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
        format!("{rel} already exists; pass overwrite to replace it"),
    )
}

/// Where the image `rel` of the vault goes. A link at that name is refused, wherever it leads: a
/// note is saved through its link, but an image written over the file behind one would replace
/// something that is not that image.
fn target_of(root: &Path, rel: &str) -> Result<PathBuf, IpcError> {
    let abs = vault_ops::confine(root, rel)?.abs;
    // asked of the name as given: `abs` is what the link leads to
    if std::fs::symlink_metadata(root.join(rel)).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(IpcError::new(
            ErrorCode::InvalidPath,
            format!("{rel} is a link, which an image is never written through"),
        ));
    }
    Ok(abs)
}

/// Runs `work` on the blocking pool (it touches the disk).
async fn on_disk<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, IpcError> + Send + 'static,
) -> Result<T, IpcError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| IpcError::new(ErrorCode::Internal, "the write did not finish"))?
}

async fn render(call: Call, args: RenderArgs, command: Render) -> Result<RenderReply, IpcError> {
    let pictures = command.pictures;
    let format = match args.format.as_deref() {
        None => command.format,
        Some(given) => {
            Format::parse(given).ok_or_else(|| IpcError::invalid_args("format is png or svg"))?
        }
    };
    let scale = scale_of(args.scale, format)?;
    let to = match (command.to, args.overwrite) {
        (to, false) => to,
        (Destination::Create, true) => Destination::Replace,
        _ => return Err(IpcError::invalid_args("this command takes no overwrite")),
    };
    let file = call.confine_existing(&args.path, true).await?;
    let stem = pictures
        .stem(&file.rel)
        .ok_or_else(|| IpcError::invalid_args(format!("{} is not {}", file.rel, pictures.noun)))?
        .to_string();
    let root = call.vault()?.root.clone();
    let image = format!("{stem}.{}", format.ext());
    // told before the window draws; what decides is asked again right before the write
    let target = match to {
        Destination::Preview => None,
        Destination::Create | Destination::Replace => {
            let (root, rel) = (root.clone(), image.clone());
            let target = on_disk(move || target_of(&root, &rel)).await?;
            if to == Destination::Create && target.exists() {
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
    let wanted = call.wanted.clone();
    let chat = call.in_app_chat();
    let path = on_disk(move || {
        let bytes = image_of(&answer, format)?;
        // the drawing took a while: a folder of the path may be a link by now, or gone
        if let Some(target) = &target {
            if target_of(&root, &image)? != *target {
                return Err(IpcError::new(
                    ErrorCode::InvalidPath,
                    format!("{image} moved while it was drawn"),
                ));
            }
        }
        if !wanted.still() {
            return Err(IpcError::new(ErrorCode::Timeout, "nobody waits for it"));
        }
        let Some(target) = target else {
            let name = stem.rsplit('/').next().unwrap_or_default();
            let base = std::env::temp_dir();
            return previews::save(&base, name, format.ext(), &bytes, SystemTime::now())
                .map(|p| p.to_string_lossy().into_owned())
                .map_err(|_| IpcError::new(ErrorCode::Internal, "could not write the preview"));
        };
        let write = || {
            if to == Destination::Replace {
                // `target` has no link in it: one that appears now is replaced, not followed
                vault_ops::write_bytes(&target, &bytes).map(|()| true)
            } else {
                vault_ops::create_bytes_in_place(&target, &bytes)
            }
        };
        let written = match chat {
            Some(chat) => vault_writes::reported(
                &root,
                move |rels| {
                    chat.note_vault_writes(rels);
                },
                write,
            ),
            None => write(),
        };
        written?
            .then_some(image.clone())
            .ok_or_else(|| already_exists(&image))
    })
    .await?;
    Ok(RenderReply { path })
}

/// The image bytes from the window's answer `{ format, data }`: base64 for a PNG, markup for an
/// SVG. One that does not start as a file of its format does is an error rather than a file; the rest
/// of it is not read.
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
    use crate::ipc::{render_testkit, Adapted, IpcCommand};
    use serde_json::{json, Value};
    use tempfile::TempDir;

    static PICTURES: Pictures = Pictures {
        noun: "a picture",
        suffixes: &[".pic"],
        topic: "pics:render",
    };

    const fn picture(name: &'static str, to: Destination, timeout: Duration) -> Adapted<Render> {
        let mut descriptor = descriptor("pics");
        descriptor.timeout = timeout;
        let render = Render {
            name,
            pictures: &PICTURES,
            to,
            format: Format::Svg,
        };
        Adapted::new(render, descriptor)
    }

    static CREATE: Adapted<Render> = picture("create", Destination::Create, RENDER_TIMEOUT);
    static REPLACE: Adapted<Render> = picture("replace", Destination::Replace, RENDER_TIMEOUT);
    static PREVIEW: Adapted<Render> = picture("preview", Destination::Preview, RENDER_TIMEOUT);
    static COMMANDS: &[IpcCommand] = &[
        IpcCommand { endpoint: &CREATE },
        IpcCommand { endpoint: &REPLACE },
        IpcCommand { endpoint: &PREVIEW },
    ];

    const SVG: &str = "<svg>new</svg>";

    /// A vault with the picture `Pics/A.pic`, and a folder outside it.
    fn vault() -> (TempDir, TempDir) {
        let (vault, outside) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        std::fs::create_dir(vault.path().join("Pics")).unwrap();
        std::fs::write(vault.path().join("Pics/A.pic"), "x").unwrap();
        (vault, outside)
    }

    fn draw(
        vault: &TempDir,
        name: &str,
        args: Value,
        meanwhile: impl Fn() + Send + Sync + 'static,
    ) -> Result<Value, IpcError> {
        let answer = json!({ "data": SVG });
        let root = vault.path();
        render_testkit::run_while(COMMANDS, name, "pics:render", root, answer, args, meanwhile).0
    }

    /// The commands that write in the vault, each as it creates and as it replaces.
    fn writing() -> [(&'static str, Value); 3] {
        [
            ("create", json!({"path": "Pics/A.pic"})),
            ("create", json!({"path": "Pics/A.pic", "overwrite": true})),
            ("replace", json!({"path": "Pics/A.pic"})),
        ]
    }

    #[test]
    fn an_image_that_is_there_is_replaced_only_when_the_call_says_so() {
        let (v, _) = vault();
        let image = v.path().join("Pics/A.svg");
        std::fs::write(&image, "mine").unwrap();
        let err = draw(&v, "create", json!({"path": "Pics/A.pic"}), || {}).unwrap_err();
        assert_eq!(
            err.message,
            "Pics/A.svg already exists; pass overwrite to replace it"
        );
        assert_eq!(std::fs::read_to_string(&image).unwrap(), "mine");
        let args = json!({"path": "Pics/A.pic", "overwrite": true});
        let out = draw(&v, "create", args.clone(), || {}).unwrap();
        assert_eq!(out, json!({"path": "Pics/A.svg"}));
        assert_eq!(std::fs::read_to_string(&image).unwrap(), SVG);
        // the others have nothing to replace, or always do
        for name in ["replace", "preview"] {
            let err = draw(&v, name, args.clone(), || {}).unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidArgs, "{name}");
        }
    }

    /// An app of the version before knows no `overwrite`: a call without it still reaches it.
    #[test]
    fn a_call_without_overwrite_does_not_name_it() {
        let args = RenderArgs {
            path: "A.pic".into(),
            format: None,
            scale: None,
            overwrite: false,
        };
        assert!(serde_json::to_value(args)
            .unwrap()
            .get("overwrite")
            .is_none());
    }

    /// A link that was there, or that appears while the window draws, never takes the image out of
    /// the vault, whether it leads to a file or nowhere.
    #[cfg(unix)]
    #[test]
    fn an_image_is_never_written_through_a_link_out_of_the_vault() {
        use std::os::unix::fs::symlink;
        for (name, args) in writing() {
            for (there, before) in [(true, true), (true, false), (false, true), (false, false)] {
                let (v, outside) = vault();
                let theirs = outside.path().join("theirs.svg");
                if there {
                    std::fs::write(&theirs, "theirs").unwrap();
                }
                let (to, link) = (theirs.clone(), v.path().join("Pics/A.svg"));
                let plant = move || symlink(&to, &link).unwrap();
                let out = if before {
                    plant();
                    draw(&v, name, args.clone(), || {})
                } else {
                    draw(&v, name, args.clone(), plant)
                };
                let case = format!("{name} {args} there={there} before={before}");
                assert!(out.is_err(), "{case}");
                let now = std::fs::read_to_string(&theirs).ok();
                assert_eq!(now.as_deref(), there.then_some("theirs"), "{case}");
            }
        }
    }

    /// The link stays in the vault, where its confinement has nothing against it: the file behind it
    /// is not the image, `overwrite` or not.
    #[cfg(unix)]
    #[test]
    fn an_image_is_never_written_over_the_file_behind_a_link_in_the_vault() {
        for (name, args) in writing() {
            for before in [true, false] {
                let (v, _) = vault();
                let note = v.path().join("Note.md");
                std::fs::write(&note, "mine").unwrap();
                let (to, link) = (note.clone(), v.path().join("Pics/A.svg"));
                let plant = move || std::os::unix::fs::symlink(&to, &link).unwrap();
                let out = if before {
                    plant();
                    draw(&v, name, args.clone(), || {})
                } else {
                    draw(&v, name, args.clone(), plant)
                };
                let case = format!("{name} {args} before={before}");
                let err = out.expect_err(&case);
                assert_eq!(
                    err.message, "Pics/A.svg is a link, which an image is never written through",
                    "{case}"
                );
                assert_eq!(std::fs::read_to_string(&note).unwrap(), "mine", "{case}");
                let leaf = std::fs::symlink_metadata(v.path().join("Pics/A.svg")).unwrap();
                assert!(leaf.file_type().is_symlink(), "{case}");
            }
        }
    }

    /// The folder of the picture becomes a link while the window draws: out of the vault, or to
    /// another folder of it.
    #[cfg(unix)]
    #[test]
    fn a_folder_that_becomes_a_link_while_the_window_draws_takes_no_image() {
        for (name, args) in writing() {
            for inside in [true, false] {
                let (v, outside) = vault();
                let root = v.path().to_path_buf();
                let other = if inside {
                    root.join("Other")
                } else {
                    outside.path().to_path_buf()
                };
                std::fs::create_dir_all(&other).unwrap();
                let to = other.clone();
                let swap = move || {
                    std::fs::rename(root.join("Pics"), root.join("Old")).unwrap();
                    std::os::unix::fs::symlink(&to, root.join("Pics")).unwrap();
                };
                let out = draw(&v, name, args.clone(), swap);
                assert!(out.is_err(), "{name} {args} inside={inside}");
                assert_eq!(std::fs::read_dir(&other).unwrap().count(), 0, "{name}");
            }
        }
    }

    #[test]
    fn a_folder_renamed_while_the_window_draws_is_not_made_again() {
        for (name, args) in writing() {
            let (v, _) = vault();
            let root = v.path().to_path_buf();
            let rename = move || std::fs::rename(root.join("Pics"), root.join("Moved")).unwrap();
            assert!(draw(&v, name, args.clone(), rename).is_err(), "{name}");
            assert!(!v.path().join("Pics").exists(), "{name} {args}");
        }
    }

    /// The caller was told "the command took too long": the image never shows up after that.
    #[test]
    fn an_image_that_comes_after_the_deadline_is_not_written() {
        const DEADLINE: Duration = Duration::from_millis(100);
        static LATE: Adapted<Render> = picture("late", Destination::Create, DEADLINE);
        static LATE_COMMANDS: &[IpcCommand] = &[IpcCommand { endpoint: &LATE }];
        let (v, _) = vault();
        let err = render_testkit::run_late(
            LATE_COMMANDS,
            "pics:render",
            v.path(),
            json!({ "data": SVG }),
            json!({"path": "Pics/A.pic"}),
            DEADLINE * 4,
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Timeout);
        assert!(!v.path().join("Pics/A.svg").exists());
    }

    #[test]
    fn an_image_above_the_bound_is_refused() {
        let mut svg = "<svg>".to_string();
        svg.push_str(&" ".repeat(MAX_IMAGE_CHARS - svg.len()));
        let answer = json!({ "data": svg });
        assert!(image_of(&answer, Format::Svg).is_ok());
        svg.push(' ');
        let answer = json!({ "data": svg });
        let err = image_of(&answer, Format::Svg).unwrap_err();
        assert_eq!(err.code, ErrorCode::TooLarge);
    }
}
