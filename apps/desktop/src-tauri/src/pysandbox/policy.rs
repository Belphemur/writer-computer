//! The sandbox a script runs in: what a process may read, write and reach, and how each OS is
//! asked to enforce it (ADR 2026-11-30). A [`Policy`] is pure data; a [`Sandbox`] turns it and a
//! program into the command that runs the program confined:
//!
//! - macOS: `/usr/bin/sandbox-exec` with a generated SBPL profile (deny by default, `bsd.sb` for
//!   what any process needs, reads only from the system and the listed roots, writes only to the
//!   listed folders, no network unless asked). Paths travel as `-D` parameters, never spliced
//!   into the profile text.
//! - Linux, first choice: `bwrap` (bubblewrap): its own mount, pid, ipc, uts, user and net namespaces, the
//!   system read-only, the listed roots read-only, the listed folders writable, no network unless
//!   asked, killed with its parent.
//! - Linux, fallback when `bwrap` is missing or cannot start: Landlock (`landlock_sandbox.rs`),
//!   applied to the child before `exec` ([`Wrapped::confine`]); it refuses unless the kernel
//!   enforces the whole ruleset, and refuses an offline run on a kernel that cannot deny TCP.
//!   With none of the three there is no sandbox and nothing runs.
//!
//! Generating the profile or the argument list is separate from running it, so the tests read
//! both. Nothing here starts a process except [`Sandbox::check`].

use super::landlock_sandbox as ll;
use super::Error;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// What a confined process may read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reads {
    /// The system (libraries, the interpreter's own files) and these folders, nothing else: no
    /// home folder, no vault.
    Only(Vec<PathBuf>),
    /// The whole disk, read-only. For the install phase, which runs `uv` and no script of the
    /// agent's: `uv` has to find the interpreter wherever the person put it.
    Everything,
}

/// What a confined process may do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    pub reads: Reads,
    /// Folders (read and write); every other path is read-only or unreachable.
    pub writes: Vec<PathBuf>,
    /// Outbound network. Off for a script unless the person's setting says otherwise.
    pub network: bool,
    /// The working directory of the process.
    pub cwd: PathBuf,
}

impl Policy {
    /// The folders a [`Reads::Only`] policy adds to the system's.
    fn reads_roots(&self) -> impl Iterator<Item = &PathBuf> {
        match &self.reads {
            Reads::Only(roots) => roots.iter(),
            Reads::Everything => [].iter(),
        }
    }
}

/// The command a [`Sandbox`] makes of a program: run this instead, in `Policy::cwd`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wrapped {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    /// Landlock rules the child applies to itself before it executes (the program runs as it is,
    /// not through a wrapper); `None` for the sandboxes that are a wrapper.
    pub confine: Option<ll::Plan>,
}

/// One OS's way to confine a process. Small on purpose, so the tests of the runner use a fake.
pub trait Sandbox: Send + Sync {
    fn name(&self) -> &'static str;
    /// Does it work here (the tool is installed, and the kernel lets it start)? `Err` is the reason.
    fn check(&self) -> Result<(), String>;
    /// `program args` confined by `policy`. `Err`: a path the OS's rules cannot carry.
    fn wrap(&self, policy: &Policy, program: &Path, args: &[OsString]) -> Result<Wrapped, String>;
}

/// A script that has the network on Linux would reach localhost and the abstract unix sockets of
/// the host, which `--share-net` and Landlock cannot separate from the internet: the online tool
/// is not available there (ADR 2026-11-30, a later phase). The install phase is `uv`, not a script.
fn script_with_network(policy: &Policy) -> Result<(), String> {
    if policy.network && matches!(policy.reads, Reads::Only(_)) {
        return Err("online runs are not available on Linux yet: its sandbox cannot keep a script from localhost and the host's local sockets while the network is on".into());
    }
    Ok(())
}

fn text(path: &Path) -> Result<&str, String> {
    path.to_str()
        .filter(|s| !s.is_empty() && !s.contains('\0') && path.is_absolute())
        .ok_or_else(|| "a sandbox path must be absolute, non-empty plain text".to_string())
}

