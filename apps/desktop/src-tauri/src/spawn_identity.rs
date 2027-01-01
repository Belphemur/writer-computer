//! What an agent child of a server starts with (SPECs/server-mode-spec.md §5.3-5.4): folders of its
//! own (`HOME`, the backends' configuration, its programs, its temp folder), the environment that
//! names them, no privilege to gain (`no_new_privs`), and the confinement that keeps it from the
//! server's secrets (`agent_confinement`). It runs as the server's own user. On the desktop, and for
//! a server started outside the image with no `--agents-dir`, there is none and a child is started
//! as the user starts it.
//!
//! One seam: [`SpawnIdentity::apply`] is called by the scope's process spawner, the detached
//! spawner and `ProcManager::spawn`, for a command made with [`SpawnIdentity::command`].

use crate::agent_confinement::{Confinement, Rule};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Where a server keeps its agents' folders, and how it holds them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnIdentity {
    /// The agent child's `HOME` (`/data/agents/home` on the image).
    pub home: PathBuf,
    /// `CLAUDE_CONFIG_DIR` (`/data/agents/claude`).
    pub claude_dir: PathBuf,
    /// The OpenCode data/config tree (`/data/agents/opencode`).
    pub opencode_dir: PathBuf,
    pub tmp_dir: PathBuf,
    /// `/data/agents/bin`, first extra directory on the child's PATH and program discovery.
    pub bin_dir: PathBuf,
    /// `/data/agents/skills`, Writer's skill bundle.
    pub skills_dir: PathBuf,
    /// `/data/agents/shared`: what the server writes for a child to read and never to change, such
    /// as the rules a program is started with. Asked for through [`child_readable_dir`], never
    /// joined by hand.
    pub shared_dir: PathBuf,
    /// The server's private data dir (`/data/writer`).
    pub data_dir: PathBuf,
    /// The confinement, with the folders no agent may see: the one list, also the shell gate's and
    /// the backends' deny rules'.
    pub rule: Rule,
    /// Environment variables pinned for every agent child.
    pub env: Vec<(String, String)>,
    /// Directories placed on the child's PATH after the launcher directory.
    pub extra_path: Vec<PathBuf>,
}

fn data_home(opencode_dir: &Path) -> PathBuf {
    opencode_dir.join("data")
}

impl SpawnIdentity {
    /// `XDG_DATA_HOME` of every agent child; each program has its own folder in it.
    pub fn agents_data_home(&self) -> PathBuf {
        data_home(&self.opencode_dir)
    }

    /// [`Self::new`] with the image's layout (`/data/writer` has its agents in `/data/agents`) and
    /// nothing protected but the data dir.
    pub fn for_host_data_dir(data_dir: &Path) -> Self {
        let agents = data_dir.parent().unwrap_or(data_dir).join("agents");
        Self::new(data_dir, &agents, Vec::new(), Confinement::None)
    }

    /// The agents of a server over `data_dir` with their folders in `root`. `protected`: what else
    /// no agent may see, beside the data dir.
    pub fn new(data_dir: &Path, root: &Path, protected: Vec<PathBuf>, by: Confinement) -> Self {
        let home = root.join("home");
        let claude_dir = root.join("claude");
        let opencode_dir = root.join("opencode");
        let tmp_dir = root.join("tmp");
        let bin_dir = root.join("bin");
        let skills_dir = root.join("skills");
        let shared_dir = root.join("shared");
        let env = vec![
            ("HOME".to_string(), path(&home)),
            ("XDG_DATA_HOME".to_string(), path(&data_home(&opencode_dir))),
            (
                "XDG_CONFIG_HOME".to_string(),
                path(&opencode_dir.join("config")),
            ),
            ("CLAUDE_CONFIG_DIR".to_string(), path(&claude_dir)),
            ("TMPDIR".to_string(), path(&tmp_dir)),
            // the mounted vault may belong to someone else than the server's user (`PUID`), and Git
            // refuses such a folder ("dubious ownership") unless it is named: this one folder, for
            // the agent's children only
            ("GIT_CONFIG_COUNT".to_string(), "1".to_string()),
            ("GIT_CONFIG_KEY_0".to_string(), "safe.directory".to_string()),
            (
                "GIT_CONFIG_VALUE_0".to_string(),
                path(&root.parent().unwrap_or(root).join("vault")),
            ),
        ];
        let rule = Rule {
            by,
            bus: None,
            protected: std::iter::once(data_dir.to_path_buf())
                .chain(protected)
                .collect(),
            read_only: vec![skills_dir.clone(), shared_dir.clone()],
        };
        Self {
            home,
            claude_dir,
            opencode_dir,
            tmp_dir,
            bin_dir: bin_dir.clone(),
            skills_dir,
            shared_dir,
            data_dir: data_dir.to_path_buf(),
            rule,
            env,
            extra_path: vec![bin_dir],
        }
    }

