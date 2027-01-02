//! A sign-in from this computer to a real host over its pinned TLS, whose agent is the fake `claude`. The
//! browser is a closure: no page is opened, and the request it would make at the end is made here.

use super::super::mcp_setup::tests::{rig_on, Rig};
use super::super::tests::{ask_in, call};
use super::*;
use crate::serve::agent_host_tests::agent_host;
use crate::serve::feature_tests::wait_for;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use tauri::Listener;
use url::Url;

const CODE: &str = "sentinel-Mb18-code";

/// The addresses the browser was told to open.
type Opened = Arc<Mutex<Vec<String>>>;

struct Signing {
    r: Rig,
    opened: Opened,
}

/// A host whose `claude` has `notes`, `pinned` (which comes back to `port`) and `no-client`, and the
/// step open on this computer.
fn signing(port: u16) -> Option<Signing> {
    let r = rig_on(|| Some(agent_host()?.served))?;
    crate::logging::test_logger();
    crate::control::devices::add(&r.host.data, "desk-1", "Desk", "a-token", 1).unwrap();
    let server = |name: &str| json!({"name": name, "transport": "http", "address": "https://mcp.example.test", "enabled": true});
    let mut pinned = server("pinned");
    pinned["oauth"] = json!({"client_id": "an-id", "callback_port": port});
    let args =
        json!({"backend": "claude", "servers": [server("notes"), pinned, server("no-client")]});
    r.host.control("mcp.set", args).unwrap();
    let s = Signing {
        r,
        opened: Opened::default(),
    };
    let opened = Arc::clone(&s.opened);
    s.browse(move |url| {
        opened.lock().push(url.to_string());
        Ok(())
    });
    s.r.read();
    s.ask("server_mcp_check", json!({})).unwrap();
    Some(s)
}

impl Signing {
    fn browse(&self, browser: impl Fn(&str) -> Result<(), String> + Send + Sync + 'static) {
        let drafts = drafts_of(self.r.app.handle()).unwrap();
        drafts.signs.open_with(Arc::new(browser));
    }

    fn ask(&self, command: &str, more: Value) -> Result<Value, String> {
        let mut args = json!({"id": "host-1", "backend": "claude"});
        let more = more.as_object().unwrap().clone();
        args.as_object_mut().unwrap().extend(more);
        call(&self.r.app, command, args)
    }

    /// The row of `name` after `command` for it.
    fn row_after(&self, command: &str, name: &str) -> Value {
        row(&self.ask(command, json!({"server": name})).unwrap(), name)
    }

    fn start(&self, name: &str) -> Value {
        self.row_after("server_mcp_sign_in", name)
    }

    fn cancel(&self, name: &str) -> Value {
        self.row_after("server_mcp_sign_in_cancel", name)
    }

    fn now(&self, name: &str) -> Value {
        row(&self.ask("server_mcp_view", json!({})).unwrap(), name)
    }

    fn paste(&self, name: &str, address: &str) -> Result<Value, String> {
        let args = json!({"server": name, "address": address});
        let setup = self.ask("server_mcp_sign_in_answer", args)?;
        Ok(row(&setup, name))
    }

    /// One that began, of which nothing was asked yet.
    fn flow(&self, name: &str) -> Flow<tauri::test::MockRuntime> {
        let app = self.r.app.handle().clone();
        let drafts = drafts_of(&app).unwrap();
        let of = Of::new(&key(), name.into());
        let target = drafts.target(&key()).unwrap().unwrap();
        let (id, cancel) = drafts.signs.begin(&of, "main", &target).unwrap();
        Flow {
            app,
            drafts,
            of,
            id,
            target,
            cancel,
        }
    }

    fn page(&self) -> String {
        self.opened.lock().last().unwrap().clone()
    }

    /// The attempt of `name`, as the host calls it.
    fn attempt(&self, name: &str) -> String {
        let drafts = drafts_of(self.r.app.handle()).unwrap();
        let table = drafts.signs.table.lock();
        let of_it = table.iter().find(|(of, _)| of.server == name).unwrap().1;
        let Slot::Open(open) = of_it else {
            panic!("it is over");
        };
        open.waits.as_ref().unwrap().attempt.clone()
    }

