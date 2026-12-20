//! The blocking client the `writer` CLI uses: read the token, connect, send one request frame,
//! wait for the answer frame (ADR 2026-11-18, point 5; frames ADR 2026-12-20). No tokio: a
//! `UnixStream` on Unix, the pipe opened as a file on Windows.
//!
//! "Writer is not running" is not an error of the exchange but a fact about the endpoint: no token
//! file, no socket, or a socket nobody listens on ([`ClientError::NotRunning`]).

use super::endpoint;
use super::protocol::{
    declared_len, decode_value, encode_frame, from_wire, Error, ErrorCode, Request, Response,
    Routing, FRAME_HEADER_BYTES, VERSION,
};

/// The one wording for a peer on another protocol version: an older app's JSON answer, or a
/// MessagePack response with a different `v`.
pub const VERSION_MISMATCH: &str =
    "Writer is running a different version of the protocol — restart the app";
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq)]
pub enum ClientError {
    /// No token, no socket, or nobody behind it.
    NotRunning,
    /// The app did not answer within the wait (some bytes of the frame arrived, then it stalled).
    Timeout,
    /// Nothing arrived before the wait ended: an older app waits for a newline on its JSON line,
    /// or one is still starting, so a restart is the likely remedy.
    NoAnswer,
    /// The app answered with an error.
    Remote(Error),
    /// The app speaks another protocol version (a JSON answer from an older Writer, or a
    /// MessagePack response with another `v`).
    VersionMismatch,
    /// The exchange itself went wrong (a broken or foreign answer).
    Protocol(String),
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotRunning => write!(f, "Writer is not running"),
            Self::Timeout => write!(f, "Writer did not answer in time"),
            Self::NoAnswer => write!(
                f,
                "Writer did not answer in time — if it was already open before an upgrade, restart the app"
            ),
            Self::Remote(e) => write!(f, "{}", e.message),
            Self::VersionMismatch => write!(f, "{VERSION_MISMATCH}"),
            Self::Protocol(m) => write!(f, "{m}"),
        }
    }
}

/// One request id per process is enough: a connection carries one request.
const REQUEST_ID: &str = "1";

/// The frame of a request (the client's encoder, pinned by `shared/ipc-vectors.json`).
pub fn encode_request(
    token: &str,
    cmd: &str,
    vault: Option<&str>,
    routing: &Routing,
    args: rmpv::Value,
) -> Result<Vec<u8>, ClientError> {
    let request = Request {
        v: VERSION,
        id: REQUEST_ID.to_string(),
        token: token.to_string(),
        cmd: cmd.to_string(),
        vault: vault.map(str::to_string),
        routing: routing.clone(),
        args,
    };
    encode_frame(&request).map_err(|e| match e.code {
        ErrorCode::TooLarge => ClientError::Remote(Error {
            code: e.code.as_str().to_string(),
            message: "the request is too large".to_string(),
        }),
        _ => ClientError::Protocol(e.message),
    })
}

/// Send `cmd` and return its result. A token the app has since rotated (the app restarted between
/// reading the file and connecting) is re-read once.
pub fn call(
    dir: &Path,
    cmd: &str,
    vault: Option<&str>,
    routing: &Routing,
    args: rmpv::Value,
    wait: Duration,
) -> Result<rmpv::Value, ClientError> {
    let mut last = None;
    for _ in 0..2 {
        let token = endpoint::read_token(dir).ok_or(ClientError::NotRunning)?;
        let request = encode_request(&token, cmd, vault, routing, args.clone())?;
        match exchange(dir, &request, wait) {
            Err(ClientError::Remote(e)) if e.code == "unauthorized" => {
                last = Some(ClientError::Remote(e));
            }
            other => return other,
        }
    }
    Err(last.unwrap_or(ClientError::NotRunning))
}

fn exchange(dir: &Path, request: &[u8], wait: Duration) -> Result<rmpv::Value, ClientError> {
    let value = transport::roundtrip(dir, request, wait)?;
    // Inspect `v` before decoding the envelope, so a future version whose envelope changed still
    // reports the version mismatch instead of a malformed response.
    if wire_version(&value).is_some_and(|v| v != u64::from(VERSION)) {
        return Err(ClientError::VersionMismatch);
    }
    let response: Response = from_wire(value)
        .map_err(|_| ClientError::Protocol("the answer is not a response".into()))?;
    if response.v != VERSION {
        return Err(ClientError::VersionMismatch);
    }
    if response.id != REQUEST_ID && !response.id.is_empty() {
        return Err(ClientError::Protocol(
            "the answer is for another request".into(),
        ));
    }
    response.outcome.map_err(ClientError::Remote)
}

/// The raw `v` field of an answer map, before the envelope is decoded.
fn wire_version(value: &rmpv::Value) -> Option<u64> {
    let rmpv::Value::Map(entries) = value else {
        return None;
    };
    entries
        .iter()
        .find_map(|(k, v)| (k.as_str() == Some("v")).then(|| v.as_u64()).flatten())
}

