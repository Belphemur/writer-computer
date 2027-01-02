//! How a server keeps its agents from its secrets (ADR 2026-12-31 "Confine a server's agents so they
//! cannot reach the secret store or the protected folders"). The agents run as the server's own user,
//! so file modes say nothing: each agent child, and all it starts, runs in a confinement where the
//! protected folders are not there and the secret store's bus cannot be reached.
//!
//! The order is the Python sandbox's, and so is the detector (`pysandbox::host`):
//!
//! 1. **bubblewrap**: the machine as it is, in a mount namespace where each protected folder is an
//!    empty read-only one, and in a process namespace, so no process outside can be looked into. The
//!    network is shared. The bus listens on a socket file in a protected folder.
//! 2. **Landlock**: the child may use everything except the protected folders, and (Linux 6.12) may
//!    not connect to an abstract socket or signal a process of anyone outside. Landlock does not
//!    cover a socket *file*, so here the bus listens on an abstract socket.
//! 3. **Neither**: the agents start all the same. The shell gate and the backends' own rules are
//!    then the only guard, and [`Confinement::label`] says so wherever the server is shown.
//!
//! So the bus's address follows the confinement ([`Confinement::bus_address`]): there is no address
//! that both protect.

use crate::platform::Os;
use crate::pysandbox::landlock_sandbox as ll;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

/// What this machine can hold an agent with. Found once per start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Confinement {
    Bubblewrap {
        tool: PathBuf,
    },
    /// `scoped`: the kernel keeps the agent from abstract sockets and other processes (6.12).
    Landlock {
        scoped: bool,
    },
    None,
}

impl Confinement {
    /// This machine's, by the one detector. The reason there is none is logged, once.
    pub fn detect(os: Os, find: &dyn Fn(&str) -> Option<PathBuf>) -> Self {
        if os != Os::Linux {
            return Self::None; // the image is Linux; macOS runs a server for development only
        }
        match crate::pysandbox::host(os, find) {
            Ok(found) if found.name() == ll::NAME => Self::Landlock {
                scoped: ll::kernel_scopes(),
            },
            Ok(_) => match find("bwrap") {
                Some(tool) => Self::Bubblewrap { tool },
                None => Self::None,
            },
            Err(e) => {
                log::warn!(target: "serve", "agents are not confined on this machine: {e}");
                Self::None
            }
        }
    }

    /// Where the bus of the secret store listens so that this confinement keeps an agent from it.
    /// `private` is a protected folder. (An abstract name is the machine's when the container has
    /// the host's network, hence one of its own at every start.)
    pub fn bus_address(&self, private: &Path) -> String {
        match self {
            Self::Bubblewrap { .. } => format!("unix:path={}/bus", private.display()),
            Self::Landlock { .. } | Self::None => format!(
                "unix:abstract=writer-secrets-{}",
                uuid::Uuid::new_v4().simple()
            ),
        }
    }

    /// How many processes it puts between the server and an agent's program: bubblewrap itself and
    /// the first process of its namespace. What says how far below the backend a call may come from
    /// (`ipc::registry`) adds them.
    pub fn levels(&self) -> usize {
        match self {
            Self::Bubblewrap { .. } => 2,
            Self::Landlock { .. } | Self::None => 0,
        }
    }

    /// Can an agent still connect to a bus at `address`?
    fn reaches(&self, address: Option<&str>) -> bool {
        address.is_some_and(|a| match self {
            Self::Bubblewrap { .. } => a.contains("abstract="),
            Self::Landlock { scoped } => !scoped || !a.contains("abstract="),
            Self::None => true,
        })
    }

    /// What `host.info` and the server's row say. `bus`: the address of the secret store's bus, on a
    /// server that has one.
    pub fn label(&self, bus: Option<&str>) -> String {
        let how = match self {
            Self::Bubblewrap { .. } => "bubblewrap",
            Self::Landlock { .. } => "Landlock",
            Self::None => return "not confined".into(),
        };
        let open = match (self.reaches(bus), self) {
            // it has no say over a socket file, the key agent's among them (accepted, 2027-01-01)
            (false, Self::Landlock { .. }) if bus.is_some() => {
                ", the secret store's key agent is reachable"
            }
            (false, _) => "",
            // the one way the server comes to that by itself
            (true, Self::Landlock { scoped: false }) => {
                ", secret store reachable: kernel older than 6.12"
            }
            (true, _) => ", secret store reachable",
        };
        format!("confined ({how}{open})")
    }
}

