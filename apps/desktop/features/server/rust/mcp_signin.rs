//! Signing in to an MCP server of a paired server from this computer (ADR 2026-12-31 "Give a server the
//! desktop's MCP servers", section 4). The agent on the server starts it and keeps what comes of it
//! (`control::mcp`, `agent::mcp_auth`); here the page is opened, and the one request its browser makes
//! at the end is caught (`loopback.rs`) or pasted, and handed on as it is.
//!
//! [`SignIns`] has those of this computer, one for each server, agent and MCP server. One goes on while
//! its step is closed, and ends with its answer, a cancel, its time, its window, a new list on the
//! server or the feature. The page says which server and nothing else: that a sign-in may be lost is
//! asked in a native dialog, and the address is shown only when it cannot be caught.
//!
//! An address here has a state or a code in it: nothing of this file logs or prints one.

use super::commands::Target;
use super::control::{MCP_AUTH, MCP_AUTH_CANCEL};
use super::loopback::{is_answer, End, Loopback};
use super::mcp_setup::{agent_of, drafts_of, gone, key_of, Drafts, Key, McpSetup};
use super::secret_send::said;
use crate::agent::mcp_auth::{Failure, Redirect};
use crate::commands::blocking;
use crate::commands::confirm::ConfirmPort;
use crate::control::mcp::{
    McpAuthCancelArgs, McpAuthFinishArgs, McpAuthFinishReply, McpAuthStartArgs, McpAuthStartReply,
    McpServerState,
};
use crate::control::protocol::{ControlError, ControlErrorCode, SecretWire};
use crate::error::AppError;
use crate::features::scope::{CancelToken, Spawner};
use crate::secret_confirm;
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, Runtime, Webview};

/// A sign-in of this server and agent is at another step: the page reads its list again.
pub(crate) const SIGN_IN_CHANGED: &str = "server:mcp-sign-in";

/// What a server says of how long one lives is believed up to here.
const LONGEST: Duration = Duration::from_secs(60 * 60);

#[derive(Debug, Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct McpSignInChanged {
    pub id: String,
    pub backend: String,
}

/// What can be done about the sign-in of a server, or how far it is.
#[derive(Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "kebab-case", tag = "step")]
pub enum McpSignIn {
    Offer,
    /// It works: one can be made in place of what it has.
    Again,
    Starting,
    /// For the page in the browser. `url`: it could not be opened, or where it ends could not be
    /// listened on: the person opens it, and pastes the address the browser ends on.
    Waiting {
        url: Option<String>,
    },
    Checking,
}

/// The address does not print.
impl std::fmt::Debug for McpSignIn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Offer => "Offer",
            Self::Again => "Again",
            Self::Starting => "Starting",
            Self::Waiting { .. } => "Waiting",
            Self::Checking => "Checking",
        })
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Of {
    host: String,
    backend: String,
    server: String,
}

/// One the server began.
struct Waits {
    attempt: String,
    redirect: Redirect,
    until: Instant,
}

enum Step {
    Starting,
    Waiting,
    /// An address is with the server.
    Checking,
}

struct Open {
    id: u64,
    window: String,
    target: Target,
    cancel: CancelToken,
    step: Step,
    url: Option<String>,
    waits: Option<Arc<Waits>>,
}

enum Slot {
    Open(Box<Open>),
    /// It did not go on. Said until another one starts or the step is closed.
    Ended(String),
}

/// Opens an address in the person's browser.
pub(super) type Browser = Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>;

pub(super) struct SignIns {
    table: Mutex<HashMap<Of, Slot>>,
    ids: std::sync::atomic::AtomicU64,
    spawner: Spawner,
    browser: Mutex<Browser>,
}

impl SignIns {
    pub(super) fn new(spawner: Spawner, browser: Browser) -> Self {
        Self {
            table: Mutex::default(),
            ids: Default::default(),
            spawner,
            browser: Mutex::new(browser),
        }
    }

    /// `None`: there is one already.
    fn begin(&self, of: &Of, window: &str, target: &Target) -> Option<(u64, CancelToken)> {
        let mut table = self.table.lock();
        if matches!(table.get(of), Some(Slot::Open(_))) {
            return None;
        }
        let id = self.ids.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let cancel = self.spawner.token().child();
        let open = Open {
            id,
            window: window.to_string(),
            target: target.clone(),
            cancel: cancel.clone(),
            step: Step::Starting,
            url: None,
            waits: None,
        };
        table.insert(of.clone(), Slot::Open(Box::new(open)));
        Some((id, cancel))
    }

