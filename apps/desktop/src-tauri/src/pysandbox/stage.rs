//! The folder one run owns, and the vault files it may read. The folder is the only place the
//! script can write; it is made fresh, private to the person, and removed when the run is over
//! (and, for a run that was killed before it could, swept later). The listed vault files are
//! copied into `vault/` inside it, read-only: the script sees a copy at a relative path, never the
//! vault itself, so no vault path or sibling file is reachable and nothing it does reaches a note.

use super::{Error, Limits};
use crate::fs_entry::{self, EntryKind};
use crate::vault_ops;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// One run's folder. Dropping it removes it.
#[derive(Debug)]
pub struct Work {
    pub dir: PathBuf,
}

impl Work {
    /// A new private folder under `runs` (which is made when missing), with `tmp/` and `vault/`
    /// inside. `runs` must be canonical (the sandbox matches real paths).
    pub fn create(runs: &Path) -> Result<Work, Error> {
        fs::create_dir_all(runs).map_err(Error::from)?;
        let dir = runs.join(uuid::Uuid::new_v4().simple().to_string());
        make_private(&dir)?;
        let work = Work { dir };
        for sub in ["tmp", "vault"] {
            make_private(&work.dir.join(sub))?;
        }
        Ok(work)
    }

    pub fn script(&self) -> PathBuf {
        self.dir.join("script.py")
    }

    pub fn vault(&self) -> PathBuf {
        self.dir.join("vault")
    }

    pub fn tmp(&self) -> PathBuf {
        self.dir.join("tmp")
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn make_private(dir: &Path) -> Result<(), Error> {
    fs::create_dir(dir).map_err(Error::from)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(Error::from)?;
    }
    Ok(())
}

/// Removes the entries of `runs` that `only` names and that are older than `max_age`: what a run that was killed
/// before its `Drop` left behind. Errors are not interesting; the next sweep tries again.
pub fn sweep(runs: &Path, max_age: Duration, only: impl Fn(&str) -> bool) {
    let Ok(entries) = fs::read_dir(runs) else {
        return;
    };
    for entry in entries.flatten() {
        if !only(&entry.file_name().to_string_lossy()) {
            continue;
        }
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| SystemTime::now().duration_since(t).ok())
            .is_some_and(|age| age > max_age);
        if old {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// What staging counts against the limits.
struct Budget<'a> {
    limits: &'a Limits,
    bytes: u64,
    files: usize,
}

impl Budget<'_> {
    fn take(&mut self, bytes: u64) -> Result<(), Error> {
        self.bytes += bytes;
        self.files += 1;
        if self.bytes > self.limits.stage_bytes || self.files > self.limits.stage_files {
            return Err(Error::BadFile(format!(
                "the listed files are too large for a run (at most {} MiB and {} files); list fewer",
                self.limits.stage_bytes >> 20,
                self.limits.stage_files
            )));
        }
        Ok(())
    }
}

/// The vault's own rule for what is not a file of the vault (hidden folders, the ignored list,
/// `node_modules`: `code_files::rel_is_visible`) and its secret names; a script never gets either.
fn shared(rel: &Path) -> bool {
    crate::code_files::rel_is_visible(rel)
        && !rel
            .file_name()
            .is_some_and(|n| crate::code_files::is_secret_name(&n.to_string_lossy()))
}

fn copy_file(src: &Path, dst: &Path, budget: &mut Budget) -> Result<(), Error> {
    let len = fs::metadata(src).map_err(Error::from)?.len();
    budget.take(len)?;
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).map_err(Error::from)?;
    }
    fs::copy(src, dst).map_err(Error::from)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dst, fs::Permissions::from_mode(0o444)).map_err(Error::from)?;
    }
    Ok(())
}

