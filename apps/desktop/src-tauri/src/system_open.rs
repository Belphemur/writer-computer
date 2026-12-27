//! Hand a file, folder or URL to the desktop's default app. The one door for it: the opener
//! plugin starts `xdg-open` with the process environment, which inside an AppImage carries the
//! bundle's libraries and Python (issue #4), so there Writer starts the opener itself with the
//! user's environment (`host_env`), through the `open` crate's list of openers; everywhere else it is
//! the plugin's own call. The webview never calls the plugin's `openUrl` / `openPath` either: it
//! goes through the commands `open_external_url` and `open_file_in_default_app` (`commands/fs.rs`).

use std::ffi::OsStr;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The openers that were still running when [`launch_first`] returned, and the one thread that
/// reaps them as they end (a file manager that stays open must not leave a zombie, and one
/// thread per open would pile up).
static RUNNING: Mutex<Vec<Child>> = Mutex::new(Vec::new());
static REAPER_ALIVE: AtomicBool = AtomicBool::new(false);

fn reap_later(child: Child) {
    let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    running.push(child);
    // the reaper clears this flag under the same lock when the list is empty, so a child pushed
    // here is either seen by the live thread or starts a new one
    if !REAPER_ALIVE.swap(true, Ordering::SeqCst) {
        std::thread::spawn(|| loop {
            std::thread::sleep(Duration::from_millis(500));
            let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
            running.retain_mut(|c| matches!(c.try_wait(), Ok(None)));
            if running.is_empty() {
                REAPER_ALIVE.store(false, Ordering::SeqCst);
                return;
            }
        });
    }
}

/// How long a started opener gets to fail before it is trusted to have worked (what the `open`
/// crate's `that_detached` waits too).
const SETTLE: Duration = Duration::from_millis(250);

/// Start `commands` in order, each in its own process group with the user's environment, and
/// stop at the first that does not exit with an error within `settle` ([`SETTLE`]); one still
/// running then is handed to the shared reaper. A failure after that counts as started, as the
/// `open` crate's `that_detached` does: an opener that dies later is not reported.
fn launch_first(
    commands: impl IntoIterator<Item = Command>,
    settle: Duration,
) -> Result<(), String> {
    let mut last = "no program to open it with".to_string();
    for mut cmd in commands {
        crate::host_env::apply(&mut cmd);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(unix)]
        cmd.process_group(0);
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) => {
                last = e.to_string();
                continue;
            }
        };
        let deadline = Instant::now() + settle;
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => return Ok(()),
                Ok(Some(status)) => {
                    last = format!("{:?} exited with {status}", cmd.get_program());
                    break;
                }
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                _ => {
                    reap_later(child);
                    return Ok(());
                }
            }
        }
    }
    Err(last)
}

/// `target` is a path or a URL. The `open` crate lists the openers of this system in order
/// (`xdg-open`, `gio open`, `gnome-open`, ...).
fn open_clean(target: &OsStr) -> Result<(), String> {
    launch_first(open::commands(target), SETTLE)
}

pub fn open_path(path: &Path) -> Result<(), String> {
    if crate::plugin_env::e2e_open_log(&format!("path\topen\t{}", path.display())) {
        return Ok(());
    }
    if crate::host_env::active() {
        return open_clean(path.as_os_str());
    }
    tauri_plugin_opener::open_path(path, None::<&str>).map_err(|e| e.to_string())
}

pub fn open_url(url: &str) -> Result<(), String> {
    if crate::plugin_env::e2e_open_log(&format!("url\t{url}")) {
        return Ok(());
    }
    if crate::host_env::active() {
        return open_clean(OsStr::new(url));
    }
    tauri_plugin_opener::open_url(url, None::<&str>).map_err(|e| e.to_string())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// For openers that end: starting one can take longer than [`SETTLE`] on a loaded machine.
    const ENDS: Duration = Duration::from_secs(20);

    #[test]
    fn a_failing_opener_hands_over_to_the_next() {
        assert!(launch_first([Command::new("false"), Command::new("true")], ENDS).is_ok());
    }

    #[test]
    fn a_missing_opener_is_skipped_too() {
        let missing = Command::new("/nonexistent/opener");
        assert!(launch_first([missing, Command::new("true")], ENDS).is_ok());
    }

    #[test]
    fn the_only_opener_failing_is_an_error() {
        assert!(launch_first([Command::new("false")], ENDS).is_err());
        assert!(launch_first(Vec::<Command>::new(), ENDS).is_err());
    }

    #[test]
    fn an_opener_that_stays_running_counts_as_started() {
        let mut stays = Command::new("sleep");
        stays.arg("2");
        assert!(launch_first([stays, Command::new("false")], SETTLE).is_ok());
    }
}
