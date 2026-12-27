//! The wire format of the CLI-to-app socket (ADR 2026-12-20, spec `SPECs/writer-cli-spec.md`
//! "Talking to the running app"): a `u32` little-endian byte length followed by exactly one
//! MessagePack value, at most [`MAX_MESSAGE_BYTES`]. Field names ride as maps (`rmp_serde`
//! `to_vec_named`), never positional arrays.
//!
//! ```text
//! Request  { v, id, token, cmd, vault: Option<String>, routing: Routing, args: rmpv::Value }
//! Response { v, id, outcome: Result<rmpv::Value, Error> }
//! Error    { code, message }
//! ```
//!
//! The shapes are pinned for both ends by `shared/ipc-vectors.json` (read by the server tests and
//! the client tests). Nothing here does IO.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// The protocol version both ends speak. An unknown `v` is refused; a breaking change bumps it
/// (additive optional fields and new commands stay on `v = 1`).
pub const VERSION: u32 = 1;
/// The longest message payload before its 4-byte length prefix. 1 MiB carries one skill write's
/// 256 KiB of file text (`skills_store::MAX_WRITE_CALL_BYTES`), the 64 KiB SKILL.md and the
/// envelope. A frame whose declared length is over is refused before its buffer is allocated.
pub const MAX_MESSAGE_BYTES: usize = 1024 * 1024;
/// How long the server waits for a request frame to arrive.
pub const READ_TIMEOUT: Duration = Duration::from_secs(5);
/// The default time a command may take (server deadline and client wait).
pub const DEFAULT_COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
/// Bytes of the little-endian `u32` frame length before the payload.
pub const FRAME_HEADER_BYTES: usize = 4;

/// A machine-readable refusal. The string form is the wire `code`: this socket's `code` field is
/// a plain string ([`Self::as_str`]); the control channel serializes the enum (the same strings).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// Not a MessagePack frame of the expected shape.
    BadRequest,
    /// The token is missing or wrong. The message never says which.
    Unauthorized,
    UnsupportedVersion,
    UnknownCommand,
    /// The command belongs to a feature that is off or failed.
    FeatureOff,
    /// The command needs a vault that is not open in Writer.
    VaultNotOpen,
    InvalidArgs,
    /// A path that must exist does not, or escapes the vault.
    InvalidPath,
    NotFound,
    Timeout,
    TooLarge,
    /// Writer is busy (too many connections) or the window did not answer.
    Unavailable,
    Internal,
    /// Control-channel state conflict (ownership/handoff); never returned over the local socket.
    Conflict,
}

impl ErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BadRequest => "bad_request",
            Self::Unauthorized => "unauthorized",
            Self::UnsupportedVersion => "unsupported_version",
            Self::UnknownCommand => "unknown_command",
            Self::FeatureOff => "feature_off",
            Self::VaultNotOpen => "vault_not_open",
            Self::InvalidArgs => "invalid_args",
            Self::InvalidPath => "invalid_path",
            Self::NotFound => "not_found",
            Self::Timeout => "timeout",
            Self::TooLarge => "too_large",
            Self::Unavailable => "unavailable",
            Self::Internal => "internal",
            Self::Conflict => "conflict",
        }
    }
}

/// A refusal or failure: a code and a short message (never note text, paths or the token).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IpcError {
    pub code: ErrorCode,
    pub message: String,
}

impl IpcError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
    pub fn invalid_args(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidArgs, message)
    }
}

impl std::fmt::Display for IpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for IpcError {}

impl From<crate::vault_ops::VaultOpError> for IpcError {
    fn from(e: crate::vault_ops::VaultOpError) -> Self {
        match e {
            crate::vault_ops::VaultOpError::NotFound(_) => {
                IpcError::new(ErrorCode::NotFound, e.to_string())
            }
            // The confinement messages quote the argument the caller sent; they stay on the
            // socket (never logged), so the caller learns what it got wrong.
            other => IpcError::new(ErrorCode::InvalidPath, other.to_string()),
        }
    }
}

/// The wire error in a response: the code as a string (so a newer app's code does not break an
/// older CLI) and the message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Error {
    pub code: String,
    pub message: String,
}

/// The older name of [`Error`] on the client side.
pub type RemoteError = Error;

impl From<IpcError> for Error {
    fn from(e: IpcError) -> Self {
        Error {
            code: e.code.as_str().to_string(),
            message: e.message,
        }
    }
}

