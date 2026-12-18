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

use super::grants::{Grant, Hidden};
use super::landlock_sandbox as ll;
use super::Error;
use crate::process_run::SandboxPair;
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

/// The size of a run's own `/tmp` under bubblewrap (ADR 2026-12-10, 3).
pub const TMP_BYTES: u64 = 256 << 20;

/// The size of the empty folder bubblewrap puts over a hidden folder of the vault (`.git`...).
pub const HIDDEN_TMP_BYTES: u64 = 1 << 20;

/// What a confined process may do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    pub reads: Reads,
    /// Folders (read and write); every other path is read-only or unreachable.
    pub writes: Vec<PathBuf>,
    /// Folders of the user's home the run was granted (ADR 2026-12-04), resolved: read-only, or
    /// read and write when the grant says so. Only a [`Reads::Only`] policy has any.
    pub grants: Vec<Grant>,
    /// Outbound network. Off for a script unless the person's setting says otherwise.
    pub network: bool,
    /// The working directory of the process.
    pub cwd: PathBuf,
    /// Copy-on-write layers of the vault (ADR 2026-12-10, 3b): bubblewrap only, empty elsewhere.
    pub overlays: Vec<Overlay>,
    /// The chat's temp folder (ADR 2026-12-17): read and write like [`Policy::writes`] on every
    /// sandbox, and bubblewrap also binds it at `/tmp` in place of the run's own tmpfs. `None`: the
    /// run's temp is its own. Never a grant: it lifts or adds no socket rule.
    pub tmp: Option<Tmp>,
    /// The run's pair of files for the macOS sweep (ADR 2026-12-18, 3): one the run may read, one
    /// it may not, in a folder no phase of the run can write, rename or delete in (the profile
    /// says so, the install phase's too). Bubblewrap and Landlock do not use it.
    pub pair: Option<SandboxPair>,
}

/// The chat's temp folder as a run gets it ([`Policy::tmp`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tmp {
    /// Canonical (the sandbox matches real paths).
    pub path: PathBuf,
    /// Its files the run must not see (a hard link, `chat_tmp::Room::hard_links`): hidden like a
    /// grant's ([`Grant::hidden`]), at `/tmp` too under bubblewrap.
    pub hidden: Vec<Hidden>,
}

/// One vault folder shown to the script as a writable overlay: the real folder below, what the run
/// changes in `upper`, never in the folder itself (`bwrap --overlay-src`, `--overlay`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overlay {
    /// The real folder, canonical.
    pub lower: PathBuf,
    /// The layer's own folders, outside the run's folder so the script cannot reach them.
    pub upper: PathBuf,
    pub work: PathBuf,
    /// Where the script sees it: `vault/<rel>` of the run's folder.
    pub dest: PathBuf,
    /// What inside it the script must not see (real paths under `lower`).
    pub hidden: Vec<Hidden>,
    /// What it shows from elsewhere over what it hides: (a folder of the run's own, where under
    /// `dest`, writable). The one use is a skill run's staged folder at the skill's vault path,
    /// read-only, with its `references/` and `assets/` writable after it (ADR 2026-12-12 addendum
    /// 2026-12-15, point 2, and "Decided with the maintainer"); empty otherwise.
    pub shown: Vec<(PathBuf, PathBuf, bool)>,
}

/// How a run sees the vault paths it named (ADR 2026-12-10, 3b), best first: a copy-on-write layer
/// where the machine has one, else the read-only mounts with only the written paths staged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layer {
    /// macOS on APFS: each named path cloned (blocks shared until written) into the run's folder.
    Clone,
    /// bubblewrap with overlay support (probed once per session).
    Overlay,
    /// The fallback.
    Mounts,
}

/// A skill run's write-back of its own `references/` and `assets/` under bubblewrap's overlay (ADR
/// 2026-12-12 addendum, decided with the maintainer, point 7): off until a real run has checked the
/// binds. To turn it on, run the four `pysandbox::tests::real::` skill tests
/// (`a_real_skill_run_changes_its_own_data_through_the_copy_back`,
/// `a_real_project_skill_run_changes_its_data_by_its_vault_path_with_agent_folders_shown`,
/// `a_global_skill_and_a_plain_run_write_nothing_of_a_skill`,
/// `a_real_skill_run_reads_its_own_folder_and_its_writes_stay_in_the_run`) under bubblewrap with
/// overlays. Turning it on changes no approval key: a run's data changes are granted by a
/// remembered "Keep these changes" (`SkillRun::data_writes`), asked when a run first writes them.
pub const OVERLAY_SKILL_DATA_WRITES: bool = false;

impl Layer {
    /// Can a vault or project skill's run change its own data on this layer? The tree layers (the
    /// macOS clone, the fallback, Landlock) can; the overlay only once [`OVERLAY_SKILL_DATA_WRITES`].
    pub fn writes_skill_data(self) -> bool {
        self != Layer::Overlay || OVERLAY_SKILL_DATA_WRITES
    }
}

impl Overlay {
    /// Where the script sees the hidden entry `h` of this overlay: its path under `lower`, at the
    /// same place under `dest`. `None` for one outside `lower`.
    pub fn hidden_at(&self, h: &Hidden) -> Option<PathBuf> {
        h.path
            .strip_prefix(&self.lower)
            .ok()
            .map(|inside| self.dest.join(inside))
    }
}

impl Policy {
    /// A policy that reads `reads`, writes nothing, has no grants, no network, and no overlay, run in `cwd`. Code that is built on one OS only (the Landlock check) uses this and
    /// struct update, so a field added here cannot leave it behind.
    pub fn new(reads: Reads, cwd: PathBuf) -> Policy {
        Policy {
            reads,
            writes: Vec::new(),
            grants: Vec::new(),
            network: false,
            cwd,
            overlays: Vec::new(),
            tmp: None,
            pair: None,
        }
    }

    /// Every folder the run reads and writes: [`Policy::writes`] and the chat's temp folder.
    pub fn writable(&self) -> impl Iterator<Item = &PathBuf> {
        self.writes.iter().chain(self.tmp.iter().map(|t| &t.path))
    }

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
    /// A seccomp program (the kernel's `sock_filter` array, as bytes) bubblewrap reads from a pipe
    /// (`--seccomp`, [`SECCOMP_FD`] in `args`): `None` for the sandboxes that need none.
    pub seccomp: Option<Vec<u8>>,
}

/// One OS's way to confine a process. Small on purpose, so the tests of the runner use a fake.
pub trait Sandbox: Send + Sync {
    fn name(&self) -> &'static str;
    /// Does it work here (the tool is installed, and the kernel lets it start)? `Err` is the reason.
    fn check(&self) -> Result<(), String>;
    /// `program args` confined by `policy`. `Err`: a path the OS's rules cannot carry.
    fn wrap(&self, policy: &Policy, program: &Path, args: &[OsString]) -> Result<Wrapped, String>;
    /// The best layer this sandbox can give the vault on this machine; [`Layer::Mounts`] when none.
    fn layer(&self) -> Layer {
        Layer::Mounts
    }
    /// Would this very overlay mount (these folders on these file systems)? Tried before the run
    /// that needs it, so a failure there is a run on the mounts, not a failed run.
    fn overlay_usable(&self, _: &Overlay) -> bool {
        true
    }
    /// Can it hide entries inside a bound folder (credential files, login tokens)? Landlock only
    /// adds rules, so it cannot: a run that needs it refuses there, and the chat's saved tool
    /// results are left out of the run (`run::fit_reach`).
    fn can_hide(&self) -> bool {
        true
    }
    /// Does it end every process a run started, with the run? Bubblewrap's own process namespace
    /// does; on macOS `process_run`'s sweep looks for the rest and says when it could not (the
    /// chat's temp folder is then tainted). Landlock alone has the process group only: a child
    /// that left it outlives the run, so the chat's temp folder is not shared with such a run
    /// (`run::fit_tmp`). On macOS this is [`Sandbox::uses_pair`] unless a sandbox says otherwise:
    /// the sweep finds the rest only by the pair, so a sandbox with none ends nothing past the
    /// group (one fact, not two defaults that can disagree).
    fn ends_descendants(&self) -> bool {
        !cfg!(target_os = "macos") || self.uses_pair()
    }
    /// Does its profile carry the run's pair of files ([`Policy::pair`]), so the macOS sweep can
    /// tell the run's processes by their sandbox? A sandbox that applies none (the test doubles)
    /// has no pair made: its run's first process would never answer the positive control.
    fn uses_pair(&self) -> bool {
        false
    }
}

