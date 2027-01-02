//! "MCP servers" of a server's setup (ADR 2026-12-31 "Give a server the desktop's MCP servers", section
//! 5): the MCP servers this computer's own agent program has are read through it, the values it hides
//! are typed once in the secret-entry window, and the chosen ones go to the paired server in one
//! `mcp.set` (`control::mcp`), in place of those it had.
//!
//! What was read and typed is a [`Draft`], in memory here and nowhere else: one for each window, server
//! and agent while its step is open. The page sees names, hosts and states, never a value, an argument
//! or the path of an address. The page also runs community plugins, so a send asks the person in a
//! native dialog first.

use super::commands::Target;
use super::connections::app_sessions;
use super::control::{MCP_LIST, MCP_SET};
use super::mcp_signin::{McpSignIn, SignIns};
use super::secret_send::said;
use crate::agent::backend::{with_ctx, Backend};
use crate::agent::mcp_auth::may_be_plain;
use crate::agent::mcp_menu::Switches;
use crate::agent::mcp_servers::{check_value, McpTransport, ReadServer, SecretRef, SentValue};
use crate::agent::session::AgentSessions;
use crate::commands::blocking;
use crate::commands::confirm::ConfirmPort;
use crate::control::mcp::{
    McpListArgs, McpListReply, McpListedServer, McpServerState, McpSetArgs, McpValue,
};
use crate::control::protocol::SecretWire;
use crate::error::AppError;
use crate::features::{host_list, Host, TauriHost};
use crate::secret_confirm;
use crate::secret_entry::{Prefill, Purpose, Request};
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use tauri::{AppHandle, Manager, Runtime, Webview};

/// A value the agent's program does not say, which the person types.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct McpAsk {
    pub name: SecretRef,
    pub label: String,
    /// It was typed here, or the server has it from before.
    pub known: bool,
    /// Its program says it in a way that can be read wrong: the person looks at what was read.
    pub check: bool,
}