/// Run `cmd` to its end with no input and no output; `Ok` when it exits 0.
fn probe(mut cmd: Command) -> Result<(), String> {
    let out = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| e.kind().to_string())?;
    if out.status.success() {
        return Ok(());
    }
    let why = String::from_utf8_lossy(&out.stderr);
    Err(why
        .trim()
        .lines()
        .last()
        .unwrap_or("it exited with an error")
        .to_string())
}

// ---------- macOS: sandbox-exec ----------

/// Where macOS keeps it. Not looked up on PATH: a shim there must not stand in for the sandbox.
pub const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// Read-only system folders of a macOS profile: the OS, the command line tools, and the parts of
/// the Homebrew prefix an interpreter and its libraries live in (not `var`, `etc` or the rest).
const MAC_SYSTEM_READS: &[&str] = &[
    "/usr",
    "/bin",
    "/sbin",
    "/System",
    "/private/etc",
    "/Library/Developer/CommandLineTools",
    "/Library/Frameworks",
    "/opt/homebrew/Cellar",
    "/opt/homebrew/opt",
    "/opt/homebrew/lib",
    "/opt/homebrew/Frameworks",
    "/opt/homebrew/share",
    "/opt/homebrew/bin",
];

/// What a program resolving names and checking certificates reads, added when the run has the
/// network: the resolver files and the certificate stores, system and Homebrew (a Homebrew
/// Python's OpenSSL looks in its own `etc`). One list for every sandbox.
pub(super) const NETWORK_ETC: &[&str] = &[
    "/etc/resolv.conf",
    "/etc/hosts",
    "/etc/nsswitch.conf",
    "/etc/ssl",
    "/etc/ca-certificates",
    "/etc/pki",
    "/opt/homebrew/etc/openssl@3",
    "/opt/homebrew/etc/ca-certificates",
    "/usr/local/etc/openssl@3",
    "/usr/local/etc/ca-certificates",
];

/// The macOS sandbox.
#[derive(Debug, Clone)]
pub struct SandboxExec {
    pub tool: PathBuf,
}

/// The SBPL profile of `policy` and its `-D` parameters. Later rules win in SBPL, so every
/// allowance follows the denial it narrows.
fn sbpl(policy: &Policy) -> Result<(String, Vec<(String, String)>), String> {
    let mut params = Vec::new();
    let mut param = |prefix: &str, path: &Path| -> Result<String, String> {
        let key = format!("{prefix}{}", params.len());
        params.push((key.clone(), text(path)?.to_string()));
        Ok(format!("(subpath (param \"{key}\"))"))
    };
    let writes = policy
        .writes
        .iter()
        .map(|p| param("W", p))
        .collect::<Result<Vec<_>, _>>()?;
    let mut p = String::from("(version 1)\n");
    match &policy.reads {
        Reads::Everything => {
            // an install: everything works except writing outside the listed folders
            p.push_str("(allow default)\n(deny file-write*)\n");
            p.push_str("(allow file-write* (literal \"/dev/null\") (literal \"/dev/dtracehelper\") (subpath \"/dev/fd\"))\n");
            if !policy.network {
                p.push_str("(deny network*)\n");
            }
        }
        Reads::Only(roots) => {
            let roots = roots
                .iter()
                .map(|r| param("R", r))
                .collect::<Result<Vec<_>, _>>()?;
            let system_paths = || {
                MAC_SYSTEM_READS
                    .iter()
                    .chain(NETWORK_ETC.iter().filter(|_| policy.network))
            };
            let system: Vec<String> = system_paths()
                .map(|s| format!("(subpath \"{s}\")"))
                .collect();
            let listed = roots.join(" ");
            p.push_str("(deny default)\n(import \"bsd.sb\")\n(allow process-fork)\n");
            // `bsd.sb` allows metadata everywhere; take that back, then give it to the allowed paths
            p.push_str("(deny file-read-metadata)\n");
            // metadata (stat) only of the allowed paths and the folders above them, enough for a
            // path to resolve; the rest of the disk does not even show its files' existence
            let mut ancestors: Vec<PathBuf> = system_paths()
                .map(PathBuf::from)
                .chain(policy.reads_roots().cloned())
                .chain(policy.writes.iter().cloned())
                .flat_map(|path| {
                    path.ancestors()
                        .skip(1)
                        .map(Path::to_path_buf)
                        .collect::<Vec<_>>()
                })
                .collect();
            ancestors.sort();
            ancestors.dedup();
            let literals = ancestors
                .iter()
                .map(|a| param("A", a).map(|s| s.replacen("subpath", "literal", 1)))
                .collect::<Result<Vec<_>, _>>()?;
            // (the wildcard `file-read*` below does not bring metadata back after the denial)
            p.push_str(&format!(
                "(allow file-read-metadata {} {listed} {} {})\n",
                system.join(" "),
                writes.join(" "),
                literals.join(" ")
            ));
            p.push_str(&format!(
                "(allow file-read* process-exec* {} {listed})\n",
                system.join(" ")
            ));
            p.push_str(&format!("(allow file-map-executable {listed})\n"));
            if policy.network {
                // the internet, not the machine: no unix socket (the user's agents and Writer's
                // own socket are those), no localhost; only the system resolver's socket
                p.push_str("(allow network-outbound (remote ip))\n");
                p.push_str("(deny network-outbound (remote ip \"localhost:*\"))\n");
                p.push_str(
                    "(allow network-outbound (literal \"/private/var/run/mDNSResponder\"))\n",
                );
                p.push_str("(allow mach-lookup (global-name \"com.apple.dnssd.service\") (global-name \"com.apple.SystemConfiguration.configd\") (global-name \"com.apple.trustd\"))\n");
            }
        }
    }
    if !writes.is_empty() {
        p.push_str(&format!(
            "(allow file-read* file-write* {})\n",
            writes.join(" ")
        ));
    }
    Ok((p, params))
}