/// A folder's files, recursively, as `fs_entry` resolves them (a link that stays inside the vault
/// is followed and copied, one that leaves it, dangles or cycles is skipped); what the vault hides
/// or keeps secret is left out (not an error: a folder is a request for what it plainly holds).
/// `real` is the folder's canonical path, `root` the vault's.
fn copy_dir(
    real: &Path,
    dst: &Path,
    root: &Path,
    budget: &mut Budget,
    seen: &mut HashSet<PathBuf>,
) -> Result<(), Error> {
    // a folder is walked once: links between folders cannot make the walk go round forever
    if !seen.insert(real.to_path_buf()) {
        return Ok(());
    }
    budget.take(0)?;
    let mut entries: Vec<_> = fs::read_dir(real).map_err(Error::from)?.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let Some(found) = fs_entry::resolve_entry(&entry.path(), kind, real, Some(root)) else {
            continue;
        };
        // `resolve_entry` already judged the real path by the visibility policy; what is left is
        // the secret name of the target and the rule on the listed path.
        let visible = found.real.strip_prefix(root).is_ok()
            && !found
                .real
                .file_name()
                .is_some_and(|n| crate::code_files::is_secret_name(&n.to_string_lossy()))
            && real
                .join(entry.file_name())
                .strip_prefix(root)
                .is_ok_and(shared);
        if !visible {
            continue;
        }
        let to = dst.join(entry.file_name());
        match found.kind {
            EntryKind::Dir => copy_dir(&found.real, &to, root, budget, seen)?,
            EntryKind::File => copy_file(&found.real, &to, budget)?,
        }
    }
    Ok(())
}

