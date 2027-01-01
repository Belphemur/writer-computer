//! The kept virtual environments of `uv` runs: `<app data>/python/envs/<hash of the requirement
//! set>`. One per set, reused by the next run, bounded in count and size (the least recently used
//! goes first), and rebuilt when its interpreter has gone. A folder is usable only with its
//! `.ready` file, written after the install finished; its modification time is the last use.

use super::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// The cache key of a requirement set: the same set reuses the same environment. `python`: the
/// interpreter a server chose (`toolchain::on_server`), resolved, so an environment built on another
/// one is never used; `None` where uv chooses.
pub fn key(deps: &[String], python: Option<&Path>) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(b"writer-python-env-v1\n");
    for d in deps {
        h.update(d.as_bytes());
        h.update(b"\n");
    }
    if let Some(python) = python {
        h.update(b"python ");
        h.update(python.as_os_str().as_encoded_bytes());
    }
    h.finalize()
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub fn python(dir: &Path) -> PathBuf {
    dir.join("bin").join("python")
}

/// A kept environment is usable when it was finished and its interpreter still resolves (a
/// Python that was upgraded or removed leaves a dangling link, and the environment is rebuilt).
pub fn ready(dir: &Path) -> bool {
    dir.join(".ready").is_file() && python(dir).canonicalize().is_ok()
}

/// Marks the environment as used now.
pub fn touch(dir: &Path) {
    let now = fs::File::options()
        .write(true)
        .open(dir.join(".ready"))
        .and_then(|f| f.set_modified(SystemTime::now()));
    let _ = now;
}

/// Makes room for a finished environment at `dir`: whatever is there (not usable, or it would
/// have been used) is renamed aside and deleted, so the swap that follows cannot fail on it.
pub fn clear_stale(dir: &Path) -> Result<(), Error> {
    if !dir.exists() && dir.symlink_metadata().is_err() {
        return Ok(());
    }
    let aside = dir.with_extension(format!("stale-{}", uuid::Uuid::new_v4().simple()));
    fs::rename(dir, &aside)?;
    let _ = fs::remove_dir_all(&aside);
    Ok(())
}

/// A folder of leftovers of a build that died: `<key>.tmp-<id>` or `<key>.stale-<id>`.
pub fn is_leftover(name: &str) -> bool {
    name.contains(".tmp-") || name.contains(".stale-")
}

fn size(dir: &Path) -> u64 {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => size(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

/// Removes the least recently used environments until at most `max_count` are left and they
/// take at most `max_bytes`; `keep` (the one just built or used) is never removed, nor is one used
/// within `grace`: another process may have just chosen it for a run that has not started yet
/// (the check and the use are not one step across processes; a run that still loses the race
/// fails to start the missing interpreter, and the next call rebuilds).
pub fn trim(envs: &Path, keep: &Path, max_count: usize, max_bytes: u64, grace: Duration) {
    let mut all: Vec<(SystemTime, PathBuf, u64)> = fs::read_dir(envs)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| !is_leftover(&e.file_name().to_string_lossy()))
        .filter_map(|e| {
            let used = fs::metadata(e.path().join(".ready"))
                .ok()?
                .modified()
                .ok()?;
            Some((used, e.path(), size(&e.path())))
        })
        .collect();
    all.sort();
    let mut count = all.len();
    let mut bytes: u64 = all.iter().map(|(_, _, b)| b).sum();
    for (used, dir, b) in all {
        if count <= max_count && bytes <= max_bytes {
            break;
        }
        if dir == keep || used.elapsed().is_ok_and(|age| age < grace) {
            continue;
        }
        if fs::remove_dir_all(&dir).is_ok() {
            count -= 1;
            bytes = bytes.saturating_sub(b);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn made(envs: &Path, name: &str, age_secs: u64, bytes: usize) -> PathBuf {
        let dir = envs.join(name);
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::write(dir.join("blob"), vec![0u8; bytes]).unwrap();
        fs::write(dir.join(".ready"), "").unwrap();
        let f = fs::File::options()
            .write(true)
            .open(dir.join(".ready"))
            .unwrap();
        f.set_modified(SystemTime::now() - Duration::from_secs(age_secs))
            .unwrap();
        dir
    }

    #[test]
    fn the_key_ignores_nothing_it_is_given_and_is_stable() {
        let both = ["numpy".to_string(), "rich".into()];
        let a = key(&both, None);
        assert_eq!(a, key(&both, None));
        assert_ne!(a, key(&["numpy".into()], None));
        assert_eq!(a.len(), 16);
        let on = |python: &str| key(&both, Some(Path::new(python)));
        assert!(on("/a/python3") != a && on("/a/python3") != on("/b/python3"));
    }

    #[test]
    fn the_least_recently_used_environments_go_first_and_the_kept_one_stays() {
        let d = tempfile::tempdir().unwrap();
        let envs = d.path();
        let oldest = made(envs, "a", 300, 10);
        let middle = made(envs, "b", 200, 10);
        let newest = made(envs, "c", 100, 10);
        trim(envs, &newest, 2, u64::MAX, Duration::ZERO);
        assert!(!oldest.exists() && middle.exists() && newest.exists());
        // the size bound: the oldest of the rest goes, but never the one in use
        trim(envs, &middle, usize::MAX, 15, Duration::ZERO);
        assert!(middle.exists() && !newest.exists());
        // leftovers are not environments and are not counted
        fs::create_dir(envs.join("x.tmp-1")).unwrap();
        trim(envs, &middle, 1, u64::MAX, Duration::ZERO);
        assert!(middle.exists() && envs.join("x.tmp-1").exists());
    }

    #[test]
    fn using_an_environment_makes_it_the_newest() {
        let d = tempfile::tempdir().unwrap();
        let a = made(d.path(), "a", 500, 1);
        let b = made(d.path(), "b", 100, 1);
        let c = made(d.path(), "c", 50, 1);
        touch(&a);
        trim(d.path(), &c, 2, u64::MAX, Duration::ZERO);
        assert!(a.exists() && c.exists() && !b.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_interpreter_is_not_ready_and_is_cleared_aside() {
        let d = tempfile::tempdir().unwrap();
        let dir = made(d.path(), "k", 1, 1);
        std::os::unix::fs::symlink("/nonexistent/python", python(&dir)).unwrap();
        assert!(!ready(&dir));
        clear_stale(&dir).unwrap();
        assert!(!dir.exists());
        assert_eq!(fs::read_dir(d.path()).unwrap().count(), 0);
        clear_stale(&dir).unwrap();
    }
}