/// Who a socket request says it is for (ADR 2026-12-02): the reserved keys moved out of the
/// command's `args` into the envelope.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Routing {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat_key: Option<String>,
}

fn empty_args() -> rmpv::Value {
    rmpv::Value::Map(Vec::new())
}

/// Serde helper: a nested typed field is a named MessagePack map, never a positional array
/// (serde-derived structs and externally tagged enums otherwise accept `visit_seq` too).
fn named_map_value<'de, D>(deserializer: D) -> Result<rmpv::Value, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = rmpv::Value::deserialize(deserializer)
        .map_err(|e| serde::de::Error::custom(e.to_string()))?;
    match value {
        rmpv::Value::Map(_) => Ok(value),
        _ => Err(serde::de::Error::custom("expected a named map")),
    }
}

/// [`Request::routing`] decodes only from its named map.
fn named_routing<'de, D>(deserializer: D) -> Result<Routing, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = named_map_value(deserializer)?;
    rmpv::ext::from_value(value).map_err(serde::de::Error::custom)
}

/// [`Response::outcome`] decodes only from its named externally tagged map (`{"Ok": ...}` or
/// `{"Err": {...}}`), with the `Err` payload a named map too.
fn named_outcome<'de, D>(deserializer: D) -> Result<Result<rmpv::Value, Error>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = named_map_value(deserializer)?;
    let rmpv::Value::Map(entries) = value else {
        unreachable!("named_map_value checked the map")
    };
    let [(key, body)] = entries.as_slice() else {
        return Err(serde::de::Error::custom(
            "expected a single-variant outcome map",
        ));
    };
    match key.as_str() {
        Some("Ok") => Ok(Ok(body.clone())),
        Some("Err") => {
            if !matches!(body, rmpv::Value::Map(_)) {
                return Err(serde::de::Error::custom("expected a named map"));
            }
            let error: Error =
                rmpv::ext::from_value(body.clone()).map_err(serde::de::Error::custom)?;
            Ok(Err(error))
        }
        _ => Err(serde::de::Error::custom("unknown outcome variant")),
    }
}

/// One request frame's value. `id` is echoed back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub v: u32,
    #[serde(default)]
    pub id: String,
    /// Missing is the same as wrong: refused as `unauthorized`, not as a shape error.
    #[serde(default)]
    pub token: String,
    pub cmd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault: Option<String>,
    #[serde(default, deserialize_with = "named_routing")]
    pub routing: Routing,
    #[serde(default = "empty_args")]
    pub args: rmpv::Value,
}

/// One answer frame's value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    pub v: u32,
    pub id: String,
    #[serde(deserialize_with = "named_outcome")]
    pub outcome: Result<rmpv::Value, Error>,
}

impl Response {
    pub fn from_outcome(id: impl Into<String>, outcome: Result<rmpv::Value, IpcError>) -> Self {
        Response {
            v: VERSION,
            id: id.into(),
            outcome: outcome.map_err(Error::from),
        }
    }

    pub fn error(id: impl Into<String>, error: IpcError) -> Self {
        Response {
            v: VERSION,
            id: id.into(),
            outcome: Err(error.into()),
        }
    }
}

/// A typed value as the dynamic MessagePack value of the wire: named encoding (`to_vec_named`),
/// never positional. `rmpv::ext::to_value` is not used: it writes structs as arrays.
pub fn to_wire<T: Serialize>(value: &T) -> Result<rmpv::Value, IpcError> {
    let bytes = rmp_serde::to_vec_named(value)
        .map_err(|_| IpcError::new(ErrorCode::Internal, "could not encode the answer"))?;
    rmp_serde::from_slice(&bytes)
        .map_err(|_| IpcError::new(ErrorCode::Internal, "could not encode the answer"))
}

/// The one decoder for envelopes and for values that may contain externally tagged enums (the
/// envelope's `Result`, the skills `Reply`): re-encodes the value with the named codec, because
/// `rmpv::ext` reads enum variants only as `[variant, value]` arrays. Prefer [`from_value`] for
/// plain structs (no intermediate re-encode).
pub fn from_wire<T: DeserializeOwned>(value: rmpv::Value) -> Result<T, String> {
    if !matches!(value, rmpv::Value::Map(_)) {
        return Err("expected a named map".to_string());
    }
    let bytes = rmp_serde::to_vec_named(&value).map_err(|e| e.to_string())?;
    rmp_serde::from_slice(&bytes).map_err(|e| e.to_string())
}