/// The file descriptor number bubblewrap's `--seccomp` is given: replaced by the real one when the
/// filter's pipe is made (`run.rs`), since a fixed number could be the spawn's own.
pub const SECCOMP_FD: &str = "{seccomp-fd}";

/// A script that has the network under Landlock would reach localhost and the host's local sockets,
/// which Landlock cannot separate from the internet: an online script run needs bubblewrap there
/// (ADR 2026-11-30 addendum 2026-12-12). Bubblewrap shares the host network and refuses
/// `socket(AF_UNIX)` for such a run (see `needs_unix_socket_filter`); localhost TCP stays reachable
/// there, the spec's known limit. The install phase is `uv`, not a script, and keeps the network
/// under either sandbox.
fn script_with_network(policy: &Policy) -> Result<(), String> {
    if policy.network && matches!(policy.reads, Reads::Only(_)) {
        return Err("online runs need bubblewrap on Linux (install it): Landlock cannot keep a script from localhost and the host's local sockets while the network is on; run without online=true".into());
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

/// The machine's shared temp folders, every spelling: never a run's own (its temp is under its run
/// folder, or the chat's temp folder). The one list: the macOS profile denies them
/// ([`machine_tmp_deny`]) and the run's report says a refused write to one names the chat's
/// folder (`run::missed_the_machine_tmp`).
pub(super) const MACHINE_TMP: [&str; 4] = ["/tmp", "/private/tmp", "/var/tmp", "/private/var/tmp"];

/// The profile line that denies [`MACHINE_TMP`].
fn machine_tmp_deny() -> String {
    let paths: Vec<String> = MACHINE_TMP
        .iter()
        .map(|t| format!("(subpath \"{t}\")"))
        .collect();
    format!("(deny file-write* file-read* {})\n", paths.join(" "))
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
        .writable()
        .map(|p| param("W", p))
        .collect::<Result<Vec<_>, _>>()?;
    let mut p = String::from("(version 1)\n");
    // what a run must not see, last: after every allowance, the writes' included (the chat's temp
    // folder is one of them and may hide a hard link)
    let mut hiding = String::new();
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
            // a grant is a parameter like any path: never text of the profile
            let granted = policy
                .grants
                .iter()
                .map(|g| {
                    // one file is a literal, a folder a subpath
                    param("G", &g.path).map(|rule| {
                        if g.file {
                            rule.replacen("subpath", "literal", 1)
                        } else {
                            rule
                        }
                    })
                })
                .collect::<Result<Vec<_>, _>>()?;
            let granted_writable: Vec<&String> = policy
                .grants
                .iter()
                .zip(&granted)
                .filter(|(g, _)| g.writable())
                .map(|(_, rule)| rule)
                .collect();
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
            // the machine's shared temp folders are never the run's: its own is `<run folder>/tmp`,
            // or the chat's temp folder (`TMPDIR`), allowed below with the writes
            p.push_str(&machine_tmp_deny());
            // `bsd.sb` allows metadata everywhere; take that back, then give it to the allowed paths
            p.push_str("(deny file-read-metadata)\n");
            // metadata (stat) only of the allowed paths and the folders above them, enough for a
            // path to resolve; the rest of the disk does not even show its files' existence
            let mut ancestors: Vec<PathBuf> = system_paths()
                .map(PathBuf::from)
                .chain(policy.reads_roots().cloned())
                .chain(policy.writable().cloned())
                .chain(policy.grants.iter().map(|g| g.path.clone()))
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
                "(allow file-read-metadata {} {listed} {} {} {})\n",
                system.join(" "),
                writes.join(" "),
                granted.join(" "),
                literals.join(" ")
            ));
            p.push_str(&format!(
                "(allow file-read* process-exec* {} {listed})\n",
                system.join(" ")
            ));
            if !granted.is_empty() {
                // read for every grant, write for the ones that said so; nothing executes there
                p.push_str(&format!("(allow file-read* {})\n", granted.join(" ")));
            }
            // unix sockets inside a folder the user allowed them for, and nowhere else
            let granted_sockets: Vec<&String> = policy
                .grants
                .iter()
                .zip(&granted)
                .filter(|(g, _)| g.sockets)
                .map(|(_, rule)| rule)
                .collect();
            if !granted_sockets.is_empty() {
                p.push_str(&format!(
                    "(allow network-outbound {})\n",
                    granted_sockets
                        .iter()
                        .map(|s| s.as_str())
                        .collect::<Vec<_>>()
                        .join(" ")
                ));
            }
            // credential files and login tokens inside a granted folder, whatever else allows them
            let hidden = hidden_of(policy)
                .into_iter()
                .map(|h| {
                    param("H", &h.path).map(|rule| {
                        if h.dir {
                            rule
                        } else {
                            rule.replacen("subpath", "literal", 1)
                        }
                    })
                })
                .collect::<Result<Vec<_>, _>>()?;
            if !granted_writable.is_empty() {
                p.push_str(&format!(
                    "(allow file-write* {})\n",
                    granted_writable
                        .iter()
                        .map(|s| s.as_str())
                        .collect::<Vec<_>>()
                        .join(" ")
                ));
            }
            p.push_str(&format!("(allow file-map-executable {listed})\n"));
            if !hidden.is_empty() {
                hiding.push_str(&format!(
                    "(deny file-read* file-write* {})\n",
                    hidden.join(" ")
                ));
            }
            // a rename of a folder above a hidden entry would move it out of the deny rule
            let guarded = hidden_parents(policy)
                .iter()
                .map(|d| param("P", d).map(|s| s.replacen("subpath", "literal", 1)))
                .collect::<Result<Vec<_>, _>>()?;
            if !guarded.is_empty() {
                hiding.push_str(&format!("(deny file-write* {})\n", guarded.join(" ")));
            }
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
    // The run's pair of files (ADR 2026-12-18, 3): it may read one and not the other, and nothing
    // else on the machine answers that way, so the sweep can tell its processes. No phase may
    // write, rename or delete in the folder or rename or delete the folder (nor the folder above
    // it): the answer follows the path, so a run that could remove or relink the readable file
    // would stop being recognised. The denial of the other file is a literal after every
    // allowance, in `hiding` below.
    if let Some(pair) = &policy.pair {
        // a writable folder above the pair's would let a run rename that ancestor, and the pair
        // with it (the profile guards the pair's folder and its parent only)
        let granted_writes = policy
            .grants
            .iter()
            .filter(|g| g.writable())
            .map(|g| &g.path);
        if policy
            .writable()
            .chain(granted_writes)
            .any(|w| pair.dir.starts_with(w))
        {
            return Err("a writable folder holds the run's own sandbox files".into());
        }
        let readable = param("Q", &pair.readable)?.replacen("subpath", "literal", 1);
        if matches!(policy.reads, Reads::Only(_)) {
            // (an install reads everything already)
            p.push_str(&format!("(allow file-read* {readable})\n"));
        }
        hiding.push_str(&format!("(deny file-write* {})\n", param("Q", &pair.dir)?));
        if let Some(parent) = pair.dir.parent() {
            let parent = param("Q", parent)?.replacen("subpath", "literal", 1);
            hiding.push_str(&format!("(deny file-write* {parent})\n"));
        }
        let denied = param("Q", &pair.denied)?.replacen("subpath", "literal", 1);
        hiding.push_str(&format!("(deny file-read* {denied})\n"));
    }
    // The chat's temp folder itself (ADR 2026-12-17): a run may write in it, never remove, rename,
    // replace or change the mode of the folder (it could put a link of its own at its path, and
    // everything that uses the folder as the chat's own would follow it), and never make a
    // symbolic link or a hard link inside it, where one would lead anywhere. Where the sandbox
    // cannot say so (bubblewrap binds the folder, so it cannot be removed or renamed; Landlock has
    // no such rule), the identity check (`TempRoot::intact`) and the room look are the guard.
    if let Some(t) = &policy.tmp {
        let root = param("T", &t.path)?.replacen("subpath", "literal", 1);
        hiding.push_str(&format!("(deny file-write* {root})\n"));
        let below = param("T", &t.path)?;
        // (`require-all`: the filters of one rule are alternatives, and a bare `vnode-type` beside
        // a path would deny every new file; probed on macOS: a file, a folder and a rename still
        // work, a symlink made or moved in does not)
        hiding.push_str(&format!(
            "(deny file-write-create (require-all (vnode-type SYMLINK) {below}))\n"
        ));
        // nor a hard link in it (probed: a name in the folder for a file of a folder the run may
        // write would be edited in both places by whoever edits the folder's copy)
        hiding.push_str(&format!("(deny file-link {below})\n"));
    }
    p.push_str(&hiding);
    Ok((p, params))
}

