//! Implementation of the standalone `writer` shell launcher.
//!
//! The CLI itself is kept dependency-free: argv parsing is hand-rolled and
//! launch behavior is abstracted behind [`Launcher`] so tests can inject a
//! fake without spawning the real desktop app.

use crate::open_target::{self, PendingOpenPayload};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// Exit code constants. Keep in sync with the spec.
const EXIT_SUCCESS: u8 = 0;
const EXIT_USAGE: u8 = 2;
const EXIT_RUNTIME: u8 = 3;

pub const USAGE: &str = "\
Usage: writer [PATH]
       writer [vault=<name|id|path>] <command> [param=value ...] [flag ...]
       writer serve --vault <path> --data-dir <dir> [--listen <addr:port>]

Open a folder or markdown file in the Writer desktop app, run a vault
command (files, read, search, base:query, ...; see `writer help`), or run
Writer as a headless host (`writer serve --help`).

Arguments:
  PATH              Directory or .md/.markdown file to open. If omitted,
                    Writer launches with no target.

Options:
  -h, --help        Print this help and exit.
  -V, --version     Print version and exit.

Environment:
  WRITER_APP_PATH   Override the path to the Writer bundle (macOS) or
                    binary (Linux/Windows). Useful for development builds.
";

/// Version embedded at compile time from the Cargo package.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// What the parser pulled out of argv.
#[derive(Debug, PartialEq, Eq)]
enum ParsedArgs {
    Help,
    Version,
    Open { path: Option<PathBuf> },
}

#[derive(Debug, PartialEq, Eq)]
enum ParseError {
    UnknownFlag(String),
    TooManyArgs,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownFlag(flag) => write!(f, "unknown option: {flag}"),
            Self::TooManyArgs => write!(f, "expected at most one path argument"),
        }
    }
}

fn parse_args(argv: &[OsString]) -> Result<ParsedArgs, ParseError> {
    // argv[0] is the program name.
    let mut positional: Option<PathBuf> = None;

    for arg in argv.iter().skip(1) {
        if let Some(flag) = arg.to_str() {
            match flag {
                "--help" | "-h" => return Ok(ParsedArgs::Help),
                "--version" | "-V" => return Ok(ParsedArgs::Version),
                _ if flag.starts_with('-') => {
                    return Err(ParseError::UnknownFlag(flag.to_string()));
                }
                _ => {}
            }
        }

        if positional.is_some() {
            return Err(ParseError::TooManyArgs);
        }
        positional = Some(PathBuf::from(arg));
    }

    Ok(ParsedArgs::Open { path: positional })
}

/// Resolve a user-supplied path against `cwd`. Relative paths and `.` / `..`
/// are normalized so the canonical form handed to the app is stable
/// regardless of where the shell was when invoking the CLI.
fn resolve_input_path(input: &Path, cwd: &Path) -> PathBuf {
    if input.is_absolute() {
        input.to_path_buf()
    } else {
        cwd.join(input)
    }
}

/// Trait boundary between the CLI's decision logic and the actual process
/// spawn. Lets tests observe the exact path that would be handed to the app
/// without requiring Writer to be installed.
pub trait Launcher {
    /// Launch the Writer app. `target` is `None` for the no-arg case.
    fn launch(&self, target: Option<&Path>) -> Result<(), LaunchError>;
}

#[derive(Debug)]
pub enum LaunchError {
    AppNotFound(String),
    Io(std::io::Error),
}

impl std::fmt::Display for LaunchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AppNotFound(msg) => write!(f, "{msg}"),
            Self::Io(err) => write!(f, "could not launch Writer: {err}"),
        }
    }
}

impl From<std::io::Error> for LaunchError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

/// Default launcher: hands the target to the OS-specific entrypoint.
pub struct SystemLauncher;

impl Launcher for SystemLauncher {
    fn launch(&self, target: Option<&Path>) -> Result<(), LaunchError> {
        launch_system(target)
    }
}

#[cfg(target_os = "macos")]
fn launch_system(target: Option<&Path>) -> Result<(), LaunchError> {
    use std::process::Command;

    let mut cmd = if let Some(override_path) = std::env::var_os("WRITER_APP_PATH") {
        let mut c = Command::new("open");
        c.arg("-a").arg(override_path);
        c
    } else {
        let mut c = Command::new("open");
        c.arg("-a").arg("Writer");
        c
    };

    if let Some(path) = target {
        cmd.arg(path);
    }

    let status = cmd.status()?;
    if !status.success() {
        return Err(LaunchError::AppNotFound(
            "Writer is not installed. Install it from the DMG or set WRITER_APP_PATH.".into(),
        ));
    }
    Ok(())
}

