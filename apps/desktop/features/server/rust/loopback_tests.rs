//! The listener with real sockets on this computer: which request ends it, and what every other gets.

use super::*;
use crate::agent::mcp_auth::tests::auth_url;
use crate::serve::feature_tests::wait_for;
use std::sync::mpsc;

const SOON: Duration = Duration::from_secs(20);

/// A program that another test starts can hold it a moment longer.
fn closed(port: u16) {
    wait_for("the port is closed", || {
        TcpListener::bind((V4, port)).is_ok()
    });
}

fn redirect(host: &str, port: u16) -> Redirect {
    let url = auth_url(&format!("http://{host}:{port}/callback"), "state-1");
    Redirect::of(&url, false).unwrap()
}

/// What a browser gets for `target` from `address`.
fn get(address: IpAddr, port: u16, request: &str) -> String {
    let mut stream = TcpStream::connect((address, port)).unwrap();
    stream.write_all(request.as_bytes()).unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    answer
}

fn asking(target: &str) -> String {
    format!("GET {target} HTTP/1.1\r\nHost: elsewhere.example.test\r\n\r\n")
}

struct Serving {
    port: u16,
    cancel: CancelToken,
    took: mpsc::Receiver<String>,
    end: std::thread::JoinHandle<End>,
}

/// One for `localhost` that lives for `lives`. An address with `code=1` in it is no sign-in.
fn serving(lives: Duration) -> Serving {
    let listener = Loopback::free().unwrap();
    let port = listener.port().unwrap();
    let to = redirect("localhost", port);
    assert!(listener.is_on(&to));
    let (cancel, (told, took)) = (CancelToken::default(), mpsc::channel());
    let token = cancel.clone();
    let end = std::thread::spawn(move || {
        listener.serve(&to, &token, Instant::now() + lives, |address, page| {
            let good = !address.contains("code=1");
            told.send(address).unwrap();
            page.say(good);
        })
    });
    Serving {
        port,
        cancel,
        took,
        end,
    }
}

#[test]
fn only_the_request_of_the_sign_in_is_given_on() {
    let s = serving(SOON);
    // a connection that says nothing holds nobody up
    let _silent = TcpStream::connect((V4, s.port)).unwrap();
    for other in [
        asking("/favicon.ico"),
        asking("/other?code=c&state=state-1"),
        asking("/callback?code=c&state=another"),
        asking("/callback?code=c"),
        asking("http://localhost/callback?code=c&state=state-1"),
        "POST /callback?code=c&state=state-1 HTTP/1.1\r\n\r\n".to_string(),
        "nonsense\r\n\r\n".to_string(),
    ] {
        let answer = get(V4, s.port, &other);
        assert!(answer.starts_with("HTTP/1.1 404 "), "{other}: {answer}");
    }
    assert!(s.took.try_recv().is_err(), "none of them was given on");
    let target = "/callback?code=a%2Fb&state=state-1&iss=x";
    let answer = get(V4, s.port, &asking(target));
    assert!(answer.starts_with("HTTP/1.1 200 "));
    assert!(answer.ends_with("You can close this tab.</p>"));
    assert!(!answer.contains("state-1"));
    // as the browser asked for it, on the host the sign-in names and not the one the request does
    let took = s.took.recv().unwrap();
    assert_eq!(took, format!("http://localhost:{}{target}", s.port));
}

/// The browser says what came of it, which only the server knows.
#[test]
fn a_no_is_given_on_and_one_that_was_not_taken_can_come_again() {
    let s = serving(SOON);
    for (query, says) in [
        ("error=access_denied", "You can close this tab."),
        ("code=1", "Not signed in. Go back to Writer."),
        ("code=2", "You can close this tab."),
    ] {
        let target = format!("/callback?{query}&state=state-1");
        let answer = get(V4, s.port, &asking(&target));
        assert!(answer.starts_with("HTTP/1.1 200 ") && answer.contains(says));
        assert!(s.took.recv().unwrap().contains(query));
    }
}

/// Another program of this computer opens connection after connection, right after the browser's.
#[test]
fn silent_connections_do_not_take_the_place_of_a_request() {
    let s = serving(SOON);
    let mut browser = TcpStream::connect((V4, s.port)).unwrap();
    let target = asking("/callback?code=c&state=state-1");
    browser.write_all(target.as_bytes()).unwrap();
    let silent: Vec<_> = (0..40)
        .map(|_| TcpStream::connect((V4, s.port)).unwrap())
        .collect();
    assert!(s.took.recv_timeout(SOON).unwrap().contains("code=c"));
    // nor do they keep it from being ended
    s.cancel.cancel();
    assert_eq!(s.end.join().unwrap(), End::Cancelled);
    drop(silent);
}

/// What `bind` fails with where the kernel has no IPv6 has no name in `ErrorKind`.
#[test]
fn only_an_address_of_another_program_is_taken() {
    for kind in [ErrorKind::AddrInUse, ErrorKind::PermissionDenied] {
        assert!(is_taken(kind));
    }
    let no_family = std::io::Error::from_raw_os_error(libc::EAFNOSUPPORT).kind();
    for kind in [ErrorKind::AddrNotAvailable, no_family] {
        assert!(!is_taken(kind), "{kind:?}");
    }
}

#[test]
fn it_listens_on_both_addresses_of_localhost() {
    if TcpListener::bind((V6, 0)).is_err() {
        return; // this computer has no such address
    }
    let s = serving(SOON);
    get(V6, s.port, &asking("/callback?code=c&state=state-1"));
    assert!(s.took.recv().unwrap().contains("code=c"));
}

#[test]
fn it_is_closed_when_it_is_cancelled_and_when_its_time_is_over() {
    let s = serving(SOON);
    s.cancel.cancel();
    assert_eq!(s.end.join().unwrap(), End::Cancelled);
    closed(s.port);

    let s = serving(Duration::from_millis(1));
    assert_eq!(s.end.join().unwrap(), End::Late);
    closed(s.port);
}

#[test]
fn a_port_of_another_program_is_taken_on_either_address() {
    let other = TcpListener::bind((V4, 0)).unwrap();
    let port = other.local_addr().unwrap().port();
    assert!(Loopback::on(&redirect("localhost", port)).is_err());
    assert!(Loopback::on(&redirect("127.0.0.1", port)).is_err());
    if let Ok(other) = TcpListener::bind((V6, 0)) {
        let port = other.local_addr().unwrap().port();
        assert!(Loopback::on(&redirect("localhost", port)).is_err());
        assert!(Loopback::on(&redirect("[::1]", port)).is_err());
    }
}

#[test]
fn it_binds_loopback_addresses_only_and_knows_where_it_is() {
    let free = Loopback::free().unwrap();
    for (address, listener) in &free.listeners {
        assert!(address.is_loopback());
        assert!(listener.local_addr().unwrap().ip().is_loopback());
    }
    let port = free.port().unwrap();
    assert!(free.is_on(&redirect("127.0.0.1", port)));
    assert!(!free.is_on(&redirect("127.0.0.1", port ^ 1)));
    let none = Loopback::default();
    assert!(none.port().is_none() && !none.is_on(&redirect("localhost", port)));
    // an address that is not of this computer is no redirect at all
    for host in ["192.0.2.1", "0.0.0.0", "login.example.test"] {
        let url = auth_url(&format!("http://{host}:{port}/callback"), "state-1");
        assert!(Redirect::of(&url, false).is_err());
    }
}
