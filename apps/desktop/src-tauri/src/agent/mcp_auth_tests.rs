use super::*;
use std::sync::atomic::AtomicUsize;
use std::sync::mpsc::channel;

/// An address as a program gives it, back to `redirect`.
pub(crate) fn auth_url(redirect: &str, state: &str) -> String {
    let mut url = Url::parse("https://login.example.test/authorize?response_type=code").unwrap();
    url.query_pairs_mut()
        .append_pair("redirect_uri", redirect)
        .append_pair("state", state);
    url.into()
}

const TO: &str = "http://localhost:41999/callback";

#[test]
fn a_page_must_come_back_to_this_computer() {
    let of = |to: &str| Redirect::of(&auth_url(to, "s"));
    let found = of(TO).unwrap();
    assert_eq!(
        (found.host.as_str(), found.port, found.path.as_str()),
        ("localhost", 41999, "/callback")
    );
    assert_eq!(of("http://127.0.0.1:1/").unwrap().path, "/");
    assert_eq!(of("http://[::1]:80/x").unwrap().port, 80);
    for other in [
        "https://localhost:41999/callback",
        "http://login.example.test:41999/callback",
        "http://localhost.example.test:41999/callback",
        "http://127.0.0.2:41999/callback",
        "http://0.0.0.0:41999/callback",
        "http://me@localhost:41999/callback",
        "http://localhost:41999/callback?next=1",
        "http://localhost:41999/callback#x",
        "writer://callback",
        "not an address",
    ] {
        assert!(of(other).is_none(), "{other}");
    }
    assert!(Redirect::of(&auth_url(TO, "")).is_none(), "no state");
    assert!(Redirect::of(&format!("{}&state=t", auth_url(TO, "s"))).is_none());
    assert!(Redirect::of("file:///etc/hosts?redirect_uri=x&state=s").is_none());
    assert!(Redirect::of("https://login.example.test/authorize?state=s").is_none());
}

#[test]
fn only_the_answer_of_the_same_sign_in_is_taken() {
    let redirect = Redirect::of(&auth_url(TO, "s 1")).unwrap();
    let check = |query: &str| redirect.check(&redirect.address(&format!("/callback?{query}")));
    assert_eq!(check("code=c&state=s%201&iss=https%3A%2F%2Fx"), Ok(()));
    assert_eq!(check("code=c&state=s+1"), Ok(()));
    for other in [
        "code=c",
        "code=c&state=other",
        "code=c&state=s%201&state=other",
        "state=s%201",
        "code=&state=s%201",
        "error=access_denied",
        "error=access_denied&state=other",
    ] {
        assert_eq!(check(other), Err(Failure::OtherAddress), "{other}");
    }
    assert_eq!(
        check("error=access_denied&state=s%201"),
        Err(Failure::Denied)
    );
    for elsewhere in [
        "http://localhost:41998/callback?code=c&state=s%201",
        "http://localhost:41999/other?code=c&state=s%201",
        "http://127.0.0.1:41999/callback?code=c&state=s%201",
        "https://localhost:41999/callback?code=c&state=s%201",
        "code=c&state=s%201",
    ] {
        assert_eq!(redirect.check(elsewhere), Err(Failure::OtherAddress));
    }
    let long = format!("code={}&state=s%201", "c".repeat(MAX_CALLBACK));
    assert_eq!(check(&long), Err(Failure::OtherAddress));
    assert!(!format!("{redirect:?}").contains("s 1"), "no state prints");
}

/// What a test sees of one sign-in.
#[derive(Default)]
struct Seen {
    asked: AtomicUsize,
    cancelled: AtomicUsize,
    dropped: AtomicUsize,
}

impl Seen {
    fn all(&self) -> [usize; 3] {
        [&self.asked, &self.cancelled, &self.dropped].map(|n| n.load(Ordering::SeqCst))
    }
}

struct Fake {
    seen: Arc<Seen>,
    answer: Box<dyn Fn() -> Result<McpState, Failure> + Send + Sync>,
}

impl SignIn for Fake {
    fn finish(&self, _: &str) -> Result<McpState, Failure> {
        self.seen.asked.fetch_add(1, Ordering::SeqCst);
        (self.answer)()
    }

