//! The one seccomp implementation of the sandbox (ADR 2026-12-04, addendum), built with
//! `seccompiler` (Linux only, the maintainer's choice of crate) for the host's architecture,
//! x86_64 or aarch64: any other architecture refuses the run. The two users, one table of syscall
//! numbers:
//!
//! - a bubblewrap run that has folders of the home folder ([`Refuse::UnixSockets`]): a read-only
//!   bind does not stop `connect()` to a unix socket inside the folder (Docker Desktop's, an SSH
//!   agent's), and `--unshare-all` only cuts the network, so `socket(AF_UNIX, ...)` fails with
//!   EPERM; bubblewrap reads the program from a file descriptor (`--seccomp`), [`bytes`] is the
//!   array of the kernel's `sock_filter` records for the pipe `run.rs` writes;
//! - an offline Landlock run ([`Refuse::AllSockets`]): every `socket()` fails with EPERM (Landlock
//!   does not restrict UDP, abstract unix sockets or localhost), [`host_program`] is what its child
//!   installs before `exec`.
//!
//! In both, `io_uring` is refused whole (a ring can open a socket without the `socket` call), the
//! x32 numbers of `socket` and `io_uring` are covered on x86_64 (the kernel takes them as the same
//! architecture; every other x32 call is allowed, as it is on the native numbers), and a call made
//! with another architecture's numbers (32-bit compatibility) kills the process, since its
//! `socket` could not be told.

/// What the filter refuses: `socket(AF_UNIX, ...)` only, or every `socket()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refuse {
    UnixSockets,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    AllSockets,
}

/// The program for the host, as bytes for `bwrap --seccomp`.
#[cfg(target_os = "linux")]
pub fn bytes(refuse: Refuse) -> Result<Vec<u8>, String> {
    use imp::{host_arch, program, to_bytes};
    let arch = host_arch()?;
    Ok(to_bytes(&program(arch, refuse)?))
}

#[cfg(not(target_os = "linux"))]
pub fn bytes(_: Refuse) -> Result<Vec<u8>, String> {
    Err("the seccomp filter is for Linux".into())
}

/// The program for the host as the kernel's structures, for a child that installs it itself.
#[cfg(target_os = "linux")]
pub fn host_program(refuse: Refuse) -> Result<Vec<libc::sock_filter>, String> {
    use imp::{host_arch, program};
    Ok(program(host_arch()?, refuse)?
        .into_iter()
        .map(|i| libc::sock_filter {
            code: i.code,
            jt: i.jt,
            jf: i.jf,
            k: i.k,
        })
        .collect())
}

#[cfg(target_os = "linux")]
mod imp {
    use super::Refuse;
    use seccompiler::{
        sock_filter, BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition,
        SeccompFilter, SeccompRule, TargetArch,
    };
    use std::collections::BTreeMap;

    /// The x32 ABI's syscalls are the x86_64 architecture with this bit set in the number.
    const X32_BASE: i64 = 0x4000_0000;
    /// `io_uring_setup`, `io_uring_enter`, `io_uring_register`: the same on every architecture.
    const IO_URING: [i64; 3] = [425, 426, 427];

    /// The one architecture of the filter's numbers: only the two Writer ships for.
    pub fn host_arch() -> Result<TargetArch, String> {
        match std::env::consts::ARCH {
            "x86_64" => Ok(TargetArch::x86_64),
            "aarch64" => Ok(TargetArch::aarch64),
            other => Err(format!(
                "a script's folders and offline runs need a seccomp filter, which Writer has only for x86_64 and aarch64, not {other}; install bubblewrap"
            )),
        }
    }

    /// `socket(2)`'s number on `arch`: the table of the filter's numbers.
    fn socket_nr(arch: TargetArch) -> Result<i64, String> {
        match arch {
            TargetArch::x86_64 => Ok(41),
            TargetArch::aarch64 => Ok(198),
            _ => Err("no seccomp filter for this architecture".into()),
        }
    }

    fn err(e: impl std::fmt::Debug) -> String {
        format!("could not build the seccomp filter ({e:?})")
    }

