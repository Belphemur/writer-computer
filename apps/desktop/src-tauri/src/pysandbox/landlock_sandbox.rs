//! The Landlock backend of the sandbox seam (`policy.rs`): the plan it builds from a policy, and
//! the enforcement (ADR 2026-11-30, dependency approved by the maintainer 2026-11-30). It is the
//! Linux fallback for a machine where `bwrap` is missing or cannot create namespaces (restricted
//! unprivileged user namespaces).
//!
//! Landlock confines the process itself: before `exec`, in the child, the kernel is told which
//! paths may be read and which written (ABI 3, Linux 6.2). It does not restrict UDP, abstract
//! unix sockets or localhost, so the network is not Landlock's: an offline run also installs a
//! seccomp filter that makes `socket()` fail (no TCP, no UDP, no unix socket, whatever the
//! kernel's Landlock ABI), built with `libc` alone. Fail closed:
//!
//! - the ruleset must come back `FullyEnforced` (it handles every file system right of ABI 3, so
//!   a kernel older than 6.2 is refused); a partial or absent enforcement stops the spawn;
//! - the filter is installed on x86_64 and aarch64 only; on another architecture an offline run is
//!   refused;
//! - a run with the network on is not available under Landlock (`policy.rs`): it would reach
//!   localhost and the host's local sockets. Only the install phase (`uv`) has the network.
//!
//! Known gaps, unlike `bwrap`: no pid, mount or ipc namespace, and a process that already holds a
//! socket (none is inherited) could use it. The ADR says so.
//!
//! [`Plan::from_policy`] and [`socket_filter`] are pure (the rules, testable anywhere); the crate
//! is named only here and only on Linux.

use super::policy::{Policy, Reads, NETWORK_ETC};
use std::path::PathBuf;

/// Read-only system paths of a run (the loader, libraries, binaries) that are not in the
/// policy's roots. Missing ones are skipped when the rules are built.
const SYSTEM_READS: &[&str] = &[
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
    "/dev/urandom",
    "/dev/zero",
];
/// The one device a script may write.
const WRITABLE_DEVICES: &[&str] = &["/dev/null"];

/// One classic-BPF instruction of the seccomp filter, as data (`libc::sock_filter` on Linux).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Insn {
    pub code: u16,
    pub jt: u8,
    pub jf: u8,
    pub k: u32,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const BPF_LD_W_ABS: u16 = 0x20;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const BPF_JEQ_K: u16 = 0x15;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const BPF_JGE_K: u16 = 0x35;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const BPF_RET_K: u16 = 0x06;
/// Offsets in `struct seccomp_data`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const OFFSET_NR: u32 = 0;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const OFFSET_ARCH: u32 = 4;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const RET_ALLOW: u32 = 0x7fff_0000;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const RET_EPERM: u32 = 0x0005_0000 | 1;
/// The x32 ABI (x86_64 with 32-bit pointers) reports the x86_64 architecture and numbers its
/// system calls from here: `socket` there is `0x40000000 + 41`, which an equality test misses.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const X32_BASE: u32 = 0x4000_0000;
/// `io_uring_setup`, `io_uring_enter`, `io_uring_register` (the same on every architecture): an
/// asynchronous ring can open and use sockets without a `socket()` call of the script's.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const IO_URING: [u32; 3] = [425, 426, 427];