    fn cancel(&self) {
        self.seen.cancelled.fetch_add(1, Ordering::SeqCst);
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.seen.dropped.fetch_add(1, Ordering::SeqCst);
    }
}

const LONG: Duration = Duration::from_secs(300);
const NOTES: (&str, &str) = ("claude", "notes");

fn good() -> String {
    format!("{TO}?code=c&state=s")
}

fn begun(
    seen: &Arc<Seen>,
    lives: Duration,
    answer: impl Fn() -> Result<McpState, Failure> + Send + Sync + 'static,
) -> Result<Begun, Failure> {
    Ok(Begun {
        url: auth_url(TO, "s"),
        lives,
        sign_in: Box::new(Fake {
            seen: Arc::clone(seen),
            answer: Box::new(answer),
        }),
    })
}

fn start(table: &Attempts, of: (&str, &str), lives: Duration) -> (Arc<Seen>, String) {
    let seen = Arc::new(Seen::default());
    let offer = table.start(of, &CancelToken::default(), |_| {
        begun(&seen, lives, || Ok(McpState::Connected))
    });
    (seen, offer.ok().unwrap().attempt)
}

#[test]
fn an_answer_ends_the_sign_in_and_says_of_which_server() {
    let table = Attempts::default();
    let (seen, id) = start(&table, NOTES, LONG);
    assert_eq!(
        table.finish(&id, "http://localhost:41999/callback?code=c&state=x"),
        Err(Failure::OtherAddress)
    );
    assert_eq!(seen.all(), [0, 0, 0], "its program is not asked about it");
    assert_eq!(
        table.finish(&id, &good()),
        Ok(Finished {
            backend: "claude".into(),
            server: "notes".into(),
            state: McpState::Connected,
        })
    );
    assert_eq!(seen.all(), [1, 0, 1]);
    assert_eq!(table.finish(&id, &good()), Err(Failure::Over));
    assert_eq!(table.finish("another", &good()), Err(Failure::Over));
}

#[test]
fn a_program_that_waits_on_is_asked_again_and_one_that_fails_is_told() {
    let table = Attempts::default();
    let (seen, tries) = (Arc::new(Seen::default()), AtomicUsize::new(0));
    let offer = table.start(NOTES, &CancelToken::default(), |_| {
        begun(&seen, LONG, move || {
            match tries.fetch_add(1, Ordering::SeqCst) {
                0 => Err(Failure::OtherAddress),
                _ => Err(Failure::NotTaken),
            }
        })
    });
    let id = offer.ok().unwrap().attempt;
    assert_eq!(table.finish(&id, &good()), Err(Failure::OtherAddress));
    assert_eq!(table.finish(&id, &good()), Err(Failure::NotTaken));
    assert_eq!(seen.all(), [2, 1, 1]);
    assert_eq!(table.finish(&id, &good()), Err(Failure::Over));
}

#[test]
fn a_no_of_the_page_ends_it() {
    let table = Attempts::default();
    let (seen, id) = start(&table, NOTES, LONG);
    let no = format!("{TO}?error=access_denied&state=s");
    assert_eq!(table.finish(&id, &no), Err(Failure::Denied));
    assert_eq!(seen.all(), [0, 1, 1]);
}

#[test]
fn one_for_each_server_and_the_second_takes_the_place_of_the_first() {
    let table = Attempts::default();
    let (first, old) = start(&table, NOTES, LONG);
    let (other, _) = start(&table, ("another", "notes"), LONG);
    let (_, new) = start(&table, NOTES, LONG);
    assert_eq!(first.all(), [0, 1, 1]);
    assert_eq!(other.all(), [0, 0, 0]);
    assert_eq!(table.finish(&old, &good()), Err(Failure::Over));
    assert!(table.finish(&new, &good()).is_ok());
}

#[test]
fn a_cancel_ends_it_and_a_second_one_is_no_error() {
    let table = Attempts::default();
    let (seen, id) = start(&table, NOTES, LONG);
    table.cancel(&id);
    table.cancel(&id);
    assert_eq!(seen.all(), [0, 1, 1]);
    assert_eq!(table.finish(&id, &good()), Err(Failure::Over));
}