impl Sandbox for SandboxExec {
    fn name(&self) -> &'static str {
        "sandbox-exec"
    }

    fn check(&self) -> Result<(), String> {
        let mut cmd = Command::new(&self.tool);
        crate::host_env::apply(&mut cmd);
        cmd.args(["-p", "(version 1)(allow default)", "/usr/bin/true"]);
        probe(cmd)
    }

    fn wrap(&self, policy: &Policy, program: &Path, args: &[OsString]) -> Result<Wrapped, String> {
        let (profile, params) = sbpl(policy)?;
        let mut out: Vec<OsString> = vec!["-p".into(), profile.into()];
        for (k, v) in params {
            out.push("-D".into());
            out.push(format!("{k}={v}").into());
        }
        out.push(text(program)?.into());
        out.extend(args.iter().cloned());
        Ok(Wrapped {
            program: self.tool.clone(),
            args: out,
            confine: None,
        })
    }
}

// ---------- Linux: bubblewrap ----------

/// Read-only system folders and files of a bubblewrap sandbox (`--ro-bind-try`: bound when they
/// exist). `/etc` is not bound whole: only what a program needs to start, and the resolver and
/// certificates when the network is on.
const BWRAP_SYSTEM: &[&str] = &[
    "/usr",
    "/bin",
    "/sbin",
    "/lib",
    "/lib32",
    "/lib64",
    "/etc/ld.so.cache",
    "/etc/ld.so.conf",
    "/etc/ld.so.conf.d",
    "/etc/alternatives",
    "/etc/localtime",
];

/// The Linux sandbox.
#[derive(Debug, Clone)]
pub struct Bubblewrap {
    pub tool: PathBuf,
}

fn bwrap_args(policy: &Policy) -> Result<Vec<OsString>, String> {
    let mut a: Vec<OsString> = Vec::new();
    let mut push = |parts: &[&str]| a.extend(parts.iter().map(OsString::from));
    push(&["--die-with-parent", "--new-session", "--unshare-all"]);
    if policy.network {
        push(&["--share-net"]);
    }
    push(&["--cap-drop", "ALL"]);
    match &policy.reads {
        Reads::Everything => push(&["--ro-bind", "/", "/"]),
        Reads::Only(roots) => {
            for path in BWRAP_SYSTEM
                .iter()
                .chain(NETWORK_ETC.iter().filter(|_| policy.network))
            {
                push(&["--ro-bind-try", path, path]);
            }
            for root in roots {
                let r = text(root)?;
                push(&["--ro-bind", r, r]);
            }
        }
    }
    push(&["--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp"]);
    for w in &policy.writes {
        let w = text(w)?;
        push(&["--bind", w, w]);
    }
    push(&["--chdir", text(&policy.cwd)?, "--"]);
    Ok(a)
}