/// Set (to `1`) on the app the launcher starts. An AppImage saved under the name `writer` would
/// otherwise be the CLI again (its runtime sets `ARGV0` to that name, whatever we pass) and
/// relaunch itself for ever; `main.rs` reads the marker, runs the app and clears it.
pub const LAUNCH_MARKER: &str = "WRITER_LAUNCH_APP";

/// File name of the app binary: `mainBinaryName` in `tauri.conf.json` (a test pins them equal).
/// Not `writer`: that name is the CLI in `main.rs`'s multi-call dispatch.
#[cfg(not(target_os = "macos"))]
const APP_BINARY_NAME: &str = "writer-desktop";

/// What the launcher spawns when `WRITER_APP_PATH` is unset. The CLI is the app binary itself, so
/// the running executable is the app (`/usr/bin/writer` is a link to it). An AppImage's own file
/// comes first: its executable lives in a mount that disappears when the CLI process exits.
/// The binary name on PATH is the last resort.
#[cfg(not(target_os = "macos"))]
fn default_program(appimage: Option<OsString>, exe: Option<PathBuf>) -> OsString {
    appimage
        .filter(|p| !p.is_empty())
        .or_else(|| exe.map(PathBuf::into_os_string))
        .unwrap_or_else(|| APP_BINARY_NAME.into())
}

/// The command that starts the app: `program`, then the target, marked as a launch, with the
/// user's environment (`host_env::apply` also drops the `ARGV0` this CLI process was itself
/// started with).
#[cfg(not(target_os = "macos"))]
fn app_command(program: &std::ffi::OsStr, target: Option<&Path>) -> std::process::Command {
    app_command_with(program, target, crate::host_env::apply)
}

/// [`app_command`] with the environment cleaning as a parameter (the test seam).
#[cfg(not(target_os = "macos"))]
fn app_command_with(
    program: &std::ffi::OsStr,
    target: Option<&Path>,
    clean: impl FnOnce(&mut std::process::Command),
) -> std::process::Command {
    let mut cmd = std::process::Command::new(program);
    clean(&mut cmd);
    cmd.env(LAUNCH_MARKER, "1");
    if let Some(path) = target {
        cmd.arg(path);
    }
    cmd
}

#[cfg(not(target_os = "macos"))]
fn launch_system(target: Option<&Path>) -> Result<(), LaunchError> {
    let program = std::env::var_os("WRITER_APP_PATH").unwrap_or_else(|| {
        if cfg!(target_os = "windows") {
            "writer.exe".into()
        } else {
            default_program(std::env::var_os("APPIMAGE"), std::env::current_exe().ok())
        }
    });

    match app_command(&program, target).spawn() {
        Ok(_) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            Err(LaunchError::AppNotFound(format!(
                "could not find the Writer binary ({}). Install Writer or set WRITER_APP_PATH.",
                program.to_string_lossy()
            )))
        }
        Err(err) => Err(err.into()),
    }
}

/// Entry point for both the binary and integration tests.
pub fn run<L: Launcher>(argv: Vec<OsString>, cwd: &Path, launcher: &L) -> ExitCode {
    // Obsidian-parity commands (`vault=...` or a known command name) are
    // handled by `cli/`; everything else is the launcher below.
    let text_args: Option<Vec<String>> = argv
        .iter()
        .skip(1)
        .map(|a| a.to_str().map(str::to_string))
        .collect();
    if let Some(args) = &text_args {
        if crate::cli::is_parity_invocation(args) {
            return ExitCode::from(crate::cli::run_main(args, cwd));
        }
    }
    match parse_args(&argv) {
        Ok(ParsedArgs::Help) => {
            println!("{USAGE}");
            ExitCode::from(EXIT_SUCCESS)
        }
        Ok(ParsedArgs::Version) => {
            println!("writer {VERSION}");
            ExitCode::from(EXIT_SUCCESS)
        }
        Ok(ParsedArgs::Open { path }) => run_open(path, cwd, launcher),
        Err(err) => {
            fail_usage(err);
            ExitCode::from(EXIT_USAGE)
        }
    }
}

fn run_open<L: Launcher>(path: Option<PathBuf>, cwd: &Path, launcher: &L) -> ExitCode {
    let target: Option<PathBuf> = match path {
        None => None,
        Some(input) => {
            let resolved = resolve_input_path(&input, cwd);
            match open_target::validate_and_resolve(&resolved) {
                Ok(payload) => Some(canonical_target(&payload)),
                Err(err) => {
                    fail_runtime(&err);
                    return ExitCode::from(EXIT_RUNTIME);
                }
            }
        }
    };

    if let Err(err) = launcher.launch(target.as_deref()) {
        fail_runtime(&err);
        return ExitCode::from(EXIT_RUNTIME);
    }

    ExitCode::from(EXIT_SUCCESS)
}

