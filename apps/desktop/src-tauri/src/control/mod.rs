//! The control channel between a paired desktop and the headless host (`SPECs/server-mode-spec.md`
//! §4, ADR 2026-12-22 "run Writer headless as a self-hosted server...").
//!
//! Tauri-free: protocol frames, the host's control identity (self-signed TLS + pin), the pairing
//! code store, the control server and client and the small control command table. The desktop
//! `server` feature and the host's `serve` wiring are the only callers; nothing here names a
//! Tauri type, a feature id or the local CLI registry.

pub mod client;
pub mod commands;
pub mod devices;
pub mod identity;
pub mod mcp;
pub mod pairing;
pub mod protocol;
pub mod secrets_import;
pub mod server;
pub mod tls;
pub mod uploads;

/// The longest control frame payload (`u32` little-endian length prefix excluded): 4 MiB, checked
/// on the declared length before any buffer is allocated so a full-size 1 MiB chat note fits
/// inside the MessagePack envelope (`SPECs/server-mode-spec.md` §4.2).
pub const MAX_CONTROL_FRAME_BYTES: usize = 4 * 1024 * 1024;

/// The first (pre-authentication) frame is a `Hello`, far smaller than the chat-note frame cap:
/// 4 KiB bounds the unauthenticated decode allocation (a Hello is well under 1 KiB).
pub const PRE_AUTH_FRAME_BYTES: usize = 4 * 1024;

/// The control protocol version both ends speak (`Hello.v` / `Welcome.v`). A mismatch refuses the
/// connection with `unsupported_version` before any command is answered.
pub const PROTOCOL_VERSION: u32 = 1;

/// Lowercase hex SHA-256 of `bytes` (cert pins, pairing code hashes, device token hashes): one
/// helper so every hash on the control channel has one spelling.
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    crate::hash::sha256_hex(bytes)
}

#[cfg(test)]
mod tests;
