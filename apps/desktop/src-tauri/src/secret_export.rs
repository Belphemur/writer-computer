//! The encrypted file of an export of secrets (ADR 2026-12-31 "Export and import secrets in one
//! encrypted file"): [`seal`] makes it, [`open`] reads it, on a desktop and on a server alike. All
//! the cryptography of an export is here, and only this file names `aes_siv` and `argon2` (a test
//! says so). Tauri-free, and nothing here touches the disk: a caller gets or gives the whole file
//! in memory, so no plain value is ever written.
//!
//! The file is text, two lines: a JSON header (how the key is made, a salt and a nonce) and the
//! base64 of the AES-256-SIV tag and text. The header's bytes, as they are in the file, are the
//! associated data, so a changed header fails like a changed text. The key is Argon2id of the
//! password. Inside is `{"secrets":{"<name>":"<value>"}}`: no grant, no approval, no path.
//!
//! What can be read without the password ([`check`]) is judged first: the size, whose file it is and
//! what its key would cost. Nothing is derived for a file that fails there.

use crate::plugin_secrets::{check_portable, SecretValues};
use aes_siv::aead::{Aead, Generate, Payload};
use aes_siv::{Aes256SivAead, Key, KeyInit, Nonce};
use argon2::{Algorithm, Argon2, Params, Version};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use unicode_normalization::UnicodeNormalization;

/// The name an export is offered to be saved under.
pub const FILE_NAME: &str = "secrets.writer-secrets";

/// The largest file read. A full store makes about 88 KB.
pub const MAX_FILE_BYTES: usize = 128 * 1024;
const MAX_HEADER_BYTES: usize = 1024;

const FORMAT: &str = "writer-secrets";
const VERSION: u32 = 1;
const CIPHER: &str = "aes-256-siv";
const KDF: &str = "argon2id";
const KDF_VERSION: Version = Version::V0x13;

/// What making a key costs. A new file takes [`Cost::NEW`]; a file that is read says its own, up to
/// [`Cost::MAX`]: its header is not verified yet when the key is made, so a made-up one could ask
/// for gigabytes.
#[derive(Clone, Copy)]
struct Cost {
    memory_kib: u32,
    passes: u32,
    lanes: u32,
}

impl Cost {
    /// RFC 9106, section 4, second recommended option.
    const NEW: Cost = Cost {
        memory_kib: 64 * 1024,
        passes: 3,
        lanes: 4,
    };
    const MAX: Cost = Cost {
        memory_kib: 256 * 1024,
        passes: 10,
        lanes: 4,
    };

    /// `None` when it is over the limits, or when Argon2 has no such parameters.
    fn params(self) -> Option<Params> {
        let within = self.memory_kib <= Self::MAX.memory_kib
            && self.passes <= Self::MAX.passes
            && self.lanes <= Self::MAX.lanes;
        within
            .then(|| Params::new(self.memory_kib, self.passes, self.lanes, None).ok())
            .flatten()
    }
}

/// Why there is no file, or no secrets out of one. None carries a name, a value or a password.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    NothingChosen,
    PasswordTooShort,
    PasswordsDiffer,
    /// A secret no export may hold (a feature's own), or more than a store takes.
    NotPortable,
    /// The system gave no random bytes.
    NoRandomness,
    NotAnExport,
    NewerWriter,
    /// The two cannot be told apart, and neither can a file somebody made up.
    WrongPasswordOrDamaged,
    /// Whoever asked did not want it any more ([`open_while`]).
    GivenUp,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NothingChosen => f.write_str("Choose at least one secret"),
            Error::PasswordTooShort => write!(
                f,
                "The password needs at least {} characters",
                min_password_chars()
            ),
            Error::PasswordsDiffer => f.write_str("The two passwords are not the same"),
            Error::NotPortable => f.write_str("These secrets cannot be exported"),
            Error::NoRandomness => f.write_str("The system gave no random numbers"),
            Error::NotAnExport => f.write_str("This is not a Writer export"),
            Error::NewerWriter => f.write_str("Made by a newer Writer"),
            Error::WrongPasswordOrDamaged => f.write_str("Wrong password or damaged file"),
            Error::GivenUp => f.write_str("The file was not opened"),
        }
    }
}

