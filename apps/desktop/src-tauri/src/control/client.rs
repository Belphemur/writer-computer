//! The control client (`SPECs/server-mode-spec.md` §4.1–4.2): TCP connect, TLS pinned to the
//! host's certificate fingerprint, `Hello`, then `Welcome` / `PairIssued`, and typed `Call`,
//! `Ping` and `Subscribe` over the same stream. Enough for the integration tests now and reusable
//! by the desktop's `server` feature later.
//!
//! Every wait is bounded by the client's timeout; ids are allocated from 1 and replies are matched
//! by `(to, id)`.

use super::protocol::{
    self, Call, ControlError, ControlErrorCode, ControlFrame, Hello, PairIssued, Ping, Pong, Reply,
    ReplyTo, Subscribe, Subscribed, Unsubscribe, Welcome,
};
use super::{MAX_CONTROL_FRAME_BYTES, PROTOCOL_VERSION};
use crate::ipc::protocol::to_wire;
use serde::Serialize;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;

/// The first frame's answer: an authenticated token session (`Welcome`) or a successful pairing
/// (`PairIssued`). The connection continues on the wrapped [`ControlClient`].
pub enum Connected {
    Welcome {
        client: ControlClient,
        welcome: Welcome,
    },
    PairIssued {
        client: ControlClient,
        issued: PairIssued,
    },
}

impl std::fmt::Debug for Connected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Welcome { client, welcome } => f
                .debug_struct("Connected::Welcome")
                .field("client", client)
                .field("welcome", welcome)
                .finish(),
            Self::PairIssued { client, issued } => f
                .debug_struct("Connected::PairIssued")
                .field("client", client)
                .field("issued", issued)
                .finish(),
        }
    }
}

pub struct ControlClient {
    stream: TlsStream<TcpStream>,
    next_id: u64,
    timeout: Duration,
}

impl std::fmt::Debug for ControlClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ControlClient(<connection>)")
    }
}

impl ControlClient {
    /// Connect to `addr`, verify the host certificate against `pin`, send `hello` and read the
    /// first answer (`Welcome` or `PairIssued`, or a typed error frame). `server_name` is the
    /// DNS name sent for SNI; the pin verifier does not validate it (the pin is the identity).
    pub async fn connect(
        addr: SocketAddr,
        pin: &str,
        server_name: &str,
        hello: Hello,
        timeout: Duration,
    ) -> Result<Connected, ControlError> {
        let config = super::tls::client_config(pin)
            .map_err(|m| ControlError::new(ControlErrorCode::InvalidArgs, m))?;
        let name = super::tls::server_name(server_name)
            .map_err(|m| ControlError::new(ControlErrorCode::InvalidArgs, m))?;
        let stream = tokio::time::timeout(timeout, TcpStream::connect(addr))
            .await
            .map_err(|_| timed_out())?
            .map_err(|_| ControlError::unavailable("could not connect to the host"))?;
        let connector = TlsConnector::from(config);
        let stream = tokio::time::timeout(timeout, connector.connect(name, stream))
            .await
            .map_err(|_| timed_out())?
            .map_err(|e| {
                let cert_error = e.get_ref().is_some_and(|inner| {
                    matches!(
                        inner.downcast_ref::<rustls::Error>(),
                        Some(rustls::Error::InvalidCertificate(_))
                    )
                });
                if cert_error {
                    ControlError::new(
                        ControlErrorCode::Unauthorized,
                        "the host certificate could not be verified",
                    )
                } else {
                    ControlError::unavailable("the TLS handshake did not complete")
                }
            })?;
        let mut client = Self {
            stream,
            next_id: 1,
            timeout,
        };
        client.write(ControlFrame::Hello(hello)).await?;
        let first = client
            .read()
            .await?
            .ok_or_else(|| ControlError::unavailable("the host closed the connection"))?;
        match first {
            ControlFrame::Welcome(welcome) => {
                if welcome.v != PROTOCOL_VERSION {
                    return Err(ControlError::unsupported_version());
                }
                Ok(Connected::Welcome { client, welcome })
            }
            ControlFrame::PairIssued(issued) => Ok(Connected::PairIssued { client, issued }),
            ControlFrame::Reply(Reply {
                outcome: Err(mut error),
                ..
            }) => {
                error.answered = true;
                Err(error)
            }
            _ => Err(ControlError::bad_request("unexpected answer to Hello")),
        }
    }