    /// The command that starts `program` as an agent child of `identity`; without one, `program`
    /// itself. The caller adds the arguments and the environment.
    pub fn command(identity: Option<&Self>, program: &Path) -> Command {
        match identity {
            Some(identity) => identity.rule.command(program),
            None => Command::new(program),
        }
    }

    /// Apply the identity to a child [`Command`] before it is spawned. `Err`: it must not start.
    pub fn apply(&self, cmd: &mut Command) -> std::io::Result<()> {
        Self::no_new_privileges(cmd);
        self.rule.confine(cmd)
    }

    /// The part of [`Self::apply`] every child of a server gets, also one held by a sandbox of its
    /// own (`features::scope::Held`).
    pub fn no_new_privileges(cmd: &mut Command) {
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::process::CommandExt;
            // SAFETY: the closure runs in the forked child before exec; it only makes one prctl
            // call and returns an io::Error on failure (no allocation, no locks, no logging).
            unsafe {
                cmd.pre_exec(|| {
                    // a setuid program or one with file capabilities gives the agent nothing;
                    // inherited by everything it starts, and set whatever Docker was told
                    let (on, off): (libc::c_ulong, libc::c_ulong) = (1, 0);
                    match libc::prctl(libc::PR_SET_NO_NEW_PRIVS, on, off, off, off) {
                        0 => Ok(()),
                        _ => Err(std::io::Error::last_os_error()),
                    }
                });
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = cmd;
    }
}

/// Where [`child_readable_dir`] is, made or not.
pub fn child_readable_root<'a>(
    identity: Option<&'a SpawnIdentity>,
    data_dir: &'a Path,
) -> &'a Path {
    identity.map_or(data_dir, |i| &i.shared_dir)
}

/// The folder for the files Writer writes and a child it starts only reads: `shared_dir` on a server
/// with agents' folders, for the data dir is closed to them; `data_dir` itself everywhere else.
pub fn child_readable_dir(
    identity: Option<&SpawnIdentity>,
    data_dir: &Path,
) -> Result<PathBuf, String> {
    let dir = child_readable_root(identity, data_dir);
    if identity.is_some() {
        std::fs::create_dir_all(dir)
            .and_then(|()| crate::plugins::make_private_dir(dir))
            .map_err(|e| format!("the agents' shared folder ({})", e.kind()))?;
    }
    Ok(dir.to_path_buf())
}

/// The files one program of Writer's is started with, in [`child_readable_dir`].
#[derive(Debug, Clone)]
pub struct ChildFiles {
    dir: PathBuf,
    own_folders: bool,
}

impl ChildFiles {
    pub fn new(identity: Option<&SpawnIdentity>, data_dir: &Path) -> Result<Self, String> {
        Ok(Self {
            dir: child_readable_dir(identity, data_dir)?,
            own_folders: identity.is_some(),
        })
    }