    /// The open one of `of`, if it is still the one of `id`.
    fn with<T>(&self, of: &Of, id: u64, work: impl FnOnce(&mut Open) -> T) -> Option<T> {
        match self.table.lock().get_mut(of) {
            Some(Slot::Open(open)) if open.id == id => Some(work(open)),
            _ => None,
        }
    }

    /// It is over, with `error` to say. Nothing when it was ended meanwhile.
    fn end(&self, of: &Of, id: u64, error: Option<String>) {
        let mut table = self.table.lock();
        if !matches!(table.get(of), Some(Slot::Open(open)) if open.id == id) {
            return;
        }
        let was = match error {
            Some(error) => table.insert(of.clone(), Slot::Ended(error)),
            None => table.remove(of),
        };
        if let Some(Slot::Open(open)) = was {
            open.cancel.cancel();
        }
    }

    /// Ends the open ones that `over` names. Each tells its server from its own thread: nobody waits.
    fn cancel_where(&self, over: impl Fn(&Of, &Open) -> bool) {
        self.table.lock().retain(|of, slot| match slot {
            Slot::Open(open) if over(of, open) => {
                open.cancel.cancel();
                false
            }
            _ => true,
        });
    }

    /// The server `host` has another list for `backend` now, and ended them itself.
    pub(super) fn replaced(&self, host: &str, backend: &str) {
        self.cancel_where(|of, _| of.host == host && of.backend == backend);
        self.forget(host);
    }

    pub(super) fn close_window(&self, window: &str) {
        self.cancel_where(|_, open| open.window == window);
    }

    /// The step of `host` is closed: what went wrong was read.
    pub(super) fn forget(&self, host: &str) {
        let read = |of: &Of, slot: &Slot| of.host == host && matches!(slot, Slot::Ended(_));
        self.table.lock().retain(|of, slot| !read(of, slot));
    }

    pub(super) fn clear(&self) {
        self.cancel_where(|_, _| true);
        self.table.lock().clear();
    }

    /// `setup` with what is under way for its servers.
    pub(super) fn show(&self, key: &Key, mut setup: McpSetup) -> McpSetup {
        let table = self.table.lock();
        for server in &mut setup.servers {
            let of = Of::new(key, server.name.clone());
            match table.get(&of) {
                Some(Slot::Open(open)) => {
                    server.sign_in = Some(match open.step {
                        Step::Starting => McpSignIn::Starting,
                        Step::Waiting => McpSignIn::Waiting {
                            url: open.url.clone(),
                        },
                        Step::Checking => McpSignIn::Checking,
                    });
                }
                Some(Slot::Ended(why)) => server.sign_in_error = Some(why.clone()),
                None => {}
            }
        }
        setup
    }

    #[cfg(test)]
    pub(super) fn open_with(&self, browser: Browser) {
        *self.browser.lock() = browser;
    }
}

impl Of {
    fn new(key: &Key, server: String) -> Self {
        Self {
            host: key.host.clone(),
            backend: key.backend.clone(),
            server,
        }
    }
}

/// One sign-in, for what runs for it.
struct Flow<R: Runtime> {
    app: AppHandle<R>,
    drafts: Arc<Drafts>,
    of: Of,
    id: u64,
    target: Target,
    cancel: CancelToken,
}

impl<R: Runtime> Clone for Flow<R> {
    fn clone(&self) -> Self {
        Self {
            app: self.app.clone(),
            drafts: Arc::clone(&self.drafts),
            of: self.of.clone(),
            id: self.id,
            target: self.target.clone(),
            cancel: self.cancel.clone(),
        }
    }
}

/// Every window: another one can have the same list open.
fn tell<R: Runtime>(app: &AppHandle<R>, of: &Of) {
    let changed = McpSignInChanged {
        id: of.host.clone(),
        backend: of.backend.clone(),
    };
    let _ = app.emit(SIGN_IN_CHANGED, changed);
}

impl<R: Runtime> Flow<R> {
    fn signs(&self) -> &SignIns {
        &self.drafts.signs
    }

    fn tell(&self) {
        tell(&self.app, &self.of);
    }

    fn end(&self, error: Option<String>) {
        self.signs().end(&self.of, self.id, error);
        self.tell();
    }

    fn call<T: serde::de::DeserializeOwned, A: Serialize>(
        &self,
        limit: Duration,
        cmd: &str,
        args: &A,
    ) -> Result<T, ControlError> {
        let changed = |e: AppError| ControlError::new(ControlErrorCode::Unavailable, e.to_string());
        let now = self.target.unchanged(&self.app).map_err(changed)?;
        now.call_typed(limit, cmd, Some(args))
    }

