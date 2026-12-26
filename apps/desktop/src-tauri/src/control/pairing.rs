//! The one-time pairing code (`SPECs/server-mode-spec.md` §4.1): 10 random bytes encoded as 16
//! RFC 4648 base32 characters (no padding), shown in two groups of 8 (`XXXXXXXX-XXXXXXXX`), valid
//! 10 minutes, single use.
//!
//! `<data-dir>/control/pairing.json` (0600, atomic, no symlink) stores ONLY the lowercase hex
//! SHA-256 of the canonical 16-character upper-case code (separators stripped) and its expiry in
//! unix milliseconds: `{ "hash": "<64 hex>", "expiresAt": <ms> }`. The serving process never sees
//! the code itself; `writer serve pair` prints it once to stdout and writes only the hash.
//!
//! Accepting a code (normalise, constant-time compare, expiry, delete) happens under one
//! process-wide lock so a code can never be consumed twice.

use super::identity::ensure_control_dir;
use super::sha256_hex;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const PAIRING_FILE: &str = "pairing.json";
/// How long a pairing code stays valid: 10 minutes.
pub const PAIRING_TTL_MS: u64 = 600_000;
/// The RFC 4648 base32 alphabet (no padding).
const BASE32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
const CODE_CHARS: usize = 16;
const RAW_BYTES: usize = 10;

/// Process-wide lock around read-check-consume/issue of pairing.json.
static PAIRING_LOCK: Mutex<()> = Mutex::new(());

/// Test seam: hold the pairing lock to block a claim in flight while another connection
/// checks that a wrong-code attempt never consumes a session permit.
#[cfg(test)]
pub(crate) fn lock_pairing_for_test() -> parking_lot::MutexGuard<'static, ()> {
    PAIRING_LOCK.lock()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PairingDoc {
    /// Lowercase hex SHA-256 of the canonical code (16 uppercase base32 chars).
    hash: String,
    expires_at: u64,
}

/// What [`issue`] produced: the displayed code and its expiry. The hash is not returned (only the
/// file holds it); the code itself is the caller's to print once.
#[derive(Clone, PartialEq, Eq)]
pub struct IssuedPairing {
    /// `XXXXXXXX-XXXXXXXX` (upper-case base32, two groups of 8).
    pub code: String,
    pub expires_at: u64,
}

impl std::fmt::Debug for IssuedPairing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IssuedPairing")
            .field("code", &"<redacted>")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

pub fn pairing_path(data_dir: &Path) -> PathBuf {
    super::identity::control_dir(data_dir).join(PAIRING_FILE)
}

/// The 16-char canonical code: strip `-` and whitespace, upper-case, require exactly 16 base32
/// characters.
pub fn normalize_code(input: &str) -> Option<String> {
    let cleaned: String = input
        .chars()
        .filter(|c| *c != '-' && !c.is_whitespace())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if cleaned.len() != CODE_CHARS || !cleaned.bytes().all(|b| BASE32.contains(&b)) {
        return None;
    }
    Some(cleaned)
}

/// Lowercase hex SHA-256 of the canonical code bytes, `None` for a malformed code. The desktop
/// hashes the same canonical string if it ever needs to (it normally just sends the code).
pub(crate) fn hash_code(code: &str) -> Option<String> {
    normalize_code(code).map(|c| sha256_hex(c.as_bytes()))
}

/// Format a canonical 16-char code as `XXXXXXXX-XXXXXXXX`.
fn group_code(canonical: &str) -> String {
    format!("{}-{}", &canonical[..8], &canonical[8..])
}