/// The filter that makes `socket()` and the io_uring calls fail with EPERM and allows every other
/// call: a call made with another architecture's numbers (32-bit compatibility) is refused too,
/// since its `socket` could not be told, and so is every x32 call (`x32`: the build is x86_64).
/// `arch` is the `AUDIT_ARCH_*` of this build, `socket_nr` its `SYS_socket`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn socket_filter(arch: u32, socket_nr: u32, x32: bool) -> Vec<Insn> {
    let mut checks = vec![];
    if x32 {
        checks.push((BPF_JGE_K, X32_BASE));
    }
    checks.push((BPF_JEQ_K, socket_nr));
    checks.extend(IO_URING.iter().map(|n| (BPF_JEQ_K, *n)));
    // 0 load arch, 1 compare, 2 load number, then the checks, allow, deny
    let deny = 3 + checks.len() + 1;
    let insn = |code, jt, jf, k| Insn { code, jt, jf, k };
    let mut out = vec![
        insn(BPF_LD_W_ABS, 0, 0, OFFSET_ARCH),
        insn(BPF_JEQ_K, 0, (deny - 2) as u8, arch),
        insn(BPF_LD_W_ABS, 0, 0, OFFSET_NR),
    ];
    for (i, (code, k)) in checks.into_iter().enumerate() {
        out.push(insn(code, (deny - (3 + i + 1)) as u8, 0, k));
    }
    out.push(insn(BPF_RET_K, 0, 0, RET_ALLOW));
    out.push(insn(BPF_RET_K, 0, 0, RET_EPERM));
    out
}

/// What to enforce on a child: the whole of the rules, as data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// Paths (folders or files) that may be read and executed, and nothing else.
    pub read: Vec<PathBuf>,
    /// Paths that may also be written and have entries created or removed: the run's folder.
    pub read_write: Vec<PathBuf>,
    /// `socket()` fails (a seccomp filter): nothing can open a network or unix socket.
    pub deny_network: bool,
}

impl Plan {
    pub fn from_policy(policy: &Policy) -> Plan {
        let read = match &policy.reads {
            // an install: the whole disk is readable, only the folders below are writable
            Reads::Everything => vec![PathBuf::from("/")],
            Reads::Only(roots) => SYSTEM_READS
                .iter()
                .chain(NETWORK_ETC.iter().filter(|_| policy.network))
                .map(PathBuf::from)
                .chain(roots.iter().cloned())
                .collect(),
        };
        let read_write = policy
            .writes
            .iter()
            .cloned()
            .chain(WRITABLE_DEVICES.iter().map(PathBuf::from))
            .collect();
        Plan {
            read,
            read_write,
            deny_network: !policy.network,
        }
    }
}

#[cfg(target_os = "linux")]
mod enforce {
    use super::{socket_filter, Plan};
    use landlock::{
        Access, AccessFs, CompatLevel, Compatible, PathBeneath, PathFd, Ruleset, RulesetAttr,
        RulesetCreated, RulesetCreatedAttr, RulesetStatus, ABI,
    };
    use std::os::unix::process::CommandExt;
    use std::process::Command;
    use std::sync::Mutex;

    /// The one Landlock ABI Writer handles: every right below comes from it.
    const LANDLOCK_ABI: ABI = ABI::V3;

    fn fs_rights() -> landlock::BitFlags<AccessFs> {
        AccessFs::from_all(LANDLOCK_ABI)
    }

    /// What a spawn's error number says when `confine`'s child refused to run (one number per
    /// ruleset status, set in `confine`).
    fn refusal(e: &std::io::Error) -> String {
        match e.raw_os_error() {
            Some(libc::EOPNOTSUPP) => {
                format!("Writer's Landlock rules were only partly enforced ({e})")
            }
            Some(libc::ENOSYS) => format!("Landlock is not enforced on this kernel ({e})"),
            _ => format!("Landlock confinement failed ({e})"),
        }
    }

    /// Can this kernel create a ruleset with every file system right Writer handles (ABI 3,
    /// Linux 6.2)? Says nothing about enforcement; [`check`] confines a child for that.
    pub fn kernel_has_abi() -> Result<(), String> {
        Ruleset::default()
            .set_compatibility(CompatLevel::HardRequirement)
            .handle_access(fs_rights())
            .and_then(|r| r.create())
            .map(drop)
            .map_err(|e| format!("Landlock is not available with every right Writer needs ({e}); Linux 6.2 or newer is required"))
    }

    #[cfg(target_arch = "x86_64")]
    const ARCH: Option<u32> = Some(0xC000_003E);
    #[cfg(target_arch = "aarch64")]
    const ARCH: Option<u32> = Some(0xC000_00B7);
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    const ARCH: Option<u32> = None;