    /// Nobody waits for it here. Best effort.
    fn give_up(&self, attempt: &str) {
        let args = McpAuthCancelArgs {
            attempt: attempt.to_string(),
        };
        let _ = self.call::<serde_json::Value, _>(MCP_AUTH_CANCEL, "mcp.auth.cancel", &args);
    }

    fn ask_start(&self, args: &McpAuthStartArgs) -> Result<McpAuthStartReply, ControlError> {
        self.call(MCP_AUTH, "mcp.auth.start", args)
    }

    /// Asks the person whether the sign-in the server works with may go.
    fn may_lose_it(&self) -> Result<bool, String> {
        let confirm = Arc::clone(&self.app.state::<ConfirmPort>().0);
        let (_, backend) = agent_of(&self.app, &self.of.backend).map_err(|e| e.to_string())?;
        let host = &self.target.host;
        let yes = secret_confirm::sign_in_again(
            &*confirm,
            (&host.name, &host.address),
            backend.ops().label(),
            &self.of.server,
        );
        Ok(yes && !self.cancel.is_cancelled())
    }

    /// From the click to the page in the browser. `Err`: it did not get there.
    fn start(&self) -> Result<(), String> {
        // an agent that is told where its page comes back to needs the port first
        let free = Loopback::free();
        let mut args = McpAuthStartArgs {
            backend: self.of.backend.clone(),
            server: self.of.server.clone(),
            port: free.as_ref().and_then(Loopback::port),
            again: false,
        };
        let mut started = self.ask_start(&args);
        if matches!(&started, Err(e) if e.code == ControlErrorCode::Conflict) {
            if !self.may_lose_it()? {
                self.end(None);
                return Ok(());
            }
            args.again = true;
            started = self.ask_start(&args);
            // it may be gone also when none began: that it works is not known any more
            let state = match &started {
                Ok(_) => McpServerState::NeedsAuth,
                Err(_) => McpServerState::Unknown,
            };
            let server = (&*self.of.host, &*self.of.backend, &*self.of.server);
            self.drafts.set_state(server, state);
        }
        let started = started.map_err(|e| said(e, false))?;
        let url = started.url.expose();
        let says = &started.redirect;
        let redirect = Redirect::of(url)
            .filter(|r| (&r.host, r.port, &r.path) == (&says.host, says.port, &says.path));
        let Some(redirect) = redirect else {
            self.give_up(&started.attempt);
            return Err(Failure::NotLoopback.text().into());
        };
        let free = free.filter(|l| l.is_on(&redirect));
        let listener = free.or_else(|| Loopback::on(&redirect).ok());
        let waits = Arc::new(Waits {
            attempt: started.attempt,
            redirect,
            until: Instant::now() + Duration::from_secs(started.expires).min(LONGEST),
        });
        let by_hand = listener.is_none().then(|| url.to_string());
        let waiting = self.signs().with(&self.of, self.id, |open| {
            open.step = Step::Waiting;
            open.url = by_hand;
            open.waits = Some(Arc::clone(&waits));
        });
        if waiting.is_none() {
            self.give_up(&waits.attempt);
            return Ok(());
        }
        let flow = self.clone();
        let (listener, of_it) = (listener.unwrap_or_default(), Arc::clone(&waits));
        let spawned = self
            .signs()
            .spawner
            .spawn("mcp-sign-in", move |_| flow.wait(listener, &of_it));
        if spawned.is_err() {
            self.give_up(&waits.attempt);
            return Err("the sign-in could not start".into());
        }
        let browser = Arc::clone(&*self.signs().browser.lock());
        // why it did not open can have the address in it
        if browser(url).is_err() {
            let by_hand = Some(url.to_string());
            self.signs()
                .with(&self.of, self.id, |open| open.url = by_hand);
        }
        self.tell();
        Ok(())
    }

    /// Until it is over, however it ends.
    fn wait(&self, listener: Loopback, waits: &Waits) {
        let take = |address: &str| self.answer(waits, address).is_ok();
        match listener.serve(&waits.redirect, &self.cancel, waits.until, take) {
            End::Answered => {}
            End::Late => {
                let idle = |open: &mut Open| !matches!(open.step, Step::Checking);
                // an answer that is with the server says how it ends
                if self.signs().with(&self.of, self.id, idle) == Some(true) {
                    self.end(Some(Failure::Over.text().into()));
                }
            }
            // the feature stops, and does not wait for a server: that ends it in time
            End::Cancelled if self.signs().spawner.token().is_cancelled() => {}
            // nothing there for one whose pasted address was taken
            End::Cancelled => self.give_up(&waits.attempt),
        }
    }