impl From<Error> for String {
    fn from(e: Error) -> String {
        e.to_string()
    }
}

fn min_password_chars() -> usize {
    crate::secret_consumers::rules().export_password_min_chars
}

/// The password of a file, in one form (NFC), so an accent typed on another system gives the same
/// key. It never prints.
#[derive(Clone)]
pub struct Password(String);

impl Password {
    /// The password of a file that exists, as it was typed.
    pub fn typed(text: &str) -> Self {
        Self(text.nfc().collect())
    }

    /// The password a person chose for a new file, typed twice.
    pub fn chosen(text: &str, again: &str) -> Result<Self, Error> {
        let (password, again) = (Self::typed(text), Self::typed(again));
        if password.0.chars().count() < min_password_chars() {
            return Err(Error::PasswordTooShort);
        }
        if password.0 != again.0 {
            return Err(Error::PasswordsDiffer);
        }
        Ok(password)
    }

    /// The password of a file that is made to be opened by a server right away: 32 random bytes that
    /// nobody types or sees, made for each send.
    pub fn one_time() -> Result<Self, Error> {
        Ok(Self(STANDARD.encode(random::<32>()?)))
    }

    /// Its text, for the one caller that hands it to the server that opens the file.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Password {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Password(<redacted>)")
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Header {
    format: String,
    version: u32,
    cipher: String,
    kdf: String,
    kdf_version: u32,
    memory_kib: u32,
    passes: u32,
    lanes: u32,
    salt: String,
    nonce: String,
}

/// What every version of the header has: read before the rest, which a newer one may change.
#[derive(Deserialize)]
struct Kind {
    format: String,
    version: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Contents {
    secrets: BTreeMap<String, String>,
}

/// A file whose first line was read and is within the limits. Nothing of it is verified yet.
struct Unverified<'a> {
    header: &'a [u8],
    params: Params,
    salt: [u8; 16],
    nonce: [u8; 16],
    sealed: Vec<u8>,
}

/// The encrypted file of `secrets`.
pub fn seal(secrets: &SecretValues, password: &Password) -> Result<String, Error> {
    seal_with(secrets, password, Cost::NEW, random()?, random()?)
}

fn seal_with(
    secrets: &SecretValues,
    password: &Password,
    cost: Cost,
    salt: [u8; 16],
    nonce: [u8; 16],
) -> Result<String, Error> {
    if secrets.0.is_empty() {
        return Err(Error::NothingChosen);
    }
    check_portable(secrets).map_err(|_| Error::NotPortable)?;
    let header = serde_json::to_string(&Header {
        format: FORMAT.into(),
        version: VERSION,
        cipher: CIPHER.into(),
        kdf: KDF.into(),
        kdf_version: KDF_VERSION.into(),
        memory_kib: cost.memory_kib,
        passes: cost.passes,
        lanes: cost.lanes,
        salt: STANDARD.encode(salt),
        nonce: STANDARD.encode(nonce),
    })
    .map_err(|_| Error::NotPortable)?;
    let text = serde_json::to_vec(&Contents {
        secrets: secrets.0.clone(),
    })
    .map_err(|_| Error::NotPortable)?;
    let params = cost.params().ok_or(Error::NotPortable)?;
    let key = derive(password, &salt, params, &|| true).map_err(|_| Error::NotPortable)?;
    let sealed = encrypt(&key, &nonce, header.as_bytes(), &text).ok_or(Error::NotPortable)?;
    let file = format!("{header}\n{}", STANDARD.encode(sealed));
    // never a file that `open` would refuse
    if file.len() > MAX_FILE_BYTES {
        return Err(Error::NotPortable);
    }
    Ok(file)
}

/// The secrets in `file`, every one of which a store takes ([`check_portable`]).
pub fn open(file: &[u8], password: &Password) -> Result<SecretValues, Error> {
    open_while(file, password, &|| true)
}

/// [`open`] unless `wanted` says no when its turn to make the key comes: a server takes a file from
/// more than one computer at a time, and each can give up while it waits.
pub fn open_while(
    file: &[u8],
    password: &Password,
    wanted: &dyn Fn() -> bool,
) -> Result<SecretValues, Error> {
    let file = read(file)?;
    let key = derive(password, &file.salt, file.params, wanted)?;
    let text = decrypt(&key, &file.nonce, file.header, &file.sealed)
        .ok_or(Error::WrongPasswordOrDamaged)?;
    // a parse error could quote a value: it is dropped here
    let contents: Contents =
        serde_json::from_slice(&text).map_err(|_| Error::WrongPasswordOrDamaged)?;
    let secrets = SecretValues(contents.secrets);
    if secrets.0.is_empty() || check_portable(&secrets).is_err() {
        return Err(Error::WrongPasswordOrDamaged);
    }
    Ok(secrets)
}

/// What is wrong with `file` that its password cannot change: it is no export, or a newer one, or
/// its first line is damaged. Derives nothing.
pub fn check(file: &[u8]) -> Result<(), Error> {
    read(file).map(|_| ())
}

fn read(file: &[u8]) -> Result<Unverified<'_>, Error> {
    if file.len() > MAX_FILE_BYTES {
        return Err(Error::NotAnExport);
    }
    let (first, second) = file.split_once(|b| *b == b'\n').unwrap_or((file, &[]));
    // a file sent as text can come back with other line ends: they are no part of what is verified
    let line = first.strip_suffix(b"\r").unwrap_or(first);
    if line.len() > MAX_HEADER_BYTES {
        return Err(Error::NotAnExport);
    }
    let kind: Kind = serde_json::from_slice(line).map_err(|_| Error::NotAnExport)?;
    if kind.format != FORMAT {
        return Err(Error::NotAnExport);
    }
    if kind.version > VERSION {
        return Err(Error::NewerWriter);
    }
    unverified(line, second).ok_or(Error::WrongPasswordOrDamaged)
}