    fn allocate_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }

    async fn write(&mut self, frame: ControlFrame) -> Result<(), ControlError> {
        with_deadline(
            self.timeout,
            protocol::write_frame(&mut self.stream, &frame),
        )
        .await
    }

    async fn read(&mut self) -> Result<Option<ControlFrame>, ControlError> {
        match tokio::time::timeout(
            self.timeout,
            protocol::read_frame(&mut self.stream, MAX_CONTROL_FRAME_BYTES),
        )
        .await
        {
            Err(_) => Err(timed_out()),
            Ok(result) => result,
        }
    }

    /// Send a `Call` and wait for its reply (`Reply { to: call, id }`), all under one overall
    /// deadline.
    pub async fn call(
        &mut self,
        cmd: &str,
        args: rmpv::Value,
    ) -> Result<rmpv::Value, ControlError> {
        let id = self.allocate_id();
        let timeout = self.timeout;
        with_deadline(timeout, async {
            self.write(ControlFrame::Call(Call {
                id,
                cmd: cmd.to_string(),
                args,
            }))
            .await?;
            loop {
                let frame = self
                    .read()
                    .await?
                    .ok_or_else(|| ControlError::unavailable("the host closed the connection"))?;
                match frame {
                    ControlFrame::Reply(Reply {
                        id: rid,
                        to: ReplyTo::Call,
                        outcome,
                    }) if rid == id => {
                        return outcome.map_err(|mut error| {
                            error.answered = true;
                            error
                        })
                    }
                    ControlFrame::Ping(Ping { nonce }) => {
                        self.write(ControlFrame::Pong(Pong { nonce })).await?;
                    }
                    // id 0 is reserved (ids start at 1): a session-level refusal.
                    ControlFrame::Reply(Reply {
                        id: 0,
                        to: ReplyTo::Call,
                        outcome: Err(mut error),
                    }) => {
                        error.answered = true;
                        return Err(error);
                    }
                    ControlFrame::Reply(_)
                    | ControlFrame::Subscribed(_)
                    | ControlFrame::Event(_) => {}
                    ControlFrame::Ask(_) => {
                        return Err(ControlError::unavailable(
                            "the host asked the client, which this client does not answer",
                        ));
                    }
                    _ => return Err(ControlError::bad_request("unexpected frame from the host")),
                }
            }
        })
        .await
    }

    /// Send a `Call` with typed arguments (encoded as a named map).
    pub async fn call_with<T: Serialize>(
        &mut self,
        cmd: &str,
        args: &T,
    ) -> Result<rmpv::Value, ControlError> {
        let value = to_wire(args).map_err(ControlError::from)?;
        self.call(cmd, value).await
    }

    /// Send a `Call` with no arguments (`{}`).
    pub async fn call_empty(&mut self, cmd: &str) -> Result<rmpv::Value, ControlError> {
        self.call(cmd, rmpv::Value::Map(Vec::new())).await
    }

    /// `Ping` / `Pong` liveness check, under one overall deadline.
    pub async fn ping(&mut self) -> Result<(), ControlError> {
        let nonce = self.allocate_id();
        let timeout = self.timeout;
        with_deadline(timeout, async {
            self.write(ControlFrame::Ping(Ping { nonce })).await?;
            loop {
                let frame = self
                    .read()
                    .await?
                    .ok_or_else(|| ControlError::unavailable("the host closed the connection"))?;
                match frame {
                    ControlFrame::Pong(Pong { nonce: got }) if got == nonce => return Ok(()),
                    ControlFrame::Ping(Ping { nonce }) => {
                        self.write(ControlFrame::Pong(Pong { nonce })).await?;
                    }
                    // id 0 is reserved (ids start at 1): a session-level refusal.
                    ControlFrame::Reply(Reply {
                        id: 0,
                        to: ReplyTo::Call,
                        outcome: Err(mut error),
                    }) => {
                        error.answered = true;
                        return Err(error);
                    }
                    ControlFrame::Reply(_)
                    | ControlFrame::Subscribed(_)
                    | ControlFrame::Event(_) => {}
                    ControlFrame::Ask(_) => {
                        return Err(ControlError::unavailable(
                            "the host asked the client, which this client does not answer",
                        ));
                    }
                    _ => return Err(ControlError::bad_request("unexpected frame from the host")),
                }
            }
        })
        .await
    }

    /// Subscribe to `topic` and wait for `Subscribed` (or an error `Reply` for that id), under
    /// one overall deadline.
    pub async fn subscribe(
        &mut self,
        topic: &str,
        args: rmpv::Value,
    ) -> Result<(u64, rmpv::Value), ControlError> {
        let id = self.allocate_id();
        let timeout = self.timeout;
        with_deadline(timeout, async {
            self.write(ControlFrame::Subscribe(Subscribe {
                id,
                topic: topic.to_string(),
                args,
            }))
            .await?;
            loop {
                let frame = self
                    .read()
                    .await?
                    .ok_or_else(|| ControlError::unavailable("the host closed the connection"))?;
                match frame {
                    ControlFrame::Subscribed(Subscribed { id: rid, snapshot }) if rid == id => {
                        return Ok((id, snapshot))
                    }
                    ControlFrame::Reply(Reply {
                        id: rid,
                        to: ReplyTo::Call,
                        outcome,
                    }) if rid == id => match outcome {
                        Err(error) => return Err(error),
                        Ok(_) => {
                            return Err(ControlError::bad_request("unexpected answer to Subscribe"))
                        }
                    },
                    ControlFrame::Ping(Ping { nonce }) => {
                        self.write(ControlFrame::Pong(Pong { nonce })).await?;
                    }
                    // id 0 is reserved (ids start at 1): a session-level refusal.
                    ControlFrame::Reply(Reply {
                        id: 0,
                        to: ReplyTo::Call,
                        outcome: Err(mut error),
                    }) => {
                        error.answered = true;
                        return Err(error);
                    }
                    ControlFrame::Reply(_)
                    | ControlFrame::Subscribed(_)
                    | ControlFrame::Event(_) => {}
                    ControlFrame::Ask(_) => {
                        return Err(ControlError::unavailable(
                            "the host asked the client, which this client does not answer",
                        ));
                    }
                    _ => return Err(ControlError::bad_request("unexpected frame from the host")),
                }
            }
        })
        .await
    }

    /// Send an `Unsubscribe` frame (no answer frame exists).
    pub async fn unsubscribe(&mut self, id: u64) -> Result<(), ControlError> {
        self.write(ControlFrame::Unsubscribe(Unsubscribe { id }))
            .await
    }

    /// Answer a host `Ask` (`Reply { to: Ask, id }`).
    pub async fn reply_ask(
        &mut self,
        id: u64,
        outcome: Result<rmpv::Value, ControlError>,
    ) -> Result<(), ControlError> {
        self.write(ControlFrame::Reply(Reply {
            id,
            to: ReplyTo::Ask,
            outcome,
        }))
        .await
    }

    /// Answer a host `Ping` with its `Pong`.
    pub async fn pong(&mut self, nonce: u64) -> Result<(), ControlError> {
        self.write(ControlFrame::Pong(Pong { nonce })).await
    }

    /// Read the next frame from the host (bounded by the client timeout).
    pub async fn next_frame(&mut self) -> Result<Option<ControlFrame>, ControlError> {
        self.read().await
    }

    /// Split the authenticated stream into its read and write halves for a persistent client
    /// that multiplexes replies, pushed events and host answers over one connection.
    pub fn into_io(self) -> ClientIo {
        let (reader, writer) = tokio::io::split(self.stream);
        ClientIo { reader, writer }
    }
}

/// The two halves of an authenticated control stream (see [`ControlClient::into_io`]).
pub struct ClientIo {
    pub reader: tokio::io::ReadHalf<TlsStream<TcpStream>>,
    pub writer: tokio::io::WriteHalf<TlsStream<TcpStream>>,
}

pub(crate) use super::protocol::timed_out;
use super::protocol::with_deadline;
