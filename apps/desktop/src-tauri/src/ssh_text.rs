//! The words of OpenSSH that Writer reads, each list once: what `git/transport.rs` tells a failed sync
//! by, and what the server setup explains (`features/server/rust/remote_setup.rs`). In lower case.

/// The host answered with another key than the one that is known.
pub(crate) const HOST_KEY_CHANGED: &[&str] = &["remote host identification has changed"];
/// The host's key is not known, or (said after the above) not the known one.
pub(crate) const HOST_KEY_UNKNOWN: &[&str] = &["host key verification failed"];
