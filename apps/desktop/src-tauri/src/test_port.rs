//! The one owner of a port where no server answers, for a test of a server that is away.
//!
//! A port that a test listened on and let go is not one. A program that another test starts at that
//! moment has every open descriptor of this process until its own `exec`, so the dropped listener
//! goes on accepting; and the port is free for anyone's `bind`. So: [`CLOSED`] for a server that
//! stays away, [`Away`] for one that comes back.

use std::net::{SocketAddr, TcpListener};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};

/// Two addresses that refuse every connection: the system hands out no port this low.
pub(crate) const CLOSED: [&str; 2] = ["127.0.0.1:1", "127.0.0.1:2"];

/// A port that is taken and does not listen yet: a connection is refused on Linux and gets no
/// answer on macOS.
pub(crate) struct Away {
    socket: OwnedFd,
    pub(crate) addr: SocketAddr,
}

impl Away {
    pub(crate) fn new() -> Away {
        // (the standard library has no socket that is bound and does not listen)
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = socket.local_addr().unwrap();
        // SAFETY: the descriptor was just given up by its only owner
        let socket = unsafe { OwnedFd::from_raw_fd(socket.into_raw_fd()) };
        Away { socket, addr }
    }

    /// The server is back: the same port, listening.
    pub(crate) fn listen(self) -> TcpListener {
        // SAFETY: a bound stream socket this value owns
        let listening = unsafe { libc::listen(self.socket.as_raw_fd(), 128) };
        assert_eq!(listening, 0, "{}", std::io::Error::last_os_error());
        TcpListener::from(self.socket)
    }
}

#[test]
fn nobody_answers_at_a_closed_port_or_before_a_server_is_back() {
    use std::{io::ErrorKind, net::TcpStream, time::Duration};
    for closed in CLOSED {
        let refused = TcpStream::connect(closed).unwrap_err();
        assert_eq!(refused.kind(), ErrorKind::ConnectionRefused, "{closed}");
    }
    let away = Away::new();
    let addr = away.addr;
    assert!(TcpStream::connect_timeout(&addr, Duration::from_millis(50)).is_err());
    assert!(TcpListener::bind(addr).is_err(), "nobody else gets it");
    let listener = away.listen();
    assert_eq!(listener.local_addr().unwrap(), addr);
    TcpStream::connect(addr).unwrap();
}