    /// Below `dir`, for a child with no folders of its own (tests of what reads them).
    #[cfg(test)]
    pub fn of_the_user(dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
            own_folders: false,
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Is the child a server's agent, with its own folders and a view of these files it cannot
    /// write?
    pub fn for_a_servers_agent(&self) -> bool {
        self.own_folders
    }

    /// Makes `folder` (below [`ChildFiles::dir`]) when it is missing.
    pub fn make_folder(&self, folder: &Path) -> Result<(), String> {
        std::fs::create_dir_all(folder)
            .map_err(|e| format!("a folder of Writer's could not be made ({})", e.kind()))
    }
}

fn path(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// Sends `signal` to `target` (a pid, or the process group `-pid` when negative). Returns the refusal
/// so the caller can log it.
#[cfg(unix)]
pub fn send_signal(target: i32, signal: i32) -> std::io::Result<()> {
    // SAFETY: kill(2) takes two integers and never dereferences memory.
    match unsafe { libc::kill(target, signal) } {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

/// Helpers shared by the tests of a server's agent children.
#[cfg(test)]
pub(crate) mod tests_support {
    use super::*;

    /// A server's identity over `data_dir`, not confined.
    pub(crate) fn host_identity(data_dir: &Path) -> SpawnIdentity {
        SpawnIdentity::for_host_data_dir(data_dir)
    }

    /// [`host_identity`] with its folders, a secret in its data dir and the confinement this machine
    /// has. `None`: it has none (`agent_confinement::tests_support::skip`).
    #[cfg(target_os = "linux")]
    pub(crate) fn confined_identity(data_dir: &Path, test: &str) -> Option<SpawnIdentity> {
        let find = |n: &str| crate::plugin_env::which(n).ok().flatten();
        let mut identity = host_identity(data_dir);
        identity.rule.by = Confinement::detect(crate::platform::Os::Linux, &find);
        if identity.rule.by == Confinement::None {
            let missing = format!("{test}: neither bubblewrap nor Landlock");
            crate::agent_confinement::tests_support::skip(&missing);
            return None;
        }
        std::fs::create_dir_all(data_dir).unwrap();
        std::fs::write(data_dir.join("secrets.json"), SECRET).unwrap();
        host_identity_dirs(&identity).unwrap();
        Some(identity)
    }

    /// What [`confined_identity`] keeps in `secrets.json`.
    #[cfg(target_os = "linux")]
    pub(crate) const SECRET: &str = "confined-secret";

    /// Runs `script` as an agent child of `identity`, `args` as `$1`...
    pub(crate) fn run_script(
        identity: &SpawnIdentity,
        script: &str,
        args: &[&std::ffi::OsStr],
    ) -> std::process::Output {
        let mut cmd = SpawnIdentity::command(Some(identity), Path::new("/bin/sh"));
        crate::host_env::apply(&mut cmd);
        cmd.args(["-c", script, "sh"]).args(args);
        identity.apply(&mut cmd).unwrap();
        cmd.output().unwrap()
    }

    /// Create the identity's agent directories, as the image's start does.
    pub(crate) fn host_identity_dirs(identity: &SpawnIdentity) -> std::io::Result<()> {
        for d in [
            &identity.home,
            &identity.claude_dir,
            &identity.opencode_dir,
            &identity.tmp_dir,
            &identity.bin_dir,
            &identity.skills_dir,
        ] {
            std::fs::create_dir_all(d)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_layout_and_the_environment_follow_the_agents_folder() {
        let id = SpawnIdentity::new(
            Path::new("/data/writer"),
            Path::new("/data/agents"),
            vec!["/data/pass".into()],
            Confinement::None,
        );
        assert_eq!(id.home, Path::new("/data/agents/home"));
        assert_eq!(id.bin_dir, Path::new("/data/agents/bin"));
        assert_eq!(id.extra_path, [PathBuf::from("/data/agents/bin")]);
        let env: std::collections::HashMap<_, _> = id.env.iter().cloned().collect();
        assert_eq!(env["HOME"], "/data/agents/home");
        assert_eq!(env["XDG_DATA_HOME"], "/data/agents/opencode/data");
        assert_eq!(env["XDG_CONFIG_HOME"], "/data/agents/opencode/config");
        assert_eq!(env["CLAUDE_CONFIG_DIR"], "/data/agents/claude");
        assert_eq!(env["TMPDIR"], "/data/agents/tmp");
        // Git takes the vault, and only the vault, whoever owns its root
        assert_eq!(env["GIT_CONFIG_COUNT"], "1");
        assert_eq!(env["GIT_CONFIG_KEY_0"], "safe.directory");
        assert_eq!(env["GIT_CONFIG_VALUE_0"], "/data/vault");
        // the data dir is always closed; the agents' own folders never are
        assert_eq!(
            id.rule.protected,
            ["/data/writer", "/data/pass"].map(PathBuf::from)
        );
        for own in [&id.home, &id.claude_dir, &id.shared_dir, &id.skills_dir] {
            assert!(!id.rule.protected.iter().any(|p| own.starts_with(p)));
        }
        assert_eq!(id.rule.read_only, [id.skills_dir, id.shared_dir]);
        // a temp data dir in tests gets its sibling agents root, never /data
        let tmp = tempfile::tempdir().unwrap();
        let id = SpawnIdentity::for_host_data_dir(&tmp.path().join("writer"));
        assert_eq!(id.skills_dir, tmp.path().join("agents/skills"));
    }

    /// Without an identity a child reads the data folder itself.
    #[test]
    fn what_a_child_reads_is_the_shared_folder_only_on_a_server_with_agents_folders() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("writer");
        assert_eq!(child_readable_dir(None, &data).unwrap(), data);
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
        let id = tests_support::host_identity(&data);
        assert_eq!(child_readable_dir(Some(&id), &data).unwrap(), id.shared_dir);
        assert!(id.shared_dir.is_dir() && !data.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_signal_reaches_a_process_and_its_group_and_a_bad_target_is_reported() {
        use std::os::unix::process::CommandExt;
        for group in [false, true] {
            let mut child = Command::new("/bin/sh")
                .args(["-c", "sleep 60"])
                .process_group(0)
                .spawn()
                .unwrap();
            let pid = child.id() as i32;
            send_signal(if group { -pid } else { pid }, libc::SIGKILL).unwrap();
            assert!(!child.wait().unwrap().success());
        }
        assert!(send_signal(i32::MAX, libc::SIGKILL).is_err());
    }

    /// An agent child gains nothing from a setuid program, whatever Docker was told.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_child_has_no_new_privileges() {
        let id = tests_support::host_identity(Path::new("/data/writer"));
        let mut cmd = SpawnIdentity::command(Some(&id), Path::new("/bin/cat"));
        cmd.arg("/proc/self/status");
        id.apply(&mut cmd).unwrap();
        let out = String::from_utf8(cmd.output().unwrap().stdout).unwrap();
        assert!(out.contains("NoNewPrivs:\t1"), "{out}");
    }
}
