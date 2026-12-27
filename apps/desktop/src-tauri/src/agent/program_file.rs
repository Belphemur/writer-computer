//! An agent program's file as the account that runs it sees it (SPECs/server-mode-spec.md §5.3).
//! On the server image the vendor installers put the program below the agent's own 0700 home, and
//! the host (another uid) cannot look in there: a `metadata()` of the host says "not there" about a
//! program the agent runs every day. So with a [`SpawnIdentity`] both questions, "which of these can
//! run?" and "is it still the same file?", are asked again by a short helper that took the agent's
//! identity where the host is refused a look ([`hidden`]); everywhere else, and always without one
//! (the desktop, a bare host), they are a plain look at the file.

use crate::plugin_env;
use crate::spawn_identity::{self, SpawnIdentity};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long one look as the agent may take. `serve::agents::STATUS_CALL_TIMEOUT` counts them.
/// ([`wait`] is longer in a test build: a loaded machine starts a process late.)
pub const LOOK_WAIT: Duration = Duration::from_secs(3);

/// Prints the position of the first argument that is a file this account may run.
const FIRST_RUNNABLE: &str = r#"i=0; for p do if [ -f "$p" ] && [ -x "$p" ]; then echo "$i"; exit 0; fi; i=$((i+1)); done; exit 1"#;

/// Prints the size, modification time, device and inode of the file a path leads to. The time is
/// `seconds date HH:MM:SS.nnnnnnnnn zone` with GNU `stat` (its `%.9Y` goes through a floating point
/// number and rounds the last digits), `seconds.fraction` with the BSD one of a developer's Mac.
const FILE_FACTS: &str =
    r#"stat -L -c '%s %Y %y %d %i' "$1" 2>/dev/null || stat -L -f '%z %Fm %d %i' "$1""#;

fn wait() -> Duration {
    if cfg!(test) {
        LOOK_WAIT * 10
    } else {
        LOOK_WAIT
    }
}

/// What `script` printed, run as the agent; `None` when it failed.
fn ask(identity: &SpawnIdentity, script: &str, args: &[&Path]) -> Option<String> {
    let args: Vec<&std::ffi::OsStr> = args.iter().map(|p| p.as_os_str()).collect();
    match spawn_identity::run_as_agent(identity, script, &args, wait()) {
        Ok(out) if out.status.success() => String::from_utf8(out.stdout).ok(),
        Ok(_) => None,
        Err(e) => {
            log::warn!(target: "agent", "agent: the agent account could not look for a program: {e}");
            None
        }
    }
}

/// Is this account refused a look at `path`? Then what is there is for the agent to say.
fn hidden(path: &Path) -> bool {
    std::fs::metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied)
}

/// [`plugin_env::which_in`] as `identity` sees the folders.
pub fn which_in(identity: Option<&SpawnIdentity>, name: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    let Some(identity) = identity else {
        return plugin_env::which_in(name, dirs).ok().flatten();
    };
    let candidates = plugin_env::candidates(name, dirs).ok()?;
    let first = candidates
        .iter()
        .find(|c| hidden(c) || plugin_env::is_executable(c))?;
    if !hidden(first) {
        return Some(first.clone());
    }
    first_runnable(identity, &candidates)
}

/// The first of `candidates` the agent can run, by its own look.
fn first_runnable(identity: &SpawnIdentity, candidates: &[PathBuf]) -> Option<PathBuf> {
    let refs: Vec<&Path> = candidates.iter().map(PathBuf::as_path).collect();
    let at: usize = ask(identity, FIRST_RUNNABLE, &refs)?.trim().parse().ok()?;
    candidates.get(at).cloned()
}

/// Which file a program path leads to (links followed): its size, modification time, device and
/// inode, never its path. Another file, or the same one rewritten, is not equal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ProgramFile {
    pub size: u64,
    /// Unix seconds and the nanoseconds after them.
    pub mtime: (u64, u32),
    pub dev: u64,
    pub ino: u64,
}

impl ProgramFile {
    pub fn of(identity: Option<&SpawnIdentity>, program: &Path) -> Option<Self> {
        match identity {
            Some(identity) if hidden(program) => Self::asked(identity, program),
            _ => Self::here(program),
        }
    }

    fn asked(identity: &SpawnIdentity, program: &Path) -> Option<Self> {
        Self::parse(&ask(identity, FILE_FACTS, &[program])?)
    }