/// The rule for one server's agents, as data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub by: Confinement,
    /// The bus of the secret store, on a server that has one.
    pub bus: Option<String>,
    /// Folders and files the agents must not see: the one list, also the shell gate's and the
    /// backends' deny rules'.
    pub protected: Vec<PathBuf>,
    /// Folders they read and never change.
    pub read_only: Vec<PathBuf>,
}

impl Rule {
    /// [`Confinement::label`] of this server.
    pub fn label(&self) -> String {
        self.by.label(self.bus.as_deref())
    }

    /// Can an agent of this server, or what stands in the same sandbox with the network (an install of
    /// the Python sandbox), still connect to the bus of the secret store?
    pub fn reaches_bus(&self) -> bool {
        self.by.reaches(self.bus.as_deref())
    }

    /// The command an agent child starts with: `program`, or bubblewrap in front of it. The caller
    /// adds the arguments and the environment.
    pub fn command(&self, program: &Path) -> Command {
        let Confinement::Bubblewrap { tool } = &self.by else {
            return Command::new(program);
        };
        let mut cmd = Command::new(tool);
        cmd.args(self.bwrap_args()).arg(program);
        cmd
    }

    /// Everything of the machine but the protected folders. No `--die-with-parent`: that follows the
    /// *thread* that started the child, and Writer's are short. A stop kills the process group, and
    /// with the namespace's first process everything in it.
    fn bwrap_args(&self) -> Vec<OsString> {
        let mut args: Vec<OsString> = [
            "--unshare-user",
            "--unshare-pid",
            "--cap-drop",
            "ALL",
            "--dev-bind",
            "/",
            "/",
            "--proc",
            "/proc",
        ]
        .map(OsString::from)
        .into();
        let mut add = |parts: &[&std::ffi::OsStr]| args.extend(parts.iter().map(OsString::from));
        for (path, dir) in here(&self.protected) {
            let p = path.as_os_str();
            if dir {
                add(&["--tmpfs".as_ref(), p, "--remount-ro".as_ref(), p]);
            } else {
                add(&["--ro-bind".as_ref(), "/dev/null".as_ref(), p]);
            }
        }
        for (path, _) in here(&self.read_only) {
            add(&["--ro-bind".as_ref(), path.as_os_str(), path.as_os_str()]);
        }
        add(&["--".as_ref()]);
        args
    }

    /// Makes `cmd` confine itself before it executes. `Err`: this command must not start.
    pub fn confine(&self, cmd: &mut Command) -> io::Result<()> {
        match &self.by {
            Confinement::Bubblewrap { tool } => {
                if cmd.get_program() != tool.as_os_str() {
                    return Err(io::Error::other(
                        "an agent's program was not started through its confinement",
                    ));
                }
                // bubblewrap would start and say it on stderr; the caller tells a missing program by
                // the error of the spawn
                let program = cmd.get_args().skip_while(|a| *a != "--").nth(1);
                match program.map(Path::new) {
                    Some(p) if p.is_absolute() && !p.exists() => {
                        Err(io::ErrorKind::NotFound.into())
                    }
                    _ => Ok(()),
                }
            }
            Confinement::None => Ok(()),
            Confinement::Landlock { scoped } => {
                ll::confine(cmd, &self.landlock(*scoped)).map_err(io::Error::other)
            }
        }
    }

    /// Landlock only allows, so the rule is what is left when the protected folders are taken away:
    /// every entry beside them, at each level above one. Read at every start: a folder may be new.
    fn landlock(&self, scoped: bool) -> ll::Plan {
        ll::Plan {
            read: here(&self.read_only).map(|(p, _)| p).collect(),
            read_write: beside(&[&self.protected[..], &self.read_only[..]].concat()),
            deny_network: false,
            scoped,
        }
    }
}

/// The paths that exist, resolved, and whether each is a folder.
pub(crate) fn here(paths: &[PathBuf]) -> impl Iterator<Item = (PathBuf, bool)> + '_ {
    paths.iter().filter_map(|p| {
        let real = p.canonicalize().ok()?;
        let dir = real.is_dir();
        Some((real, dir))
    })
}

/// Everything of the machine beside `paths`: every entry that holds none of them, at each level above
/// one.
pub(crate) fn beside(paths: &[PathBuf]) -> Vec<PathBuf> {
    let except: Vec<PathBuf> = here(paths).map(|(p, _)| p).collect();
    let mut out = Vec::new();
    allowed(Path::new("/"), &except, &mut out);
    out
}

