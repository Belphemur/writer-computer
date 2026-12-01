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
