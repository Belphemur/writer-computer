//! The host's control identity (`SPECs/server-mode-spec.md` §4.1): `<data-dir>/control/identity.json`
//! (`{ "hostId": "<32 lowercase hex>", "name": "<device name>" }`, 0600) and the TLS pair under
//! `<data-dir>/control/tls/` (`key.pem` 0600, `cert.pem` 0644, folder 0700).
//!
//! Generated once, together, on first start (or by `writer serve pair` when it is missing), then
//! loaded as-is forever: an unreadable, corrupt or partial pair is an explicit error, never a
//! silent rotation (the pin is pinned by every paired desktop). The device id is not stored here.

use super::tls::{self, GeneratedCert};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// `<data-dir>/control`.
pub(crate) fn control_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("control")
}

/// `<data-dir>/control/tls`.
pub fn tls_dir(data_dir: &Path) -> PathBuf {
    control_dir(data_dir).join("tls")
}

pub fn identity_path(data_dir: &Path) -> PathBuf {
    control_dir(data_dir).join("identity.json")
}

pub fn key_path(data_dir: &Path) -> PathBuf {
    tls_dir(data_dir).join("key.pem")
}

pub fn cert_path(data_dir: &Path) -> PathBuf {
    tls_dir(data_dir).join("cert.pem")
}

/// The JSON document stored in `identity.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct IdentityDoc {
    host_id: String,
    name: String,
}

impl IdentityDoc {
    fn validate(&self) -> Result<(), String> {
        if !is_host_id(&self.host_id) {
            return Err("the control identity's host id is not 32 lowercase hex characters".into());
        }
        if self.name.trim().is_empty() {
            return Err("the control identity has no name".into());
        }
        Ok(())
    }
}

/// Is `id` a control `hostId`: exactly 32 lowercase hex characters?
pub fn is_host_id(id: &str) -> bool {
    id.len() == 32
        && id
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
}

/// The host's control identity, complete (identity document + TLS pair + pin).
#[derive(Clone, PartialEq, Eq)]
pub struct ControlIdentity {
    pub host_id: String,
    pub name: String,
    pub cert_pem: String,
    pub key_pem: String,
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
    /// Lowercase hex SHA-256 of `cert_der` (the out-of-band pairing fingerprint).
    pub pin: String,
}

impl std::fmt::Debug for ControlIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControlIdentity")
            .field("host_id", &self.host_id)
            .field("name", &self.name)
            .field("cert_pem", &self.cert_pem)
            .field("key_pem", &"<redacted>")
            .field("cert_der", &self.cert_der.len())
            .field("key_der", &"<redacted>")
            .field("pin", &self.pin)
            .finish()
    }
}

/// Ensure `<data-dir>/control` (and the TLS folder when `with_tls`) exists as a plain directory,
/// refusing a symlinked or non-directory entry, and restrict it to its owner (0700).
pub(crate) fn ensure_control_dir(data_dir: &Path) -> Result<PathBuf, String> {
    let dir = control_dir(data_dir);
    ensure_private_dir(&dir)?;
    Ok(dir)
}

fn ensure_private_dir(dir: &Path) -> Result<(), String> {
    crate::plugins::ensure_plain_dir(dir)
        .map_err(|_| "the control directory is not a plain directory".to_string())?;
    crate::plugins::make_private_dir(dir).map_err(|e| {
        format!(
            "the control directory could not be restricted to its owner ({})",
            e.kind()
        )
    })?;
    Ok(())
}

fn ensure_tls_dir(data_dir: &Path) -> Result<PathBuf, String> {
    ensure_control_dir(data_dir)?;
    let dir = tls_dir(data_dir);
    ensure_private_dir(&dir)?;
    Ok(dir)
}