/// The hash of everything staged under `dir` (`vault/` of a run's folder): each file's relative
/// path and bytes, in sorted order. What an approval is tied to, so a file that changed between two
/// calls is a different call.
pub fn content_digest(dir: &Path) -> Result<String, Error> {
    use sha2::{Digest, Sha256};
    fn walk(dir: &Path, rel: &str, out: &mut Vec<(String, PathBuf)>) -> std::io::Result<()> {
        for e in fs::read_dir(dir)? {
            let e = e?;
            let name = format!("{rel}{}", e.file_name().to_string_lossy());
            if e.file_type()?.is_dir() {
                walk(&e.path(), &format!("{name}/"), out)?;
            } else {
                out.push((name, e.path()));
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    walk(dir, "", &mut files).map_err(Error::from)?;
    files.sort();
    let mut hasher = Sha256::new();
    for (rel, path) in files {
        let bytes = fs::read(&path).map_err(Error::from)?;
        hasher.update(format!("{}:{rel};{}:", rel.len(), bytes.len()).as_bytes());
        hasher.update(&bytes);
    }
    Ok(crate::hash::hex(&hasher.finalize()))
}

/// Copies `inputs` (vault-relative files or folders) from the vault `root` (canonical) into
/// `dest` at the same relative paths; returns those paths. A listed file that is missing, outside
/// the vault, protected (`.obsidian`, `.git`), hidden or secret-named is an error that names it.
pub fn stage(
    root: &Path,
    dest: &Path,
    inputs: &[String],
    limits: &Limits,
) -> Result<Vec<String>, Error> {
    let mut budget = Budget {
        limits,
        bytes: 0,
        files: 0,
    };
    let mut staged = Vec::new();
    for input in inputs {
        let mut seen = HashSet::new();
        let refuse = |why: &str| Error::BadFile(format!("{input}: {why}"));
        let c = vault_ops::confine(root, input).map_err(|e| refuse(&e.to_string()))?;
        if !shared(Path::new(&c.rel)) {
            return Err(refuse(
                "hidden, ignored and secret files are not shared with scripts",
            ));
        }
        let meta = fs::metadata(&c.abs).map_err(|_| refuse("no such file"))?;
        let to = dest.join(&c.rel);
        if meta.is_dir() {
            copy_dir(&c.abs, &to, root, &mut budget, &mut seen)?;
        } else if meta.is_file() {
            copy_file(&c.abs, &to, &mut budget)?;
        } else {
            return Err(refuse("not a file or folder"));
        }
        staged.push(c.rel);
    }
    Ok(staged)
}

/// The digest of what a run would stage from `inputs`, without running it: the files are copied
/// to a scratch folder under the engine's `runs` (`<data dir>/python/runs`, removed after) with the
/// one staging rules ([`stage`]) and hashed ([`content_digest`]). What an approval of a run that
/// reads vault files is tied to, so the bytes it reads are the bytes the user approved. A listed
/// file that cannot be staged is the same error a run would give.
pub fn inputs_digest(
    data_dir: &Path,
    root: &Path,
    inputs: &[String],
    limits: &Limits,
) -> Result<String, Error> {
    let runs = data_dir.join("python").join("runs");
    fs::create_dir_all(&runs).map_err(Error::from)?;
    let work = Work::create(&runs.canonicalize().map_err(Error::from)?)?;
    stage(root, &work.vault(), inputs, limits)?;
    content_digest(&work.vault())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vault() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("data/sub")).unwrap();
        fs::create_dir_all(root.join(".obsidian")).unwrap();
        fs::write(root.join("data/a.csv"), "x,y\n1,2\n").unwrap();
        fs::write(root.join("data/sub/b.txt"), "b").unwrap();
        fs::write(root.join("data/.hidden"), "h").unwrap();
        fs::write(root.join("data/.env"), "SECRET=1").unwrap();
        fs::write(root.join("note.md"), "# n").unwrap();
        fs::write(root.join(".obsidian/app.json"), "{}").unwrap();
        (dir, root)
    }

    fn limits() -> Limits {
        Limits::default()
    }

    #[test]
    fn a_file_and_a_folder_are_copied_read_only_at_their_relative_paths() {
        let (_v, root) = vault();
        let runs = tempfile::tempdir().unwrap();
        let work = Work::create(&runs.path().canonicalize().unwrap()).unwrap();
        let staged = stage(
            &root,
            &work.vault(),
            &["note.md".into(), "data".into()],
            &limits(),
        )
        .unwrap();
        assert_eq!(staged, ["note.md", "data"]);
        assert_eq!(
            fs::read_to_string(work.vault().join("note.md")).unwrap(),
            "# n"
        );
        assert!(work.vault().join("data/a.csv").is_file());
        assert!(work.vault().join("data/sub/b.txt").is_file());
        // hidden files and secrets of a listed folder are left out
        assert!(!work.vault().join("data/.hidden").exists());
        assert!(!work.vault().join("data/.env").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(work.vault().join("note.md"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o222, 0, "copies are read-only");
        }
    }

    #[test]
    fn the_digest_of_inputs_follows_their_bytes_and_names() {
        let (_v, root) = vault();
        let data = tempfile::tempdir().unwrap();
        let one = |files: &[&str]| {
            let files: Vec<String> = files.iter().map(|f| f.to_string()).collect();
            inputs_digest(data.path(), &root, &files, &limits()).unwrap()
        };
        let a = one(&["note.md", "data"]);
        assert_eq!(a, one(&["note.md", "data"]));
        assert_ne!(a, one(&["note.md"]));
        fs::write(root.join("note.md"), "# changed").unwrap();
        assert_ne!(a, one(&["note.md", "data"]));
        assert!(inputs_digest(data.path(), &root, &["../x".into()], &limits()).is_err());
        // the scratch copy is gone
        let left = fs::read_dir(data.path().join("python/runs"))
            .unwrap()
            .count();
        assert_eq!(left, 0);
    }

    #[test]
    fn a_file_outside_the_vault_or_protected_or_secret_is_refused_by_name() {
        let (_v, root) = vault();
        let dest = tempfile::tempdir().unwrap();
        for bad in [
            "../outside.txt",
            "/etc/passwd",
            ".obsidian/app.json",
            "data/.env",
            "data/.hidden",
            "missing.md",
        ] {
            let e = stage(&root, dest.path(), &[bad.into()], &limits()).unwrap_err();
            assert!(matches!(e, Error::BadFile(_)), "{bad}: {e}");
            assert!(e.to_string().contains(bad), "{bad}: {e}");
        }
        assert_eq!(fs::read_dir(dest.path()).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn links_are_followed_inside_the_vault_and_never_out_of_it() {
        let (_v, root) = vault();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("s.txt"), "secret").unwrap();
        std::os::unix::fs::symlink(outside.path().join("s.txt"), root.join("leak.txt")).unwrap();
        std::os::unix::fs::symlink(outside.path().join("s.txt"), root.join("data/leak2.txt"))
            .unwrap();
        // a link inside the vault is a file of the vault
        std::os::unix::fs::symlink(root.join("note.md"), root.join("data/alias.md")).unwrap();
        let dest = tempfile::tempdir().unwrap();
        assert!(stage(&root, dest.path(), &["leak.txt".into()], &limits()).is_err());
        stage(&root, dest.path(), &["data".into()], &limits()).unwrap();
        assert!(!dest.path().join("data/leak2.txt").exists());
        assert_eq!(
            fs::read_to_string(dest.path().join("data/alias.md")).unwrap(),
            "# n"
        );
    }

    #[test]
    fn what_the_vault_ignores_is_not_shared_from_a_folder_and_refused_by_name() {
        let (_v, root) = vault();
        fs::create_dir_all(root.join("data/node_modules/pkg")).unwrap();
        fs::write(root.join("data/node_modules/pkg/i.js"), "x").unwrap();
        let dest = tempfile::tempdir().unwrap();
        stage(&root, dest.path(), &["data".into()], &limits()).unwrap();
        assert!(dest.path().join("data/a.csv").is_file());
        assert!(!dest.path().join("data/node_modules").exists());
        let e = stage(
            &root,
            dest.path(),
            &["data/node_modules/pkg/i.js".into()],
            &limits(),
        );
        assert!(matches!(e, Err(Error::BadFile(_))));
    }

    #[cfg(unix)]
    #[test]
    fn folders_that_link_to_each_other_do_not_loop_the_walk() {
        let (_v, root) = vault();
        fs::create_dir_all(root.join("a")).unwrap();
        fs::create_dir_all(root.join("b")).unwrap();
        std::os::unix::fs::symlink(root.join("b"), root.join("a/to-b")).unwrap();
        std::os::unix::fs::symlink(root.join("a"), root.join("b/to-a")).unwrap();
        let dest = tempfile::tempdir().unwrap();
        let t = std::time::Instant::now();
        stage(&root, dest.path(), &["a".into(), "b".into()], &limits()).unwrap();
        assert!(t.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn the_size_and_count_limits_stop_staging() {
        let (_v, root) = vault();
        let dest = tempfile::tempdir().unwrap();
        let small = Limits {
            stage_bytes: 4,
            ..Limits::default()
        };
        let e = stage(&root, dest.path(), &["data".into()], &small).unwrap_err();
        assert!(e.to_string().contains("too large"), "{e}");
        let few = Limits {
            stage_files: 1,
            ..Limits::default()
        };
        assert!(stage(&root, dest.path(), &["data".into()], &few).is_err());
    }

    #[test]
    fn the_work_folder_is_private_and_goes_away_with_its_owner() {
        let runs = tempfile::tempdir().unwrap();
        let runs = runs.path().canonicalize().unwrap();
        let dir = {
            let work = Work::create(&runs).unwrap();
            fs::write(work.script(), "print(1)").unwrap();
            assert!(work.tmp().is_dir() && work.vault().is_dir());
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = fs::metadata(&work.dir).unwrap().permissions().mode();
                assert_eq!(mode & 0o077, 0);
            }
            work.dir.clone()
        };
        assert!(!dir.exists());
    }

    #[test]
    fn the_sweep_removes_only_old_folders() {
        let runs = tempfile::tempdir().unwrap();
        let runs = runs.path().canonicalize().unwrap();
        fs::create_dir(runs.join("fresh")).unwrap();
        sweep(&runs, Duration::from_secs(3600), |_| true);
        assert!(runs.join("fresh").exists());
        std::thread::sleep(Duration::from_millis(30));
        sweep(&runs, Duration::from_millis(1), |_| true);
        assert!(!runs.join("fresh").exists());
    }
}