/// The parts of a file of this format's own version; `None` when one of them cannot be right.
fn unverified<'a>(line: &'a [u8], second: &[u8]) -> Option<Unverified<'a>> {
    let header: Header = serde_json::from_slice(line).ok()?;
    let known = header.version == VERSION
        && header.cipher == CIPHER
        && header.kdf == KDF
        && header.kdf_version == u32::from(KDF_VERSION);
    let cost = Cost {
        memory_kib: header.memory_kib,
        passes: header.passes,
        lanes: header.lanes,
    };
    let bytes = |text: &str| STANDARD.decode(text).ok()?.try_into().ok();
    known.then_some(Unverified {
        header: line,
        params: cost.params()?,
        salt: bytes(&header.salt)?,
        nonce: bytes(&header.nonce)?,
        sealed: STANDARD.decode(second.trim_ascii_end()).ok()?,
    })
}

fn random<const N: usize>() -> Result<[u8; N], Error>
where
    [u8; N]: Generate,
{
    Generate::try_generate().map_err(|_| Error::NoRandomness)
}

/// Argon2id of the password: both halves of the cipher's key. One at a time in the process, as each
/// takes its memory for the whole time. `wanted` is asked when the turn comes.
fn derive(
    password: &Password,
    salt: &[u8; 16],
    params: Params,
    wanted: &dyn Fn() -> bool,
) -> Result<Key<Aes256SivAead>, Error> {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _turn = ONE_AT_A_TIME.lock();
    if !wanted() {
        return Err(Error::GivenUp);
    }
    #[cfg(test)]
    {
        tests::DERIVED.set(tests::DERIVED.get() + 1);
        if let Some(meanwhile) = MEANWHILE.take() {
            meanwhile();
        }
    }
    let mut key = Key::<Aes256SivAead>::default();
    Argon2::new(Algorithm::Argon2id, KDF_VERSION, params)
        .hash_password_into(password.0.as_bytes(), salt, &mut key)
        .map_err(|_| Error::WrongPasswordOrDamaged)?;
    Ok(key)
}

fn encrypt(
    key: &Key<Aes256SivAead>,
    nonce: &[u8; 16],
    header: &[u8],
    text: &[u8],
) -> Option<Vec<u8>> {
    let payload = Payload {
        msg: text,
        aad: header,
    };
    Aes256SivAead::new(key)
        .encrypt(&Nonce::from(*nonce), payload)
        .ok()
}

