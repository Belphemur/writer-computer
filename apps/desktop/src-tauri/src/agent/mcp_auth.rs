//! Signing in to an MCP server of a Writer server from a paired desktop (ADR 2026-12-31 "Give a server
//! the desktop's MCP servers", section 4). Tauri-free; names no backend.
//!
//! The agent's own program does the sign-in and keeps what comes of it: Writer carries the address the
//! person opens one way and the one request their browser makes the other way, both as they are, and
//! never sees a token.
//!
//! - [`Redirect`]: where that request goes, read from the address and never written. The server and the
//!   desktop ask the same two questions of it: is it a loopback address, and is a request the answer of
//!   this sign-in.
//! - [`SignIn`]: one that waits for its answer, as a backend holds it (`BackendOps::mcp_auth_start`).
//! - [`Attempts`]: the ones of this server, one for each backend and server. It is never locked while a
//!   program is asked.
//!
//! An address here has a code or a state in it: nothing of this file logs or prints one.

use super::events::McpState;
use super::mcp_servers::McpServerDef;
use super::mcp_wiring::server_key;
use super::ports::{GivenServers, NotGiven};
use crate::features::scope::CancelToken;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use url::Url;

/// The longest address a browser is believed to end on.
pub const MAX_CALLBACK: usize = 16 * 1024;

/// Why a sign-in does not go on, in words of Writer's own: what a program says can hold an address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// The program has no such request.
    Unsupported,
    /// The list does not have the server, it is off, or it cannot run here.
    NotThere,
    /// There is nothing to sign in to.
    NoSignIn,
    /// The server has no way to register a client, and the definition names none.
    NeedsClient,
    /// Its page would come back to a port of the desktop, which has none.
    NoPort,
    /// The program says no, and not why.
    NotStarted,
    /// It works now, and starting would end that.
    Connected,
    /// How it does is not known, and starting would end a sign-in it may have.
    Unreachable,
    /// The program did not answer.
    NoAnswer,
    /// The program cannot be handed its servers.
    NotGiven,
    /// Its page is no address to open in a browser.
    BadPage,
    /// Its page does not come back to the computer the browser is on.
    NotLoopback,
    /// The address is not the one this sign-in ends on. It waits on.
    OtherAddress,
    /// An answer of it is being looked at.
    Busy,
    /// The page said no.
    Denied,
    /// The program did not take the answer.
    NotTaken,
    /// It ended: it was cancelled, it took too long, or another one started.
    Over,
}

impl Failure {
    pub fn text(self) -> &'static str {
        match self {
            Self::Unsupported => "this version of the agent cannot sign in from here",
            Self::NotThere => "this server is not there, or cannot run on the server",
            Self::NoSignIn => "this server takes no sign-in",
            Self::NeedsClient => "this server needs a client id",
            Self::NoPort => "this computer has no free port for the sign-in page",
            Self::NotStarted => {
                "the sign-in did not start: a client id is missing, or its port is in use on the server"
            }
            Self::Connected => "the server is connected: its sign-in would be lost",
            Self::Unreachable => "the server could not be reached: nothing was changed",
            Self::NoAnswer => "the agent did not answer",
            Self::NotGiven => "the agent could not be given its servers",
            Self::BadPage => "its sign-in page has an address that is not safe to open",
            Self::NotLoopback => "its sign-in page does not come back to this computer",
            Self::OtherAddress => "this is not the address the sign-in ends on",
            Self::Busy => "the sign-in is being checked",
            Self::Denied => "the sign-in was refused",
            Self::NotTaken => "the sign-in was not accepted",
            Self::Over => "this sign-in is over: start again",
        }
    }

    /// Does the sign-in wait on?
    fn waits_on(self) -> bool {
        matches!(self, Self::OtherAddress | Self::Busy)
    }
}

/// Between two looks of [`settle`].
pub const LOOK: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 250 });

/// What `look` sees once it is `settled`, or last when there is no time for another look: one that never
/// settles is for the caller to judge by what it says. Blocking.
pub fn settle<T>(
    cancel: &CancelToken,
    until: Instant,
    settled: impl Fn(&T) -> bool,
    mut look: impl FnMut() -> Result<T, Failure>,
) -> Result<T, Failure> {
    loop {
        let seen = look()?;
        if settled(&seen) || Instant::now() + LOOK >= until {
            return Ok(seen);
        }
        if !cancel.sleep(LOOK) {
            return Err(Failure::Over);
        }
    }
}