    /// Can this kernel create a ruleset with every file system right of ABI 3 (Linux 6.2), and
    /// does it really enforce it? A kernel can accept the ruleset and still not enforce it (the
    /// LSM off in `lsm=`, a container), so a `/bin/true` child is confined for real once, with
    /// the rules an offline run has.
    pub fn check() -> Result<(), String> {
        kernel_has_abi()?;
        // The shape of a real offline run (system folders, single files, `/dev/null`), so the check
        // cannot pass where a run would be refused.
        let probe = Plan::from_policy(&super::Policy {
            reads: super::Reads::Only(vec![]),
            writes: vec![],
            network: false,
            cwd: "/".into(),
        });
        let mut cmd = Command::new("/bin/true");
        crate::host_env::apply(&mut cmd);
        confine(&mut cmd, &probe)?;
        match cmd.status() {
            Ok(s) if s.success() => Ok(()),
            Ok(s) => Err(format!("Landlock confinement failed on this kernel ({s})")),
            Err(e) => Err(refusal(&e)),
        }
    }

    /// The ruleset of `plan`, made in the parent (it opens files and allocates), so the child
    /// only has to restrict itself.
    fn build(plan: &Plan) -> Result<RulesetCreated, String> {
        let err = |e: landlock::RulesetError| e.to_string();
        let mut created = Ruleset::default()
            .handle_access(fs_rights())
            .map_err(err)?
            .create()
            .map_err(err)?;
        let reads = plan
            .read
            .iter()
            .map(|p| (p, AccessFs::from_read(LANDLOCK_ABI)));
        let writes = plan.read_write.iter().map(|p| (p, fs_rights()));
        for (path, access) in reads.chain(writes) {
            // A file (`/etc/ld.so.cache`, `/dev/null`) takes only the file rights: with a
            // directory's rights the crate drops them and reports the ruleset as only partly
            // enforced, which `confine` refuses.
            let access = if path.is_dir() {
                access
            } else {
                access & AccessFs::from_file(LANDLOCK_ABI)
            };
            // a path this machine lacks (`/lib32`) has nothing to allow
            if let Ok(fd) = PathFd::new(path) {
                created = created
                    .add_rule(PathBeneath::new(fd, access))
                    .map_err(err)?;
            }
        }
        Ok(created)
    }

    /// The filter as the kernel's structures, made in the parent. `None`: not needed. `Err`: needed
    /// and this architecture cannot have it.
    fn seccomp(plan: &Plan) -> Result<Option<Vec<libc::sock_filter>>, String> {
        if !plan.deny_network {
            return Ok(None);
        }
        let arch = ARCH.ok_or("offline runs need a seccomp filter, which Writer has only for x86_64 and aarch64; install bubblewrap")?;
        Ok(Some(
            socket_filter(arch, libc::SYS_socket as u32, cfg!(target_arch = "x86_64"))
                .into_iter()
                .map(|i| libc::sock_filter {
                    code: i.code,
                    jt: i.jt,
                    jf: i.jf,
                    k: i.k,
                })
                .collect(),
        ))
    }