    /// The host is asked with an address that ends nothing.
    fn host_waits(&self, attempt: &str) -> bool {
        let sessions = self.r.host.sessions();
        let said = sessions.mcp_auth().finish(attempt, "x").unwrap_err();
        said == Failure::OtherAddress
    }
}

fn key() -> Key {
    Key {
        window: "main".into(),
        host: "host-1".into(),
        backend: "claude".into(),
    }
}

fn row(setup: &Value, name: &str) -> Value {
    let rows = setup["servers"].as_array().unwrap();
    let of_it = rows.iter().find(|s| s["name"] == name);
    of_it
        .unwrap_or_else(|| panic!("no {name} in {setup}"))
        .clone()
}

/// Where the browser ends for the page `url`.
fn end_of(url: &str, query: &str) -> Url {
    let url = Url::parse(url).unwrap();
    let of = |name: &str| url.query_pairs().find(|(k, _)| k == name).unwrap().1;
    Url::parse(&format!(
        "{}?{query}&state={}",
        of("redirect_uri"),
        of("state")
    ))
    .unwrap()
}

fn is_free(url: &Url) -> bool {
    TcpListener::bind(("127.0.0.1", url.port().unwrap())).is_ok()
}

/// The status the browser gets there, once what came of it is known. `None`: nobody listens.
fn visit(url: &Url) -> Option<String> {
    let mut stream = TcpStream::connect(("127.0.0.1", url.port().unwrap())).ok()?;
    let target = &url[url::Position::BeforePath..];
    stream
        .set_read_timeout(Some(crate::test_script::PATIENCE))
        .ok()?;
    stream
        .write_all(format!("GET {target} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes())
        .ok()?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer).ok()?;
    Some(answer.split(' ').nth(1)?.to_string())
}

fn step(row: &Value) -> &Value {
    &row["signIn"]["step"]
}

/// The whole way, and that a click on one that waits does nothing more.
#[test]
fn a_sign_in_ends_in_the_browser_and_the_row_says_connected() {
    let Some(s) = signing(1) else { return };
    assert_eq!(s.now("notes")["signIn"], json!({"step": "offer"}));
    let waiting = json!({"step": "waiting", "page": "login.example.test", "url": null});
    assert_eq!(s.start("notes")["signIn"], waiting);
    assert_eq!(s.start("notes")["signIn"], waiting);
    assert_eq!(s.opened.lock().len(), 1, "one page");

    let page = s.page();
    let end = end_of(&page, &format!("code={CODE}"));
    let mut other = end.clone();
    other.set_query(Some("code=c&state=another"));
    assert_eq!(visit(&other).as_deref(), Some("404"));
    assert_eq!(step(&s.now("notes")), "waiting");
    // the step is closed meanwhile, and opened again
    s.r.close();
    s.r.read();
    assert_eq!(step(&s.now("notes")), "waiting");
    assert_eq!(visit(&end).as_deref(), Some("200"));
    wait_for("it is signed in", || step(&s.now("notes")) == "again");
    assert_eq!(s.now("notes")["there"]["state"], "connected");
    wait_for("the port is free again", || is_free(&end));

    let said = crate::logging::test_records();
    let state = end.query().unwrap().rsplit('=').next().unwrap().to_string();
    for hidden in [CODE, &page, &state] {
        assert!(!said.iter().any(|l| l.contains(hidden)), "in the log");
    }
}

#[test]
fn a_cancel_closes_the_port_and_tells_the_server() {
    let Some(s) = signing(1) else { return };
    s.start("notes");
    let (attempt, end) = (s.attempt("notes"), end_of(&s.page(), "code=c"));
    assert!(s.host_waits(&attempt));
    assert_eq!(step(&s.cancel("notes")), "offer");
    assert_eq!(step(&s.cancel("notes")), "offer");
    wait_for("the port is closed", || is_free(&end));
    wait_for("the server knows", || !s.host_waits(&attempt));
    assert_eq!(step(&s.start("notes")), "waiting");
    // the page said no
    let no = end_of(&s.page(), "error=access_denied");
    assert_eq!(visit(&no).as_deref(), Some("200"));
    wait_for("it is over", || step(&s.now("notes")) == "offer");
    assert_eq!(s.now("notes")["signInError"], "the sign-in was refused");
    // it was read
    s.r.close();
    s.r.read();
    assert_eq!(s.now("notes")["signInError"], Value::Null);
}

/// The browser came back, and the server takes its time with the answer: a cancel does not wait for it.
#[test]
fn a_cancel_while_the_answer_is_looked_at_ends_it_on_the_server() {
    let Some(s) = signing(1) else { return };
    let home = s.r.host.data.parent().unwrap().join("fake/home");
    std::fs::create_dir_all(&home).unwrap();
    let hold = home.join("mcp-hold");
    std::fs::write(&hold, "").unwrap();
    s.start("notes");
    let (attempt, end) = (s.attempt("notes"), end_of(&s.page(), "code=c"));
    let browser = {
        let end = end.clone();
        std::thread::spawn(move || visit(&end))
    };
    wait_for("it is checked", || step(&s.now("notes")) == "checking");
    assert!(s.host_waits(&attempt));
    assert_eq!(step(&s.cancel("notes")), "offer");
    wait_for("the port is closed", || is_free(&end));
    wait_for("the server knows", || !s.host_waits(&attempt));
    assert!(hold.exists(), "the provider never answered");
    // the browser is told that it came to nothing, and the row stays as it was
    assert_eq!(browser.join().unwrap().as_deref(), Some("200"));
    let row = s.now("notes");
    assert_eq!(
        (step(&row), &row["there"]["state"], &row["signInError"]),
        (&json!("offer"), &json!("needs-auth"), &Value::Null)
    );
    std::fs::remove_file(&hold).unwrap();
    assert_eq!(step(&s.start("notes")), "waiting");
    assert_eq!(visit(&end_of(&s.page(), "code=c")).as_deref(), Some("200"));
    wait_for("it is signed in", || step(&s.now("notes")) == "again");
}

/// The port of the client's registration is another program's: the address is pasted.
#[test]
fn an_address_that_cannot_be_caught_is_pasted() {
    let other = TcpListener::bind("127.0.0.1:0").unwrap();
    let Some(s) = signing(other.local_addr().unwrap().port()) else {
        return;
    };
    let waiting = s.start("pinned");
    assert_eq!(
        waiting["signIn"],
        json!({"step": "waiting", "page": "login.example.test", "url": s.page()})
    );
    let end = end_of(&s.page(), "code=c");
    let no = "this is not the address the sign-in ends on";
    for wrong in ["", "notes", "http://localhost:1/callback?code=c&state=x"] {
        assert!(s.paste("pinned", wrong).unwrap_err().contains(no));
    }
    assert_eq!(step(&s.now("pinned")), "waiting");
    let done = s.paste("pinned", &format!(" {end}\n")).unwrap();
    assert_eq!(
        (&done["there"]["state"], step(&done)),
        (&json!("connected"), &json!("again"))
    );
    let over = s.paste("pinned", end.as_str()).unwrap_err();
    assert!(over.contains("this sign-in is over"), "{over}");

    // no browser: the same, and where it ends is listened on all the same
    s.browse(|_| Err("no program opens it".into()));
    let waiting = s.start("notes");
    let url = waiting["signIn"]["url"].as_str().unwrap();
    assert_eq!(visit(&end_of(url, "code=c")).as_deref(), Some("200"));
    wait_for("it is signed in", || step(&s.now("notes")) == "again");
}

/// Claude gives up the sign-in it has before it asks for another: the person is asked first, natively.
#[test]
fn a_server_that_works_is_signed_in_again_only_on_a_yes() {
    let Some(s) = signing(1) else { return };
    s.start("notes");
    visit(&end_of(&s.page(), "code=c"));
    wait_for("it is signed in", || step(&s.now("notes")) == "again");

    let no = ask_in(&s.r.app, false, || {});
    let row = s.start("notes");
    assert_eq!(
        (step(&row), &row["signInError"]),
        (&json!("again"), &Value::Null)
    );
    let asked = no.messages.lock().unwrap().concat();
    assert!(asked.contains("\"notes\" is connected for Claude Code on \"Studio\""));
    assert_eq!(s.opened.lock().len(), 1);

    // cancelled while it was asked: a late yes is none, and until it is there nothing is asked again
    let late = s.r.app.handle().clone();
    let asked = ask_in(&s.r.app, true, move || {
        let drafts = drafts_of(&late).unwrap();
        drafts.signs.cancel_where(|_, _| true);
        let target = drafts.target(&key()).unwrap().unwrap();
        let of = Of::new(&key(), "notes".into());
        assert!(drafts.signs.begin(&of, "main", &target).is_none());
        let other = Of::new(&key(), "pinned".into());
        let (id, _) = drafts.signs.begin(&other, "main", &target).unwrap();
        drafts.signs.end(&other, id, None);
    });
    assert_eq!(step(&s.start("notes")), "again");
    assert_eq!(asked.messages.lock().unwrap().len(), 1);
    assert_eq!(s.opened.lock().len(), 1);

    // given up before the server said that there is something to ask
    let drafts = drafts_of(s.r.app.handle()).unwrap();
    let none = ask_in(&s.r.app, true, || {});
    let flow = s.flow("notes");
    drafts.signs.cancel_where(|_, _| true);
    assert_eq!(flow.may_lose_it(), Ok(false));
    assert!(none.messages.lock().unwrap().is_empty());

    ask_in(&s.r.app, true, || {});
    assert_eq!(step(&s.start("notes")), "waiting");
    let row = s.cancel("notes");
    assert_eq!(row["there"]["state"], "needs-auth", "it was lost");
    assert_eq!(step(&row), "offer");
    // also for one who opens the list now
    s.r.close();
    s.r.read();
    assert_eq!(s.now("notes")["there"]["state"], "needs-auth");
}

/// What a sign-in learns of a server is of the list it began with: a server of the next list can have
/// the same name.
#[test]
fn a_late_answer_says_nothing_of_a_new_list() {
    let Some(s) = signing(1) else { return };
    let drafts = drafts_of(s.r.app.handle()).unwrap();
    let state = || s.now("notes")["there"]["state"].clone();
    let old = s.flow("notes");
    drafts.signs.replaced("host-1", "claude");
    old.set_state(McpServerState::Connected);
    assert_eq!(state(), "needs-auth");
    s.flow("notes").set_state(McpServerState::Connected);
    assert_eq!(state(), "connected");
}

#[test]
fn one_that_does_not_start_says_why_and_one_nobody_answers_ends() {
    let Some(s) = signing(1) else { return };
    let row = s.start("no-client");
    assert_eq!(step(&row), "offer");
    assert_eq!(row["signInError"], "this server needs a client id");
    assert!(s.opened.lock().is_empty());

    let flow = s.flow("notes");
    let url = crate::agent::mcp_auth::tests::auth_url("http://localhost:1/callback", "s");
    let waits = Waits {
        attempt: "an-attempt".into(),
        redirect: Redirect::of(&url, false).unwrap(),
        until: Instant::now(),
    };
    flow.wait(Loopback::default(), &Arc::new(waits));
    let why = s.now("notes")["signInError"].clone();
    assert_eq!(why, "this sign-in is over: start again");
}

/// A new list, the window and the feature each end it, and the port is closed.
#[test]
fn it_ends_with_the_list_the_window_and_the_feature() {
    let Some(s) = signing(1) else { return };
    let started = || {
        s.start("notes");
        end_of(&s.page(), "code=c")
    };
    let closed = |end: &Url| wait_for("the port is closed", || is_free(end));

    let end = started();
    ask_in(&s.r.app, true, || {});
    s.r.send(&[]).unwrap();
    closed(&end);
    let again = json!({"backend": "claude", "servers": [{"name": "notes", "transport": "http", "address": "https://mcp.example.test", "enabled": true}]});
    s.r.host.control("mcp.set", again).unwrap();

    s.r.read();
    let end = started();
    // another window can show it too
    let told = Arc::new(AtomicU64::new(0));
    let hears = Arc::clone(&told);
    s.r.app.handle().listen_any(SIGN_IN_CHANGED, move |_| {
        hears.fetch_add(1, Ordering::SeqCst);
    });
    crate::features::workspace_close(s.r.app.handle(), "main");
    closed(&end);
    wait_for("every window is told", || told.load(Ordering::SeqCst) > 0);

    s.r.read();
    let end = started();
    crate::features::exit(s.r.app.handle());
    closed(&end);
}