fn decrypt(
    key: &Key<Aes256SivAead>,
    nonce: &[u8; 16],
    header: &[u8],
    sealed: &[u8],
) -> Option<Vec<u8>> {
    let payload = Payload {
        msg: sealed,
        aad: header,
    };
    Aes256SivAead::new(key)
        .decrypt(&Nonce::from(*nonce), payload)
        .ok()
}

#[cfg(test)]
thread_local! {
    /// Runs once, while the next key of this thread is being derived.
    pub(crate) static MEANWHILE: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::Cell::new(None) };
}

/// The password of every export a test makes, and one that opens none of them. What is nearly the
/// right one is made from it.
#[cfg(test)]
pub(crate) const TEST_PASSWORD: &str = "correct horse battery";
#[cfg(test)]
pub(crate) const WRONG_PASSWORD: &str = "another password";

/// [`seal`] at the least cost Argon2 takes with 4 lanes: a file is read with the cost it says, so a
/// test that opens thousands of them does not wait for 64 MiB each.
#[cfg(test)]
pub(crate) fn seal_cheaply(secrets: &SecretValues, password: &Password) -> String {
    let cost = Cost {
        memory_kib: 32,
        passes: 1,
        lanes: 4,
    };
    seal_with(
        secrets,
        password,
        cost,
        random().unwrap(),
        random().unwrap(),
    )
    .unwrap()
}

/// A file somebody made by hand: the right password over any text, which [`seal`] may refuse.
#[cfg(test)]
pub(crate) fn sealed_by_hand(text: &str, password: &Password) -> String {
    let one = SecretValues([("A".to_string(), "1".to_string())].into());
    let file = seal_cheaply(&one, password);
    let header = file.split_once('\n').unwrap().0;
    let read = read(file.as_bytes()).unwrap();
    let key = derive(password, &read.salt, read.params, &|| true).unwrap();
    let sealed = encrypt(&key, &read.nonce, header.as_bytes(), text.as_bytes()).unwrap();
    format!("{header}\n{}", STANDARD.encode(sealed))
}

#[cfg(test)]
mod tests {
    use super::{TEST_PASSWORD as PASSWORD, *};
    use crate::plugin_secrets::MAX_SECRET_BYTES;

    thread_local! {
        /// The keys this test's thread derived.
        pub(super) static DERIVED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    const DAMAGED: Error = Error::WrongPasswordOrDamaged;

    fn values(pairs: &[(&str, &str)]) -> SecretValues {
        SecretValues(
            pairs
                .iter()
                .map(|(n, v)| (n.to_string(), v.to_string()))
                .collect(),
        )
    }

    fn cheap(secrets: &SecretValues, password: &str) -> String {
        seal_cheaply(secrets, &Password::typed(password))
    }

    fn opened(file: impl AsRef<[u8]>, password: &str) -> Result<BTreeMap<String, String>, Error> {
        open(file.as_ref(), &Password::typed(password)).map(|s| s.0)
    }

    fn vectors() -> serde_json::Value {
        serde_json::from_str(include_str!("../../shared/secret-export-vectors.json")).unwrap()
    }

    fn hex<const N: usize>(text: &serde_json::Value) -> [u8; N] {
        let text = text.as_str().unwrap();
        let byte = |i: usize| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).unwrap();
        assert_eq!(text.len(), 2 * N);
        std::array::from_fn(byte)
    }

    /// The ADR's first known answer: the password's key, and the bytes it makes.
    #[test]
    fn the_key_and_the_text_are_what_a_second_implementation_makes() {
        let v = &vectors()["raw"];
        let text = |k: &str| v[k].as_str().unwrap();
        let password = Password::typed(text("password"));
        let key = derive(
            &password,
            &hex(&v["salt"]),
            Cost::NEW.params().unwrap(),
            &|| true,
        )
        .unwrap();
        assert_eq!(key.as_slice(), hex::<64>(&v["key"]));
        let (header, plain) = (text("header").as_bytes(), text("text").as_bytes());
        let nonce = hex(&v["nonce"]);
        let out = encrypt(&key, &nonce, header, plain).unwrap();
        assert_eq!(out, hex::<25>(&v["out"]));
        assert_eq!(decrypt(&key, &nonce, header, &out).unwrap(), plain);
    }