/// Decode plain struct values (a command's `Args`) straight from their wire value with no
/// intermediate re-encode. Never use for an externally tagged enum such as a `Reply`: `rmpv::ext`
/// accepts those only as `[variant, value]` arrays while `rmp_serde::to_vec_named` writes them as
/// `{"Ok": ...}` maps — use [`from_wire`] for those.
pub fn from_value<T: DeserializeOwned>(value: rmpv::Value) -> Result<T, String> {
    if !matches!(value, rmpv::Value::Map(_)) {
        return Err("expected a named map".to_string());
    }
    rmpv::ext::from_value(value).map_err(|e| e.to_string())
}

/// Lossless projection of a wire value onto JSON for the call digest: string map keys and
/// valid-UTF-8 strings only. `None` when the shape cannot be represented faithfully, so a digest
/// over two different wire values can never collapse them. `cli::cmd_app::wire_to_json` is the
/// separate lossy display projection for `format=json`; never dedupe them, this one must stay
/// lossless.
pub fn value_to_json(value: &rmpv::Value) -> Option<serde_json::Value> {
    use rmpv::Value as W;
    use serde_json::Value as J;
    match value {
        W::Nil => Some(J::Null),
        W::Boolean(b) => Some(J::Bool(*b)),
        W::Integer(i) => i
            .as_i64()
            .map(|n| J::Number(n.into()))
            .or_else(|| i.as_u64().map(|n| J::Number(n.into()))),
        W::F32(f) => serde_json::Number::from_f64(f64::from(*f)).map(J::Number),
        W::F64(f) => serde_json::Number::from_f64(*f).map(J::Number),
        W::String(s) => s.as_str().map(|s| J::String(s.to_string())),
        W::Array(items) => items
            .iter()
            .map(value_to_json)
            .collect::<Option<Vec<_>>>()
            .map(J::Array),
        W::Map(entries) => {
            let mut map = serde_json::Map::new();
            for (key, value) in entries {
                let key = key.as_str()?.to_string();
                map.insert(key, value_to_json(value)?);
            }
            Some(J::Object(map))
        }
        W::Binary(_) | W::Ext(_, _) => None,
    }
}

/// [`declared_len`] with the caller's cap and refusal sentence: the socket uses
/// [`MAX_MESSAGE_BYTES`], the control channel uses `control::MAX_CONTROL_FRAME_BYTES`
/// (SPECs/server-mode-spec.md 4.2) through the same check.
pub fn declared_len_with(
    header: [u8; FRAME_HEADER_BYTES],
    max: usize,
    too_large: &'static str,
) -> Result<usize, IpcError> {
    let len = u32::from_le_bytes(header) as usize;
    if len > max {
        Err(IpcError::new(ErrorCode::TooLarge, too_large))
    } else {
        Ok(len)
    }
}

/// The declared payload length of a frame header, refused before any buffer is allocated when it
/// is over [`MAX_MESSAGE_BYTES`].
pub fn declared_len(header: [u8; FRAME_HEADER_BYTES]) -> Result<usize, IpcError> {
    declared_len_with(header, MAX_MESSAGE_BYTES, "the request is too large")
}

/// One MessagePack payload value (without its length prefix).
pub fn decode_value(payload: &[u8]) -> Result<rmpv::Value, IpcError> {
    let mut cursor = std::io::Cursor::new(payload);
    let value = rmpv::decode::read_value(&mut cursor)
        .map_err(|_| IpcError::new(ErrorCode::BadRequest, "malformed request"))?;
    if cursor.position() as usize != payload.len() {
        return Err(IpcError::new(ErrorCode::BadRequest, "malformed request"));
    }
    Ok(value)
}

/// The named MessagePack payload of a value, with its length prefix; the one encoder.
fn frame_of<T: Serialize>(value: &T) -> Result<Vec<u8>, IpcError> {
    let payload = rmp_serde::to_vec_named(value)
        .map_err(|_| IpcError::new(ErrorCode::Internal, "could not encode the message"))?;
    let len = u32::try_from(payload.len())
        .map_err(|_| IpcError::new(ErrorCode::TooLarge, "the message is too large"))?;
    let mut frame = Vec::with_capacity(FRAME_HEADER_BYTES + payload.len());
    frame.extend_from_slice(&len.to_le_bytes());
    frame.extend_from_slice(&payload);
    Ok(frame)
}