/// Pick the single path the app should receive. A markdown target hands
/// back the file (opened standalone by the app), while a directory target
/// hands back the workspace.
fn canonical_target(payload: &PendingOpenPayload) -> PathBuf {
    payload
        .file
        .as_deref()
        .or(payload.workspace.as_deref())
        .map(PathBuf::from)
        .expect("classify always sets exactly one of file or workspace")
}

fn fail_usage(err: ParseError) {
    tracing::error!(target: "cli", "usage error: {err}");
    eprintln!("writer: {err}");
    eprintln!();
    eprint!("{USAGE}");
}

fn fail_runtime(err: &dyn std::fmt::Display) {
    tracing::error!(target: "cli", "{err}");
    eprintln!("writer: {err}");
}

#[cfg(test)]
mod tests {

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn app_binary_name_is_the_configured_main_binary_name() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert_eq!(conf["mainBinaryName"], super::APP_BINARY_NAME);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn the_launched_app_loses_the_cli_argv0_inside_an_appimage() {
        use std::ffi::OsString;
        let before: Vec<(OsString, OsString)> = [
            ("APPIMAGE", "/home/u/writer"),
            ("APPDIR", "/tmp/.mount_x"),
            ("ARGV0", "writer"),
        ]
        .iter()
        .map(|(k, v)| ((*k).into(), (*v).into()))
        .collect();
        let after = crate::host_env::sanitize(before.clone());
        let cmd = super::app_command_with(&OsString::from("/x/writer"), None, |c| {
            crate::host_env::apply_from(c, &before, &after)
        });
        let envs: std::collections::HashMap<_, _> = cmd.get_envs().collect();
        assert_eq!(envs.get(std::ffi::OsStr::new("ARGV0")), Some(&None));
        assert_eq!(
            envs.get(std::ffi::OsStr::new(super::LAUNCH_MARKER)),
            Some(&Some(std::ffi::OsStr::new("1")))
        );
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn the_launched_app_is_marked() {
        let cmd = super::app_command(&OsString::from("/x/writer"), Some(Path::new("/notes")));
        let envs: std::collections::HashMap<_, _> = cmd.get_envs().collect();
        assert_eq!(
            envs.get(std::ffi::OsStr::new(super::LAUNCH_MARKER)),
            Some(&Some(std::ffi::OsStr::new("1")))
        );
        assert_eq!(
            cmd.get_args().collect::<Vec<_>>(),
            [std::ffi::OsStr::new("/notes")]
        );
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn default_program_prefers_the_appimage_then_the_running_binary() {
        use super::default_program;
        let exe = Some(PathBuf::from("/usr/bin/writer-desktop"));
        assert_eq!(
            default_program(Some("/home/u/Writer.AppImage".into()), exe.clone()),
            OsString::from("/home/u/Writer.AppImage")
        );
        assert_eq!(
            default_program(Some("".into()), exe.clone()),
            OsString::from("/usr/bin/writer-desktop")
        );
        assert_eq!(
            default_program(None, exe),
            OsString::from("/usr/bin/writer-desktop")
        );
        assert_eq!(
            default_program(None, None),
            OsString::from("writer-desktop")
        );
    }
    use super::*;
    use std::cell::RefCell;
    use std::fs;
    use tempfile::tempdir;

    struct FakeLauncher {
        calls: RefCell<Vec<Option<PathBuf>>>,
        fail: Option<LaunchError>,
    }

    impl FakeLauncher {
        fn new() -> Self {
            Self {
                calls: RefCell::new(Vec::new()),
                fail: None,
            }
        }

        fn failing(err: LaunchError) -> Self {
            Self {
                calls: RefCell::new(Vec::new()),
                fail: Some(err),
            }
        }
    }

    impl Launcher for FakeLauncher {
        fn launch(&self, target: Option<&Path>) -> Result<(), LaunchError> {
            self.calls
                .borrow_mut()
                .push(target.map(|p| p.to_path_buf()));
            match &self.fail {
                Some(LaunchError::AppNotFound(msg)) => Err(LaunchError::AppNotFound(msg.clone())),
                Some(LaunchError::Io(err)) => Err(LaunchError::Io(std::io::Error::new(
                    err.kind(),
                    err.to_string(),
                ))),
                None => Ok(()),
            }
        }
    }

    fn argv(parts: &[&str]) -> Vec<OsString> {
        parts.iter().map(OsString::from).collect()
    }

    #[test]
    fn parse_help_flags() {
        assert_eq!(
            parse_args(&argv(&["writer", "--help"])).unwrap(),
            ParsedArgs::Help
        );
        assert_eq!(
            parse_args(&argv(&["writer", "-h"])).unwrap(),
            ParsedArgs::Help
        );
    }

    #[test]
    fn parse_version_flags() {
        assert_eq!(
            parse_args(&argv(&["writer", "--version"])).unwrap(),
            ParsedArgs::Version
        );
        assert_eq!(
            parse_args(&argv(&["writer", "-V"])).unwrap(),
            ParsedArgs::Version
        );
    }

    #[test]
    fn parse_no_args() {
        assert_eq!(
            parse_args(&argv(&["writer"])).unwrap(),
            ParsedArgs::Open { path: None }
        );
    }

    #[test]
    fn parse_single_path() {
        assert_eq!(
            parse_args(&argv(&["writer", "."])).unwrap(),
            ParsedArgs::Open {
                path: Some(PathBuf::from("."))
            }
        );
    }

    #[test]
    fn parse_rejects_multiple_positional() {
        assert!(matches!(
            parse_args(&argv(&["writer", "a", "b"])),
            Err(ParseError::TooManyArgs)
        ));
    }

    #[test]
    fn parse_rejects_unknown_flag() {
        assert!(matches!(
            parse_args(&argv(&["writer", "--bogus"])),
            Err(ParseError::UnknownFlag(_))
        ));
    }

    #[test]
    fn run_no_args_launches_with_none() {
        let cwd = tempdir().unwrap();
        let launcher = FakeLauncher::new();
        let code = run(argv(&["writer"]), cwd.path(), &launcher);
        assert_eq!(
            format!("{code:?}"),
            format!("{:?}", ExitCode::from(EXIT_SUCCESS))
        );
        assert_eq!(launcher.calls.borrow().as_slice(), &[None]);
    }

    #[test]
    fn run_directory_target_passes_canonical_workspace() {
        let cwd = tempdir().unwrap();
        let target = cwd.path().join("project");
        fs::create_dir(&target).unwrap();

        let launcher = FakeLauncher::new();
        let _ = run(argv(&["writer", "project"]), cwd.path(), &launcher);

        let calls = launcher.calls.borrow();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].as_ref().unwrap(), &target.canonicalize().unwrap());
    }