/// Read the identity and TLS pair; never creates or repairs anything.
pub fn load(data_dir: &Path) -> Result<ControlIdentity, String> {
    crate::plugins::require_plain_dir(data_dir)
        .map_err(|_| "the data directory is not a plain directory".to_string())?;
    let dir = control_dir(data_dir);
    crate::plugins::require_plain_dir(&dir)
        .map_err(|_| "the control directory is not a plain directory".to_string())?;
    match std::fs::symlink_metadata(&dir) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => return Err("the control directory is not a plain directory".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err("the host has no control identity".into())
        }
        Err(e) => {
            return Err(format!(
                "the control directory is unreadable ({})",
                e.kind()
            ))
        }
    }
    crate::plugins::require_plain_dir(&tls_dir(data_dir))
        .map_err(|_| "the control TLS directory is not a plain directory".to_string())?;
    let doc_path = identity_path(data_dir);
    match crate::plugins::plain_file_present(&doc_path) {
        Ok(true) => {}
        Ok(false) => return Err("the host has no control identity".into()),
        Err(_) => return Err("the control identity is not a plain file".into()),
    }
    let raw =
        std::fs::read(&doc_path).map_err(|_| "the control identity is unreadable".to_string())?;
    let doc: IdentityDoc = serde_json::from_slice(&raw)
        .map_err(|_| "the control identity is unreadable".to_string())?;
    doc.validate()?;

    let cert_pem = read_plain_string(&cert_path(data_dir), "the control certificate")?;
    let key_pem = read_plain_string(&key_path(data_dir), "the control key")?;
    let cert_der = tls::pem_decode(&cert_pem, "CERTIFICATE")
        .map_err(|e| format!("the control certificate is unreadable ({e})"))?;
    let key_der = tls::pem_decode(&key_pem, "PRIVATE KEY")
        .map_err(|e| format!("the control key is unreadable ({e})"))?;
    if cert_der.is_empty() || key_der.is_empty() {
        return Err("the control identity is incomplete".into());
    }
    let pin = tls::cert_pin(&cert_der);
    Ok(ControlIdentity {
        host_id: doc.host_id,
        name: doc.name,
        cert_pem,
        key_pem,
        cert_der,
        key_der,
        pin,
    })
}

fn read_plain_string(path: &Path, what: &str) -> Result<String, String> {
    match crate::plugins::plain_file_present(path) {
        Ok(true) => {}
        Ok(false) => return Err(format!("{what} is missing")),
        Err(_) => return Err(format!("{what} is not a plain file")),
    }
    std::fs::read_to_string(path).map_err(|_| format!("{what} is unreadable"))
}

fn file_exists(path: &Path) -> Result<bool, String> {
    crate::plugins::plain_file_present(path)
        .map_err(|_| "a control identity file is not a plain file".to_string())
}

/// Cross-process advisory lock file guarding first-time identity creation under
/// `<data-dir>/control/`. The OS releases the lock when the holder exits or crashes, so no
/// staleness heuristic is needed.
const IDENTITY_LOCK_FILE: &str = ".identity.lock";
/// How long a loser waits for the winner to publish the identity (or release the lock).
pub(crate) const IDENTITY_LOCK_WAIT: Duration = Duration::from_secs(5);
pub(crate) const IDENTITY_LOCK_POLL: Duration = Duration::from_millis(20);

enum ExistingIdentity {
    Complete(ControlIdentity),
    Missing,
    Partial,
}

/// Inspect the control identity without writing. Mirrors `load_or_create`'s fail-closed rules:
/// a symlinked control/TLS directory or a corrupt stored pair is an error, a partial set is
/// `Partial`, and only an absent set is `Missing`.
fn read_existing(data_dir: &Path) -> Result<ExistingIdentity, String> {
    let dir = control_dir(data_dir);
    match std::fs::symlink_metadata(&dir) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => return Err("the control directory is not a plain directory".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(ExistingIdentity::Missing),
        Err(e) => {
            return Err(format!(
                "the control directory is unreadable ({})",
                e.kind()
            ))
        }
    }
    match std::fs::symlink_metadata(tls_dir(data_dir)) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => return Err("the control TLS directory is not a plain directory".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(format!(
                "the control TLS directory is unreadable ({})",
                e.kind()
            ))
        }
    }
    let have_doc = file_exists(&identity_path(data_dir))?;
    let have_cert = file_exists(&cert_path(data_dir))?;
    let have_key = file_exists(&key_path(data_dir))?;
    match (have_doc, have_cert, have_key) {
        (true, true, true) => {
            let identity = load(data_dir)?;
            // The stored pair must be a usable server certificate: a corrupt pair is an error.
            tls::server_config(&identity.cert_der, &identity.key_der)?;
            Ok(ExistingIdentity::Complete(identity))
        }
        (false, false, false) => Ok(ExistingIdentity::Missing),
        _ => Ok(ExistingIdentity::Partial),
    }
}

