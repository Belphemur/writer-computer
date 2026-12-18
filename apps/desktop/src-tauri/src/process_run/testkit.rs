//! What the sweep's tests share (one copy of each): the unswept counter, and on macOS the profile
//! a test process runs under and the daemon it leaves.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// An unswept hook and how many times it ran.
pub(crate) fn counted() -> (Arc<dyn Fn() + Send + Sync>, Arc<AtomicUsize>) {
    let n = Arc::new(AtomicUsize::new(0));
    let seen = n.clone();
    (
        Arc::new(move || {
            seen.fetch_add(1, Ordering::SeqCst);
        }),
        n,
    )
}

/// The smallest profile that makes a process a member of `pair`: everything allowed, and a literal
/// denial of `denied` (not what `pysandbox/policy.rs` gives a run, which confines it as well).
#[cfg(target_os = "macos")]
pub(crate) fn deny_profile(pair: &super::SandboxPair) -> String {
    format!(
        "(version 1)\n(allow default)\n(deny file-read* (literal \"{}\"))\n",
        pair.denied.display()
    )
}

/// A perl program that leaves a daemon which forked twice, started a new session, closed its
/// descriptors and cleared its environment, and writes `log` every 20 ms until killed; the program
/// itself waits for the first write.
#[cfg(target_os = "macos")]
pub(crate) fn perl_daemon(log: &Path) -> String {
    format!(
        r#"use POSIX; if (!fork) {{ POSIX::setsid(); if (!fork) {{ open(STDIN, "<", "/dev/null"); open(STDOUT, ">", "/dev/null"); open(STDERR, ">", "/dev/null"); %ENV = (); exec("/usr/bin/perl", "-e", q{{while (1) {{ open(F, ">>", "{log}"); print F "x"; close F; select(undef, undef, undef, 0.02); }}}}); }} exit 0 }} for (1..1500) {{ last if -s "{log}"; select(undef, undef, undef, 0.02); }}"#,
        log = log.display()
    )
}