fn is_loopback(host: &str) -> bool {
    ["localhost", "127.0.0.1", "[::1]"].contains(&host)
}

/// May the sign-in page of a server at `address` be one without encryption? Only where the way to the
/// server itself has none, or stays on its computer.
pub fn may_be_plain(address: Option<&str>) -> bool {
    let url = address.and_then(|a| Url::parse(a).ok());
    url.is_some_and(|u| u.scheme() == "http" || u.host_str().is_some_and(is_loopback))
}

/// Where the browser goes at the end: a loopback address, and the state only this sign-in has.
#[derive(Clone, PartialEq, Eq)]
pub struct Redirect {
    /// The host of the page that sends it there, which the person is told.
    pub page: String,
    /// As it is written: `localhost`, `127.0.0.1` or `[::1]`.
    pub host: String,
    pub port: u16,
    pub path: String,
    state: String,
}

impl std::fmt::Debug for Redirect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Redirect({}:{}{})", self.host, self.port, self.path)
    }
}

/// The one value `name` has in the query of `url`.
fn only(url: &Url, name: &str) -> Option<String> {
    let mut values = url.query_pairs().filter(|(key, _)| key == name);
    let value = values.next()?.1.into_owned();
    (values.next().is_none() && !value.is_empty()).then_some(value)
}

fn no_user(url: &Url) -> bool {
    url.username().is_empty() && url.password().is_none()
}

impl Redirect {
    /// The one `auth_url` names. [`Failure::BadPage`]: it is no address to open in a browser. A name
    /// before the host makes it look like another site, and one without encryption is only for a server
    /// that has none (`plain`, [`may_be_plain`]). [`Failure::NotLoopback`]: it does not end on the
    /// computer the browser is on.
    pub fn of(auth_url: &str, plain: bool) -> Result<Self, Failure> {
        let url = Url::parse(auth_url).map_err(|_| Failure::BadPage)?;
        let scheme = url.scheme() == "https" || (plain && url.scheme() == "http");
        let page = url.host_str().filter(|_| scheme && no_user(&url));
        let page = page.ok_or(Failure::BadPage)?.to_string();
        Self::to_here(&url, page).ok_or(Failure::NotLoopback)
    }

    fn to_here(url: &Url, page: String) -> Option<Self> {
        let to = Url::parse(&only(url, "redirect_uri")?).ok()?;
        let host = to.host_str()?;
        let good = to.scheme() == "http"
            && is_loopback(host)
            && to.query().is_none()
            && to.fragment().is_none()
            && no_user(&to);
        // (nobody can be at port 0)
        let port = to.port_or_known_default().filter(|p| good && *p != 0)?;
        Some(Self {
            page,
            host: host.to_string(),
            port,
            path: to.path().to_string(),
            state: only(url, "state")?,
        })
    }

    /// The whole address of a request for `target` (`/callback?code=…`) that came to it.
    pub fn address(&self, target: &str) -> String {
        format!("http://{}:{}{target}", self.host, self.port)
    }

    /// Is `callback` the answer of this sign-in? [`Failure::OtherAddress`]: it is not.
    /// [`Failure::Denied`]: it is, and it is a no.
    pub fn check(&self, callback: &str) -> Result<(), Failure> {
        let url = Url::parse(callback)
            .ok()
            .filter(|_| callback.len() <= MAX_CALLBACK)
            .ok_or(Failure::OtherAddress)?;
        let here = url.scheme() == "http"
            && url.host_str() == Some(&self.host)
            && url.port_or_known_default() == Some(self.port)
            && url.path() == self.path
            && no_user(&url)
            && only(&url, "state").as_ref() == Some(&self.state);
        if !here {
            return Err(Failure::OtherAddress);
        }
        if url.query_pairs().any(|(key, _)| key == "error") {
            return Err(Failure::Denied);
        }
        only(&url, "code").map(drop).ok_or(Failure::OtherAddress)
    }
}

/// How a process of the backend is handed this server's list: what a chat that starts now gets
/// (`McpServersPort::launch`), read when it is called.
pub type GivenNow<'a> = &'a dyn Fn() -> Result<Option<GivenServers>, NotGiven>;