/// Open (creating when absent) the creation lock file as a plain 0600 file, refusing a symlinked
/// or non-file entry. The file is left in place after the lock is released: it is a stable inode
/// for the kernel-released advisory lock, so no contender ever unlinks a lock another process
/// holds (removing it would reopen a rename race).
fn open_identity_lock(lock_path: &Path) -> Result<std::fs::File, String> {
    if crate::plugins::plain_file_present(lock_path).is_err() {
        return Err("the control identity lock is not a plain file".into());
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
        // Refuse a symlink even if one appeared between the check above and the open.
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(lock_path).map_err(|e| {
        format!(
            "the control identity lock could not be opened ({})",
            e.kind()
        )
    })?;
    let metadata = file
        .metadata()
        .map_err(|e| format!("the control identity lock is unreadable ({})", e.kind()))?;
    if !metadata.is_file() {
        return Err("the control identity lock is not a plain file".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|e| {
                format!(
                    "the control identity lock could not be restricted to its owner ({})",
                    e.kind()
                )
            })?;
    }
    Ok(file)
}

/// Load the host's control identity if complete, else generate it once (identity document + TLS
/// pair written atomically, key 0600, cert 0644). A partial or unreadable identity is an error: it
/// is never rotated.
///
/// First creation is serialised across processes with a kernel-released exclusive advisory lock
/// on `<data-dir>/control/.identity.lock`: the winner writes all three files and drops the lock
/// last, a loser waits and reloads the winner's identity instead of generating a second one. The
/// OS releases the lock when a holder exits or crashes, so there is no stale-timeout reclaim
/// race; the lock file itself stays in place (0600, plain). A complete identity loads without
/// touching the lock; a partial or corrupt set fails closed.
pub fn load_or_create(data_dir: &Path) -> Result<ControlIdentity, String> {
    load_or_create_with_limits(data_dir, IDENTITY_LOCK_WAIT, IDENTITY_LOCK_POLL)
}

pub(crate) fn load_or_create_with_limits(
    data_dir: &Path,
    wait: Duration,
    poll: Duration,
) -> Result<ControlIdentity, String> {
    if !data_dir.is_dir() {
        return Err("the data directory does not exist".into());
    }
    crate::plugins::require_plain_dir(data_dir)
        .map_err(|_| "the data directory is not a plain directory".to_string())?;
    let dir = control_dir(data_dir);
    let lock_path = dir.join(IDENTITY_LOCK_FILE);
    match read_existing(data_dir)? {
        ExistingIdentity::Complete(identity) => return Ok(identity),
        ExistingIdentity::Partial => {
            if std::fs::symlink_metadata(&lock_path).is_err() {
                return Err("the control identity is incomplete".into());
            }
        }
        ExistingIdentity::Missing => {}
    }
    ensure_control_dir(data_dir)?;
    let lock_file = open_identity_lock(&lock_path)?;
    let deadline = Instant::now() + wait;
    loop {
        match lock_file.try_lock() {
            Ok(()) => {
                return match read_existing(data_dir)? {
                    ExistingIdentity::Complete(identity) => Ok(identity),
                    ExistingIdentity::Missing => generate(data_dir),
                    ExistingIdentity::Partial => Err("the control identity is incomplete".into()),
                };
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return Err("the control identity could not be created in time".into());
                }
                std::thread::sleep(poll);
            }
            Err(std::fs::TryLockError::Error(e)) => {
                return Err(format!(
                    "the control identity lock could not be taken ({})",
                    e.kind()
                ))
            }
        }
    }
}

fn generate(data_dir: &Path) -> Result<ControlIdentity, String> {
    let _tls = ensure_tls_dir(data_dir)?;
    let device_id = crate::device::identity_pinned(data_dir)
        .map_err(|e| format!("the host identity could not be stored ({e})"))?
        .id;
    let host_id = random_host_id();
    let name = crate::device::name();
    let GeneratedCert {
        cert_pem,
        key_pem,
        cert_der,
        key_der,
    } = tls::generate_self_signed(&device_id, &host_id)?;
    let doc = IdentityDoc {
        host_id: host_id.clone(),
        name: name.clone(),
    };
    doc.validate()?;
    let dir = control_dir(data_dir);
    let tls_dir = tls_dir(data_dir);
    // identity.json 0600, key.pem 0600, cert.pem 0644, all atomic (never via a symlink).
    let doc_bytes =
        serde_json::to_vec(&doc).map_err(|_| "the control identity could not be encoded")?;
    crate::plugins::write_atomic_private(&tls_dir, "key.pem", key_pem.as_bytes(), 0o600)?;
    crate::plugins::write_atomic_private(&tls_dir, "cert.pem", cert_pem.as_bytes(), 0o644)?;
    crate::plugins::write_atomic_private(&dir, "identity.json", &doc_bytes, 0o600)?;
    let pin = tls::cert_pin(&cert_der);
    Ok(ControlIdentity {
        host_id,
        name,
        cert_pem,
        key_pem,
        cert_der,
        key_der,
        pin,
    })
}

/// A fresh control `hostId`: 32 lowercase hex characters from 16 random bytes (a UUIDv4's
/// getrandom bytes; 122 random bits, the 6 version/variant bits are fixed).
pub fn random_host_id() -> String {
    let b = uuid::Uuid::new_v4().into_bytes();
    let mut out = String::with_capacity(32);
    for byte in b {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}
