//! Which program runs the script: `uv` when it is there (a cached virtual environment with the
//! script's dependencies installed first, see `run.rs`), else `python3` with the standard library
//! only. The setting `agent.python.binary` names one of them and wins. Nothing is installed here
//! or anywhere: a missing tool is an error that says how the person installs it.

use super::Error;
use std::path::{Path, PathBuf};

/// The two ways to run a script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Toolchain {
    /// `uv`: makes the environment (`uv venv`, `uv pip install`), the run itself uses its Python.
    Uv(PathBuf),
    /// A bare interpreter: standard library only.
    Python(PathBuf),
}

/// The program `binary` names, by its file name: `uv` or `python*`.
fn named(binary: &Path) -> Result<Toolchain, Error> {
    let bad = |why: &str| Error::BadBinary(format!("{}: {why}", binary.display()));
    if !binary.is_file() {
        return Err(bad("no such file"));
    }
    let stem = binary
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if stem == "uv" {
        Ok(Toolchain::Uv(binary.to_path_buf()))
    } else if stem.starts_with("python") {
        Ok(Toolchain::Python(binary.to_path_buf()))
    } else {
        Err(bad("expected uv or python (a file named uv or python3)"))
    }
}

/// The toolchain for a run: the setting, else `uv`, else `python3` (`find` looks a program up the
/// way `plugin_env::which` does). `needs_deps`: the run asks for packages, which only uv installs.
pub fn select(
    binary: Option<&Path>,
    find: &dyn Fn(&str) -> Option<PathBuf>,
    needs_deps: bool,
) -> Result<Toolchain, Error> {
    let chosen = match binary {
        Some(b) => named(b)?,
        None => match (find("uv"), find("python3")) {
            (Some(uv), _) => Toolchain::Uv(uv),
            (None, Some(py)) => Toolchain::Python(py),
            (None, None) => return Err(Error::NoRuntime),
        },
    };
    match chosen {
        Toolchain::Python(_) if needs_deps => Err(Error::NeedsUv),
        t => Ok(t),
    }
}

/// The interpreter of a run on a staged root (ADR 2026-12-16): python itself, never through uv,
/// whose environment step (even for no packages) can take `Limits::install_timeout` that the
/// caller's one budget (`app_run::worst_case` of the timeout) does not hold. The setting when it
/// names a python; a setting that names `uv` or no usable file is the error that says so, never
/// replaced by another python; with no setting, `python3` found.
pub fn staged(
    binary: Option<&Path>,
    find: &dyn Fn(&str) -> Option<PathBuf>,
) -> Result<PathBuf, Error> {
    match binary.map(named) {
        Some(Ok(Toolchain::Python(p))) => Ok(p),
        Some(Ok(Toolchain::Uv(uv))) => Err(Error::BadBinary(format!(
            "{}: a script on a skill's copy runs on python itself, not through uv: set agent.python.binary to a python, or clear it",
            uv.display()
        ))),
        Some(Err(e)) => Err(e),
        None => find("python3").ok_or(Error::NoRuntime),
    }
}

/// The interpreter of every run on a server: the python the setting names, else the `python3` the
/// server's own lookup finds. The server names it to uv, which would otherwise take the first one it
/// sees, and a script with no packages runs on it as it is.
pub fn on_server(
    binary: Option<&Path>,
    find: &dyn Fn(&str) -> Option<PathBuf>,
) -> Result<PathBuf, Error> {
    match binary.map(named).transpose()? {
        Some(Toolchain::Python(python)) => Ok(python),
        Some(Toolchain::Uv(_)) | None => find("python3").ok_or(Error::NoRuntime),
    }
}

/// Does `python` start and end well (`python -I -c pass`, nothing of the environment, a short
/// bound)? A found file is not a usable interpreter: macOS's `/usr/bin/python3` is a shim that,
/// without the developer tools, opens an install dialog and fails, so it is not started then (its
/// developer directory is read from the `xcode-select` link, the way `git/repo.rs` does). A python
/// that ran is not asked again in this process; one that did not is (it may be installed since).
pub fn interpreter_runs(python: &Path, spawner: Option<&crate::features::scope::Spawner>) -> bool {
    use std::collections::HashSet;
    use std::sync::{Mutex, OnceLock};
    static RAN: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    let ran = RAN.get_or_init(Default::default);
    if ran.lock().is_ok_and(|r| r.contains(python)) {
        return true;
    }
    if cfg!(target_os = "macos") && python == Path::new("/usr/bin/python3") && !developer_python() {
        return false;
    }
    let detached;
    let spawner = match spawner {
        Some(s) => s,
        None => {
            detached = crate::features::scope::Spawner::detached();
            &detached
        }
    };
    let mut cmd = spawner.command(python);
    // the one cleaning of a child's environment, then none of it: the check needs no variable
    crate::host_env::apply(&mut cmd);
    cmd.args(["-I", "-c", "pass"])
        .env_clear()
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let opts = crate::process_run::RunOptions::new(std::time::Duration::from_secs(10));
    let ok = crate::process_run::run(spawner, cmd, &opts).is_ok_and(|out| out.ok());
    if ok {
        if let Ok(mut r) = ran.lock() {
            r.insert(python.to_path_buf());
        }
    }
    ok
}