impl Sandbox for SandboxExec {
    fn uses_pair(&self) -> bool {
        cfg!(target_os = "macos")
    }

    fn layer(&self) -> Layer {
        if cfg!(target_os = "macos") {
            Layer::Clone
        } else {
            Layer::Mounts
        }
    }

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
            seccomp: None,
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

/// What the run must not see inside its grants: each grant's hidden things, except one that is
/// itself granted by its own path, which the user chose explicitly (a grant inside a login-token
/// folder is refused when resolved, so none is under a hidden one).
fn hidden_of(policy: &Policy) -> Vec<&Hidden> {
    policy
        .grants
        .iter()
        .flat_map(|g| g.hidden.iter())
        .chain(policy.tmp.iter().flat_map(|t| t.hidden.iter()))
        .filter(|h| !policy.grants.iter().any(|g| g.path == h.path))
        .collect()
}

/// The folders between a writable grant and each thing hidden inside it (the grant's own folder
/// excluded: renaming it needs write in a folder that is not granted). Renaming one of them moves
/// the hidden entry to a name the deny rule does not cover, so macOS denies writing to each.
fn hidden_parents(policy: &Policy) -> Vec<PathBuf> {
    let hidden = hidden_of(policy);
    let mut out: Vec<PathBuf> = Vec::new();
    let folders = policy
        .grants
        .iter()
        .filter(|g| g.writable() && !g.file)
        .map(|g| &g.path)
        .chain(policy.tmp.iter().map(|t| &t.path));
    for folder in folders {
        for h in hidden.iter().filter(|h| h.path.starts_with(folder)) {
            out.extend(
                h.path
                    .ancestors()
                    .skip(1)
                    .take_while(|a| *a != folder && a.starts_with(folder))
                    .map(Path::to_path_buf),
            );
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Does a run with these grants need the filter that refuses `socket(AF_UNIX)`? A read-only bind
/// does not stop `connect()` to a socket inside the folder (Docker Desktop's, an SSH agent's); only
/// a folder the user allowed sockets for lifts it, and then it is lifted for the whole run. So a
/// run that mixes a folder allowed sockets with another folder that holds a socket and is not
/// allowed is refused: the filter cannot be lifted for one folder.
fn needs_unix_socket_filter(policy: &Policy) -> Result<bool, String> {
    // the chat's saved tool results are no grant: a run that asks nothing is the same with or
    // without them (a reach that held a socket at the look was left out, `run::fit_reach`)
    if policy.grants.iter().all(|g| g.reach) {
        // an online script run shares the host network (`--share-net`), so abstract unix sockets
        // would reach the host's agents even with no folder granted: refuse them too. An install
        // (`Reads::Everything`, run by `uv` alone) needs none.
        return Ok(policy.network && matches!(policy.reads, Reads::Only(_)));
    }
    super::grants::check_socket_mix(&policy.grants).map_err(String::from)?;
    Ok(!policy.grants.iter().any(|g| g.sockets))
}

/// Does this bubblewrap (and kernel) give an unprivileged overlay? One trivial run, made once per
/// session by the caller: `--overlay` needs bubblewrap 0.11 and overlayfs in a user namespace.
fn overlay_works(tool: &Path) -> bool {
    let base = std::env::temp_dir().join(format!(
        "writer-overlay-probe-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let dirs = ["lower", "upper", "work", "dest"].map(|d| base.join(d));
    let ok = dirs.iter().all(|d| std::fs::create_dir_all(d).is_ok())
        && overlay_mounts(tool, &dirs[0], &dirs[1], &dirs[2], &dirs[3]);
    let _ = std::fs::remove_dir_all(&base);
    ok
}

/// One run of `true` with `lower` shown at `dest` as an overlay over `upper` and `work`.
fn overlay_mounts(tool: &Path, lower: &Path, upper: &Path, work: &Path, dest: &Path) -> bool {
    let mut cmd = Command::new(tool);
    crate::host_env::apply(&mut cmd);
    cmd.args([
        "--unshare-all",
        "--die-with-parent",
        "--ro-bind",
        "/",
        "/",
        "--overlay-src",
    ]);
    cmd.arg(lower)
        .arg("--overlay")
        .arg(upper)
        .arg(work)
        .arg(dest);
    cmd.args(["/bin/sh", "-c", ":"]);
    probe(cmd).is_ok()
}

#[cfg(test)]
pub(super) fn bwrap_args(policy: &Policy) -> Result<Vec<OsString>, String> {
    bwrap_args_with(policy, false)
}

/// `sized`: this bubblewrap takes `--size` (0.9 and later), so the run's `/tmp` is capped at
/// [`TMP_BYTES`]; else a plain tmpfs bounded by the memory limits and `RLIMIT_FSIZE` per file.
fn bwrap_args_with(policy: &Policy, sized: bool) -> Result<Vec<OsString>, String> {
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
    push(&["--proc", "/proc", "--dev", "/dev"]);
    match &policy.tmp {
        // the chat's temp folder at `/tmp` too, so a literal `/tmp/x` is the chat's (ADR
        // 2026-12-17, 2); it is also bound at its own path with the writes below
        Some(tmp) => push(&["--bind", text(&tmp.path)?, "/tmp"]),
        // the run's own `/tmp`: a tmpfs of its own, in memory, gone with the sandbox (ADR
        // 2026-12-10, 3)
        None => {
            if sized {
                push(&["--size", &TMP_BYTES.to_string()]);
            }
            push(&["--tmpfs", "/tmp"]);
        }
    }
    for w in policy.writable() {
        let w = text(w)?;
        push(&["--bind", w, w]);
    }
    // the resolved folder only: a link inside it that leads out is not there to follow
    for g in &policy.grants {
        let path = text(&g.path)?;
        push(&[
            if g.writable() { "--bind" } else { "--ro-bind" },
            path,
            path,
        ]);
    }
    // the vault's copy-on-write layers, then what each must not show
    for o in &policy.overlays {
        let (lower, upper, work, dest) = (
            text(&o.lower)?,
            text(&o.upper)?,
            text(&o.work)?,
            text(&o.dest)?,
        );
        push(&["--overlay-src", lower, "--overlay", upper, work, dest]);
        for h in &o.hidden {
            let at = o.hidden_at(h).ok_or("a hidden path outside its folder")?;
            let at = text(&at)?.to_string();
            if h.dir {
                // a hidden folder stays empty: its memory is capped where bubblewrap can, so a
                // script cannot fill it (what it writes there is discarded anyway)
                if sized {
                    push(&["--size", &HIDDEN_TMP_BYTES.to_string()]);
                }
                push(&["--tmpfs", &at]);
            } else {
                push(&["--ro-bind", "/dev/null", &at]);
            }
        }
        // after what it hides: a bind inside a hidden folder's empty tmpfs shows that one folder
        // and nothing else of what the tmpfs covers
        for (from, at, writable) in &o.shown {
            push(&[
                if *writable { "--bind" } else { "--ro-bind" },
                text(from)?,
                text(at)?,
            ]);
        }
    }
    // credential files and login tokens inside a granted folder: an empty file or folder over them
    for h in hidden_of(policy) {
        let path = text(&h.path)?;
        if h.dir {
            push(&["--tmpfs", path]);
        } else {
            push(&["--ro-bind", "/dev/null", path]);
        }
    }
    // and what the chat's temp folder hides, at `/tmp` too: that bind was made before the covers
    // above, so they are not seen through it
    if let Some(t) = &policy.tmp {
        for h in &t.hidden {
            let rel = h
                .path
                .strip_prefix(&t.path)
                .map_err(|_| "a hidden path outside its folder")?;
            let at = Path::new("/tmp").join(rel);
            let at = text(&at)?;
            if h.dir {
                push(&["--tmpfs", at]);
            } else {
                push(&["--ro-bind", "/dev/null", at]);
            }
        }
    }
    // The run's root is bubblewrap's own in-memory folder, writable unless told otherwise, and the
    // folders above each bind (a home folder above a grant) are made in it. Left writable, a
    // script could "write" a file in a home folder that exists only for the run and vanishes with
    // it; read-only, that fails as it does on macOS. Only the root: the binds, `/tmp` and the
    // run's folder are their own mounts. It applies to every run that is not an install and must
    // stay after every mount operation (`--bind`, `--ro-bind`, `--tmpfs`), which cannot make its
    // mount point in a read-only root: the argv test pins the order.
    if matches!(policy.reads, Reads::Only(_)) {
        push(&["--remount-ro", "/"]);
    }
    if needs_unix_socket_filter(policy)? {
        push(&["--seccomp", SECCOMP_FD]);
    }
    push(&["--chdir", text(&policy.cwd)?, "--"]);
    Ok(a)
}

impl Bubblewrap {
    /// Does this bubblewrap take `--size` before `--tmpfs`? One trial run per session.
    fn tmpfs_size(&self) -> bool {
        static SIZED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *SIZED.get_or_init(|| {
            let mut cmd = Command::new(&self.tool);
            crate::host_env::apply(&mut cmd);
            cmd.args([
                "--unshare-all",
                "--die-with-parent",
                "--ro-bind",
                "/",
                "/",
                "--size",
                "1048576",
                "--tmpfs",
                "/tmp",
                "/bin/sh",
                "-c",
                ":",
            ]);
            probe(cmd).is_ok()
        })
    }
}

/// `trial()` for `key`, remembering only a success in `worked`: a failure may be the machine's
/// passing state (a full disk, a busy kernel), so the next call tries again (`Engine::layer_for`
/// keeps no failure either).
fn succeeded_once(
    worked: &std::sync::Mutex<std::collections::HashSet<PathBuf>>,
    key: &Path,
    trial: impl FnOnce() -> bool,
) -> bool {
    if worked.lock().is_ok_and(|w| w.contains(key)) {
        return true;
    }
    let ok = trial();
    if ok {
        if let Ok(mut w) = worked.lock() {
            w.insert(key.to_path_buf());
        }
    }
    ok
}

impl Sandbox for Bubblewrap {
    /// Its PID namespace ends with the run, on any system it is built for.
    fn ends_descendants(&self) -> bool {
        true
    }

    fn name(&self) -> &'static str {
        "bwrap"
    }

    fn overlay_usable(&self, o: &Overlay) -> bool {
        // a trial is a program run, and what decides it is the file system of the folder, so a
        // success is kept per vault folder for the process (ADR 2026-12-11, 6)
        static WORKED: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<PathBuf>>> =
            std::sync::LazyLock::new(Default::default);
        succeeded_once(&WORKED, &o.lower, || {
            overlay_mounts(&self.tool, &o.lower, &o.upper, &o.work, &o.dest)
        })
    }

    fn layer(&self) -> Layer {
        static OVERLAY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *OVERLAY.get_or_init(|| overlay_works(&self.tool)) {
            Layer::Overlay
        } else {
            Layer::Mounts
        }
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
        let mut out = bwrap_args_with(policy, self.tmpfs_size())?;
        out.push(text(program)?.into());
        out.extend(args.iter().cloned());
        let seccomp = if needs_unix_socket_filter(policy)? {
            Some(super::seccomp::bytes(super::seccomp::Refuse::UnixSockets)?)
        } else {
            None
        };
        Ok(Wrapped {
            program: self.tool.clone(),
            args: out,
            confine: None,
            seccomp,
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

    fn can_hide(&self) -> bool {
        false
    }

    fn ends_descendants(&self) -> bool {
        false
    }

    fn wrap(&self, policy: &Policy, program: &Path, args: &[OsString]) -> Result<Wrapped, String> {
        script_with_network(policy)?;
        // the offline filter of the plan already refuses every socket(); a folder the user allowed
        // sockets for needs bubblewrap, which can lift it for the run
        if policy.grants.iter().any(|g| g.sockets) {
            return Err(
                "unix sockets in a folder need bubblewrap on this machine (install it)".into(),
            );
        }
        // hiding credential files inside a folder is bubblewrap's to do (Landlock only adds)
        if !self.can_hide() && !hidden_of(policy).is_empty() {
            return Err("hiding what a mounted or granted folder must not show (credential files, or the vault's .git, .obsidian, hidden and secret files) needs bubblewrap on this machine (install it)".into());
        }
        // a rule on one file is bubblewrap's to make
        if policy.grants.iter().any(|g| g.file) {
            return Err("a single file as a grant needs bubblewrap on this machine (install it); name its folder".into());
        }
        for p in policy
            .writable()
            .chain(policy.grants.iter().map(|g| &g.path))
            .chain(std::iter::once(&policy.cwd))
        {
            text(p)?;
        }
        Ok(Wrapped {
            program: text(program).map(PathBuf::from)?,
            args: args.to_vec(),
            confine: Some(ll::Plan::from_policy(policy)),
            seccomp: None,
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
            grants: vec![],
            network,
            cwd: "/data/runs/r1".into(),

            overlays: Vec::new(),
            tmp: None,
            pair: None,
        }
    }

    /// A failed overlay trial is tried again; a success is not tried twice.
    #[test]
    fn only_a_successful_overlay_trial_is_remembered() {
        let worked = std::sync::Mutex::new(std::collections::HashSet::new());
        let key = Path::new("/vault");
        let calls = std::cell::Cell::new(0);
        let trial = |ok: bool| {
            let calls = &calls;
            move || {
                calls.set(calls.get() + 1);
                ok
            }
        };
        assert!(!succeeded_once(&worked, key, trial(false)));
        assert!(!succeeded_once(&worked, key, trial(false)));
        assert_eq!(calls.get(), 2, "a failure is tried again");
        assert!(succeeded_once(&worked, key, trial(true)));
        assert!(succeeded_once(&worked, key, trial(false)));
        assert_eq!(calls.get(), 3, "a success is kept");
        assert!(!succeeded_once(&worked, Path::new("/other"), trial(false)));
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
            grants: vec![],
            network: true,
            cwd: "/cache".into(),

            overlays: Vec::new(),
            tmp: None,
            pair: None,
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
                grants: vec![],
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
        // the root, where the folders above a bind are made, is read-only, set after every mount
        let remount = a
            .iter()
            .position(|s| s == "--remount-ro")
            .expect("--remount-ro");
        assert_eq!(a[remount + 1], "/");
        let last_mount = a
            .iter()
            .rposition(|s| {
                matches!(
                    s.as_str(),
                    "--bind" | "--ro-bind" | "--ro-bind-try" | "--tmpfs"
                )
            })
            .unwrap();
        assert!(remount > last_mount, "{joined}");
        // the home folder is never bound; only the one writable bind exists
        assert_eq!(a.iter().filter(|s| *s == "--bind").count(), 1);
        assert!(!joined.contains("--ro-bind / /"));
    }

    #[test]
    fn bubblewrap_shares_the_network_and_the_resolver_only_when_asked() {
        let a = strings(bwrap_args(&run_policy(true)).unwrap());
        assert!(a.contains(&"--share-net".to_string()));
        // an online script run shares the host network, so unix sockets are refused even with
        // no folder granted (abstract sockets would reach the host's agents)
        assert!(a.contains(&"--seccomp".to_string()), "{a:?}");
        assert!(a
            .join(" ")
            .contains("--ro-bind-try /etc/resolv.conf /etc/resolv.conf"));
        let everything = Policy {
            reads: Reads::Everything,
            ..run_policy(false)
        };
        let a = strings(bwrap_args(&everything).unwrap()).join(" ");
        assert!(a.contains("--ro-bind / /") && !a.contains("--remount-ro"));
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

    fn granted(path: &str, rw: bool) -> Grant {
        use super::super::grants::{GrantLine, Mode};
        Grant {
            line: GrantLine {
                rel: "~/x".into(),
                mode: if rw { Mode::ReadWrite } else { Mode::Read },
            },
            path: path.into(),
            real: "~/x".into(),
            write_pending: false,
            sockets: false,
            has_socket: false,
            file: false,
            hidden: vec![],
            reach: false,
        }
    }

    fn with_grants() -> Policy {
        Policy {
            grants: vec![
                granted("/home/u/.aws", false),
                granted("/home/u/.aws/sso/cache", true),
            ],
            ..run_policy(false)
        }
    }

    #[test]
    fn a_macos_grant_is_a_parameter_with_a_read_rule_and_a_write_rule_only_when_it_says_so() {
        let (p, params) = sbpl(&with_grants()).unwrap();
        // never in the profile text; always a parameter, G<n>
        for path in ["/home/u/.aws", "/home/u/.aws/sso/cache"] {
            assert!(!p.contains(path), "{path} leaked into the profile");
        }
        let g: Vec<&(String, String)> = params.iter().filter(|(k, _)| k.starts_with('G')).collect();
        assert_eq!(g.len(), 2);
        assert_eq!(g[0].1, "/home/u/.aws");
        assert_eq!(g[1].1, "/home/u/.aws/sso/cache");
        let (ro, rw) = (&g[0].0, &g[1].0);
        assert!(p.contains(&format!(
            "(allow file-read* (subpath (param \"{ro}\")) (subpath (param \"{rw}\")))"
        )));
        // writing is allowed for the second only
        assert!(p.contains(&format!("(allow file-write* (subpath (param \"{rw}\")))")));
        assert!(!p.contains(&format!("file-write* (subpath (param \"{ro}\"))")));
        assert!(!p.contains(&format!(
            "(subpath (param \"{ro}\")) (subpath (param \"{rw}\"))) file-write"
        )));
        // the path to a grant resolves (metadata of the folders above it)
        assert!(params
            .iter()
            .any(|(k, v)| k.starts_with('A') && v == "/home/u"));
        // the grant's own metadata is allowed with its reads
        let meta = p
            .lines()
            .find(|l| l.starts_with("(allow file-read-metadata"))
            .unwrap();
        assert!(meta.contains(&format!("(param \"{ro}\")")));
        // no grant: no rule, no parameter, the home folder is not touched
        let (plain, plain_params) = sbpl(&run_policy(false)).unwrap();
        assert!(plain_params.iter().all(|(k, _)| !k.starts_with('G')));
        assert!(!plain.contains("(allow file-write* (subpath (param \"G"));
    }

    #[test]
    fn a_grant_the_profile_cannot_carry_is_refused_not_escaped() {
        for bad in ["relative/dir", "", "/with\0nul"] {
            let policy = Policy {
                grants: vec![granted(bad, false)],
                ..run_policy(false)
            };
            assert!(sbpl(&policy).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_macos_command_carries_the_grants_as_parameters() {
        let sb = SandboxExec {
            tool: SANDBOX_EXEC.into(),
        };
        let w = sb
            .wrap(&with_grants(), Path::new("/env/bin/python"), &[])
            .unwrap();
        let args = strings(w.args);
        assert!(args
            .iter()
            .any(|a| a.ends_with("=/home/u/.aws") && a.starts_with('G')));
        assert!(args
            .iter()
            .any(|a| a.ends_with("=/home/u/.aws/sso/cache") && a.starts_with('G')));
        // the profile text is the one argument after -p, with no path of a grant in it
        assert!(!args[1].contains("/home/u"));
    }

    fn socket_granted(path: &str) -> Grant {
        Grant {
            sockets: true,
            ..granted(path, false)
        }
    }

    #[test]
    fn bubblewrap_binds_each_grant_and_a_grant_run_gets_the_unix_socket_filter() {
        let a = strings(bwrap_args(&with_grants()).unwrap());
        let joined = a.join(" ");
        assert!(joined.contains("--ro-bind /home/u/.aws /home/u/.aws"));
        assert!(joined.contains("--bind /home/u/.aws/sso/cache /home/u/.aws/sso/cache"));
        // the run's own folder plus the one writable grant; the read-only one is not --bind
        assert_eq!(a.iter().filter(|s| *s == "--bind").count(), 2);
        assert!(!joined.contains("--bind /home/u/.aws /home/u/.aws"));
        // the filter is read from a pipe: the argument is the placeholder `run.rs` swaps
        let at = a.iter().position(|s| s == "--seccomp").expect("--seccomp");
        assert_eq!(a[at + 1], SECCOMP_FD);
        assert!(joined.ends_with("--chdir /data/runs/r1 --"));
        // no grants: no home folder bound and no filter
        let none = strings(bwrap_args(&run_policy(false)).unwrap()).join(" ");
        assert!(!none.contains("/home") && !none.contains("--seccomp"));
        // a folder the user allowed sockets for lifts the filter (for the run)
        let lifted = Policy {
            grants: vec![socket_granted("/home/u/.docker")],
            ..run_policy(false)
        };
        let l = strings(bwrap_args(&lifted).unwrap()).join(" ");
        assert!(
            l.contains("--ro-bind /home/u/.docker /home/u/.docker") && !l.contains("--seccomp")
        );
        // the chat's saved tool results alone, offline: no filter, as with nothing granted
        let reach = Policy {
            grants: vec![Grant {
                reach: true,
                ..granted("/home/u/.claude/projects/-h-V/S/tool-results", false)
            }],
            ..run_policy(false)
        };
        let r = strings(bwrap_args(&reach).unwrap()).join(" ");
        assert!(
            r.contains("--ro-bind /home/u/.claude") && !r.contains("--seccomp"),
            "{r}"
        );
        // beside a grant, the grant decides as before
        let both = Policy {
            grants: vec![
                granted("/home/u/.aws", false),
                Grant {
                    reach: true,
                    ..granted("/home/u/.claude/projects/-h-V/S/tool-results", false)
                },
            ],
            ..run_policy(false)
        };
        assert!(strings(bwrap_args(&both).unwrap()).contains(&"--seccomp".to_string()));
        // a path bubblewrap cannot take is refused
        let bad = Policy {
            grants: vec![granted("relative", false)],
            ..run_policy(false)
        };
        assert!(bwrap_args(&bad).is_err());
    }

    #[test]
    fn landlock_reads_every_grant_writes_the_writable_ones_and_cannot_lift_the_socket_filter() {
        let w = Landlock
            .wrap(&with_grants(), Path::new("/env/bin/python"), &[])
            .unwrap();
        let plan = w.confine.unwrap();
        assert!(plan.read.contains(&"/home/u/.aws".into()));
        assert!(plan.read.contains(&"/home/u/.aws/sso/cache".into()));
        assert!(plan.read_write.contains(&"/home/u/.aws/sso/cache".into()));
        assert!(!plan.read_write.contains(&"/home/u/.aws".into()));
        // an offline plan refuses every socket(); a folder with sockets allowed needs bubblewrap
        assert!(plan.deny_network);
        let lifted = Policy {
            grants: vec![socket_granted("/home/u/.docker")],
            ..run_policy(false)
        };
        let e = Landlock.wrap(&lifted, Path::new("/p"), &[]).unwrap_err();
        assert!(e.contains("need bubblewrap"), "{e}");
        let bad = Policy {
            grants: vec![granted("relative", false)],
            ..run_policy(false)
        };
        assert!(Landlock.wrap(&bad, Path::new("/p"), &[]).is_err());
    }

    /// The folders between a writable grant and what is hidden in it are write-denied on macOS (a
    /// rename of one would move the hidden entry out of its deny rule), and only those.
    #[test]
    fn macos_denies_writing_to_the_folders_above_a_hidden_entry_inside_a_writable_grant() {
        use super::super::grants::{GrantLine, Hidden, Mode};
        let grant = |path: &str, rw: bool, hidden: Vec<Hidden>| Grant {
            line: GrantLine {
                rel: "~/x".into(),
                mode: if rw { Mode::ReadWrite } else { Mode::Read },
            },
            hidden,
            ..granted(path, rw)
        };
        let secret = |p: &str| Hidden {
            path: p.into(),
            dir: false,
            token: false,
        };
        let policy = Policy {
            grants: vec![
                grant(
                    "/home/u/cache",
                    true,
                    vec![
                        secret("/home/u/cache/a/b/.env"),
                        secret("/home/u/cache/top.key"),
                    ],
                ),
                // read-only: nothing can be renamed, no parent rule
                grant("/home/u/ro", false, vec![secret("/home/u/ro/a/.env")]),
            ],
            ..run_policy(false)
        };
        let mut parents = hidden_parents(&policy);
        parents.sort();
        // the grant's own folder is not one (renaming it needs write in a folder not granted)
        assert_eq!(
            parents,
            [
                PathBuf::from("/home/u/cache/a"),
                PathBuf::from("/home/u/cache/a/b")
            ]
        );
        let (p, params) = sbpl(&policy).unwrap();
        let guards: Vec<&(String, String)> =
            params.iter().filter(|(k, _)| k.starts_with('P')).collect();
        assert_eq!(guards.len(), 2);
        let rule = p
            .lines()
            .find(|l| l.starts_with("(deny file-write* (literal (param \"P"))
            .expect("a write denial for the parents");
        for (k, _) in &guards {
            assert!(
                rule.contains(&format!("(literal (param \"{k}\"))")),
                "{rule}"
            );
        }
        // none of the paths is in the profile text
        assert!(!p.contains("/home/u"));
    }

    /// One filter for the whole run: a run that mixes a folder allowed sockets with another that
    /// holds a socket it is not allowed is refused, not half-lifted.
    #[test]
    fn a_run_that_mixes_a_socket_folder_with_an_unallowed_one_is_refused_on_bubblewrap() {
        let holds = Grant {
            has_socket: true,
            ..granted("/home/u/agent", false)
        };
        let allowed = Grant {
            has_socket: true,
            ..socket_granted("/home/u/.docker")
        };
        let mixed = Policy {
            grants: vec![allowed.clone(), holds.clone()],
            ..run_policy(false)
        };
        let e = bwrap_args(&mixed).unwrap_err();
        assert!(e.contains("separate runs"), "{e}");
        let bw = Bubblewrap {
            tool: "/usr/bin/bwrap".into(),
        };
        assert!(bw.wrap(&mixed, Path::new("/p"), &[]).is_err());
        // either alone is fine: the filter stays for the one not allowed, is lifted for the other
        let only_held = Policy {
            grants: vec![holds, granted("/home/u/plain", false)],
            ..run_policy(false)
        };
        assert!(strings(bwrap_args(&only_held).unwrap()).contains(&"--seccomp".to_string()));
        let only_allowed = Policy {
            grants: vec![allowed, granted("/home/u/plain", false)],
            ..run_policy(false)
        };
        assert!(!strings(bwrap_args(&only_allowed).unwrap()).contains(&"--seccomp".to_string()));
    }

    /// A hidden folder is shown only to a grant that is that folder, not to one under it.
    #[test]
    fn a_hidden_entry_is_unhidden_only_by_a_grant_of_its_own_path() {
        use super::super::grants::Hidden;
        let token = Hidden {
            path: "/home/u/.aws/sso/cache".into(),
            dir: true,
            token: true,
        };
        let parent = Grant {
            hidden: vec![token.clone()],
            ..granted("/home/u/.aws", false)
        };
        let own = granted("/home/u/.aws/sso/cache", false);
        let inside = granted("/home/u/.aws/sso/cache/inner", false);
        let hidden = |grants: Vec<Grant>| {
            hidden_of(&Policy {
                grants,
                ..run_policy(false)
            })
            .len()
        };
        assert_eq!(hidden(vec![parent.clone()]), 1);
        assert_eq!(hidden(vec![parent.clone(), own]), 0);
        assert_eq!(hidden(vec![parent, inside]), 1);
    }

    fn with_hidden() -> Policy {
        use super::super::grants::Hidden;
        Policy {
            grants: vec![Grant {
                hidden: vec![
                    Hidden {
                        path: "/home/u/.aws/credentials".into(),
                        dir: false,
                        token: false,
                    },
                    Hidden {
                        path: "/home/u/.aws/sso/cache".into(),
                        dir: true,
                        token: true,
                    },
                ],
                ..granted("/home/u/.aws", false)
            }],
            ..run_policy(false)
        }
    }

    #[test]
    fn credential_files_and_login_tokens_are_hidden_on_every_sandbox_that_can() {
        // bubblewrap: an empty file or folder over each, after the bind of the folder
        let a = strings(bwrap_args(&with_hidden()).unwrap());
        let joined = a.join(" ");
        let bind = joined.find("--ro-bind /home/u/.aws /home/u/.aws").unwrap();
        let file = joined
            .find("--ro-bind /dev/null /home/u/.aws/credentials")
            .unwrap();
        let dir = joined.find("--tmpfs /home/u/.aws/sso/cache").unwrap();
        assert!(bind < file && bind < dir, "{joined}");
        // macOS: a deny rule per path, a literal for a file, after every allowance, as parameters
        let (p, params) = sbpl(&with_hidden()).unwrap();
        assert!(!p.contains("/home/u"), "no path in the profile");
        let h: Vec<&(String, String)> = params.iter().filter(|(k, _)| k.starts_with('H')).collect();
        assert_eq!(h.len(), 2);
        let deny = p
            .lines()
            .find(|l| l.starts_with("(deny file-read* file-write*"))
            .expect("a deny rule");
        assert!(
            deny.contains(&format!("(literal (param \"{}\"))", h[0].0)),
            "{deny}"
        );
        assert!(
            deny.contains(&format!("(subpath (param \"{}\"))", h[1].0)),
            "{deny}"
        );
        let allow = p.rfind("(allow file-read* (subpath (param \"G").unwrap();
        assert!(p.find(deny).unwrap() > allow);
        // Landlock only adds rights: it cannot hide, so it refuses
        let e = Landlock
            .wrap(&with_hidden(), Path::new("/p"), &[])
            .unwrap_err();
        assert!(e.contains("needs bubblewrap"), "{e}");
        // a path granted by its own name is not hidden: the user chose it
        let mut explicit = with_hidden();
        explicit
            .grants
            .push(granted("/home/u/.aws/sso/cache", false));
        let joined = strings(bwrap_args(&explicit).unwrap()).join(" ");
        assert!(
            !joined.contains("--tmpfs /home/u/.aws/sso/cache"),
            "{joined}"
        );
        assert!(joined.contains("--ro-bind /dev/null /home/u/.aws/credentials"));
        // none hidden, nothing added
        assert!(!strings(bwrap_args(&with_grants()).unwrap())
            .join(" ")
            .contains("/dev/null"));
    }

    #[test]
    fn a_single_file_is_a_literal_on_macos_a_bind_on_bubblewrap_and_bubblewrap_only() {
        let file = Policy {
            grants: vec![Grant {
                file: true,
                ..granted("/home/u/.aws/config", false)
            }],
            ..run_policy(false)
        };
        let (p, params) = sbpl(&file).unwrap();
        let g = params.iter().find(|(k, _)| k.starts_with('G')).unwrap();
        assert!(p.contains(&format!("(literal (param \"{}\"))", g.0)));
        assert!(!p.contains(&format!("(subpath (param \"{}\"))", g.0)));
        let a = strings(bwrap_args(&file).unwrap()).join(" ");
        assert!(a.contains("--ro-bind /home/u/.aws/config /home/u/.aws/config"));
        let e = Landlock.wrap(&file, Path::new("/p"), &[]).unwrap_err();
        assert!(e.contains("needs bubblewrap"), "{e}");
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
                seccomp: None,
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
        // a script with the network is refused under Landlock (it needs bubblewrap there) and
        // allowed under bubblewrap, with the unix-socket filter on (it shares the host network)
        let e = (&Landlock as &dyn Sandbox)
            .wrap(&run_policy(true), Path::new("/p"), &[])
            .unwrap_err();
        assert!(e.contains("need bubblewrap"), "{e}");
        let bw = Bubblewrap {
            tool: "/bwrap".into(),
        };
        // building the unix-socket seccomp program is Linux-only (seccomp::bytes refuses
        // elsewhere), so the online bubblewrap wrap is asserted there; on macOS CI this
        // test otherwise panicked on that refusal
        if cfg!(target_os = "linux") {
            let w = bw.wrap(&run_policy(true), Path::new("/p"), &[]).unwrap();
            assert!(w.seccomp.is_some(), "an online run refuses unix sockets");
            assert!(strings(w.args).contains(&"--share-net".to_string()));
        }
        let offline = bw.wrap(&run_policy(false), Path::new("/p"), &[]).unwrap();
        assert!(
            offline.seccomp.is_none(),
            "an offline run with no grants needs no filter"
        );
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

    /// ADR 2026-12-10, 3b: a vault folder is an overlay whose lower layer is the real folder, with
    /// what the vault hides covered inside the run's view of it.
    #[test]
    fn bwrap_shows_a_vault_folder_as_an_overlay_with_the_hidden_entries_covered() {
        use super::super::grants::Hidden;
        let policy = Policy {
            reads: Reads::Only(vec![]),
            writes: vec![PathBuf::from("/run/w")],
            grants: vec![],
            network: false,
            cwd: PathBuf::from("/run/w"),
            overlays: vec![Overlay {
                lower: PathBuf::from("/v"),
                upper: PathBuf::from("/l/0/upper"),
                work: PathBuf::from("/l/0/work"),
                dest: PathBuf::from("/run/w/vault"),
                hidden: vec![
                    Hidden {
                        dir: true,
                        path: PathBuf::from("/v/.git"),
                        token: false,
                    },
                    Hidden {
                        dir: false,
                        path: PathBuf::from("/v/.env"),
                        token: false,
                    },
                    Hidden {
                        dir: true,
                        path: PathBuf::from("/v/.agents"),
                        token: false,
                    },
                ],
                shown: vec![
                    (
                        PathBuf::from("/run/w/skill"),
                        PathBuf::from("/run/w/vault/.agents/skills/s"),
                        false,
                    ),
                    (
                        PathBuf::from("/run/w/skill/references"),
                        PathBuf::from("/run/w/vault/.agents/skills/s/references"),
                        true,
                    ),
                ],
            }],
            tmp: None,
            pair: None,
        };
        let joined = bwrap_args(&policy)
            .unwrap()
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" ");
        let at = joined
            .find("--overlay-src /v --overlay /l/0/upper /l/0/work /run/w/vault")
            .expect(&joined);
        assert!(
            joined[at..].contains("--tmpfs /run/w/vault/.git"),
            "{joined}"
        );
        assert!(
            joined[at..].contains("--ro-bind /dev/null /run/w/vault/.env"),
            "{joined}"
        );
        // after the run folder it sits in, before the root is made read-only
        assert!(joined.find("--bind /run/w /run/w").unwrap() < at);
        assert!(at < joined.find("--remount-ro /").unwrap());
        // a running skill's staged folder is shown read-only at its vault path, after the empty
        // folder over `.agents` (so only that folder of it is seen), before the read-only root
        let hide = joined.find("--tmpfs /run/w/vault/.agents").expect(&joined);
        let show = joined
            .find("--ro-bind /run/w/skill /run/w/vault/.agents/skills/s")
            .expect(&joined);
        assert!(hide < show && show < joined.find("--remount-ro /").unwrap());
        // its `references/` writable, after the read-only whole (a later mount wins)
        let rw = joined
            .find("--bind /run/w/skill/references /run/w/vault/.agents/skills/s/references")
            .expect(&joined);
        assert!(show < rw && rw < joined.find("--remount-ro /").unwrap());
    }

    #[test]
    fn the_throw_away_tmp_is_capped_where_bubblewrap_has_the_flag() {
        let p = Policy {
            reads: Reads::Only(vec![]),
            writes: vec![],
            grants: vec![],
            network: false,
            cwd: PathBuf::from("/run/w"),
            overlays: vec![],
            tmp: None,
            pair: None,
        };
        let joined = |sized| {
            bwrap_args_with(&p, sized)
                .unwrap()
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(" ")
        };
        assert!(joined(true).contains(&format!("--size {} --tmpfs /tmp", TMP_BYTES)));
        assert!(!joined(false).contains("--size"));
    }

    /// A run of a chat (ADR 2026-12-17): its temp folder bound at its own path and at `/tmp` in
    /// place of the tmpfs; a run of no chat keeps the tmpfs. No grant, so no unix-socket filter for
    /// an offline run either way.
    #[test]
    fn bubblewrap_binds_the_chats_temp_folder_at_its_path_and_at_tmp_with_no_tmpfs() {
        let chat = Policy {
            tmp: chat_tmp(vec![]),
            pair: None,
            ..run_policy(false)
        };
        let joined = |p: &Policy| {
            bwrap_args_with(p, true)
                .unwrap()
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(" ")
        };
        let with = joined(&chat);
        assert!(
            with.contains("--bind /data/python/chat-tmp/s/t /tmp"),
            "{with}"
        );
        assert!(
            with.contains("--bind /data/python/chat-tmp/s/t /data/python/chat-tmp/s/t"),
            "{with}"
        );
        assert!(!with.contains("--tmpfs /tmp"), "{with}");
        assert!(!with.contains("--seccomp"), "{with}");
        // the binds come before the root is made read-only
        assert!(with.find("/tmp").unwrap() < with.find("--remount-ro /").unwrap());
        let without = joined(&run_policy(false));
        assert!(without.contains("--tmpfs /tmp") && !without.contains("chat-tmp"));
        assert!(!without.contains("--seccomp"));
    }

    /// ADR 2026-12-18, 3: both phases carry the pair: the run reads one file and a literal after
    /// every allowance denies the other; the folder and its parent are write-denied, all as
    /// parameters.
    #[test]
    fn the_macos_profile_of_both_phases_carries_the_pair_with_its_folder_write_denied() {
        // (a real pair for its identity; the profile is built from the paths alone)
        let made = tempfile::tempdir().unwrap();
        let mut pair = SandboxPair::make(&made.path().join("pair")).unwrap();
        pair.dir = PathBuf::from("/data/python/runs/b/r.pair");
        pair.readable = pair.dir.join("readable");
        pair.denied = pair.dir.join("denied");
        for reads in [Reads::Only(vec![]), Reads::Everything] {
            let only = matches!(reads, Reads::Only(_));
            let policy = Policy {
                pair: Some(pair.clone()),
                writes: vec![PathBuf::from("/data/python/runs/b/r")],
                ..Policy::new(reads, PathBuf::from("/data/python/runs/b/r"))
            };
            let (p, params) = sbpl(&policy).unwrap();
            let key = |path: &str| {
                params
                    .iter()
                    .find(|(k, v)| k.starts_with('Q') && v == path)
                    .map(|(k, _)| k.clone())
                    .unwrap_or_else(|| panic!("{path} is a pair parameter"))
            };
            assert!(!p.contains("r.pair"), "a path in the profile: {p}");
            let (dir, parent) = (
                key("/data/python/runs/b/r.pair"),
                key("/data/python/runs/b"),
            );
            let (readable, denied) = (
                key("/data/python/runs/b/r.pair/readable"),
                key("/data/python/runs/b/r.pair/denied"),
            );
            let allow = format!("(allow file-read* (literal (param \"{readable}\")))");
            assert_eq!(p.contains(&allow), only, "{p}");
            let deny_read = format!("(deny file-read* (literal (param \"{denied}\")))");
            let last_allow = p.rfind("(allow ").unwrap();
            assert!(p.rfind(&deny_read).unwrap() > last_allow, "{p}");
            assert!(
                p.contains(&format!("(deny file-write* (subpath (param \"{dir}\")))")),
                "{p}"
            );
            assert!(
                p.contains(&format!(
                    "(deny file-write* (literal (param \"{parent}\")))"
                )),
                "{p}"
            );
        }
        // none without a pair
        let (none, _) = sbpl(&run_policy(false)).unwrap();
        assert!(!none.contains("(param \"Q"));
    }

    /// The profile guards the pair's folder and its parent; a writable folder higher up could be
    /// renamed with the pair in it, so such a policy is refused.
    #[test]
    fn a_policy_that_can_write_above_the_pair_is_refused() {
        let made = tempfile::tempdir().unwrap();
        let mut pair = SandboxPair::make(&made.path().join("pair")).unwrap();
        pair.dir = PathBuf::from("/data/python/runs/b/r.pair");
        for above in ["/data", "/data/python/runs/b", "/data/python/runs/b/r.pair"] {
            let policy = Policy {
                pair: Some(pair.clone()),
                writes: vec![PathBuf::from(above)],
                ..Policy::new(Reads::Only(vec![]), PathBuf::from("/data"))
            };
            assert!(sbpl(&policy).is_err(), "{above}");
        }
        let beside = Policy {
            pair: Some(pair),
            writes: vec![PathBuf::from("/data/python/runs/b/r")],
            ..Policy::new(Reads::Only(vec![]), PathBuf::from("/data"))
        };
        assert!(sbpl(&beside).is_ok());
    }

    #[test]
    fn the_macos_profile_writes_the_chats_temp_folder_and_still_denies_the_machines_tmp() {
        let chat = Policy {
            tmp: chat_tmp(vec![]),
            pair: None,
            ..run_policy(false)
        };
        let (p, params) = sbpl(&chat).unwrap();
        let key = params
            .iter()
            .find(|(_, v)| v == "/data/python/chat-tmp/s/t")
            .map(|(k, _)| k.clone())
            .expect("the folder is a parameter");
        assert!(key.starts_with('W'), "{key}");
        assert!(
            !p.contains("/data/python/chat-tmp"),
            "a path in the profile"
        );
        assert!(p.contains(machine_tmp_deny().trim_end()));
        assert!(
            p.contains(&format!(
                "(allow file-read* file-write* (subpath (param \"W0\")) (subpath (param \"{key}\")))"
            )),
            "{p}"
        );
        // no unix socket rule comes with it
        assert!(!p.contains("network-outbound"), "{p}");
        let (none, _) = sbpl(&run_policy(false)).unwrap();
        assert!(!none.contains("W1"));
    }

    #[test]
    fn landlock_writes_the_chats_temp_folder() {
        let chat = Policy {
            tmp: chat_tmp(vec![]),
            pair: None,
            ..run_policy(false)
        };
        let plan = super::super::landlock_sandbox::Plan::from_policy(&chat);
        assert!(plan
            .read_write
            .iter()
            .any(|p| p == Path::new("/data/python/chat-tmp/s/t")));
        assert!(plan.deny_network);
        let plan = super::super::landlock_sandbox::Plan::from_policy(&run_policy(false));
        assert!(!plan
            .read_write
            .iter()
            .any(|p| p.starts_with("/data/python/chat-tmp")));
    }

    fn chat_tmp(hidden: Vec<&str>) -> Option<Tmp> {
        Some(Tmp {
            path: "/data/python/chat-tmp/s/t".into(),
            hidden: hidden
                .into_iter()
                .map(|p| Hidden {
                    path: p.into(),
                    dir: false,
                    token: false,
                })
                .collect(),
        })
    }

    /// A hard link in the chat's temp folder is hidden as a grant's credential file is: an empty
    /// file over it at its path and at `/tmp` (bubblewrap), denied by its path with the folders
    /// above it write-denied (macOS), and Landlock, which cannot hide, refuses the policy.
    #[test]
    fn a_hard_link_in_the_chats_temp_folder_is_hidden_on_every_sandbox_that_can() {
        let chat = Policy {
            tmp: chat_tmp(vec!["/data/python/chat-tmp/s/t/d/linked"]),
            pair: None,
            ..run_policy(false)
        };
        let joined = strings(bwrap_args(&chat).unwrap()).join(" ");
        let bind = joined
            .find("--bind /data/python/chat-tmp/s/t /tmp")
            .expect(&joined);
        let real = joined
            .find("--ro-bind /dev/null /data/python/chat-tmp/s/t/d/linked")
            .expect(&joined);
        let alias = joined
            .find("--ro-bind /dev/null /tmp/d/linked")
            .expect(&joined);
        // after both binds, before the root is made read-only
        let own = joined
            .find("--bind /data/python/chat-tmp/s/t /data/python/chat-tmp/s/t")
            .unwrap();
        assert!(bind < real && own < real && bind < alias);
        assert!(alias < joined.find("--remount-ro /").unwrap());
        assert!(!joined.contains("--seccomp"), "{joined}");
        let (p, params) = sbpl(&chat).unwrap();
        let key = |v: &str| {
            params
                .iter()
                .find(|(_, p)| p == v)
                .map(|(k, _)| k.clone())
                .unwrap_or_else(|| panic!("{v} is a parameter: {p}"))
        };
        let hidden = key("/data/python/chat-tmp/s/t/d/linked");
        let deny = format!("(deny file-read* file-write* (literal (param \"{hidden}\")))");
        // after the folder's own allowance, which would win if it came later
        let allowed = p.rfind("(allow file-read* file-write*").expect(&p);
        assert!(p.find(&deny).is_some_and(|d| d > allowed), "{p}");
        let above = key("/data/python/chat-tmp/s/t/d");
        assert!(
            p.contains(&format!("(deny file-write* (literal (param \"{above}\")))")),
            "{p}"
        );
        let refused = Landlock.wrap(&chat, Path::new("/p"), &[]).unwrap_err();
        assert!(refused.contains("needs bubblewrap"), "{refused}");
    }

    /// The chat's temp folder keeps what it was (macOS's profile; ADR 2026-12-17): its own path is
    /// write-denied by name, after the allowance that would win if it came later (no remove,
    /// rename, replace or `chmod` of the folder, no making it again once gone), and a symbolic
    /// link cannot be created under it. The link rule must be one `require-all`: the filters of a
    /// rule are alternatives, and a bare `vnode-type` beside a path would deny every new file
    /// there (probed with `sandbox-exec`). The profile text is checked here on every machine; a
    /// real one is run by `chat_tmp_runs::real_sandbox_cannot_replace_the_chats_temp_folder...`.
    #[test]
    fn the_chats_temp_folder_is_write_denied_by_name_and_takes_no_link_on_macos() {
        let chat = Policy {
            tmp: chat_tmp(vec![]),
            pair: None,
            ..run_policy(false)
        };
        let (p, params) = sbpl(&chat).unwrap();
        let keys: Vec<&String> = params
            .iter()
            .filter(|(_, v)| v == "/data/python/chat-tmp/s/t")
            .map(|(k, _)| k)
            .collect();
        assert!(!keys.is_empty(), "{p}");
        let allowed = p.rfind("(allow file-read* file-write*").expect(&p);
        let own = keys
            .iter()
            .map(|k| format!("(deny file-write* (literal (param \"{k}\")))"))
            .find_map(|r| p.find(&r))
            .unwrap_or_else(|| panic!("{p}"));
        assert!(own > allowed, "{p}");
        let link = keys
            .iter()
            .map(|k| {
                format!(
                    "(deny file-write-create (require-all (vnode-type SYMLINK) (subpath (param \"{k}\"))))"
                )
            })
            .find_map(|r| p.find(&r))
            .unwrap_or_else(|| panic!("{p}"));
        assert!(link > allowed, "{p}");
        // and no hard link made into it or out of it
        assert!(
            keys.iter()
                .any(|k| p.contains(&format!("(deny file-link (subpath (param \"{k}\")))"))),
            "{p}"
        );
        // never the bare form
        assert!(
            !p.contains("(deny file-write-create (vnode-type SYMLINK) "),
            "{p}"
        );
        // a run with no chat folder has none of it
        let (plain, _) = sbpl(&run_policy(false)).unwrap();
        assert!(!plain.contains("vnode-type"), "{plain}");
    }
}