    /// Makes `cmd` restrict itself with `plan` before it executes. The spawn fails (never runs
    /// the program) unless the kernel enforces the whole ruleset and the filter.
    pub fn confine(cmd: &mut Command, plan: &Plan) -> Result<(), String> {
        let cell = Mutex::new(Some(build(plan)?));
        let mut filter = seccomp(plan)?;
        // SAFETY: between fork and exec the closure only takes its own, uncontended mutex and
        // makes the Landlock, prctl and seccomp system calls; everything was built before the fork.
        unsafe {
            cmd.pre_exec(move || {
                let ruleset = cell
                    .lock()
                    .ok()
                    .and_then(|mut c| c.take())
                    .ok_or_else(|| std::io::Error::from_raw_os_error(libc::EINVAL))?;
                // errors here are bare error numbers: nothing may allocate between fork and exec
                let status = ruleset
                    .restrict_self()
                    .map_err(|_| std::io::Error::from_raw_os_error(libc::EPERM))?;
                // a distinct error number per status, so a failure says which one it was
                match status.ruleset {
                    RulesetStatus::FullyEnforced => {}
                    RulesetStatus::PartiallyEnforced => {
                        return Err(std::io::Error::from_raw_os_error(libc::EOPNOTSUPP))
                    }
                    RulesetStatus::NotEnforced => {
                        return Err(std::io::Error::from_raw_os_error(libc::ENOSYS))
                    }
                }
                if let Some(insns) = filter.as_mut() {
                    let prog = libc::sock_fprog {
                        len: insns.len() as u16,
                        filter: insns.as_mut_ptr(),
                    };
                    let (one, none) = (1 as libc::c_ulong, 0 as libc::c_ulong);
                    if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, one, none, none, none) != 0
                        || libc::prctl(
                            libc::PR_SET_SECCOMP,
                            libc::SECCOMP_MODE_FILTER as libc::c_ulong,
                            &prog as *const libc::sock_fprog,
                        ) != 0
                    {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        Ok(())
    }
}

#[cfg(not(target_os = "linux"))]
mod enforce {
    use super::Plan;
    use std::process::Command;

    pub fn check() -> Result<(), String> {
        Err("Landlock is Linux only".into())
    }
    pub fn confine(_: &mut Command, _: &Plan) -> Result<(), String> {
        Err("Landlock is Linux only".into())
    }
}

pub use enforce::{check, confine};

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
    fn a_run_reads_the_system_and_its_roots_and_writes_only_its_folder_and_dev_null() {
        let plan = Plan::from_policy(&run_policy(false));
        assert!(plan.read.contains(&PathBuf::from("/usr")));
        assert!(plan.read.contains(&PathBuf::from("/py/prefix")));
        assert!(plan.read.contains(&PathBuf::from("/data/envs/abc")));
        // nothing of the home folder or the vault, and the disk root is not readable
        assert!(!plan.read.contains(&PathBuf::from("/")));
        assert!(plan.read.iter().all(|p| !p.starts_with("/home")));
        assert_eq!(
            plan.read_write,
            [PathBuf::from("/data/runs/r1"), PathBuf::from("/dev/null")]
        );
        assert!(plan.deny_network);
        assert!(!plan.read.contains(&PathBuf::from("/etc/resolv.conf")));
    }

    #[test]
    fn the_network_plan_reads_the_resolver_files_and_installs_no_socket_filter() {
        let plan = Plan::from_policy(&run_policy(true));
        assert!(!plan.deny_network);
        assert!(plan.read.contains(&PathBuf::from("/etc/resolv.conf")));
        assert!(plan.read.contains(&PathBuf::from("/etc/ssl")));
    }

    #[test]
    fn an_install_reads_the_whole_disk_and_writes_only_its_folders() {
        let plan = Plan::from_policy(&Policy {
            reads: Reads::Everything,
            writes: vec!["/cache".into(), "/env".into()],
            network: true,
            cwd: "/cache".into(),
        });
        assert_eq!(plan.read, [PathBuf::from("/")]);
        assert_eq!(&plan.read_write[..2], ["/cache", "/env"].map(PathBuf::from));
        assert!(!plan.deny_network);
    }

    /// Runs the classic-BPF program over a system call, as the kernel would.
    fn verdict(f: &[Insn], arch: u32, nr: u32) -> u32 {
        let (mut acc, mut pc) = (0u32, 0usize);
        loop {
            let i = f[pc];
            pc += 1;
            match i.code {
                BPF_LD_W_ABS => acc = if i.k == OFFSET_ARCH { arch } else { nr },
                BPF_JEQ_K => pc += if acc == i.k { i.jt } else { i.jf } as usize,
                BPF_JGE_K => pc += if acc >= i.k { i.jt } else { i.jf } as usize,
                BPF_RET_K => return i.k,
                other => panic!("unknown instruction {other:#x}"),
            }
        }
    }

    #[test]
    fn the_filter_fails_socket_io_uring_x32_and_foreign_calls_and_allows_the_rest() {
        const X86_64: u32 = 0xC000_003E;
        for x32 in [true, false] {
            let f = socket_filter(X86_64, 41, x32);
            for denied in [41, 425, 426, 427] {
                assert_eq!(verdict(&f, X86_64, denied), RET_EPERM, "{denied}");
            }
            for allowed in [0, 1, 2, 59, 231, 424, 428] {
                assert_eq!(verdict(&f, X86_64, allowed), RET_ALLOW, "{allowed}");
            }
            // a foreign architecture is refused whatever the call
            assert_eq!(verdict(&f, 0x4000_0003, 0), RET_EPERM);
            // x32: its `socket` and any other of its calls
            let want = if x32 { RET_EPERM } else { RET_ALLOW };
            assert_eq!(verdict(&f, X86_64, X32_BASE + 41), want);
            assert_eq!(verdict(&f, X86_64, X32_BASE), want);
        }
        // every jump of the program lands inside it
        let f = socket_filter(X86_64, 41, true);
        for (i, insn) in f.iter().enumerate() {
            if insn.code == BPF_JEQ_K || insn.code == BPF_JGE_K {
                assert!(i + 1 + (insn.jt.max(insn.jf) as usize) < f.len());
            }
        }
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn off_linux_landlock_is_unavailable_and_refuses_to_confine() {
        assert!(check().is_err());
        let mut cmd = std::process::Command::new("/usr/bin/true");
        assert!(confine(&mut cmd, &Plan::from_policy(&run_policy(false))).is_err());
    }

    /// What the filter must also stop: an x32 `socket` and `io_uring_setup`, by raw system call.
    #[cfg(target_os = "linux")]
    const PROBE: &str = r#"import ctypes, platform; l = ctypes.CDLL(None, use_errno=True); r = l.syscall(425, 1, 0); print("IOURING-EPERM" if r == -1 and ctypes.get_errno() == 1 else "IOURING-OPEN"); r = l.syscall(0x40000000 + 41, 2, 1, 0) if platform.machine() == "x86_64" else -1; print("X32-EPERM" if r == -1 and ctypes.get_errno() == 1 else "X32-OPEN")"#;

    /// A real child confined by Landlock on a kernel that has it; skipped where it does not.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_confined_child_cannot_write_outside_its_folder_or_use_tcp() {
        use std::net::TcpListener;
        use std::process::Command;
        // Skip only where the kernel lacks Landlock; once it has it, Writer's own rules must be
        // enforced in full, so a rule that is only partly enforced fails here instead of skipping.
        if enforce::kernel_has_abi().is_err() {
            eprintln!("skipped: Landlock is not available on this kernel");
            return;
        }
        check().unwrap();
        let work = tempfile::tempdir().unwrap().keep();
        let outside = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let script = format!(
            "echo ok > {w}/in.txt && echo IN-OK; echo x > {o}/out.txt 2>/dev/null && echo OUT-WRITTEN; \
             (exec 3<>/dev/tcp/127.0.0.1/{port}) 2>/dev/null && echo TCP-OPEN; \
             python3 -c 'import socket; socket.socket(socket.AF_INET, socket.SOCK_DGRAM)' 2>/dev/null && echo UDP-OPEN; \
             python3 -c '{probe}' 2>/dev/null",
            probe = PROBE,
            w = work.display(),
            o = outside.path().display()
        );
        let policy = Policy {
            reads: Reads::Only(vec![]),
            writes: vec![work.clone()],
            network: false,
            cwd: work.clone(),
        };
        let mut cmd = Command::new("/bin/bash");
        cmd.args(["-c", &script]).current_dir(&work);
        confine(&mut cmd, &Plan::from_policy(&policy)).unwrap();
        let out = cmd.output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains("IN-OK"), "{text} {:?}", out.stderr);
        assert!(
            !text.contains("OUT-WRITTEN") && !text.contains("TCP-OPEN"),
            "{text}"
        );
        assert!(!outside.path().join("out.txt").exists());
        assert!(listener.accept().is_err());
    }
}