/// The folder that holds an interpreter's files: `<prefix>/bin/python` gives `<prefix>`, through
/// symlinks (a virtual environment's `python` points at the real one). A run may read all of it,
/// so a prefix that is, or holds, the home folder (`HOME` of `env`, else this process's), the
/// vault, Writer's data or `/` (a `python3` dropped straight into a home folder) is refused: the
/// sandbox would open them. The one rule, for a run and for whether `code` is offered.
pub fn prefix(
    python: &Path,
    env: &[(String, String)],
    vault: Option<&Path>,
    data_dir: &Path,
) -> Result<PathBuf, Error> {
    let real = python.canonicalize().map_err(Error::from)?;
    let root = real
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .ok_or_else(|| Error::BadBinary(format!("{} has no prefix folder", python.display())))?;
    let home = env
        .iter()
        .find(|(k, _)| k == "HOME")
        .map(|(_, v)| PathBuf::from(v))
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .and_then(|h| h.canonicalize().ok());
    let guarded = [
        home,
        vault.and_then(|v| v.canonicalize().ok()),
        data_dir.canonicalize().ok(),
    ];
    let opens = |p: &Path| p.starts_with(&root);
    if root.parent().is_none() || guarded.iter().flatten().any(|p| opens(p)) {
        return Err(Error::BadBinary(format!(
            "{}: its folder ({}) would give scripts your home folder, vault or Writer's data; use an interpreter installed in its own folder (a venv, Homebrew, /usr/bin)",
            python.display(),
            root.display()
        )));
    }
    Ok(root)
}

/// Is there a python behind macOS's `/usr/bin/python3` shim: the selected developer directory's
/// (`/var/db/xcode_select_link`), else the Command Line Tools'.
fn developer_python() -> bool {
    let developer = std::fs::read_link("/var/db/xcode_select_link")
        .unwrap_or_else(|_| PathBuf::from("/Library/Developer/CommandLineTools"));
    developer.join("usr/bin/python3").is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finder(have: &'static [&'static str]) -> impl Fn(&str) -> Option<PathBuf> {
        move |n| {
            have.contains(&n)
                .then(|| PathBuf::from(format!("/bin/{n}")))
        }
    }

    #[test]
    fn uv_wins_over_python_and_python_is_the_fallback() {
        let t = select(None, &finder(&["uv", "python3"]), true).unwrap();
        assert_eq!(t, Toolchain::Uv("/bin/uv".into()));
        let t = select(None, &finder(&["python3"]), false).unwrap();
        assert_eq!(t, Toolchain::Python("/bin/python3".into()));
    }

    #[test]
    fn dependencies_without_uv_say_so_and_neither_tool_says_how_to_install() {
        let e = select(None, &finder(&["python3"]), true).unwrap_err();
        assert!(matches!(e, Error::NeedsUv));
        assert!(e.to_string().contains("brew install uv"), "{e}");
        let e = select(None, &finder(&[]), false).unwrap_err();
        assert!(matches!(e, Error::NoRuntime));
        let text = e.to_string();
        assert!(text.contains("astral.sh/uv/install.sh") && text.contains("Python 3"));
    }

    #[test]
    fn the_setting_picks_by_file_name_and_must_exist() {
        let dir = tempfile::tempdir().unwrap();
        let make = |n: &str| {
            let p = dir.path().join(n);
            std::fs::write(&p, "").unwrap();
            p
        };
        let none = finder(&[]);
        let uv = make("uv");
        assert_eq!(select(Some(&uv), &none, true).unwrap(), Toolchain::Uv(uv));
        let py = make("python3.12");
        assert_eq!(
            select(Some(&py), &none, false).unwrap(),
            Toolchain::Python(py.clone())
        );
        assert!(matches!(
            select(Some(&py), &none, true),
            Err(Error::NeedsUv)
        ));
        let other = make("ruby");
        assert!(matches!(
            select(Some(&other), &none, false),
            Err(Error::BadBinary(_))
        ));
        let gone = dir.path().join("nope");
        assert!(matches!(
            select(Some(&gone), &none, false),
            Err(Error::BadBinary(_))
        ));
    }
}
