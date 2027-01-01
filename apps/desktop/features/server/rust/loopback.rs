//! The listener a sign-in page comes back to (`mcp_signin.rs`): on the loopback addresses only, for as
//! long as its sign-in waits. It answers one request, the one of its own sign-in
//! (`agent::mcp_auth::Redirect::check`), and a 404 to any other: a page that guesses the port cannot end
//! it. Tauri-free.
//!
//! What it reads has a code in it: nothing here logs or prints.

use crate::agent::mcp_auth::{Failure, Redirect, MAX_CALLBACK};
use crate::features::scope::CancelToken;
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, TcpListener, TcpStream};
use std::time::{Duration, Instant};

const V4: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const V6: IpAddr = IpAddr::V6(Ipv6Addr::LOCALHOST);

/// Between two looks at the sockets.
const LOOK: Duration = Duration::from_millis(50);
/// A browser also opens connections it says nothing on.
const MAX_OPEN: usize = 16;
const IDLE: Duration = Duration::from_secs(10);
/// The address, and the cookies a browser has for every program of this computer.
const MAX_HEAD: usize = 4 * MAX_CALLBACK;
const WRITE: Duration = Duration::from_secs(2);

/// The port is another program's, or cannot be had.
#[derive(Debug)]
pub(super) struct Taken;

/// Listening on no address: it waits only.
#[derive(Default)]
pub(super) struct Loopback {
    listeners: Vec<(IpAddr, TcpListener)>,
}

/// Why it does not listen any more.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum End {
    /// Its request came and was taken.
    Answered,
    Late,
    Cancelled,
}

impl Loopback {
    fn bind(addresses: &[IpAddr], port: u16) -> Result<Self, Taken> {
        let (mut listeners, mut port) = (Vec::new(), port);
        for address in addresses {
            match TcpListener::bind((*address, port)) {
                Ok(listener) => {
                    listener.set_nonblocking(true).map_err(|_| Taken)?;
                    // the next address gets the same one
                    port = listener.local_addr().map_err(|_| Taken)?.port();
                    listeners.push((*address, listener));
                }
                // this computer does not have that address: a browser does not go there either
                Err(e) if e.kind() == ErrorKind::AddrNotAvailable && addresses.len() > 1 => {}
                Err(_) => return Err(Taken),
            }
        }
        if listeners.is_empty() {
            return Err(Taken);
        }
        Ok(Self { listeners })
    }

    /// On a port nobody has.
    pub(super) fn free() -> Option<Self> {
        // one that is free on the first address can be taken on the second
        (0..8).find_map(|_| Self::bind(&[V4, V6], 0).ok())
    }

    /// Where `redirect` says: `localhost` is both addresses, and a browser may use either.
    pub(super) fn on(redirect: &Redirect) -> Result<Self, Taken> {
        Self::bind(addresses_of(redirect), redirect.port)
    }

    pub(super) fn port(&self) -> Option<u16> {
        let (_, first) = self.listeners.first()?;
        Some(first.local_addr().ok()?.port())
    }

    /// Does it listen where `redirect` goes?
    pub(super) fn is_on(&self, redirect: &Redirect) -> bool {
        let has = |address: &IpAddr| self.listeners.iter().any(|(own, _)| own == address);
        self.port() == Some(redirect.port) && addresses_of(redirect).iter().any(has)
    }

    /// Waits for the request that answers `redirect`'s sign-in and gives its whole address to `take`,
    /// until that says it was taken. Ends when `cancel` fires or at `until`.
    pub(super) fn serve(
        self,
        redirect: &Redirect,
        cancel: &CancelToken,
        until: Instant,
        mut take: impl FnMut(&str) -> bool,
    ) -> End {
        let mut open: Vec<Conn> = Vec::new();
        loop {
            for (_, listener) in &self.listeners {
                while let Ok((stream, _)) = listener.accept() {
                    if open.len() == MAX_OPEN {
                        open.remove(0);
                    }
                    open.extend(Conn::of(stream));
                }
            }
            let mut waiting = Vec::new();
            for mut conn in std::mem::take(&mut open) {
                match conn.read() {
                    Head::Partly => waiting.push(conn),
                    Head::Gone => {}
                    Head::Of(target) => {
                        let address = target.map(|target| redirect.address(&target));
                        let address = address.filter(|a| is_answer(redirect, a));
                        conn.answer(address.is_some());
                        if address.is_some_and(|a| take(&a)) {
                            return End::Answered;
                        }
                    }
                }
            }
            open = waiting;
            if Instant::now() >= until {
                return End::Late;
            }
            if !cancel.sleep(LOOK) {
                return End::Cancelled;
            }
        }
    }
}

/// A no is an answer too: the server is told of it.
pub(super) fn is_answer(redirect: &Redirect, address: &str) -> bool {
    matches!(redirect.check(address), Ok(()) | Err(Failure::Denied))
}

fn addresses_of(redirect: &Redirect) -> &'static [IpAddr] {
    match redirect.host.as_str() {
        "localhost" => &[V4, V6],
        "[::1]" => &[V6],
        _ => &[V4],
    }
}

struct Conn {
    stream: TcpStream,
    head: Vec<u8>,
    since: Instant,
}

enum Head {
    Partly,
    Gone,
    /// What it asks for. `None`: nothing this listener has.
    Of(Option<String>),
}

impl Conn {
    fn of(stream: TcpStream) -> Option<Self> {
        stream.set_nonblocking(true).ok()?;
        Some(Self {
            stream,
            head: Vec::new(),
            since: Instant::now(),
        })
    }

    fn read(&mut self) -> Head {
        let mut part = [0; 4096];
        loop {
            match self.stream.read(&mut part) {
                Ok(0) => return Head::Gone,
                Ok(n) => self.head.extend_from_slice(&part[..n]),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(_) => return Head::Gone,
            }
            if self.head.len() > MAX_HEAD {
                return Head::Of(None);
            }
        }
        if self.head.windows(4).any(|w| w == b"\r\n\r\n") {
            return Head::Of(target_of(&self.head));
        }
        if self.since.elapsed() > IDLE {
            return Head::Gone;
        }
        Head::Partly
    }

    fn answer(mut self, is_it: bool) {
        let (status, body) = if is_it {
            ("200 OK", "<p>You can close this tab.</p>")
        } else {
            ("404 Not Found", "<p>Not found.</p>")
        };
        let page = format!("<!doctype html><meta charset=\"utf-8\"><title>Writer</title>{body}");
        let answer = format!(
            "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'none'\r\nConnection: close\r\n\r\n{page}",
            page.len()
        );
        // best effort: the browser can be gone, and what it brought is here
        let _ = self.stream.set_nonblocking(false);
        let _ = self.stream.set_write_timeout(Some(WRITE));
        let _ = self.stream.write_all(answer.as_bytes());
        let _ = self.stream.shutdown(Shutdown::Write);
    }
}

/// The target of a `GET` (`/callback?code=…`).
fn target_of(head: &[u8]) -> Option<String> {
    let line = head.split(|b| *b == b'\r').next()?;
    let line = std::str::from_utf8(line).ok()?;
    let mut parts = line.split(' ');
    let (method, target, version) = (parts.next()?, parts.next()?, parts.next()?);
    let plain = method == "GET" && target.starts_with('/') && version.starts_with("HTTP/1.");
    (plain && parts.next().is_none()).then(|| target.to_string())
}

#[cfg(test)]
#[path = "loopback_tests.rs"]
mod tests;
