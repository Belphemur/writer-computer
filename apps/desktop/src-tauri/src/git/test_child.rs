//! Hermetic child processes for tests that compare gix with the real `git`.
//!
//! gix reads the process environment (`HOME`, `XDG_CONFIG_HOME`, `GIT_CONFIG_*`) and the tests of
//! a binary run in parallel threads, so a test never changes its own environment: it re-runs this
//! test binary on one `#[test]` (the "child") with a cleared environment and reads what the child
//! prints. The child test returns at once unless [`arg`] is set, so a plain run does nothing.
//!
//! The child's environment is a temporary `HOME` and `XDG_CONFIG_HOME`, `GIT_CONFIG_NOSYSTEM=1`,
//! `GIT_CONFIG_GLOBAL` on its own copy of [`GLOBAL_CONFIG`] and only `PATH` from the parent: the user's git
//! config is never read. `env` overrides any of these; an empty value removes the variable (a test
//! that wants git's own `~/.gitconfig` and XDG lookup).

use std::path::Path;
use std::process::Command;

/// The global git configuration of a test that wants none of the user's: nothing in it but no
/// automatic maintenance.
pub(crate) const GLOBAL_CONFIG: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/src/git/fixtures/test.gitconfig"
);

const ARG: &str = "WRITER_TEST_CHILD_ARG";

/// The argument [`in_child`] passed, `None` in a plain test run (the child test returns then).
pub(crate) fn arg() -> Option<String> {
    std::env::var(ARG).ok()
}

/// The environment of a hermetic process rooted in `home`, `overrides` applied last.
pub(crate) fn env(home: &Path, overrides: &[(&str, String)]) -> Vec<(String, String)> {
    let global = home.join("global.gitconfig");
    if !global.exists() {
        std::fs::copy(GLOBAL_CONFIG, &global).unwrap();
    }
    let mut env: Vec<(String, String)> = vec![
        ("HOME".into(), home.display().to_string()),
        (
            "XDG_CONFIG_HOME".into(),
            home.join("xdg").display().to_string(),
        ),
        ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
        ("GIT_CONFIG_GLOBAL".into(), global.display().to_string()),
    ];
    for (key, value) in overrides {
        env.retain(|(k, _)| k != key);
        if !value.is_empty() {
            env.push(((*key).to_string(), value.clone()));
        }
    }
    env
}

/// Runs test `test` (its full path, `git::tests::identity_child`) of this binary in a hermetic
/// process with `arg` as [`arg`] and returns its stdout.
pub(crate) fn in_child(test: &str, overrides: &[(&str, String)], arg: &str) -> String {
    let home = tempfile::tempdir().unwrap();
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .envs(env(home.path(), overrides))
        .env(ARG, arg)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// The installed `git` in `dir` under the same hermetic environment (the reference side of a
/// parity test), its stdout; panics when it fails.
pub(crate) fn git(env: &[(String, String)], dir: &Path, args: &[&str]) -> String {
    let out = crate::test_script::git()
        .args(args)
        .current_dir(dir)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .envs(env.iter().map(|(k, v)| (k, v)))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

pub(crate) fn have_git() -> bool {
    crate::test_script::installed("git")
}