    /// The program for `arch`.
    pub fn program(arch: TargetArch, refuse: Refuse) -> Result<BpfProgram, String> {
        // a syscall whose list is empty is matched on its number alone
        let socket_rules = match refuse {
            Refuse::AllSockets => vec![],
            Refuse::UnixSockets => vec![SeccompRule::new(vec![SeccompCondition::new(
                0,
                SeccompCmpArgLen::Dword,
                SeccompCmpOp::Eq,
                libc::AF_UNIX as u64,
            )
            .map_err(err)?])
            .map_err(err)?],
        };
        let mut rules: BTreeMap<i64, Vec<SeccompRule>> = BTreeMap::new();
        let socket = socket_nr(arch)?;
        rules.insert(socket, socket_rules.clone());
        for nr in IO_URING {
            rules.insert(nr, vec![]);
        }
        if arch == TargetArch::x86_64 {
            rules.insert(socket | X32_BASE, socket_rules);
            for nr in IO_URING {
                rules.insert(nr | X32_BASE, vec![]);
            }
        }
        let filter = SeccompFilter::new(
            rules,
            SeccompAction::Allow,
            SeccompAction::Errno(libc::EPERM as u32),
            arch,
        )
        .map_err(err)?;
        BpfProgram::try_from(filter).map_err(err)
    }