/// How a server of the list does on the paired server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct McpThere {
    pub state: McpServerState,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct McpSetupServer {
    pub name: String,
    /// Its host, or its command.
    pub target: String,
    /// Is it on this computer? One that is not goes with the next send.
    pub here: bool,
    /// Is it on, on this computer?
    pub enabled: bool,
    /// Why it cannot be sent.
    pub reason: Option<String>,
    pub asks: Vec<McpAsk>,
    /// `None`: the server does not have it.
    pub there: Option<McpThere>,
    /// `None`: there is no sign-in to make.
    pub sign_in: Option<McpSignIn>,
    /// Why the last one came to nothing.
    pub sign_in_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct McpSetup {
    pub servers: Vec<McpSetupServer>,
    /// Can the server be asked how each does?
    pub can_check: bool,
    /// The list the server has cannot be read.
    pub damaged: bool,
    /// Why this computer's own servers could not be read: only those of the server are in the list.
    pub unread: Option<String>,
    /// Why the server could not say how each does.
    pub unchecked: Option<String>,
    /// Higher in one that is newer: two that were asked for can arrive in the other order.
    pub revision: u32,
}

/// Of this process, so that it goes on when the feature starts again.
static REVISIONS: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct Key {
    pub(super) window: String,
    pub(super) host: String,
    pub(super) backend: String,
}

struct Draft {
    /// Which opening of the step it is of: what was begun for an older one finds it gone.
    serial: u64,
    /// The server as it was when the step was opened: nothing goes to another one.
    target: Option<Target>,
    /// Each with the names its program hid. What is typed for them joins the other values.
    here: Vec<(ReadServer, Vec<SecretRef>)>,
    /// Why there is nothing in `here`.
    unread: Option<String>,
    there: McpListReply,
    sending: bool,
}

/// The answer to anything about a step that was closed, or opened again since.
pub(super) fn gone() -> AppError {
    AppError::Refused("This list was closed. Nothing was sent.".into())
}

pub(super) struct Drafts {
    open: Mutex<HashMap<Key, Draft>>,
    serials: AtomicU64,
    /// One read of an agent's program at a time: a step that is opened again and again starts no
    /// second row of its processes.
    reading: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    pub(super) signs: SignIns,
}

impl Drafts {
    pub(super) fn new(signs: SignIns) -> Self {
        Self {
            open: Mutex::default(),
            serials: Default::default(),
            reading: Mutex::default(),
            signs,
        }
    }

    fn begin(&self, key: &Key) -> u64 {
        let serial = self.serials.fetch_add(1, Ordering::SeqCst);
        let draft = Draft {
            serial,
            target: None,
            here: Vec::new(),
            unread: None,
            there: McpListReply::default(),
            sending: false,
        };
        self.open.lock().insert(key.clone(), draft);
        serial
    }

    /// The draft of `key`, if it is the one of `serial` (any, when `None`).
    fn with<T>(
        &self,
        key: &Key,
        serial: Option<u64>,
        work: impl FnOnce(&mut Draft) -> T,
    ) -> Result<T, AppError> {
        let mut open = self.open.lock();
        let draft = open.get_mut(key);
        let draft = draft.filter(|d| serial.is_none_or(|s| s == d.serial));
        draft.map(work).ok_or_else(gone)
    }

    /// What the page shows of it once `work` was done, with the sign-ins that are under way.
    fn show(
        &self,
        key: &Key,
        serial: Option<u64>,
        work: impl FnOnce(&mut Draft),
    ) -> Result<McpSetup, AppError> {
        self.signs.show(key, || {
            self.with(key, serial, |draft| {
                work(draft);
                draft.view()
            })
        })
    }

    pub(super) fn view(&self, key: &Key) -> Result<McpSetup, AppError> {
        self.show(key, None, |_| ())
    }

    /// The server the step was opened for. `None`: it is being read.
    pub(super) fn target(&self, key: &Key) -> Result<Option<Target>, AppError> {
        self.with(key, None, |draft| draft.target.clone())
    }

    /// `agent::mcp_auth::may_be_plain`, as far as this computer knows the address of `name` itself: the
    /// server on the other side is not believed about it.
    pub(super) fn may_be_plain(&self, key: &Key, name: &str) -> bool {
        let of_it = |draft: &mut Draft| {
            let there = draft.there.servers.iter().find(|l| l.name == name)?;
            let here = draft.here.iter().map(|(s, _)| &s.def);
            let mut same = here.filter(|d| d.name == name && d.target() == there.target);
            Some(may_be_plain(same.next()?.address.as_deref()))
        };
        self.with(key, None, of_it)
            .is_ok_and(|plain| plain == Some(true))
    }

    /// `(host, backend, server)` is in `state` now, wherever it is shown.
    pub(super) fn set_state(
        &self,
        (host, backend, server): (&str, &str, &str),
        state: McpServerState,
    ) {
        let mut open = self.open.lock();
        let of_it = open
            .iter_mut()
            .filter(|(key, _)| key.host == host && key.backend == backend);
        for (_, draft) in of_it {
            let listed = draft.there.servers.iter_mut();
            for listed in listed.filter(|l| l.name == server) {
                listed.state = state;
                listed.reason = None;
            }
        }
    }

    fn turn(&self, backend: &str) -> Arc<Mutex<()>> {
        let mut reading = self.reading.lock();
        Arc::clone(reading.entry(backend.to_string()).or_default())
    }

    /// The feature stops: whatever was typed is forgotten.
    pub(super) fn clear(&self) {
        self.open.lock().clear();
        self.signs.clear();
    }

    /// Forgets what the steps of `window` hold, or those of one server. A sign-in goes on without its
    /// step, and not without its window.
    pub(super) fn close(&self, window: &str, host: Option<&str>) {
        let of_it = |key: &Key| key.window == window && host.is_none_or(|h| h == key.host);
        self.open.lock().retain(|key, _| !of_it(key));
        match host {
            Some(host) => self.signs.forget(host),
            None => self.signs.close_window(window),
        }
    }
}

/// What to do about the sign-in of a server of the list. Whether one that works has a sign-in is the
/// server's to say: it has the definition and the values.
fn sign_in_of(listed: &McpListedServer) -> Option<McpSignIn> {
    match listed.state {
        _ if listed.transport == McpTransport::Stdio => None,
        McpServerState::NeedsAuth => Some(McpSignIn::Offer),
        McpServerState::Connected if listed.sign_in => Some(McpSignIn::Again),
        _ => None,
    }
}

impl Draft {
    /// What the server has for `server`, while it goes to the same place as here.
    fn kept(&self, server: &ReadServer) -> &[SecretRef] {
        let same = |l: &&McpListedServer| {
            (&l.name, l.transport, &l.target)
                == (&server.def.name, server.def.transport, &server.def.target())
        };
        self.there
            .servers
            .iter()
            .find(same)
            .map_or(&[], |l| l.stored.as_slice())
    }

    fn view(&self) -> McpSetup {
        let listed = |name: &str| self.there.servers.iter().find(|l| l.name == name);
        let there = |listed: &McpListedServer| McpThere {
            state: listed.state,
            reason: listed.reason.clone(),
        };
        let here = self.here.iter().map(|(server, hidden)| {
            let (hides, kept) = (server.hidden(), self.kept(server));
            let asks = hidden.iter().map(|name| McpAsk {
                name: name.clone(),
                label: name.label().to_string(),
                known: !hides.contains(name) || kept.contains(name),
                check: server.guesses.0.contains_key(name.as_str()),
            });
            McpSetupServer {
                name: server.def.name.clone(),
                target: server.def.target(),
                here: true,
                enabled: server.def.enabled,
                reason: server.not_sent.clone(),
                asks: asks.collect(),
                there: listed(&server.def.name).map(there),
                sign_in: listed(&server.def.name).and_then(sign_in_of),
                sign_in_error: None,
            }
        });
        let is_here = |name: &str| self.here.iter().any(|(s, _)| s.def.name == name);
        let only_there = self.there.servers.iter().filter(|l| !is_here(&l.name));
        let only_there = only_there.map(|l| McpSetupServer {
            name: l.name.clone(),
            target: l.target.clone(),
            here: false,
            enabled: false,
            reason: None,
            asks: Vec::new(),
            there: Some(there(l)),
            sign_in: sign_in_of(l),
            sign_in_error: None,
        });
        McpSetup {
            servers: here.chain(only_there).collect(),
            can_check: self.there.can_check,
            damaged: self.there.damaged,
            unread: self.unread.clone(),
            unchecked: self.there.error.clone(),
            revision: REVISIONS.fetch_add(1, Ordering::SeqCst),
        }
    }

    /// The servers of `args` that work there and had a header, which is sent again: a sign-in they have
    /// beside it goes with it, if it is another one. Whether it is, only the server could say. One with
    /// `Authorization` of its own has no sign-in.
    fn may_lose_sign_in(&self, args: &McpSetArgs) -> Vec<String> {
        let has_header = |listed: &McpListedServer, name: &SecretRef| {
            name.of_header().is_some() && listed.stored.contains(name)
        };
        let own_key = |name: &SecretRef| {
            let header = name.of_header();
            header.is_some_and(|h| h.eq_ignore_ascii_case("Authorization"))
        };
        let again = self.there.servers.iter().filter(|listed| {
            let mut sent = args.values.iter().filter(|v| v.server == listed.name);
            listed.state == McpServerState::Connected
                && !listed.stored.iter().any(own_key)
                && sent.any(|v| has_header(listed, &v.name))
        });
        again.map(|listed| listed.name.clone()).collect()
    }

    /// The call for the servers `names`, with every value there is for them.
    fn call(&self, backend: &str, names: &[String]) -> Result<McpSetArgs, String> {
        let mut args = McpSetArgs {
            backend: backend.to_string(),
            servers: Vec::new(),
            values: Vec::new(),
        };
        for name in names {
            let server = self.here.iter().find(|(s, _)| &s.def.name == name);
            let (server, _) = server.ok_or_else(|| format!("{name}: it is not in the list"))?;
            if let Some(why) = &server.not_sent {
                return Err(format!("{name}: {why}"));
            }
            let kept = self.kept(server);
            if let Some(missing) = server.hidden().iter().find(|v| !kept.contains(v)) {
                return Err(format!("{name}: enter {}", missing.label()));
            }
            args.servers.push(server.def.clone());
            args.values
                .extend(server.values().map(|(value, text)| McpValue {
                    server: name.clone(),
                    name: value.clone(),
                    value: SecretWire::new(text),
                }));
        }
        Ok(args)
    }
}

pub(super) fn drafts_of<R: Runtime>(app: &AppHandle<R>) -> Result<Arc<Drafts>, AppError> {
    crate::features::state_of::<R, Drafts>(app, "server")
        .ok_or_else(|| AppError::Refused("the server feature is not running".into()))
}

pub(super) fn agent_of<R: Runtime>(
    app: &AppHandle<R>,
    id: &str,
) -> Result<(Arc<AgentSessions>, Arc<Backend>), AppError> {
    let sessions = app_sessions(app)
        .ok_or_else(|| AppError::Refused("The agent is off on this computer".into()))?;
    let backend = sessions.backend_for(Some(id)).map_err(AppError::from)?;
    Ok((sessions, backend))
}

/// The MCP servers of this computer's `backend`, each on or off as the menu of its chats says.
/// Blocking, and slow: the program is asked about each.
fn definitions<R: Runtime>(
    app: &AppHandle<R>,
    window: &str,
    backend: &str,
) -> Result<Vec<ReadServer>, AppError> {
    let (sessions, backend) = agent_of(app, backend)?;
    let host = TauriHost::for_workspace(app);
    let root = host
        .workspace_root(window)
        .ok_or_else(|| AppError::Refused("Open a vault first".into()))?;
    let probe = sessions.probe();
    let read = with_ctx(&host, &sessions, &backend, window, &root, |ctx| {
        backend.ops().mcp_definitions(ctx, &*probe)
    });
    let read = read.ok_or_else(|| AppError::Refused("Not installed on this computer".into()))?;
    let mut read = read.map_err(AppError::Refused)?;
    if let Some(spec) = backend.ops().mcp_switches() {
        let switches = Switches::new(&spec, host_list(&host, window, spec.setting));
        for server in &mut read {
            server.def.enabled &= switches.on(&server.def.name);
        }
    }
    for server in &mut read {
        server.check_values(backend.mcp());
    }
    Ok(read)
}

/// The list the server has, and how each does. `refresh`: its agent is asked now.
fn list<R: Runtime>(
    app: &AppHandle<R>,
    target: &Target,
    backend: &str,
    refresh: bool,
) -> Result<McpListReply, AppError> {
    let args = McpListArgs {
        backend: backend.to_string(),
        refresh,
    };
    let now = target.unchanged(app)?;
    let reply = now.call_typed::<McpListReply, _>(MCP_LIST, "mcp.list", Some(&args));
    reply.map_err(|e| AppError::Refused(said(e, false)))
}

fn read<R: Runtime>(app: &AppHandle<R>, key: &Key, serial: u64) -> Result<McpSetup, AppError> {
    let drafts = drafts_of(app)?;
    let target = Target::of(app, &key.host)?;
    // first, as it is quick: a server that is away or too old makes the rest useless
    let there = list(app, &target, &key.backend, false)?;
    let turn = drafts.turn(&key.backend);
    let _one = turn.lock();
    drafts.with(key, Some(serial), |draft| {
        draft.target = Some(target);
        draft.there = there;
    })?;
    // the list of the server stands without it: it can still be looked at and taken away
    let (here, unread) = match definitions(app, &key.window, &key.backend) {
        Ok(here) => (here, None),
        Err(why) => (Vec::new(), Some(why.to_string())),
    };
    drafts.show(key, Some(serial), |draft| {
        draft.unread = unread;
        let with_hidden = |server: ReadServer| {
            let hidden = server.hidden();
            (server, hidden)
        };
        draft.here = here.into_iter().map(with_hidden).collect();
    })
}

pub(super) fn key_of<R: Runtime>(webview: &Webview<R>, host: String, backend: String) -> Key {
    Key {
        window: webview.label().to_string(),
        host,
        backend,
    }
}

/// Opens the list of `backend` for the server `id`: what this computer has, and what the server has.
#[tauri::command]
pub async fn server_mcp_read<R: Runtime>(
    id: String,
    backend: String,
    webview: Webview<R>,
    app: AppHandle<R>,
) -> Result<McpSetup, AppError> {
    let key = key_of(&webview, id, backend);
    // at once: a close that comes while it reads finds something to close
    let serial = drafts_of(&app)?.begin(&key);
    blocking(move || read(&app, &key, serial)).await
}

/// The open list as it is now: a value was typed.
#[tauri::command]
pub async fn server_mcp_view<R: Runtime>(
    id: String,
    backend: String,
    webview: Webview<R>,
    app: AppHandle<R>,
) -> Result<McpSetup, AppError> {
    drafts_of(&app)?.view(&key_of(&webview, id, backend))
}

/// Asks the server how each does now: its agent may start them for it.
#[tauri::command]
pub async fn server_mcp_check<R: Runtime>(
    id: String,
    backend: String,
    webview: Webview<R>,
    app: AppHandle<R>,
) -> Result<McpSetup, AppError> {
    let key = key_of(&webview, id, backend);
    blocking(move || {
        let drafts = drafts_of(&app)?;
        let (serial, target) = drafts.with(&key, None, |d| (d.serial, d.target.clone()))?;
        let there = list(&app, &target.ok_or_else(gone)?, &key.backend, true)?;
        drafts.show(&key, Some(serial), |draft| draft.there = there)
    })
    .await
}

/// The secret-entry window for one value: what it is called there, what is done with it, and what
/// Writer holds for it already.
type Asked = (String, Purpose, Option<Prefill>);

/// What to know of the arguments: how the guess was made, and how a list is typed.
fn note_of(name: &SecretRef, guess: Option<&str>) -> Option<String> {
    const FORM: &str = r#"["-y", "two words"]"#;
    if *name != SecretRef::args() {
        return None;
    }
    let guess = guess.and_then(|g| serde_json::from_str::<Vec<String>>(g).ok());
    Some(match guess {
        Some(args) => format!(
            "Read as {} arguments, one at each space. Change them if one has a space in it, as a list: {FORM}",
            args.len()
        ),
        None => format!("As a list: {FORM}"),
    })
}

/// What the secret-entry window does with a value for `name` of `server`, and what it calls it: it is
/// kept in the draft until the person sends the list.
fn value_for<R: Runtime>(
    app: &AppHandle<R>,
    key: Key,
    server: String,
    name: String,
) -> Result<Asked, AppError> {
    let name = SecretRef::try_from(name).map_err(AppError::Refused)?;
    let asked = drafts_of(app)?.with(&key, None, |draft| {
        let of_it = |(s, hidden): &&(ReadServer, Vec<SecretRef>)| {
            s.def.name == server && hidden.contains(&name)
        };
        let (of, _) = draft.here.iter().find(of_it)?;
        let known = !of.hidden().contains(&name) || draft.kept(of).contains(&name);
        // once it is known, the guess is not what is there any more
        let guess = of.guesses.0.get(name.as_str()).filter(|_| !known).cloned();
        Some((draft.serial, draft.target.clone()?, known, guess))
    })?;
    let (serial, target, replaces, guess) =
        asked.ok_or_else(|| AppError::Refused(format!("{server} does not ask for it")))?;
    let title = format!("{server}: {}", name.label());
    let note = note_of(&name, guess.as_deref());
    let app = app.clone();
    let put = Arc::new(move |_: &str, value: &str| -> Result<(), String> {
        let words = |e: AppError| e.to_string();
        let (_, backend) = agent_of(&app, &key.backend).map_err(words)?;
        let sent = SentValue {
            server: &server,
            name: &name,
            value,
        };
        check_value(&sent, backend.mcp())?;
        let keep = |draft: &mut Draft| {
            let of = draft.here.iter_mut().find(|(s, _)| s.def.name == server);
            if let Some((of, _)) = of {
                of.type_in(&name, value);
            }
        };
        let drafts = drafts_of(&app).map_err(words)?;
        drafts.with(&key, Some(serial), keep).map_err(words)
    });
    let purpose = Purpose::Held {
        server: target.host.name,
        address: target.host.address,
        replaces,
        note,
        put,
    };
    Ok((title, purpose, guess.map(Prefill::new)))
}

/// Opens the secret-entry window for the value `name` of `server`. It is typed there; this command
/// takes and returns none.
#[tauri::command]
pub async fn server_mcp_enter<R: Runtime>(
    id: String,
    backend: String,
    server: String,
    name: String,
    webview: Webview<R>,
    app: AppHandle<R>,
) -> Result<(), AppError> {
    let key = key_of(&webview, id, backend);
    let opener = webview.label().to_string();
    blocking(move || {
        let (title, purpose, prefill) = value_for(&app, key, server, name)?;
        crate::commands::secret_entry::open(
            &app,
            Request {
                name: Some(title),
                suggested: None,
                purpose,
                done: crate::commands::secret_entry::tell_opener(app.clone(), opener.clone()),
                opener,
                prefill,
            },
        )
    })
    .await
}

fn send<R: Runtime>(
    app: &AppHandle<R>,
    drafts: &Drafts,
    key: &Key,
    names: &[String],
) -> Result<Option<McpSetup>, AppError> {
    let begun = drafts.with(key, None, |draft| {
        if draft.sending {
            return Err("It is being sent already".to_string());
        }
        let target = draft.target.clone().ok_or("The list is not read yet")?;
        let args = draft.call(&key.backend, names)?;
        draft.sending = true;
        let had = draft.there.servers.iter().map(|l| l.name.clone());
        let had = (had.collect::<Vec<_>>(), draft.may_lose_sign_in(&args));
        Ok((draft.serial, target, args, had))
    })?;
    let (serial, target, args, had) = begun.map_err(AppError::Refused)?;
    let sent = deliver(app, drafts, (key, serial), &target, &args, &had);
    // gone when the step was closed meanwhile, and nothing is pending then
    let _ = drafts.with(key, Some(serial), |draft| draft.sending = false);
    sent
}

/// Asks the person, then sends `args`. `had`: the servers that are there, and those of them that may lose
/// their sign-in ([`Draft::may_lose_sign_in`]).
fn deliver<R: Runtime>(
    app: &AppHandle<R>,
    drafts: &Drafts,
    (key, serial): (&Key, u64),
    target: &Target,
    args: &McpSetArgs,
    (had, again): &(Vec<String>, Vec<String>),
) -> Result<Option<McpSetup>, AppError> {
    let confirm = Arc::clone(&app.state::<ConfirmPort>().0);
    let to = (target.host.name.as_str(), target.host.address.as_str());
    let (_, backend) = agent_of(app, &key.backend)?;
    let names: Vec<&str> = args.servers.iter().map(|d| d.name.as_str()).collect();
    let had: Vec<&str> = had.iter().map(String::as_str).collect();
    let keeps_by_value = backend.mcp().sign_in_has_values();
    let again = again.iter().filter(|_| keeps_by_value);
    let again: Vec<&str> = again.map(String::as_str).collect();
    let goes = (names.as_slice(), args.values.len());
    let label = backend.ops().label();
    if !secret_confirm::send_mcp_servers(&*confirm, to, label, goes, (&had, &again)) {
        return Ok(None);
    }
    // the step was closed while the person was asked: that is a no
    drafts.with(key, Some(serial), |_| ())?;
    let now = target.unchanged(app)?;
    let reply = now.call_typed::<McpListReply, _>(MCP_SET, "mcp.set", Some(args));
    let reply = reply.map_err(|e| AppError::Refused(said(e, true)))?;
    log::info!(target: "server", "mcp servers sent (servers={}, values={})", goes.0.len(), goes.1);
    drafts.signs.replaced(&key.host, &key.backend);
    drafts
        .show(key, Some(serial), |draft| {
            draft.there = reply;
            // "Kept until you press Send": what was typed is on the server now
            for (server, hidden) in &mut draft.here {
                hidden.iter().for_each(|name| server.forget(name));
            }
        })
        .map(Some)
}

/// Sends the servers `servers` of the list, in place of those the server has. `null`: the person said
/// no in the native dialog, and nothing was sent.
#[tauri::command]
pub async fn server_mcp_send<R: Runtime>(
    id: String,
    backend: String,
    servers: Vec<String>,
    webview: Webview<R>,
    app: AppHandle<R>,
) -> Result<Option<McpSetup>, AppError> {
    let key = key_of(&webview, id, backend);
    blocking(move || {
        let drafts = drafts_of(&app)?;
        send(&app, &drafts, &key, &servers)
    })
    .await
}

/// The step is closed: what it read and what was typed is forgotten.
#[tauri::command]
pub async fn server_mcp_close<R: Runtime>(
    id: String,
    webview: Webview<R>,
    app: AppHandle<R>,
) -> Result<(), AppError> {
    drafts_of(&app)?.close(webview.label(), Some(&id));
    Ok(())
}

#[cfg(test)]
#[path = "mcp_setup_tests.rs"]
pub(super) mod tests;