impl Sandbox for Bubblewrap {
    fn name(&self) -> &'static str {
        "bwrap"
    }

    fn check(&self) -> Result<(), String> {
        let mut cmd = Command::new(&self.tool);
        crate::host_env::apply(&mut cmd);
        cmd.args([
            "--unshare-all",
            "--die-with-parent",
            "--ro-bind",
            "/",
            "/",
            "/bin/sh",
            "-c",
            ":",
        ]);
        probe(cmd).map_err(|why| {
            format!("bwrap cannot start here ({why}); unprivileged user namespaces may be disabled")
        })
    }

    fn wrap(&self, policy: &Policy, program: &Path, args: &[OsString]) -> Result<Wrapped, String> {
        script_with_network(policy)?;
        let mut out = bwrap_args(policy)?;
        out.push(text(program)?.into());
        out.extend(args.iter().cloned());
        Ok(Wrapped {
            program: self.tool.clone(),
            args: out,
            confine: None,
        })
    }
}

// ---------- Linux: Landlock ----------

/// The Landlock fallback: no wrapper, the child restricts itself (`landlock_sandbox.rs`).
#[derive(Debug, Clone, Copy)]
pub struct Landlock;

impl Sandbox for Landlock {
    fn name(&self) -> &'static str {
        "landlock"
    }

    fn check(&self) -> Result<(), String> {
        ll::check()
    }

    fn wrap(&self, policy: &Policy, program: &Path, args: &[OsString]) -> Result<Wrapped, String> {
        script_with_network(policy)?;
        for p in policy.writes.iter().chain(std::iter::once(&policy.cwd)) {
            text(p)?;
        }
        Ok(Wrapped {
            program: text(program).map(PathBuf::from)?,
            args: args.to_vec(),
            confine: Some(ll::Plan::from_policy(policy)),
        })
    }
}

// ---------- the host's ----------

/// What to install, for a message.
pub fn install_hint(os: crate::platform::Os) -> &'static str {
    match os {
        crate::platform::Os::MacOs => "sandbox-exec ships with macOS",
        crate::platform::Os::Linux => {
            "install bubblewrap (apt install bubblewrap, dnf install bubblewrap)"
        }
    }
}

/// The first of `candidates` that works here; when none does, every reason, so the error tells
/// the person what each one lacked.
pub fn pick(candidates: Vec<Box<dyn Sandbox>>) -> Result<Box<dyn Sandbox>, Error> {
    let mut why = Vec::new();
    for c in candidates {
        match c.check() {
            Ok(()) => return Ok(c),
            Err(reason) => why.push(format!("{}: {reason}", c.name())),
        }
    }
    Err(Error::NoSandbox(why.join("; ")))
}