/// The error of a wait that expired before the answer frame finished: the restart hint only
/// when no byte arrived at all, a plain timeout once the answer started arriving. Shared by both
/// transports (`read_answer` on Unix, the progress flag on Windows).
pub(super) fn timed_out(got_bytes: bool) -> ClientError {
    if got_bytes {
        ClientError::Timeout
    } else {
        ClientError::NoAnswer
    }
}

/// Read one answer frame of at most [`super::protocol::MAX_MESSAGE_BYTES`].
fn read_answer<R: Read>(mut reader: R) -> Result<rmpv::Value, ClientError> {
    let io = |e: std::io::Error| match e.kind() {
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => ClientError::Timeout,
        std::io::ErrorKind::UnexpectedEof => {
            ClientError::Protocol("Writer closed the connection".into())
        }
        _ => ClientError::Protocol(e.to_string()),
    };
    let mut header = [0u8; FRAME_HEADER_BYTES];
    // A timeout before the first byte is no answer at all (an older app waits for a newline on
    // its JSON line, so it normally never starts answering): name the restart there. Once any
    // byte arrived, a stalled frame stays a plain timeout.
    let mut got = 0;
    while got < header.len() {
        match reader.read(&mut header[got..]) {
            Ok(0) => return Err(ClientError::Protocol("Writer closed the connection".into())),
            Ok(n) => got += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                return Err(timed_out(got > 0))
            }
            Err(e) => return Err(io(e)),
        }
    }
    // An older Writer's JSON protocol answers with `{"v":`, whose first 4 bytes as a
    // little-endian length are 0x2276227b (578,167,419 > 1 MiB): no valid frame can collide.
    if header == *b"{\"v\"" {
        return Err(ClientError::VersionMismatch);
    }
    let len = declared_len(header)
        .map_err(|_| ClientError::Protocol("the answer is too large".into()))?;
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload).map_err(io)?;
    decode_value(&payload).map_err(|e| ClientError::Protocol(e.message))
}

#[cfg(unix)]
mod transport {
    use super::*;
    use std::io::ErrorKind;
    use std::os::unix::net::UnixStream;

    pub fn roundtrip(
        dir: &Path,
        request: &[u8],
        wait: Duration,
    ) -> Result<rmpv::Value, ClientError> {
        let mut stream =
            UnixStream::connect(endpoint::socket_path(dir)).map_err(|e| match e.kind() {
                ErrorKind::NotFound | ErrorKind::ConnectionRefused => ClientError::NotRunning,
                _ => ClientError::Protocol(e.to_string()),
            })?;
        let io = |e: std::io::Error| ClientError::Protocol(e.to_string());
        stream.set_read_timeout(Some(wait)).map_err(io)?;
        stream.set_write_timeout(Some(wait)).map_err(io)?;
        stream.write_all(request).map_err(io)?;
        read_answer(&stream)
    }
}

#[cfg(windows)]
mod transport {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    /// Marks that the answer started arriving, so a wait that expires after a partial frame is a
    /// plain timeout (as on Unix) and only an empty wait is [`ClientError::NoAnswer`].
    struct SawBytes<'a, R: Read> {
        inner: &'a mut R,
        got: &'a AtomicBool,
    }

    impl<R: Read> Read for SawBytes<'_, R> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.inner.read(buf)?;
            if n > 0 {
                self.got.store(true, Ordering::SeqCst);
            }
            Ok(n)
        }
    }

    /// A pipe handle has no read timeout, so the exchange runs on a thread that is abandoned when
    /// the wait is over (the process exits right after). A wait that expires with no byte read is
    /// [`ClientError::NoAnswer`] (the restart hint, as on an empty socket); one that expires after
    /// bytes arrived is [`ClientError::Timeout`], decided by the shared [`timed_out`].
    pub fn roundtrip(
        _dir: &Path,
        request: &[u8],
        wait: Duration,
    ) -> Result<rmpv::Value, ClientError> {
        let name =
            super::super::windows::pipe_name().map_err(|e| ClientError::Protocol(e.to_string()))?;
        let mut pipe = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&name)
            .map_err(|_| ClientError::NotRunning)?;
        let request = request.to_vec();
        let progress = Arc::new(AtomicBool::new(false));
        let seen = Arc::clone(&progress);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = pipe
                .write_all(&request)
                .map_err(|e| ClientError::Protocol(e.to_string()))
                .and_then(|()| {
                    let mut reader = SawBytes {
                        inner: &mut pipe,
                        got: &seen,
                    };
                    read_answer(&mut reader)
                });
            let _ = tx.send(result);
        });
        rx.recv_timeout(wait)
            .unwrap_or_else(|_| Err(timed_out(progress.load(Ordering::SeqCst))))
    }
}