/// [`encode_frame`] with the caller's cap and refusal sentence (the control channel's 4 MiB
/// frame, SPECs/server-mode-spec.md 4.2): one encoder, one check.
pub fn encode_frame_with<T: Serialize>(
    value: &T,
    max: usize,
    too_large: &'static str,
) -> Result<Vec<u8>, IpcError> {
    let frame = frame_of(value)?;
    if frame.len() - FRAME_HEADER_BYTES > max {
        return Err(IpcError::new(ErrorCode::TooLarge, too_large));
    }
    Ok(frame)
}

/// One whole frame: length prefix plus payload, refused when the payload is over the cap.
pub fn encode_frame<T: Serialize>(value: &T) -> Result<Vec<u8>, IpcError> {
    encode_frame_with(value, MAX_MESSAGE_BYTES, "the message is too large")
}

/// The test seam for a frame whose declared length is over the cap: the reader refuses it before
/// allocating, so the writer must be able to produce the header without the cap check.
#[cfg(test)]
pub fn encode_frame_unchecked<T: Serialize>(value: &T) -> Result<Vec<u8>, IpcError> {
    frame_of(value)
}

/// Decode one whole frame from bytes (the server tests' shared vectors). Refuses a declared
/// length over the cap before allocating.
pub fn decode_frame_bytes(frame: &[u8]) -> Result<rmpv::Value, IpcError> {
    if frame.len() < FRAME_HEADER_BYTES {
        return Err(IpcError::new(ErrorCode::BadRequest, "malformed request"));
    }
    let header: [u8; FRAME_HEADER_BYTES] = frame[..FRAME_HEADER_BYTES].try_into().expect("4 bytes");
    let len = declared_len(header)?;
    let payload = &frame[FRAME_HEADER_BYTES..];
    if payload.len() != len {
        return Err(IpcError::new(ErrorCode::BadRequest, "malformed request"));
    }
    decode_value(payload)
}

/// Read one length-prefixed MessagePack frame from an async reader. A declared length over
/// [`MAX_MESSAGE_BYTES`] is refused before the buffer is allocated.
pub async fn read_frame<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut R,
) -> Result<rmpv::Value, IpcError> {
    use tokio::io::AsyncReadExt;
    let mut header = [0u8; FRAME_HEADER_BYTES];
    match reader.read_exact(&mut header).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
            return Err(IpcError::new(ErrorCode::BadRequest, "empty request"));
        }
        Err(_) => {
            return Err(IpcError::new(ErrorCode::BadRequest, "malformed request"));
        }
    }
    let len = declared_len(header)?;
    let mut payload = vec![0u8; len];
    reader
        .read_exact(&mut payload)
        .await
        .map_err(|_| IpcError::new(ErrorCode::BadRequest, "the request is not a full frame"))?;
    decode_value(&payload)
}

/// Constant-time token comparison (the length of a token is not secret, its bytes are).
pub fn token_matches(expected: &str, given: &str) -> bool {
    crate::hash::constant_time_eq(expected.as_bytes(), given.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmpv::Value as W;

    #[test]
    fn value_to_json_projects_nested_maps_and_arrays_losslessly() {
        let value = W::Map(vec![
            (
                W::String("a".into()),
                W::Array(vec![
                    W::Integer(1.into()),
                    W::Nil,
                    W::Boolean(true),
                    W::String("héllo".into()),
                ]),
            ),
            (
                W::String("m".into()),
                W::Map(vec![(W::String("k".into()), W::F64(0.5))]),
            ),
        ]);
        assert_eq!(
            value_to_json(&value),
            Some(serde_json::json!({"a": [1, null, true, "héllo"], "m": {"k": 0.5}}))
        );
    }

    #[test]
    fn value_to_json_refuses_non_string_keys_and_non_json_shapes() {
        assert_eq!(
            value_to_json(&W::Map(vec![(W::Integer(1.into()), W::Nil)])),
            None
        );
        assert_eq!(value_to_json(&W::Binary(vec![1, 2])), None);
        assert_eq!(value_to_json(&W::Ext(1, vec![1])), None);
        let invalid = rmpv::decode::read_value(&mut &[0xa1u8, 0xff][..]).unwrap();
        assert_eq!(value_to_json(&invalid), None);
        assert_eq!(value_to_json(&W::F64(f64::NAN)), None);
    }
}