#[test]
fn one_nobody_answers_in_time_is_over() {
    let table = Attempts::default();
    let (seen, id) = start(&table, NOTES, Duration::ZERO);
    assert_eq!(table.finish(&id, &good()), Err(Failure::Over));
    assert_eq!(seen.all(), [0, 1, 1]);
    let (late, _) = start(&table, NOTES, Duration::ZERO);
    let (waits, id) = start(&table, ("claude", "other"), LONG);
    table.reap();
    assert_eq!(late.all(), [0, 0, 1]);
    assert_eq!(waits.all(), [0, 0, 0]);
    assert!(table.finish(&id, &good()).is_ok());
}

#[test]
fn a_new_list_ends_those_of_its_backend_only() {
    let table = Attempts::default();
    let (mine, _) = start(&table, NOTES, LONG);
    let (other, _) = start(&table, ("another", "notes"), LONG);
    table.clear(Some("claude"));
    assert_eq!((mine.all(), other.all()), ([0, 0, 1], [0, 0, 0]));
    table.clear(None);
    assert_eq!(other.all(), [0, 0, 1]);
}

/// The list can be replaced, or another start come, while a program is asked: what it answers then is
/// of a server that is gone.
#[test]
fn a_start_that_was_ended_meanwhile_is_dropped() {
    for end in [
        (|t: &Attempts| t.clear(Some("claude"))) as fn(&Attempts),
        |t| drop(start(t, NOTES, LONG)),
    ] {
        let table = Attempts::default();
        let seen = Arc::new(Seen::default());
        let offer = table.start(NOTES, &CancelToken::default(), |cancel| {
            end(&table);
            assert!(cancel.is_cancelled(), "its program is told to stop");
            begun(&seen, LONG, || Ok(McpState::Connected))
        });
        assert_eq!(offer.err(), Some(Failure::Over));
        assert_eq!(seen.all(), [0, 1, 1]);
    }
}

#[test]
fn a_start_that_fails_leaves_nothing() {
    let table = Attempts::default();
    let none = table.start(NOTES, &CancelToken::default(), |_| {
        Err(Failure::NeedsClient)
    });
    assert_eq!(none.err(), Some(Failure::NeedsClient));
    let seen = Arc::new(Seen::default());
    let away = table.start(NOTES, &CancelToken::default(), |_| {
        let mut begun = begun(&seen, LONG, || Ok(McpState::Connected))?;
        begun.url = auth_url("https://elsewhere.example.test/callback", "s");
        Ok(begun)
    });
    assert_eq!(away.err(), Some(Failure::NotLoopback));
    assert_eq!(seen.all(), [0, 1, 1]);
    assert!(table.slots.lock().is_empty());
}

/// The listener and a pasted address can bring the same answer: a code works once.
#[test]
fn an_answer_is_given_once_and_a_cancel_does_not_wait_for_it() {
    let table = Arc::new(Attempts::default());
    let (entered, in_it) = channel::<()>();
    let (release, go) = channel::<()>();
    let (entered, go) = (Mutex::new(entered), Mutex::new(go));
    let seen = Arc::new(Seen::default());
    let offer = table.start(NOTES, &CancelToken::default(), |_| {
        begun(&seen, LONG, move || {
            entered.lock().send(()).unwrap();
            go.lock().recv().unwrap();
            Ok(McpState::Connected)
        })
    });
    let id = offer.ok().unwrap().attempt;
    let first = {
        let (table, id) = (Arc::clone(&table), id.clone());
        std::thread::spawn(move || table.finish(&id, &good()))
    };
    in_it.recv().unwrap();
    assert_eq!(table.finish(&id, &good()), Err(Failure::Busy));
    table.cancel(&id);
    release.send(()).unwrap();
    assert_eq!(first.join().unwrap(), Err(Failure::Over));
    assert_eq!(seen.all(), [1, 1, 1]);
}

#[test]
fn nothing_here_can_log() {
    let live = crate::path_inventory_tests::live_code();
    for file in ["agent/mcp_auth.rs", "agent/claude_signin.rs"] {
        super::super::mcp_servers::tests::assert_silent(&live[file]);
    }
}
