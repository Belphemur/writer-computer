//! Where a feature's `preview` command puts its image (a drawing's, a chart's; `ipc::render`): a
//! `writer-previews/` folder in the OS temp directory, outside every vault, readable by the user
//! alone (`0700`, files `0600`). A preview is a look at the file, not a file of the user's, so it
//! never lands in the vault and old ones are swept on the next preview. Tauri-free; the base
//! directory is a parameter so tests never touch the real temp folder.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

pub const FOLDER: &str = "writer-previews";
/// A preview older than this is deleted by the next one.
pub const KEEP: Duration = Duration::from_secs(60 * 60);

/// The user the previews are for (`None` where files have no such owner).
fn me() -> Option<u32> {
    #[cfg(unix)]
    // SAFETY: `geteuid` has no preconditions.
    return Some(unsafe { libc::geteuid() });
    #[cfg(not(unix))]
    None
}

/// The previews folder, made when missing. In a temp folder every user shares, another one can make
/// it first and read or swap what lands there: only a plain folder of `owner`'s is used.
fn private_dir(base: &Path, owner: Option<u32>) -> std::io::Result<PathBuf> {
    let dir = base.join(FOLDER);
    if std::fs::symlink_metadata(&dir).is_err() {
        let mut b = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
        b.create(&dir)?;
    }
    let meta = std::fs::symlink_metadata(&dir)?;
    if !meta.is_dir() {
        return Err(std::io::Error::other(
            "the previews folder is not a plain folder",
        ));
    }
    #[cfg(not(unix))]
    let _ = owner;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if owner != Some(meta.uid()) {
            return Err(std::io::Error::other(
                "the previews folder belongs to another user",
            ));
        }
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(dir)
}

/// Delete the files of `dir` last written more than [`KEEP`] before `now`.
fn sweep(dir: &Path, now: SystemTime) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let old = e
            .metadata()
            .ok()
            .filter(|m| m.is_file())
            .and_then(|m| m.modified().ok())
            .is_some_and(|t| now.duration_since(t).is_ok_and(|age| age > KEEP));
        if old {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// A name that is safe in any folder: the file's stem reduced to a short, plain label.
fn label(stem: &str) -> String {
    let plain: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .take(32)
        .collect();
    if plain.is_empty() {
        "preview".into()
    } else {
        plain
    }
}

/// Write `bytes` as a new preview file under `base`/writer-previews and return its absolute path.
pub fn save(
    base: &Path,
    stem: &str,
    ext: &str,
    bytes: &[u8],
    now: SystemTime,
) -> std::io::Result<PathBuf> {
    let dir = private_dir(base, me())?;
    sweep(&dir, now);
    let id = uuid::Uuid::new_v4().simple().to_string();
    let path = dir.join(format!("{}-{}.{ext}", label(stem), &id[..8]));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    opts.open(&path)?.write_all(bytes)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn previews_are_private_and_old_ones_are_swept() {
        let base = TempDir::new().unwrap();
        let now = SystemTime::now();
        let first = save(base.path(), "My note/odd name", "png", b"a", now).unwrap();
        let name = first.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            name.starts_with("My-note-odd-name-") && name.ends_with(".png"),
            "{name}"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(first.parent().unwrap()), 0o700);
            assert_eq!(mode(&first), 0o600);
        }
        // a later preview, past the keep time, sweeps the first
        let later = now + KEEP + Duration::from_secs(60);
        // the file's mtime is real "now", so age it by asking from the future
        let second = save(base.path(), "x", "png", b"b", later).unwrap();
        assert!(!first.exists() && second.exists());
        // a symlink in the place of the folder is refused
        #[cfg(unix)]
        {
            let other = TempDir::new().unwrap();
            let b2 = TempDir::new().unwrap();
            std::os::unix::fs::symlink(other.path(), b2.path().join(FOLDER)).unwrap();
            assert!(save(b2.path(), "x", "png", b"c", now).is_err());
        }
    }

    /// A folder another user made first in a shared temp folder is refused as it is.
    #[cfg(unix)]
    #[test]
    fn a_previews_folder_of_another_user_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let base = TempDir::new().unwrap();
        let dir = base.path().join(FOLDER);
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let another = me().map(|uid| uid + 1);
        let err = private_dir(base.path(), another).unwrap_err();
        assert!(err.to_string().contains("another user"), "{err}");
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755, "it is not touched");
        assert_eq!(private_dir(base.path(), me()).unwrap(), dir);
    }
}