fn base32_encode(bytes: &[u8]) -> String {
    let mut out = String::new();
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    for byte in bytes {
        acc = (acc << 8) | (*byte as u32);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(BASE32[((acc >> bits) & 0x1f) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(BASE32[((acc << (5 - bits)) & 0x1f) as usize] as char);
    }
    out
}

/// 10 random bytes from the OS RNG (UUIDv4's getrandom source, taking the 10 byte positions the
/// UUID does not touch with fixed version/variant bits: 80 bits of entropy), encoded as 16
/// base32 chars.
fn random_code_canonical() -> String {
    let b = uuid::Uuid::new_v4().into_bytes();
    let bytes = [
        b[0], b[1], b[2], b[3], b[4], b[5], b[10], b[11], b[12], b[13],
    ];
    debug_assert_eq!(bytes.len(), RAW_BYTES);
    let code = base32_encode(&bytes);
    debug_assert_eq!(code.len(), CODE_CHARS);
    code
}

/// Generate a fresh code and write ONLY its hash + expiry to `<data-dir>/control/pairing.json`
/// (0600, atomic); an existing unexpired pairing file is overwritten, so the previous code stops
/// working. A symlinked/data-dir problem leaves nothing half-written and no code printed by the
/// caller.
pub fn issue(data_dir: &Path, now_ms: u64) -> Result<IssuedPairing, String> {
    let _guard = PAIRING_LOCK.lock();
    let dir = ensure_control_dir(data_dir)?;
    sweep_stale_claimed(&dir);
    let path = matching_path(&dir)?;
    let canonical = random_code_canonical();
    let hash = sha256_hex(canonical.as_bytes());
    let expires_at = now_ms.saturating_add(PAIRING_TTL_MS);
    let doc = PairingDoc { hash, expires_at };
    let bytes = serde_json::to_vec(&doc).map_err(|_| "the pairing code could not be encoded")?;
    write_pairing_file(&dir, &path, &bytes)?;
    Ok(IssuedPairing {
        code: group_code(&canonical),
        expires_at,
    })
}

const CLAIMED_PREFIX: &str = "pairing.json.claimed.";

/// Remove `pairing.json.claimed.*` files older than [`PAIRING_TTL_MS`]: any in-flight claim is
/// seconds old, while a claimed file older than the pairing TTL can no longer be a live claim
/// (a crash between `claim` and `commit`/`restore` left it behind). Best-effort, plain files
/// only, bounded to the control directory.
fn sweep_stale_claimed(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with(CLAIMED_PREFIX) {
            continue;
        }
        let path = entry.path();
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(m) if m.is_file() => m,
            _ => continue,
        };
        let stale = metadata
            .modified()
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age > Duration::from_millis(PAIRING_TTL_MS));
        if stale {
            match std::fs::remove_file(&path) {
                Ok(()) => log::debug!(target: "control", "removed a stale claimed pairing file"),
                Err(_) => {
                    log::debug!(target: "control", "a stale claimed pairing file could not be removed")
                }
            }
        }
    }
}

/// The pairing file's path, refusing any non-plain existing entry (symlink, directory).
fn matching_path(dir: &Path) -> Result<PathBuf, String> {
    let path = dir.join(PAIRING_FILE);
    crate::plugins::plain_file_present(&path)
        .map_err(|_| "the pairing file is not a plain file".to_string())?;
    Ok(path)
}

fn write_pairing_file(dir: &Path, path: &Path, bytes: &[u8]) -> Result<(), String> {
    if path.exists() || std::fs::symlink_metadata(path).is_ok() {
        crate::plugins::plain_file_present(path)
            .map_err(|_| "the pairing file is not a plain file".to_string())?;
    }
    crate::plugins::write_atomic_private(dir, PAIRING_FILE, bytes, 0o600)
}

/// A claimed pairing file: `pairing.json` was atomically renamed to a unique claimed name in the
/// same directory and its content verified against `code`. Only the claimed file is touched:
/// [`Claim::commit`] deletes it (consuming the code), [`Claim::restore`] (and dropping the claim)
/// puts it back only if no newer `pairing.json` was issued meanwhile. Cross-process safety comes
/// from the atomic rename of `pairing.json` to this claim's unique name; the process-wide mutex
/// only serialises the claim selection itself.
pub struct Claim {
    claimed: Option<PathBuf>,
    active: PathBuf,
}