    fn here(program: &Path) -> Option<Self> {
        let meta = std::fs::metadata(program).ok()?;
        let mtime = meta
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        #[cfg(unix)]
        let (dev, ino) = {
            use std::os::unix::fs::MetadataExt;
            (meta.dev(), meta.ino())
        };
        #[cfg(not(unix))]
        let (dev, ino) = (0, 0);
        Some(Self {
            size: meta.len(),
            mtime: (mtime.as_secs(), mtime.subsec_nanos()),
            dev,
            ino,
        })
    }

    fn parse(facts: &str) -> Option<Self> {
        let fields: Vec<&str> = facts.split_whitespace().collect();
        let (size, secs, fraction, dev, ino) = match fields[..] {
            [size, secs, _date, time, _zone, dev, ino] => {
                (size, secs, time.split_once(['.', ','])?.1, dev, ino)
            }
            [size, time, dev, ino] => {
                let (secs, fraction) = time.split_once(['.', ','])?;
                (size, secs, fraction, dev, ino)
            }
            _ => return None,
        };
        let nanos = format!("{fraction:0<9}").get(..9)?.parse().ok()?;
        Some(Self {
            size: size.parse().ok()?,
            mtime: (secs.parse().ok()?, nanos),
            dev: dev.parse().ok()?,
            ino: ino.parse().ok()?,
        })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::spawn_identity::tests_support::identity_for_current_user;
    use std::os::unix::fs::PermissionsExt;

    /// A helper is a process to start: none is, for a file the host may look at itself.
    #[test]
    fn the_agent_is_not_asked_about_what_the_host_can_see() {
        let dir = tempfile::tempdir().unwrap();
        let tool = dir.path().join("tool");
        std::fs::write(&tool, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut id = identity_for_current_user(&dir.path().join("writer"));
        id.helper_shell = dir.path().join("no-shell");
        let dirs = [dir.path().join("missing"), dir.path().to_path_buf()];
        assert_eq!(which_in(Some(&id), "tool", &dirs), Some(tool.clone()));
        assert!(ProgramFile::of(Some(&id), &tool).is_some());
    }

    /// What each `stat` prints, read to the last digit of the time.
    #[test]
    fn both_shapes_of_the_file_facts_are_read() {
        let facts = ProgramFile {
            size: 10,
            mtime: (1_766_746_563, 123_456_789),
            dev: 66_306,
            ino: 4_242,
        };
        let gnu = "10 1766746563 2025-12-26 10:56:03.123456789 +0000 66306 4242\n";
        assert_eq!(ProgramFile::parse(gnu), Some(facts));
        let bsd = "10 1766746563.123456789 66306 4242\n";
        assert_eq!(ProgramFile::parse(bsd), Some(facts));
        assert_eq!(ProgramFile::parse("10 1766746563 66306 4242\n"), None);
        assert_eq!(ProgramFile::parse(""), None);
    }

    /// The helper and the plain look agree on every fact, and on which candidate can run (a
    /// folder, a file without the bit and a dangling link cannot).
    #[test]
    fn the_agents_look_and_the_plain_one_agree() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let id = identity_for_current_user(&d.join("writer"));
        for sub in ["a/tool", "b", "c", "e"] {
            std::fs::create_dir_all(d.join(sub)).unwrap();
        }
        std::fs::write(d.join("b/tool"), "no bit").unwrap();
        std::os::unix::fs::symlink(d.join("gone"), d.join("c/tool")).unwrap();
        let tool = d.join("e/tool");
        std::fs::write(&tool, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        let dirs: Vec<PathBuf> = ["a", "b", "c", "e"].iter().map(|s| d.join(s)).collect();
        for identity in [None, Some(&id)] {
            assert_eq!(which_in(identity, "tool", &dirs), Some(tool.clone()));
            assert_eq!(which_in(identity, "tool", &dirs[..3]), None);
            assert_eq!(which_in(identity, "../tool", &dirs), None);
            assert_eq!(
                which_in(identity, tool.to_str().unwrap(), &[]),
                Some(tool.clone())
            );
            assert_eq!(ProgramFile::of(identity, &d.join("gone")), None);
        }
        let all: Vec<PathBuf> = dirs.iter().map(|d| d.join("tool")).collect();
        assert_eq!(first_runnable(&id, &all), Some(tool.clone()));
        assert_eq!(first_runnable(&id, &all[..3]), None);
        assert_eq!(ProgramFile::asked(&id, &d.join("gone")), None);
        let facts = ProgramFile::of(None, &tool).unwrap();
        assert_eq!(ProgramFile::asked(&id, &tool), Some(facts));
        assert_eq!(facts.size, 10);
    }
}