/// What a backend is asked to start.
pub struct SignInAsk<'a> {
    pub def: &'a McpServerDef,
    /// A free port of the desktop, for a backend that is told where its page comes back to.
    pub port: Option<u16>,
    /// The person agreed to lose the sign-in the server works with.
    pub again: bool,
    pub given: GivenNow<'a>,
    /// Fires when this sign-in is over, however it ends.
    pub cancel: &'a CancelToken,
}

/// One that waits for its answer. Dropping it ends what runs for it.
pub trait SignIn: Send + Sync {
    /// The address the browser ended on, which [`Redirect::check`] took: the state of the server then.
    /// [`Failure::OtherAddress`] leaves it waiting; any other failure ends it. Blocking.
    fn finish(&self, callback: &str) -> Result<McpState, Failure>;

    /// Nobody waits for it any more: for a backend whose program would go on. Best effort, blocking.
    fn cancel(&self) {}
}

/// A sign-in that began.
pub struct Begun {
    /// As the program says it.
    pub url: String,
    /// How long its program waits.
    pub lives: Duration,
    /// The sign-in the server worked with is gone: its program gives that up first.
    pub lost: bool,
    pub sign_in: Box<dyn SignIn>,
}

/// One that did not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotBegun {
    pub why: Failure,
    /// As [`Begun::lost`], and it is not known whether it is.
    pub lost: bool,
}

impl From<Failure> for NotBegun {
    fn from(why: Failure) -> Self {
        Self { why, lost: false }
    }
}

/// What the desktop gets of one.
pub struct Offer {
    pub attempt: String,
    pub url: String,
    pub redirect: Redirect,
    pub lives: Duration,
    /// [`Begun::lost`].
    pub lost: bool,
}

/// What came of one: of which server, and how that does now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finished {
    pub backend: String,
    /// Its name.
    pub server: String,
    pub state: McpState,
}

/// The backend's id and the server's key (`mcp_wiring::server_key`).
type Key = (String, String);

struct Waiting {
    redirect: Redirect,
    until: Instant,
    sign_in: Box<dyn SignIn>,
}

struct Slot {
    attempt: String,
    server: String,
    cancel: CancelToken,
    /// `None` while its program is asked for the address.
    waiting: Option<Arc<Waiting>>,
    /// An answer of it is with the program, until that is done with it.
    finishing: bool,
}

impl Slot {
    /// `tell`: its program goes on and would wait.
    fn end(self, tell: bool) {
        self.cancel.cancel();
        if let Some(waiting) = self.waiting.filter(|_| tell) {
            waiting.sign_in.cancel();
        }
    }
}

/// The sign-ins of this server.
#[derive(Default)]
pub struct Attempts {
    slots: Mutex<HashMap<Key, Slot>>,
}

impl Attempts {
    /// Starts one for `server` of `backend` with `begin`, in place of one that waits: who starts again
    /// has lost the page of the first. One whose answer is being looked at goes on
    /// ([`Failure::Busy`]). `plain`: [`may_be_plain`]. `scope` ends it with the agent. Blocking.
    pub fn start(
        &self,
        (backend, server): (&str, &str),
        plain: bool,
        scope: &CancelToken,
        begin: impl FnOnce(&CancelToken) -> Result<Begun, NotBegun>,
    ) -> Result<Offer, NotBegun> {
        let key: Key = (backend.to_string(), server_key(server));
        let attempt = uuid::Uuid::new_v4().to_string();
        let cancel = scope.child();
        let slot = Slot {
            attempt: attempt.clone(),
            server: server.to_string(),
            cancel: cancel.clone(),
            waiting: None,
            finishing: false,
        };
        let before = {
            let mut slots = self.slots.lock();
            if slots.get(&key).is_some_and(|s| s.finishing) {
                return Err(Failure::Busy.into());
            }
            slots.insert(key.clone(), slot)
        };
        if let Some(before) = before {
            before.end(true);
        }
        let begun = begin(&cancel).and_then(|begun| match Redirect::of(&begun.url, plain) {
            Ok(redirect) => Ok((begun, redirect)),
            Err(why) => {
                begun.sign_in.cancel();
                let lost = begun.lost;
                Err(NotBegun { why, lost })
            }
        });
        let mut slots = self.slots.lock();
        // it can have been ended, or replaced, while its program was asked
        let mine = slots.get_mut(&key).filter(|s| s.attempt == attempt);
        match (mine, begun) {
            (Some(slot), Ok((begun, redirect))) => {
                slot.waiting = Some(Arc::new(Waiting {
                    redirect: redirect.clone(),
                    until: Instant::now() + begun.lives,
                    sign_in: begun.sign_in,
                }));
                Ok(Offer {
                    attempt,
                    url: begun.url,
                    redirect,
                    lives: begun.lives,
                    lost: begun.lost,
                })
            }
            (Some(_), Err(why)) => {
                slots.remove(&key);
                Err(why)
            }
            (None, begun) => {
                drop(slots);
                let lost = match begun {
                    Ok((begun, _)) => {
                        begun.sign_in.cancel();
                        begun.lost
                    }
                    Err(none) => none.lost,
                };
                let why = Failure::Over;
                Err(NotBegun { why, lost })
            }
        }
    }