    /// Hands `address` on. `Err`: it was not taken, and the sign-in waits on.
    fn answer(&self, waits: &Waits, address: &str) -> Result<(), String> {
        let mine = self.signs().with(&self.of, self.id, |open| {
            let waiting = matches!(open.step, Step::Waiting);
            if waiting {
                open.step = Step::Checking;
            }
            waiting
        });
        match mine {
            None => return Ok(()),
            Some(false) => return Err(Failure::Busy.text().into()),
            Some(true) => self.tell(),
        }
        let args = McpAuthFinishArgs {
            attempt: waits.attempt.clone(),
            callback: SecretWire::new(address),
        };
        let done = self.call::<McpAuthFinishReply, _>(MCP_AUTH, "mcp.auth.finish", &args);
        match done {
            Ok(reply) => {
                log::info!(target: "server", "signed in to an mcp server of a server");
                let server = (&*self.of.host, &*self.of.backend, &*self.of.server);
                self.drafts.set_state(server, reply.state);
                self.end(None);
                Ok(())
            }
            Err(e) => {
                let another = [ControlErrorCode::InvalidArgs, ControlErrorCode::Conflict];
                let goes_on = another.contains(&e.code) && Instant::now() < waits.until;
                let why = said(e, false);
                if !goes_on {
                    self.end(Some(why));
                    return Ok(());
                }
                self.signs()
                    .with(&self.of, self.id, |open| open.step = Step::Waiting);
                self.tell();
                Err(why)
            }
        }
    }
}

/// Starts a sign-in and opens its page. One that is there already goes on, and nothing else is done.
#[tauri::command]
pub async fn server_mcp_sign_in<R: Runtime>(
    id: String,
    backend: String,
    server: String,
    webview: Webview<R>,
    app: AppHandle<R>,
) -> Result<McpSetup, AppError> {
    let key = key_of(&webview, id, backend);
    blocking(move || {
        let drafts = drafts_of(&app)?;
        let target = drafts.target(&key)?.ok_or_else(gone)?;
        let of = Of::new(&key, server);
        if let Some((id, cancel)) = drafts.signs.begin(&of, &key.window, &target) {
            let flow = Flow {
                app: app.clone(),
                drafts: Arc::clone(&drafts),
                of,
                id,
                target,
                cancel,
            };
            flow.tell();
            if let Err(why) = flow.start() {
                flow.end(Some(why));
            }
        }
        drafts.view(&key)
    })
    .await
}

/// Takes `address`, where the browser ended, when it could not be caught. An error is about the address,
/// and the sign-in waits on.
#[tauri::command]
pub async fn server_mcp_sign_in_answer<R: Runtime>(
    id: String,
    backend: String,
    server: String,
    address: String,
    webview: Webview<R>,
    app: AppHandle<R>,
) -> Result<McpSetup, AppError> {
    let key = key_of(&webview, id, backend);
    blocking(move || {
        let drafts = drafts_of(&app)?;
        let of = Of::new(&key, server);
        let flow = match drafts.signs.table.lock().get(&of) {
            Some(Slot::Open(open)) => open.waits.clone().map(|waits| {
                let flow = Flow {
                    app: app.clone(),
                    drafts: Arc::clone(&drafts),
                    of: of.clone(),
                    id: open.id,
                    target: open.target.clone(),
                    cancel: open.cancel.clone(),
                };
                (flow, waits)
            }),
            _ => None,
        };
        let refused = |why: &str| AppError::Refused(why.to_string());
        let (flow, waits) = flow.ok_or_else(|| refused(Failure::Over.text()))?;
        let address = address.trim();
        if !is_answer(&waits.redirect, address) {
            return Err(refused(Failure::OtherAddress.text()));
        }
        flow.answer(&waits, address).map_err(|why| refused(&why))?;
        drafts.view(&key)
    })
    .await
}

/// Ends one. The server is told later: nobody waits for that.
#[tauri::command]
pub async fn server_mcp_sign_in_cancel<R: Runtime>(
    id: String,
    backend: String,
    server: String,
    webview: Webview<R>,
    app: AppHandle<R>,
) -> Result<McpSetup, AppError> {
    let key = key_of(&webview, id, backend);
    let drafts = drafts_of(&app)?;
    let gives_up = Of::new(&key, server);
    drafts.signs.cancel_where(|of, _| *of == gives_up);
    tell(&app, &gives_up);
    drafts.view(&key)
}

#[cfg(all(test, unix))]
#[path = "mcp_signin_tests.rs"]
mod tests;