    #[test]
    fn whole_files_are_what_a_second_implementation_makes() {
        for v in vectors()["files"].as_array().unwrap() {
            let secrets: BTreeMap<String, String> =
                serde_json::from_value(v["secrets"].clone()).unwrap();
            let password = Password::typed(v["password"].as_str().unwrap());
            let file = v["file"].as_str().unwrap();
            let made = seal_with(
                &SecretValues(secrets.clone()),
                &password,
                Cost::NEW,
                hex(&v["salt"]),
                hex(&v["nonce"]),
            );
            assert_eq!(made.unwrap(), file, "{}", v["name"]);
            assert_eq!(open(file.as_bytes(), &password).unwrap().0, secrets);
        }
    }

    #[test]
    fn what_goes_in_comes_out() {
        let long = "v".repeat(MAX_SECRET_BYTES);
        let many: Vec<(String, String)> = (0..256)
            .map(|i| (format!("KEY_{i}"), format!("value {i}")))
            .collect();
        let full: Vec<(String, String)> = (0..31)
            .map(|i| (format!("KEY_{i}"), long.clone()))
            .collect();
        let pairs =
            |v: &[(String, String)]| SecretValues(v.iter().cloned().collect::<BTreeMap<_, _>>());
        for secrets in [
            values(&[("JIRA_TOKEN", "synthetic-1234")]),
            values(&[("BIG", &long)]),
            values(&[("odd \"name\" 🦊", "a\n\"b\"\\\t\u{0}é🦊"), ("empty", "")]),
            pairs(&many),
            pairs(&full),
        ] {
            let file = cheap(&secrets, PASSWORD);
            assert!(file.len() <= MAX_FILE_BYTES);
            assert_eq!(opened(&file, PASSWORD).unwrap(), secrets.0);
        }
    }

    /// A new file costs what the ADR says, and says so in its first line, which holds no name.
    #[test]
    fn a_new_file_says_how_its_key_is_made_and_nothing_of_what_it_holds() {
        let file = seal(
            &values(&[("JIRA_TOKEN", "sentinel-Zq93-VALUE")]),
            &Password::typed(PASSWORD),
        )
        .unwrap();
        let (first, second) = file.split_once('\n').unwrap();
        assert!(first.starts_with(
            r#"{"format":"writer-secrets","version":1,"cipher":"aes-256-siv","kdf":"argon2id","kdfVersion":19,"memoryKib":65536,"passes":3,"lanes":4,"salt":""#
        ));
        assert!(!second.contains('\n'));
        for hidden in ["JIRA_TOKEN", "sentinel", PASSWORD] {
            assert!(!file.contains(hidden));
        }
        assert_eq!(opened(&file, PASSWORD).unwrap().len(), 1);
    }

    #[test]
    fn a_password_typed_with_the_other_form_of_an_accent_opens_the_file() {
        let secrets = values(&[("A", "1")]);
        let typed = |accent: &str| format!("{PASSWORD} {accent}");
        let file = cheap(&secrets, &typed("e\u{301}"));
        assert_eq!(opened(&file, &typed("\u{e9}")).unwrap(), secrets.0);
    }

    #[test]
    fn two_exports_of_the_same_secrets_share_nothing() {
        let secrets = values(&[("A", "1")]);
        let (a, b) = (cheap(&secrets, PASSWORD), cheap(&secrets, PASSWORD));
        let parts = |file: &str| {
            let (first, second) = file.split_once('\n').unwrap();
            let header: Header = serde_json::from_str(first).unwrap();
            [header.salt, header.nonce, second.to_string()]
        };
        for (x, y) in parts(&a).iter().zip(&parts(&b)) {
            assert_ne!(x, y);
        }
    }

    /// Cut at every length: no part of a file opens. Before the end of the first line it is not
    /// known for an export any more; after it, a cut file is a damaged one.
    #[test]
    fn a_cut_file_is_refused_at_every_length() {
        let file = cheap(&values(&[("A", "1")]), PASSWORD);
        let header = file.find('\n').unwrap();
        for end in 0..file.len() {
            let want = if end < header {
                Error::NotAnExport
            } else {
                DAMAGED
            };
            assert_eq!(opened(&file[..end], PASSWORD).unwrap_err(), want, "{end}");
        }
    }