impl Claim {
    /// Consume the claimed code: delete only the claimed file. A newly issued `pairing.json`
    /// written while the claim was open is left untouched.
    pub fn commit(mut self) -> Result<(), String> {
        let claimed = self
            .claimed
            .take()
            .ok_or_else(|| "the pairing claim is already settled".to_string())?;
        std::fs::remove_file(&claimed)
            .map_err(|_| "the pairing code could not be consumed".to_string())
    }

    /// Put the claimed code back when no newer `pairing.json` exists; if a new code was issued
    /// while the claim was open, the new code supersedes this one and the claimed file is removed.
    pub fn restore(mut self) -> Result<(), String> {
        let claimed = self
            .claimed
            .take()
            .ok_or_else(|| "the pairing claim is already settled".to_string())?;
        restore_claimed(&self.active, &claimed)
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        if let Some(claimed) = self.claimed.take() {
            let _ = restore_claimed(&self.active, &claimed);
        }
    }
}

/// Restore `claimed` to `active` only if `active` is absent (hard link refuses to replace it),
/// so a newer code issued concurrently is never overwritten. Fallback rename for filesystems
/// without hard links.
fn restore_claimed(active: &Path, claimed: &Path) -> Result<(), String> {
    match std::fs::hard_link(claimed, active) {
        Ok(()) => std::fs::remove_file(claimed)
            .map_err(|_| "the claimed pairing file could not be cleaned up".to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let _ = std::fs::remove_file(claimed);
            Ok(())
        }
        Err(_) => {
            if std::fs::symlink_metadata(active).is_err() {
                match std::fs::rename(claimed, active) {
                    Ok(()) => Ok(()),
                    Err(_) => {
                        let _ = std::fs::remove_file(claimed);
                        Err("the pairing code could not be restored".into())
                    }
                }
            } else {
                let _ = std::fs::remove_file(claimed);
                Ok(())
            }
        }
    }
}

/// Claim and verify `code` without consuming it yet: atomically rename `pairing.json` to a
/// unique claimed name (so a concurrent attempt sees no active code and a concurrent `issue`
/// writes a fresh `pairing.json` that this claim never touches), then verify the claimed file's
/// hash and expiry in constant time. A wrong, expired or malformed code (or a malformed/missing
/// file) restores the claimed file and returns an error. An invalid claim is dropped/restored.
pub fn claim(data_dir: &Path, code: &str, now_ms: u64) -> Result<Claim, String> {
    let guard = PAIRING_LOCK.lock();
    let control = super::identity::control_dir(data_dir);
    crate::plugins::require_plain_dir(&control)
        .map_err(|_| "the control directory is not a plain directory".to_string())?;
    sweep_stale_claimed(&control);
    let active = pairing_path(data_dir);
    match crate::plugins::plain_file_present(&active) {
        Ok(true) => {}
        Ok(false) => return Err("no pairing code is active".into()),
        Err(_) => return Err("the pairing file is not a plain file".into()),
    }
    let dir = active
        .parent()
        .ok_or_else(|| "the pairing file has no folder".to_string())?
        .to_path_buf();
    let claimed = dir.join(format!("{PAIRING_FILE}.claimed.{}", uuid::Uuid::new_v4()));
    match std::fs::rename(&active, &claimed) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err("no pairing code is active".into())
        }
        Err(_) => return Err("the pairing file could not be read".into()),
    }
    match verify_claimed(&claimed, code, now_ms) {
        Ok(()) => {
            drop(guard);
            Ok(Claim {
                claimed: Some(claimed),
                active,
            })
        }
        Err(reason) => {
            if let Err(restore) = restore_claimed(&active, &claimed) {
                let _ = std::fs::remove_file(&claimed);
                return Err(format!("{reason} ({restore})"));
            }
            Err(reason)
        }
    }
}