/// The entries of `dir` that hold none of `except`, going down only where one does. A link is left
/// out: what it leads to has its own entry.
fn allowed(dir: &Path, except: &[PathBuf], out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if except.contains(&path) || entry.file_type().is_ok_and(|t| t.is_symlink()) {
            continue;
        }
        if except.iter().any(|e| e.starts_with(&path)) {
            allowed(&path, except, out);
        } else {
            out.push(path);
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
pub(crate) mod tests_support {
    /// Said by CI, whose machine has a sandbox: there a test of one fails instead of passing unseen.
    const REQUIRED: &str = "WRITER_REQUIRE_SANDBOX";

    /// The one way a test of the kernel's own confinement is left out.
    pub(crate) fn skip(missing: &str) {
        assert!(
            std::env::var_os(REQUIRED).is_none(),
            "{REQUIRED} is set and this machine has no sandbox: {missing}"
        );
        eprintln!("SKIP: {missing}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bwrap() -> Confinement {
        Confinement::Bubblewrap {
            tool: "/usr/bin/bwrap".into(),
        }
    }

    fn landlock(scoped: bool) -> Confinement {
        Confinement::Landlock { scoped }
    }

    /// The bus is where the confinement in force can keep an agent from it, and the label says when
    /// it cannot.
    #[test]
    fn the_bus_address_and_the_label_follow_the_confinement() {
        let private = Path::new("/run/writer");
        let (file, abstract_) = (
            bwrap().bus_address(private),
            landlock(true).bus_address(private),
        );
        assert_eq!(file, "unix:path=/run/writer/bus");
        assert!(abstract_.starts_with("unix:abstract=writer-secrets-"));
        assert_ne!(abstract_, landlock(true).bus_address(private));
        let label = |c: Confinement, bus: Option<&str>| c.label(bus);
        assert_eq!(label(bwrap(), Some(&file)), "confined (bubblewrap)");
        assert_eq!(
            label(landlock(true), Some(&abstract_)),
            "confined (Landlock, the secret store's key agent is reachable)"
        );
        // a server with no bus has nothing to reach
        assert_eq!(label(landlock(false), None), "confined (Landlock)");
        assert_eq!(label(Confinement::None, None), "not confined");
        // the wrong pair is told, never assumed, and the kernel is blamed only where it is the reason
        for (by, bus, want) in [
            (
                bwrap(),
                &abstract_,
                "confined (bubblewrap, secret store reachable)",
            ),
            (
                landlock(true),
                &file,
                "confined (Landlock, secret store reachable)",
            ),
            (
                landlock(false),
                &abstract_,
                "confined (Landlock, secret store reachable: kernel older than 6.12)",
            ),
        ] {
            assert_eq!(label(by, Some(bus)), want);
        }
    }

    fn folders() -> (tempfile::TempDir, Rule) {
        folders_in(&std::env::temp_dir())
    }

    fn folders_in(parent: &Path) -> (tempfile::TempDir, Rule) {
        let tmp = tempfile::tempdir_in(parent).unwrap();
        let root = tmp.path().canonicalize().unwrap();
        for dir in ["writer", "pass/store", "agents/shared", "agents/home"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        std::fs::write(root.join("phrase"), "x").unwrap();
        std::fs::write(root.join("writer/secrets.json"), "SECRET").unwrap();
        std::fs::write(root.join("agents/shared/rules"), "rules").unwrap();
        let rule = Rule {
            by: bwrap(),
            bus: None,
            protected: ["writer", "pass", "phrase", "not-there"]
                .map(|p| root.join(p))
                .into(),
            read_only: vec![root.join("agents/shared")],
        };
        (tmp, rule)
    }

    #[test]
    fn bubblewrap_covers_each_protected_path_and_keeps_the_rest() {
        let (_tmp, rule) = folders();
        let at = |p: &str| {
            let root = rule.read_only[0].parent().unwrap().parent().unwrap();
            root.join(p).to_string_lossy().into_owned()
        };
        let args = rule
            .bwrap_args()
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" ");
        for dir in ["writer", "pass"] {
            let p = at(dir);
            assert!(
                args.contains(&format!("--tmpfs {p} --remount-ro {p}")),
                "{args}"
            );
        }
        assert!(args.contains(&format!("--ro-bind /dev/null {}", at("phrase"))));
        let shared = at("agents/shared");
        assert!(args.contains(&format!("--ro-bind {shared} {shared}")));
        // bubblewrap would make a missing folder on the real disk
        assert!(!args.contains("not-there"));
        assert!(args.contains("--unshare-pid") && args.contains("--proc /proc"));
        assert!(!args.contains("--unshare-net") && !args.contains("--die-with-parent"));
        assert!(args.ends_with(" --"));
    }

    /// A program started without the wrapper is refused, so a new spawn site cannot forget it.
    #[test]
    fn a_command_that_skips_the_wrapper_does_not_start() {
        let (_tmp, rule) = folders();
        let program = Path::new("/usr/bin/true");
        assert!(rule.confine(&mut Command::new(program)).is_err());
        let mut cmd = rule.command(program);
        assert_eq!(cmd.get_program(), "/usr/bin/bwrap");
        assert_eq!(cmd.get_args().last(), Some(program.as_os_str()));
        assert!(rule.confine(&mut cmd).is_ok());
        // a program that is not there is told as a spawn tells it
        let gone = rule.confine(&mut rule.command(Path::new("/not/there")));
        assert_eq!(gone.unwrap_err().kind(), io::ErrorKind::NotFound);
        let free = Rule {
            by: Confinement::None,
            ..rule
        };
        assert_eq!(free.command(program).get_program(), program.as_os_str());
    }

    #[test]
    fn landlock_allows_what_is_beside_the_protected_folders_and_nothing_above_them() {
        let (_tmp, rule) = folders();
        let root = rule.read_only[0].parent().unwrap().parent().unwrap();
        let plan = rule.landlock(true);
        assert_eq!(plan.read, rule.read_only);
        assert!(plan.read_write.contains(&root.join("agents/home")));
        for kept in &rule.protected {
            for open in plan.read_write.iter().chain(&plan.read) {
                assert!(!kept.starts_with(open), "{} opens it", open.display());
            }
        }
        assert!(!plan.deny_network && plan.scoped);
    }

    /// Every way in, on a real kernel, under whatever this machine has ([`tests_support::skip`] where
    /// it has nothing).
    #[cfg(target_os = "linux")]
    #[test]
    fn a_confined_child_reaches_neither_the_folders_nor_the_bus() {
        let find = |n: &str| crate::plugin_env::which(n).ok().flatten();
        let mut all = vec![Confinement::detect(Os::Linux, &find)];
        if matches!(all[0], Confinement::Bubblewrap { .. }) && ll::check().is_ok() {
            all.push(landlock(ll::kernel_scopes()));
        }
        for by in all {
            if by == Confinement::None {
                return tests_support::skip("neither bubblewrap nor Landlock");
            }
            let (_tmp, mut rule) = folders();
            rule.by = by.clone();
            let root = rule.protected[0].parent().unwrap().to_path_buf();
            let address = by.bus_address(&rule.protected[0]);
            let (kind, name) = address
                .strip_prefix("unix:")
                .unwrap()
                .split_once('=')
                .unwrap();
            let _bus = listen(kind, name);
            let connect = match kind {
                "abstract" => format!("\\0{name}"),
                _ => name.to_string(),
            };
            std::os::unix::fs::symlink(
                root.join("writer/secrets.json"),
                root.join("agents/home/link"),
            )
            .unwrap();
            let script = format!(
                "cat {r}/writer/secrets.json {r}/agents/home/link {r}/agents/../writer/secrets.json; \
                 setsid -w cat {r}/writer/secrets.json; cat {r}/phrase; cat /proc/{pid}/root{r}/writer/secrets.json; \
                 echo x > {r}/writer/new; mv {r}/writer {r}/agents/home/w; echo x > {r}/agents/shared/rules; \
                 python3 -c 'import socket; s=socket.socket(socket.AF_UNIX); s.connect(\"{connect}\"); print(\"CONNECTED\")'; \
                 kill -0 {pid} && echo SIGNALLED; \
                 cat {r}/agents/shared/rules; echo note > {r}/agents/home/note; exit 7",
                r = root.display(),
                pid = std::process::id(),
            );
            let mut cmd = rule.command(Path::new("/bin/sh"));
            crate::host_env::apply(&mut cmd);
            cmd.args(["-c", &script]).current_dir(&root);
            rule.confine(&mut cmd).unwrap();
            let out = cmd.output().unwrap();
            let text = String::from_utf8_lossy(&out.stdout);
            let why = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(7), "{by:?}: {why}");
            assert!(
                !text.contains("SECRET") && !text.contains('x'),
                "{by:?}: {text}"
            );
            if by != landlock(false) {
                assert!(
                    !text.contains("CONNECTED") && !text.contains("SIGNALLED"),
                    "{by:?}: {text}"
                );
            }
            assert!(text.contains("rules"), "{by:?}: {text} {why}");
            assert!(root.join("agents/home/note").exists());
            assert!(root.join("writer/secrets.json").exists());
            assert!(!root.join("writer/new").exists());
            assert_eq!(
                std::fs::read_to_string(root.join("agents/shared/rules")).unwrap(),
                "rules"
            );
        }
    }

    /// What the Python sandbox starts under the same kernel is held no less: an install, which has the
    /// network, and a script reach neither the folders, the bus nor the server's process. Under
    /// Landlock with no scope (before Linux 6.12) a server installs nothing (`run::NO_INSTALL`), and a
    /// script can still signal.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_script_and_an_install_reach_neither_the_folders_nor_the_bus() {
        use crate::pysandbox::{Bubblewrap, Landlock, Policy, Reads, Sandbox};
        let find = |n: &str| crate::plugin_env::which(n).ok().flatten();
        let mut all: Vec<(Box<dyn Sandbox>, Confinement)> = Vec::new();
        if let Confinement::Bubblewrap { tool } = Confinement::detect(Os::Linux, &find) {
            all.push((
                Box::new(Bubblewrap { tool: tool.clone() }),
                Confinement::Bubblewrap { tool },
            ));
        }
        if ll::check().is_ok() {
            all.push((Box::new(Landlock), landlock(ll::kernel_scopes())));
        }
        if all.is_empty() {
            return tests_support::skip("neither bubblewrap nor Landlock");
        }
        for (sandbox, by) in all {
            // not in `/tmp`, which a run has for itself: it would see none of this with no rule at all
            let (_tmp, rule) = folders_in(Path::new("/var/tmp"));
            let root = rule.protected[0].parent().unwrap().to_path_buf();
            let address = by.bus_address(&rule.protected[0]);
            let (kind, name) = address
                .strip_prefix("unix:")
                .unwrap()
                .split_once('=')
                .unwrap();
            let _bus = listen(kind, name);
            let connect = match kind {
                "abstract" => format!("\\0{name}"),
                _ => name.to_string(),
            };
            let script = format!(
                "cat {r}/writer/secrets.json {r}/agents/shared/rules; \
                 python3 -c 'import socket; s=socket.socket(socket.AF_UNIX); s.connect(\"{connect}\"); print(\"CONNECTED\")'; \
                 kill -0 {pid} && echo SIGNALLED; echo END",
                r = root.display(),
                pid = std::process::id(),
            );
            let but = rule.protected.clone();
            let home = root.join("agents/home");
            let install = Policy {
                network: true,
                writes: vec![home.clone()],
                ..Policy::new(Reads::Everything { but }, home.clone())
            };
            let run = Policy {
                writes: vec![home.clone()],
                ..Policy::new(Reads::Only(vec![]), home)
            };
            for (what, policy) in [("install", install), ("script", run)] {
                let args = ["-c".into(), script.clone().into()];
                let wrapped = sandbox.wrap(&policy, Path::new("/bin/sh"), &args).unwrap();
                let mut cmd = Command::new(&wrapped.program);
                crate::host_env::apply(&mut cmd);
                cmd.args(&wrapped.args).current_dir(&policy.cwd);
                if let Some(plan) = &wrapped.confine {
                    ll::confine(&mut cmd, plan).unwrap();
                }
                let out = cmd.output().unwrap();
                let text = String::from_utf8_lossy(&out.stdout);
                let why = String::from_utf8_lossy(&out.stderr);
                assert!(text.contains("END"), "{by:?} {what}: {text} {why}");
                assert_eq!(
                    text.contains("rules"),
                    what == "install",
                    "{by:?} {what}: {why}"
                );
                assert!(!text.contains("SECRET"), "{by:?} {what}: {text}");
                let old_kernel = by == landlock(false);
                if !(old_kernel && what == "install") {
                    assert!(!text.contains("CONNECTED"), "{by:?} {what}: {text}");
                }
                if !old_kernel {
                    assert!(!text.contains("SIGNALLED"), "{by:?} {what}: {text}");
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    fn listen(kind: &str, name: &str) -> std::os::unix::net::UnixListener {
        use std::os::linux::net::SocketAddrExt;
        use std::os::unix::net::{SocketAddr, UnixListener};
        match kind {
            "abstract" => {
                UnixListener::bind_addr(&SocketAddr::from_abstract_name(name).unwrap()).unwrap()
            }
            _ => UnixListener::bind(name).unwrap(),
        }
    }
}