    /// The kernel's `struct sock_filter` array: u16 code, u8 jt, u8 jf, u32 k, native order.
    pub fn to_bytes(program: &[sock_filter]) -> Vec<u8> {
        let mut out = Vec::with_capacity(program.len() * 8);
        for i in program {
            out.extend_from_slice(&i.code.to_ne_bytes());
            out.push(i.jt);
            out.push(i.jf);
            out.extend_from_slice(&i.k.to_ne_bytes());
        }
        out
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        const ALLOW: u32 = 0x7fff_0000;
        const EPERM: u32 = 0x0005_0000 | 1;
        const KILL: u32 = 0x8000_0000;
        const AUDIT_X86_64: u32 = 62 | 0x8000_0000 | 0x4000_0000;
        const AUDIT_AARCH64: u32 = 183 | 0x8000_0000 | 0x4000_0000;
        const AUDIT_I386: u32 = 3 | 0x4000_0000;

        /// Runs the classic-BPF program over a system call as the kernel would: the
        /// `seccomp_data` is `nr` (offset 0), `arch` (4) and six 64-bit arguments (16...).
        fn verdict(p: &[sock_filter], arch: u32, nr: u32, arg0: u64) -> u32 {
            let mut data = [0u8; 64];
            data[0..4].copy_from_slice(&nr.to_ne_bytes());
            data[4..8].copy_from_slice(&arch.to_ne_bytes());
            data[16..24].copy_from_slice(&arg0.to_ne_bytes());
            let (mut acc, mut pc) = (0u32, 0usize);
            loop {
                let i = &p[pc];
                pc += 1;
                match i.code {
                    // BPF_LD | BPF_W | BPF_ABS
                    0x20 => {
                        let at = i.k as usize;
                        acc = u32::from_ne_bytes(data[at..at + 4].try_into().unwrap());
                    }
                    // BPF_ALU | BPF_AND | BPF_K
                    0x54 => acc &= i.k,
                    // BPF_JMP | BPF_JEQ / JGT / JGE | BPF_K
                    0x15 => pc += if acc == i.k { i.jt } else { i.jf } as usize,
                    0x25 => pc += if acc > i.k { i.jt } else { i.jf } as usize,
                    0x35 => pc += if acc >= i.k { i.jt } else { i.jf } as usize,
                    // BPF_JMP | BPF_JA
                    0x05 => pc += i.k as usize,
                    // BPF_RET | BPF_K
                    0x06 => return i.k,
                    other => panic!("unknown instruction {other:#x}"),
                }
            }
        }

        #[test]
        fn the_filter_compiles_for_both_architectures_and_is_a_whole_number_of_records() {
            for arch in [TargetArch::x86_64, TargetArch::aarch64] {
                for refuse in [Refuse::UnixSockets, Refuse::AllSockets] {
                    let p = program(arch, refuse).unwrap();
                    assert!(p.len() > 4 && p.len() < 200, "{arch:?}: {}", p.len());
                    assert_eq!(to_bytes(&p).len(), p.len() * 8);
                    // every jump lands inside the program
                    for (i, insn) in p.iter().enumerate() {
                        if matches!(insn.code, 0x15 | 0x25 | 0x35) {
                            assert!(i + 1 + (insn.jt.max(insn.jf) as usize) < p.len());
                        }
                    }
                }
            }
            // x32 numbers are covered on x86_64 only: a longer program
            assert!(
                program(TargetArch::x86_64, Refuse::UnixSockets)
                    .unwrap()
                    .len()
                    > program(TargetArch::aarch64, Refuse::UnixSockets)
                        .unwrap()
                        .len()
            );
        }

        #[test]
        fn riscv_and_other_architectures_are_refused() {
            for refuse in [Refuse::UnixSockets, Refuse::AllSockets] {
                assert!(program(TargetArch::riscv64, refuse).is_err());
            }
        }

        #[test]
        fn unix_sockets_are_refused_and_other_sockets_and_calls_go_through() {
            let af_unix = libc::AF_UNIX as u64;
            let af_inet = libc::AF_INET as u64;
            for (arch, audit, socket) in [
                (TargetArch::x86_64, AUDIT_X86_64, 41u32),
                (TargetArch::aarch64, AUDIT_AARCH64, 198),
            ] {
                let p = program(arch, Refuse::UnixSockets).unwrap();
                assert_eq!(verdict(&p, audit, socket, af_unix), EPERM);
                assert_eq!(verdict(&p, audit, socket, af_inet), ALLOW);
                for nr in [425, 426, 427] {
                    assert_eq!(verdict(&p, audit, nr, 0), EPERM, "io_uring {nr}");
                }
                for nr in [0, 1, 2, 59, 231, 424, 428] {
                    assert_eq!(verdict(&p, audit, nr, af_unix), ALLOW, "{nr}");
                }
            }
            // x32 numbers of the same architecture
            let p = program(TargetArch::x86_64, Refuse::UnixSockets).unwrap();
            assert_eq!(verdict(&p, AUDIT_X86_64, 41 | 0x4000_0000, af_unix), EPERM);
            assert_eq!(verdict(&p, AUDIT_X86_64, 425 | 0x4000_0000, 0), EPERM);
        }

        #[test]
        fn every_socket_is_refused_when_the_scope_is_all_sockets() {
            for (arch, audit, socket) in [
                (TargetArch::x86_64, AUDIT_X86_64, 41u32),
                (TargetArch::aarch64, AUDIT_AARCH64, 198),
            ] {
                let p = program(arch, Refuse::AllSockets).unwrap();
                for domain in [
                    libc::AF_UNIX,
                    libc::AF_INET,
                    libc::AF_INET6,
                    16, // AF_NETLINK
                ] {
                    assert_eq!(verdict(&p, audit, socket, domain as u64), EPERM, "{domain}");
                }
                assert_eq!(verdict(&p, audit, 425, 0), EPERM);
                assert_eq!(verdict(&p, audit, 59, 0), ALLOW);
            }
            let p = program(TargetArch::x86_64, Refuse::AllSockets).unwrap();
            assert_eq!(verdict(&p, AUDIT_X86_64, 41 | 0x4000_0000, 2), EPERM);
        }

        /// A call made with another architecture's numbers is not let through: the process is
        /// killed, whatever the call.
        #[test]
        fn a_call_of_another_architecture_kills_the_process() {
            for refuse in [Refuse::UnixSockets, Refuse::AllSockets] {
                let p = program(TargetArch::x86_64, refuse).unwrap();
                for (audit, nr) in [(AUDIT_I386, 102), (AUDIT_I386, 0), (AUDIT_AARCH64, 198)] {
                    assert_eq!(verdict(&p, audit, nr, 1), KILL, "{audit:#x} {nr}");
                }
                let p = program(TargetArch::aarch64, refuse).unwrap();
                assert_eq!(verdict(&p, AUDIT_X86_64, 41, 1), KILL);
            }
        }
    }
}