    /// Hands `callback` to the sign-in `attempt`. It is over after that, unless the address is not its
    /// own. Blocking.
    pub fn finish(&self, attempt: &str, callback: &str) -> Result<Finished, Failure> {
        let out = match self.take_up(attempt, callback) {
            Err(why) if why.waits_on() => return Err(why),
            Err(why) => Err(why),
            Ok(waiting) => waiting.sign_in.finish(callback),
        };
        match out {
            Err(why) if why.waits_on() => {
                let mut slots = self.slots.lock();
                if let Some(slot) = slots.values_mut().find(|s| s.attempt == attempt) {
                    slot.finishing = false;
                }
                Err(why)
            }
            // nobody else brought an answer until it is gone from the table
            out => {
                let ((backend, _), slot) = self.take(attempt).ok_or(Failure::Over)?;
                let server = slot.server.clone();
                slot.end(out.is_err());
                out.map(|state| Finished {
                    backend,
                    server,
                    state,
                })
            }
        }
    }

    /// The one `callback` is the answer of, which looks at no other until this is done with.
    fn take_up(&self, attempt: &str, callback: &str) -> Result<Arc<Waiting>, Failure> {
        let mut slots = self.slots.lock();
        let slot = slots.values_mut().find(|s| s.attempt == attempt);
        let slot = slot.ok_or(Failure::Over)?;
        let waiting = slot.waiting.clone().ok_or(Failure::Over)?;
        if !slot.finishing && Instant::now() >= waiting.until {
            return Err(Failure::Over);
        }
        match waiting.redirect.check(callback) {
            Err(Failure::OtherAddress) => Err(Failure::OtherAddress),
            _ if slot.finishing => Err(Failure::Busy),
            Err(why) => Err(why),
            Ok(()) => {
                slot.finishing = true;
                Ok(waiting)
            }
        }
    }

    fn take(&self, attempt: &str) -> Option<(Key, Slot)> {
        let mut slots = self.slots.lock();
        let of_it = slots.iter().find(|(_, s)| s.attempt == attempt);
        let key = of_it.map(|(key, _)| key.clone())?;
        slots.remove_entry(&key)
    }

    /// The person gave it up. One that is over already is no error. Blocking.
    pub fn cancel(&self, attempt: &str) {
        if let Some((_, slot)) = self.take(attempt) {
            slot.end(true);
        }
    }

    /// Ends those of `backend` (`None`: all), whose program ends or has other servers now.
    pub fn clear(&self, backend: Option<&str>) {
        self.end_where(|(of, _), _| backend.is_none_or(|b| b == of));
    }

    /// Ends those nobody answered in time: their programs gave them up too.
    pub fn reap(&self) {
        let now = Instant::now();
        let late = |w: &Arc<Waiting>| now >= w.until;
        self.end_where(|_, slot| !slot.finishing && slot.waiting.as_ref().is_some_and(late));
    }

    fn end_where(&self, over: impl Fn(&Key, &Slot) -> bool) {
        let ended: Vec<Slot> = {
            let mut slots = self.slots.lock();
            let ended = slots.extract_if(|key, slot| over(key, slot));
            ended.map(|(_, slot)| slot).collect()
        };
        for slot in ended {
            slot.end(false);
        }
    }
}

#[cfg(test)]
#[path = "mcp_auth_tests.rs"]
pub(crate) mod tests;