    /// One changed bit anywhere. What says whose file it is and its version can no longer say so
    /// when it is hit; everything else is the one error.
    #[test]
    fn a_changed_bit_is_refused_at_every_place() {
        let file = cheap(&values(&[("A", "1")]), PASSWORD).into_bytes();
        let kind = br#"{"format":"writer-secrets","version":1,"#.len();
        let header = file.iter().position(|b| *b == b'\n').unwrap();
        for at in 0..file.len() {
            for bit in 0..8 {
                let mut changed = file.clone();
                changed[at] ^= 1 << bit;
                let error = opened(&changed, PASSWORD).unwrap_err();
                if at > header {
                    assert_eq!(error, DAMAGED, "{at}.{bit}");
                } else {
                    // JSON that is broken is no export; JSON that still reads is a damaged one
                    let recognised = [DAMAGED, Error::NotAnExport].contains(&error);
                    assert!(
                        recognised || (at < kind && error == Error::NewerWriter),
                        "{at}.{bit}: {error:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_wrong_password_and_the_header_of_another_file_are_the_same_error() {
        let secrets = values(&[("A", "1")]);
        let (a, b) = (cheap(&secrets, PASSWORD), cheap(&secrets, PASSWORD));
        let (cut, longer) = (&PASSWORD[..PASSWORD.len() - 1], format!("{PASSWORD} "));
        for wrong in [&PASSWORD[..0], cut, &longer] {
            assert_eq!(opened(&a, wrong).unwrap_err(), DAMAGED);
        }
        let swapped = format!(
            "{}\n{}",
            a.split_once('\n').unwrap().0,
            b.split_once('\n').unwrap().1
        );
        assert_eq!(opened(swapped, PASSWORD).unwrap_err(), DAMAGED);
    }

    #[test]
    fn a_file_sent_as_text_still_opens() {
        let secrets = values(&[("A", "1")]);
        let file = cheap(&secrets, PASSWORD).replace('\n', "\r\n") + "\r\n";
        assert_eq!(opened(&file, PASSWORD).unwrap(), secrets.0);
    }

    /// The header is judged before a key is made: a made-up one cannot take the memory it asks for.
    #[test]
    fn a_header_out_of_its_limits_is_refused_before_a_key_is_derived() {
        let file = cheap(&values(&[("A", "1")]), PASSWORD);
        let derived = DERIVED.get();
        for (from, to, want) in [
            (r#""memoryKib":32"#, r#""memoryKib":2097152"#, DAMAGED),
            (r#""memoryKib":32"#, r#""memoryKib":262145"#, DAMAGED),
            (r#""memoryKib":32"#, r#""memoryKib":31"#, DAMAGED),
            (r#""memoryKib":32"#, r#""memoryKib":99999999999"#, DAMAGED),
            (r#""passes":1"#, r#""passes":1000"#, DAMAGED),
            (r#""passes":1"#, r#""passes":0"#, DAMAGED),
            (r#""lanes":4"#, r#""lanes":0"#, DAMAGED),
            (r#""lanes":4"#, r#""lanes":5"#, DAMAGED),
            ("argon2id", "argon2i", DAMAGED),
            ("aes-256-siv", "aes-128-siv", DAMAGED),
            (r#""version":1"#, r#""version":0"#, DAMAGED),
            (r#""lanes":4"#, r#""lanes":4,"more":1"#, DAMAGED),
            (
                r#""version":1"#,
                r#""version":2,"more":1"#,
                Error::NewerWriter,
            ),
            ("writer-secrets", "other-secrets", Error::NotAnExport),
        ] {
            assert!(file.contains(from));
            let made_up = file.replacen(from, to, 1);
            assert_eq!(opened(&made_up, PASSWORD).unwrap_err(), want, "{to}");
            assert_eq!(check(made_up.as_bytes()).unwrap_err(), want, "{to}");
        }
        let padded = file.replacen('{', &format!("{{{}", " ".repeat(MAX_HEADER_BYTES)), 1);
        for other in [
            padded.into_bytes(),
            vec![b'a'; MAX_FILE_BYTES + 1],
            b"\x89PNG\r\n".to_vec(),
            b"{}".to_vec(),
            Vec::new(),
        ] {
            assert_eq!(opened(&other, PASSWORD).unwrap_err(), Error::NotAnExport);
        }
        assert_eq!(DERIVED.get(), derived, "no key was made");
        check(file.as_bytes()).unwrap();
        assert_eq!(DERIVED.get(), derived, "nor for a good file");
        opened(&file, PASSWORD).unwrap();
        assert_eq!(DERIVED.get(), derived + 1, "the counter counts");
    }

    /// Writer never writes such a file; somebody who knows the password could.
    #[test]
    fn a_file_made_by_hand_with_what_no_store_takes_is_refused() {
        let by_hand = |text: &str| sealed_by_hand(text, &Password::typed(PASSWORD));
        let one =
            |name: &str, value: &str| serde_json::json!({ "secrets": { name: value } }).to_string();
        let many: BTreeMap<String, &str> = (0..257).map(|i| (format!("K{i}"), "v")).collect();
        for text in [
            one("features.server.host-tokens", "x"),
            one("BIG", &"v".repeat(MAX_SECRET_BYTES + 1)),
            one("", "x"),
            one("a\nb", "x"),
            serde_json::json!({ "secrets": many }).to_string(),
            serde_json::json!({ "secrets": {} }).to_string(),
            r#"{"secrets":{"A":"1"},"access":{"A":["agent"]}}"#.to_string(),
            r#"{"secrets":{"A":1}}"#.to_string(),
            "not json".to_string(),
        ] {
            let error = opened(by_hand(&text), PASSWORD).unwrap_err();
            assert_eq!(error, DAMAGED, "{text:.60}");
        }
        // the same way of making one opens when what it holds is right
        assert_eq!(opened(by_hand(&one("A", "1")), PASSWORD).unwrap()["A"], "1");
    }

    #[test]
    fn nothing_and_a_features_secret_are_never_sealed() {
        let password = Password::typed(PASSWORD);
        assert_eq!(
            seal(&values(&[]), &password).unwrap_err(),
            Error::NothingChosen
        );
        for name in ["features.server.host-tokens", "features.git.token"] {
            assert_eq!(
                seal(&values(&[("A", "1"), (name, "x")]), &password).unwrap_err(),
                Error::NotPortable
            );
        }
    }

    #[test]
    fn a_chosen_password_has_twelve_characters_and_is_typed_twice() {
        let twelve = "é".repeat(12);
        assert!(Password::chosen(&twelve, &twelve).is_ok());
        // characters as they are read, whichever way an accent was typed
        let decomposed = "e\u{301}".repeat(12);
        assert!(Password::chosen(&twelve, &decomposed).is_ok());
        let eleven = "e\u{301}".repeat(11);
        for short in [&PASSWORD[..0], &PASSWORD[..11], &eleven] {
            assert_eq!(
                Password::chosen(short, short).unwrap_err(),
                Error::PasswordTooShort
            );
        }
        assert_eq!(
            Password::chosen(&twelve, PASSWORD).unwrap_err(),
            Error::PasswordsDiffer
        );
        assert!(Error::PasswordTooShort.to_string().contains("12"));
    }

    /// Made for each send, from as many random bytes as the key has, and good for a file.
    #[test]
    fn a_one_time_password_is_another_one_each_time() {
        let all: std::collections::BTreeSet<String> = (0..64)
            .map(|_| Password::one_time().unwrap().expose().to_string())
            .collect();
        assert_eq!(all.len(), 64);
        for one in all {
            assert_eq!(STANDARD.decode(&one).unwrap().len(), 32);
            assert!(!format!("{:?}", Password::typed(&one)).contains(&one));
            assert_eq!(Password::typed(&one).expose(), one, "NFC leaves it");
        }
    }

    #[test]
    fn a_password_never_prints() {
        assert_eq!(
            format!("{:?}", Password::typed("sentinel-Zq93")),
            "Password(<redacted>)"
        );
    }

    /// One file holds the cryptography of an export.
    #[test]
    fn only_this_file_names_the_two_crates() {
        let naming: Vec<String> = crate::path_inventory_tests::live_code()
            .into_iter()
            .filter(|(_, code)| code.contains("aes_siv") || code.contains("argon2::"))
            .map(|(file, _)| file)
            .collect();
        assert_eq!(naming, ["secret_export.rs"]);
    }
}