fn verify_claimed(path: &Path, code: &str, now_ms: u64) -> Result<(), String> {
    let raw = std::fs::read(path).map_err(|_| "the pairing file is unreadable".to_string())?;
    let doc: PairingDoc =
        serde_json::from_slice(&raw).map_err(|_| "the pairing file is unreadable".to_string())?;
    if doc.hash.len() != 64 || !doc.hash.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("the pairing file is unreadable".into());
    }
    let computed = hash_code(code).ok_or_else(|| "the pairing code is not valid".to_string())?;
    if !crate::ipc::protocol::token_matches(&doc.hash, &computed) {
        return Err("the pairing code is not valid".into());
    }
    if now_ms >= doc.expires_at {
        return Err("the pairing code has expired".into());
    }
    Ok(())
}

/// Verify `code` and consume it. A wrong, expired or malformed code (or a malformed/missing file)
/// fails without consuming; a valid code deletes the claimed pairing file under the lock, and a
/// second use fails. The comparison is constant time on the SHA-256 hex strings. Test-only: the
/// control server consumes a code through [`claim`]/[`Claim::commit`].
#[cfg(test)]
pub fn verify_and_consume(data_dir: &Path, code: &str, now_ms: u64) -> Result<(), String> {
    claim(data_dir, code, now_ms)?.commit()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
    }

    #[test]
    fn base32_matches_the_rfc_4648_vectors() {
        assert_eq!(base32_encode(b""), "");
        assert_eq!(base32_encode(b"f"), "MY");
        assert_eq!(base32_encode(b"fo"), "MZXQ");
        assert_eq!(base32_encode(b"foobar"), "MZXW6YTBOI");
        // 10 bytes encode to exactly 16 characters without padding
        assert_eq!(base32_encode(&[0u8; 10]).len(), 16);
        assert_eq!(base32_encode(&[0xffu8; 10]), "7777777777777777");
    }

    #[test]
    fn code_normalisation_accepts_case_and_separators_and_refuses_junk() {
        let canonical = "ABCDEFGH23456723";
        assert_eq!(normalize_code(canonical).as_deref(), Some(canonical));
        assert_eq!(
            normalize_code("abcd-efgh-2345-6723").as_deref(),
            Some(canonical)
        );
        assert_eq!(
            normalize_code(" abcd efgh 2345 6723 ").as_deref(),
            Some(canonical)
        );
        assert!(normalize_code("ABCDEFGH2345672").is_none());
        assert!(normalize_code("ABCDEFGH2345672!").is_none());
        assert!(
            normalize_code("ABCDEFGH01890189").is_none(),
            "0 and 1 are not base32"
        );
        assert_eq!(
            hash_code("abcd-efgh-2345-6723").unwrap(),
            hash_code(canonical).unwrap()
        );
        assert_eq!(hash_code(canonical).unwrap().len(), 64);
    }

    #[test]
    fn issue_writes_only_hash_and_expiry_private_and_consumes_once() {
        let dir = tempfile::tempdir().unwrap();
        let now = now();
        let issued = issue(dir.path(), now).unwrap();
        assert_eq!(issued.expires_at, now + PAIRING_TTL_MS);
        assert_eq!(issued.code.len(), 17);
        assert_eq!(&issued.code[8..9], "-");
        assert!(issued
            .code
            .chars()
            .filter(|c| *c != '-')
            .all(|c| c.is_ascii_uppercase() || ('2'..='7').contains(&c)));
        let path = pairing_path(dir.path());
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let obj = raw.as_object().unwrap();
        assert_eq!(obj.len(), 2, "only hash and expiry are stored: {raw}");
        assert_eq!(
            obj["hash"].as_str().unwrap(),
            hash_code(&issued.code).unwrap()
        );
        assert_eq!(obj["expiresAt"].as_u64().unwrap(), issued.expires_at);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        // case and separators are accepted
        let lower = issued.code.to_ascii_lowercase();
        assert!(verify_and_consume(dir.path(), &lower, now + 1000).is_ok());
        assert!(!path.exists());
        // consumed: a second use fails
        assert!(verify_and_consume(dir.path(), &issued.code, now + 1000).is_err());
    }

    #[test]
    fn wrong_and_expired_codes_fail_without_consuming() {
        let dir = tempfile::tempdir().unwrap();
        let now = now();
        let issued = issue(dir.path(), now).unwrap();
        // wrong code does not consume: the right one still works afterwards
        let wrong = "AAAAAAAA-AAAAAAAA";
        assert!(verify_and_consume(dir.path(), wrong, now + 1).is_err());
        assert!(pairing_path(dir.path()).exists());
        // malformed code does not consume
        assert!(verify_and_consume(dir.path(), "nope", now + 1).is_err());
        assert!(pairing_path(dir.path()).exists());
        // expired code fails (and is not accepted)
        let err = verify_and_consume(dir.path(), &issued.code, issued.expires_at).unwrap_err();
        assert!(err.contains("expired"), "{err}");
        assert!(verify_and_consume(dir.path(), &issued.code, issued.expires_at - 1).is_ok());
    }

    #[test]
    fn issuing_twice_invalidates_the_first_code() {
        let dir = tempfile::tempdir().unwrap();
        let now = now();
        let first = issue(dir.path(), now).unwrap();
        let second = issue(dir.path(), now + 1).unwrap();
        assert_ne!(first.code, second.code);
        assert!(verify_and_consume(dir.path(), &first.code, now + 2).is_err());
        assert!(
            pairing_path(dir.path()).exists(),
            "the second code is still active"
        );
        assert!(verify_and_consume(dir.path(), &second.code, now + 2).is_ok());
    }

    #[test]
    fn a_malformed_file_fails_closed_and_symlinks_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let now = now();
        let control = dir.path().join("control");
        std::fs::create_dir_all(&control).unwrap();
        let path = control.join(PAIRING_FILE);
        std::fs::write(&path, b"{not json").unwrap();
        assert!(verify_and_consume(dir.path(), "ABCDEFGH-23456723", now).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"{not json");
        std::fs::write(&path, br#"{"hash":"zz","expiresAt":9999999999999}"#).unwrap();
        assert!(verify_and_consume(dir.path(), "ABCDEFGH-23456723", now).is_err());
        // no file at all
        std::fs::remove_file(&path).unwrap();
        assert!(verify_and_consume(dir.path(), "ABCDEFGH-23456723", now).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let outside = dir.path().join("outside.json");
            std::fs::write(&outside, br#"{"hash":"x","expiresAt":1}"#).unwrap();
            symlink(&outside, &path).unwrap();
            assert!(issue(dir.path(), now).is_err());
            assert!(verify_and_consume(dir.path(), "ABCDEFGH-23456723", now).is_err());
            assert_eq!(std::fs::read(&outside).unwrap().len(), 26);
        }
    }

    fn claimed_files(dir: &std::path::Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("pairing.json.claimed."))
            .collect()
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_control_directory_is_refused_on_verify_and_issue() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let issued = issue(outside.path(), now()).unwrap();
        let outside_control = outside.path().join("control");
        let real_control = dir.path().join("control");
        symlink(&outside_control, &real_control).unwrap();
        let err = verify_and_consume(dir.path(), &issued.code, now()).unwrap_err();
        assert!(err.contains("not a plain directory"), "{err}");
        assert!(outside_control.join(PAIRING_FILE).exists());
        assert!(issue(dir.path(), now()).is_err());
    }

    #[test]
    fn a_new_code_issued_while_an_old_code_is_claimed_survives_commit_and_restore() {
        let dir = tempfile::tempdir().unwrap();
        let now = now();
        let first = issue(dir.path(), now).unwrap();
        let claimed = claim(dir.path(), &first.code, now + 1).unwrap();
        assert!(
            !pairing_path(dir.path()).exists(),
            "the old code is claimed away"
        );
        let second = issue(dir.path(), now + 2).unwrap();
        assert!(pairing_path(dir.path()).exists(), "the new code is active");
        // committing the old claim deletes only its own claimed file
        claimed.commit().unwrap();
        assert!(pairing_path(dir.path()).exists());
        assert!(verify_and_consume(dir.path(), &first.code, now + 3).is_err());
        assert!(verify_and_consume(dir.path(), &second.code, now + 3).is_ok());
        assert!(claimed_files(&dir.path().join("control")).is_empty());

        // and restoring the old claim never overwrites a newer code either
        let third = issue(dir.path(), now + 4).unwrap();
        let claimed = claim(dir.path(), &third.code, now + 5).unwrap();
        let fourth = issue(dir.path(), now + 6).unwrap();
        claimed.restore().unwrap();
        assert!(verify_and_consume(dir.path(), &third.code, now + 7).is_err());
        assert!(verify_and_consume(dir.path(), &fourth.code, now + 7).is_ok());
        assert!(claimed_files(&dir.path().join("control")).is_empty());
    }

    #[test]
    fn a_wrong_code_restores_the_claimed_file_without_leaving_claimed_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let now = now();
        let issued = issue(dir.path(), now).unwrap();
        let before = std::fs::read(pairing_path(dir.path())).unwrap();
        assert!(claim(dir.path(), "AAAAAAAA-AAAAAAAA", now + 1).is_err());
        assert_eq!(std::fs::read(pairing_path(dir.path())).unwrap(), before);
        assert!(claimed_files(&dir.path().join("control")).is_empty());
        let err = claim(dir.path(), &issued.code, issued.expires_at)
            .err()
            .unwrap();
        assert!(err.contains("expired"), "{err}");
        assert!(pairing_path(dir.path()).exists());
        assert!(claimed_files(&dir.path().join("control")).is_empty());
        assert!(verify_and_consume(dir.path(), &issued.code, issued.expires_at - 1).is_ok());
        assert!(claimed_files(&dir.path().join("control")).is_empty());
    }

    #[test]
    fn stale_claimed_pairing_files_are_swept_and_fresh_ones_survive() {
        let dir = tempfile::tempdir().unwrap();
        let now = now();
        issue(dir.path(), now).unwrap();
        let control = dir.path().join("control");
        let stale = control.join("pairing.json.claimed.stale");
        let fresh = control.join("pairing.json.claimed.fresh");
        std::fs::write(&stale, b"{}").unwrap();
        std::fs::write(&fresh, b"{}").unwrap();
        let old = std::time::SystemTime::now() - Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(&stale)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(old))
            .unwrap();
        // issue sweeps stale claimed files and keeps fresh claims
        let second = issue(dir.path(), now + 1).unwrap();
        assert!(!stale.exists(), "a stale claimed file is removed on issue");
        assert!(fresh.exists(), "a fresh claim is left alone");
        assert!(pairing_path(dir.path()).exists());

        // claim sweeps stale claimed files too (a host that never re-issues still cleans up)
        let stale2 = control.join("pairing.json.claimed.stale2");
        std::fs::write(&stale2, b"{}").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&stale2)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(old))
            .unwrap();
        let claim = claim(dir.path(), &second.code, now + 2).unwrap();
        assert!(!stale2.exists(), "a stale claimed file is removed on claim");
        assert!(fresh.exists(), "a fresh claim is still left alone");
        claim.restore().unwrap();
        assert!(verify_and_consume(dir.path(), &second.code, now + 3).is_ok());
    }

    #[test]
    fn concurrent_claims_of_the_same_code_allow_exactly_one() {
        let dir = tempfile::tempdir().unwrap();
        let now = now();
        let issued = issue(dir.path(), now).unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let root = dir.path().to_path_buf();
            let barrier = std::sync::Arc::clone(&barrier);
            let code = issued.code.clone();
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                verify_and_consume(&root, &code, now + 1).is_ok()
            }));
        }
        let wins = handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .filter(|ok| *ok)
            .count();
        assert_eq!(wins, 1);
        assert!(claimed_files(&dir.path().join("control")).is_empty());
    }
}