    #[test]
    fn run_markdown_target_passes_file_path() {
        let cwd = tempdir().unwrap();
        let md = cwd.path().join("note.md");
        fs::write(&md, "").unwrap();

        let launcher = FakeLauncher::new();
        let _ = run(argv(&["writer", "note.md"]), cwd.path(), &launcher);

        let calls = launcher.calls.borrow();
        assert_eq!(calls[0].as_ref().unwrap(), &md.canonicalize().unwrap());
    }

    #[test]
    fn run_unsupported_file_is_runtime_error_without_launch() {
        let cwd = tempdir().unwrap();
        let img = cwd.path().join("pic.png");
        fs::write(&img, "").unwrap();

        let launcher = FakeLauncher::new();
        let code = run(argv(&["writer", "pic.png"]), cwd.path(), &launcher);
        assert_eq!(
            format!("{code:?}"),
            format!("{:?}", ExitCode::from(EXIT_RUNTIME))
        );
        assert!(launcher.calls.borrow().is_empty());
    }

    #[test]
    fn run_missing_path_is_runtime_error() {
        let cwd = tempdir().unwrap();
        let launcher = FakeLauncher::new();
        let code = run(argv(&["writer", "nope.md"]), cwd.path(), &launcher);
        assert_eq!(
            format!("{code:?}"),
            format!("{:?}", ExitCode::from(EXIT_RUNTIME))
        );
        assert!(launcher.calls.borrow().is_empty());
    }

    #[test]
    fn run_bad_flag_is_usage_error() {
        let cwd = tempdir().unwrap();
        let launcher = FakeLauncher::new();
        let code = run(argv(&["writer", "--nope"]), cwd.path(), &launcher);
        assert_eq!(
            format!("{code:?}"),
            format!("{:?}", ExitCode::from(EXIT_USAGE))
        );
        assert!(launcher.calls.borrow().is_empty());
    }

    #[test]
    fn run_propagates_launcher_failure_as_runtime_error() {
        let cwd = tempdir().unwrap();
        let launcher = FakeLauncher::failing(LaunchError::AppNotFound("nope".into()));
        let code = run(argv(&["writer"]), cwd.path(), &launcher);
        assert_eq!(
            format!("{code:?}"),
            format!("{:?}", ExitCode::from(EXIT_RUNTIME))
        );
    }

    #[test]
    fn resolve_input_path_joins_relative_against_cwd() {
        let cwd = Path::new("/tmp/work");
        assert_eq!(resolve_input_path(Path::new("foo"), cwd), cwd.join("foo"));
        assert_eq!(
            resolve_input_path(Path::new("/abs/path"), cwd),
            PathBuf::from("/abs/path")
        );
    }
}