/// This machine's sandbox, checked: macOS `sandbox-exec`; Linux `bwrap`, else Landlock. `Err`
/// when there is none, and then nothing runs.
pub fn host(
    os: crate::platform::Os,
    find: &dyn Fn(&str) -> Option<PathBuf>,
) -> Result<Box<dyn Sandbox>, Error> {
    let mut candidates: Vec<Box<dyn Sandbox>> = Vec::new();
    match os {
        crate::platform::Os::MacOs => candidates.push(Box::new(SandboxExec {
            tool: PathBuf::from(SANDBOX_EXEC),
        })),
        crate::platform::Os::Linux => {
            if let Some(tool) = find("bwrap") {
                candidates.push(Box::new(Bubblewrap { tool }));
            }
            candidates.push(Box::new(Landlock));
        }
    }
    pick(candidates).map_err(|e| match (os, e) {
        (crate::platform::Os::Linux, Error::NoSandbox(why)) => {
            Error::NoSandbox(format!("{}; {why}", install_hint(os)))
        }
        (_, e) => e,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_policy(network: bool) -> Policy {
        Policy {
            reads: Reads::Only(vec!["/py/prefix".into(), "/data/envs/abc".into()]),
            writes: vec!["/data/runs/r1".into()],
            network,
            cwd: "/data/runs/r1".into(),
        }
    }

    #[test]
    fn the_macos_run_profile_denies_by_default_and_names_only_the_listed_paths() {
        let (p, params) = sbpl(&run_policy(false)).unwrap();
        assert!(p.starts_with("(version 1)\n(deny default)\n(import \"bsd.sb\")"));
        assert!(!p.contains("network") && !p.contains("(allow default)"));
        // every path is a parameter: none is written into the profile text
        for path in ["/py/prefix", "/data/envs/abc", "/data/runs/r1"] {
            assert!(!p.contains(path), "{path} leaked into the profile");
        }
        assert_eq!(
            params[..3],
            [
                ("W0".to_string(), "/data/runs/r1".to_string()),
                ("R1".to_string(), "/py/prefix".to_string()),
                ("R2".to_string(), "/data/envs/abc".to_string()),
            ]
        );
        // the rest are the folders above the allowed paths, for metadata only
        assert!(params[3..].iter().all(|(k, _)| k.starts_with('A')));
        assert!(params.iter().any(|(_, v)| v == "/opt/homebrew"));
        assert!(
            !p.contains("(subpath \"/opt/homebrew\")"),
            "Homebrew is not read whole"
        );
        assert!(!p.contains("(subpath \"/Library\")"));
        // the home folder is not a system read
        assert!(!p.contains("/Users") && !p.contains("(subpath \"/private/var\")"));
        assert!(p.contains("(allow file-read* file-write* (subpath (param \"W0\")))"));
    }

    #[test]
    fn the_macos_profile_opens_the_network_only_when_asked() {
        let (on, _) = sbpl(&run_policy(true)).unwrap();
        // the internet, never the machine: no `network*`, localhost denied, no unix socket allowed
        assert!(!on.contains("(allow network*)"));
        assert!(on.contains("(allow network-outbound (remote ip))"));
        assert!(on.contains("(deny network-outbound (remote ip \"localhost:*\"))"));
        assert!(!on.contains("remote unix-socket"));
        let install = Policy {
            reads: Reads::Everything,
            writes: vec!["/cache".into()],
            network: true,
            cwd: "/cache".into(),
        };
        let (p, _) = sbpl(&install).unwrap();
        assert!(p.contains("(allow default)\n(deny file-write*)"));
        assert!(!p.contains("(deny network*)"));
        let (offline, _) = sbpl(&Policy {
            network: false,
            ..install
        })
        .unwrap();
        assert!(offline.contains("(deny network*)"));
    }

    #[test]
    fn a_path_the_profile_cannot_carry_is_refused_not_escaped() {
        for bad in ["relative/dir", "", "/with\0nul"] {
            let policy = Policy {
                writes: vec![bad.into()],
                ..run_policy(false)
            };
            assert!(sbpl(&policy).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_macos_command_puts_the_program_after_the_profile() {
        let sb = SandboxExec {
            tool: SANDBOX_EXEC.into(),
        };
        let w = sb
            .wrap(
                &run_policy(false),
                Path::new("/env/bin/python"),
                &["-I".into(), "/data/runs/r1/script.py".into()],
            )
            .unwrap();
        assert_eq!(w.program, Path::new(SANDBOX_EXEC));
        let args: Vec<String> = w.args.iter().map(|a| a.to_string_lossy().into()).collect();
        assert_eq!(args[0], "-p");
        let at = args.iter().position(|a| a == "/env/bin/python").unwrap();
        assert_eq!(&args[at + 1..], ["-I", "/data/runs/r1/script.py"]);
        assert!(args.contains(&"W0=/data/runs/r1".to_string()));
    }

    fn strings(a: Vec<OsString>) -> Vec<String> {
        a.into_iter().map(|s| s.to_string_lossy().into()).collect()
    }

    #[test]
    fn the_bubblewrap_run_has_no_network_a_read_only_system_and_one_writable_folder() {
        let a = strings(bwrap_args(&run_policy(false)).unwrap());
        assert_eq!(
            &a[..3],
            ["--die-with-parent", "--new-session", "--unshare-all"]
        );
        assert!(!a.contains(&"--share-net".to_string()));
        assert!(!a.contains(&"/etc/resolv.conf".to_string()));
        let joined = a.join(" ");
        assert!(joined.contains("--cap-drop ALL"));
        assert!(joined.contains("--ro-bind-try /usr /usr"));
        assert!(joined.contains("--ro-bind /py/prefix /py/prefix"));
        assert!(joined.contains("--bind /data/runs/r1 /data/runs/r1"));
        assert!(joined.ends_with("--chdir /data/runs/r1 --"));
        // the home folder is never bound; only the one writable bind exists
        assert_eq!(a.iter().filter(|s| *s == "--bind").count(), 1);
        assert!(!joined.contains("--ro-bind / /"));
    }

    #[test]
    fn bubblewrap_shares_the_network_and_the_resolver_only_when_asked() {
        let a = strings(bwrap_args(&run_policy(true)).unwrap());
        assert!(a.contains(&"--share-net".to_string()));
        assert!(a
            .join(" ")
            .contains("--ro-bind-try /etc/resolv.conf /etc/resolv.conf"));
        let everything = Policy {
            reads: Reads::Everything,
            ..run_policy(false)
        };
        let a = strings(bwrap_args(&everything).unwrap()).join(" ");
        assert!(a.contains("--ro-bind / /"));
    }

    #[test]
    fn bubblewrap_wraps_the_program_after_the_double_dash() {
        let bw = Bubblewrap {
            tool: "/usr/bin/bwrap".into(),
        };
        let w = bw
            .wrap(
                &run_policy(false),
                Path::new("/env/bin/python"),
                &["-I".into()],
            )
            .unwrap();
        let a = strings(w.args);
        let dash = a.iter().rposition(|s| s == "--").unwrap();
        assert_eq!(&a[dash + 1..], ["/env/bin/python", "-I"]);
        assert_eq!(w.program, Path::new("/usr/bin/bwrap"));
    }

    struct Fake(&'static str, bool);

    impl Sandbox for Fake {
        fn name(&self) -> &'static str {
            self.0
        }
        fn check(&self) -> Result<(), String> {
            self.1
                .then_some(())
                .ok_or_else(|| "cannot start".to_string())
        }
        fn wrap(&self, _: &Policy, program: &Path, args: &[OsString]) -> Result<Wrapped, String> {
            Ok(Wrapped {
                program: program.to_path_buf(),
                args: args.to_vec(),
                confine: None,
            })
        }
    }

    #[test]
    fn bwrap_comes_first_and_landlock_is_the_fallback_when_it_cannot_start() {
        let both: Vec<Box<dyn Sandbox>> = vec![
            Box::new(Fake("bwrap", true)),
            Box::new(Fake("landlock", true)),
        ];
        assert_eq!(pick(both).unwrap().name(), "bwrap");
        let broken: Vec<Box<dyn Sandbox>> = vec![
            Box::new(Fake("bwrap", false)),
            Box::new(Fake("landlock", true)),
        ];
        assert_eq!(pick(broken).unwrap().name(), "landlock");
    }

    #[test]
    fn with_no_sandbox_the_error_lists_why_each_failed_and_says_nothing_runs() {
        let none: Vec<Box<dyn Sandbox>> = vec![
            Box::new(Fake("bwrap", false)),
            Box::new(Fake("landlock", false)),
        ];
        let text = pick(none).err().unwrap().to_string();
        assert!(
            text.contains("bwrap: cannot start") && text.contains("landlock: cannot start"),
            "{text}"
        );
        assert!(text.contains("does not run code without one"), "{text}");
    }

    #[test]
    fn landlock_wraps_nothing_and_carries_the_plan_for_the_child() {
        // the rules are built the same on every OS; only enforcing them is Linux
        // a script with the network is not available under Landlock or bwrap
        for s in [
            &Landlock as &dyn Sandbox,
            &Bubblewrap {
                tool: "/bwrap".into(),
            },
        ] {
            let e = s.wrap(&run_policy(true), Path::new("/p"), &[]).unwrap_err();
            assert!(e.contains("not available on Linux"), "{e}");
        }
        let w = Landlock.wrap(
            &run_policy(false),
            Path::new("/env/bin/python"),
            &["-I".into()],
        );
        let w = w.unwrap();
        assert_eq!(w.program, Path::new("/env/bin/python"));
        assert_eq!(w.args, ["-I"]);
        let plan = w.confine.unwrap();
        assert!(plan.deny_network && plan.read_write.contains(&"/data/runs/r1".into()));
    }
}
