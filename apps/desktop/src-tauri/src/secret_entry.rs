//! The separate secret-entry window (ADR 2026-12-02, addendum 3, point 4). A secret's value is
//! typed in a small Writer window of its own, never in the main window: the main webview also runs
//! community plugins, which could read a field there or hook the call. The entry window loads only
//! Writer's own code (`secret-entry.html`, a test pins that its imports never reach the plugin
//! host), and its commands are the plugin `secret-entry` that only its capability grants.
//!
//! This module is the Tauri-free core: what a window was opened for ([`Request`]), what it may
//! show ([`Info`], never a value), and the one submit that writes the value to the keyring through
//! the native confirmation ([`Entries::submit`]). The value goes from the window to the store and
//! nowhere else: not an event, not the opener, not a log. What the opener learns is a name and
//! whether a value was replaced ([`Saved`]). The window is looked up by its own label, so a request
//! can be answered only from the window it was opened for.
//!
//! The same window exports secrets to an encrypted file and imports one ([`transfer`], ADR
//! 2026-12-31): the password is typed here, and the names, the file and what an import would do are
//! shown here only. For a paired server ([`Receiver`]) it sends the chosen secrets, or those of a
//! file, in the same steps.

mod transfer;

pub use transfer::{Destination, FileDialogs, Sealed};

use crate::plugin_secrets::PluginSecrets;
use crate::secret_confirm::{self, Confirm};
use crate::secret_consumers::Consumer;
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::Arc;

/// Every entry window's label starts with this; the capability's window pattern is
/// `secret-entry-*`.
pub const LABEL_PREFIX: &str = "secret-entry-";

/// The page the window loads (its own entry point, `secret-entry.html`).
pub const PAGE: &str = "secret-entry.html";

/// The event the opener hears when something was stored: the name and a flag of a value ([`Saved`]), or
/// the names of an import (`ImportPlan`). Never a value.
pub const DONE_EVENT: &str = "secret-entry:done";

/// The event the opener hears when a save failed after its window was cancelled: nobody else is
/// left to show why.
pub const FAILED_EVENT: &str = "secret-entry:failed";

/// Sends a secret `(name, value)` to the server it is for.
pub type Put = Arc<dyn Fn(&str, &str) -> Result<(), String> + Send + Sync>;

/// What storing the value means.
#[derive(Clone)]
pub enum Purpose {
    /// Settings > Secrets: the user's own secret. Nothing is granted by it; a replaced secret keeps
    /// its grants.
    Settings,
    /// A chat's card or composer: stored and granted to the agent for `project` (a canonical path)
    /// only, after the native confirmation. `None` is the user's own form (the New skill form):
    /// every project.
    Agent { project: Option<String> },
    /// A built-in feature's own declared secret (Settings > Features, the Git token): stored under
    /// the request's name (the key) for that feature, and granted to nobody else.
    Feature { id: String },
    /// Settings > Server > Secrets: the value goes to the paired server `server` (its name) at
    /// `address` and is stored there, never in this computer's keychain. `put` is bound to that
    /// address and its certificate when the window opens. `replaces`: the server has a value.
    Server {
        server: String,
        address: String,
        replaces: bool,
        put: Put,
    },
    /// Settings > Server > "MCP servers…": a value that goes to the paired server with the list it is
    /// of, when the person sends that. Until then `put` keeps it in memory.
    Held {
        server: String,
        address: String,
        replaces: bool,
        /// What the person should know of its form, or of the value Writer holds for it. Never a part
        /// of a value.
        note: Option<String>,
        put: Put,
    },
    /// Settings > Secrets, "Export…": the chosen secrets go to an encrypted file.
    Export,
    /// Settings > Secrets, "Import…": the secrets of such a file come into this computer's keychain.
    Import,
    /// Settings > Server > Secrets, "Send secrets…": the chosen secrets go to a paired server.
    SendTo(Receiver),
    /// Settings > Server > Secrets, "Import file…": the secrets of such a file go to a paired server.
    ImportTo(Receiver),
}

/// The paired server secrets go to. `destination` is bound to `address` and its certificate when the
/// window opens.
#[derive(Clone)]
pub struct Receiver {
    /// Which server it is: one window at a time sends to it.
    pub id: String,
    pub name: String,
    pub address: String,
    pub destination: Arc<dyn Destination + Send + Sync>,
}

/// What a window does, and which form its page shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Task {
    Save,
    Export,
    Import,
    Send,
}

impl Purpose {
    pub fn task(&self) -> Task {
        match self {
            Purpose::Export => Task::Export,
            Purpose::Import | Purpose::ImportTo(_) => Task::Import,
            Purpose::SendTo(_) => Task::Send,
            _ => Task::Save,
        }
    }

    pub fn receiver(&self) -> Option<&Receiver> {
        match self {
            Purpose::SendTo(to) | Purpose::ImportTo(to) => Some(to),
            _ => None,
        }
    }
}

/// A value the window may be opened with (a token found in the composer). Its `Debug` and every
/// other formatting are absent, so no log line can carry it.
pub struct Prefill(String);

impl Prefill {
    pub fn new(value: String) -> Self {
        Self(value)
    }
}

/// What a window was opened for.
pub struct Request {
    /// The name to store under. `None`: the window asks for it (a token pasted into the chat).
    pub name: Option<String>,
    /// A name to offer in the field when none is fixed.
    pub suggested: Option<String>,
    pub purpose: Purpose,
    /// The label of the window that asked: it hears [`Saved`], nobody else.
    pub opener: String,
    pub prefill: Option<Prefill>,
    /// Runs once, after the value is stored.
    pub done: Box<dyn FnOnce(&Saved) + Send>,
}

impl Request {
    /// An export, an import or a send (`purpose`): it asks for no value of one name.
    pub fn transfer(purpose: Purpose, opener: String) -> Self {
        Self {
            name: None,
            suggested: None,
            purpose,
            opener,
            prefill: None,
            done: Box::new(|_| {}),
        }
    }
}

/// What a stored value tells the opener.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Saved {
    pub name: String,
    pub replaced: bool,
}

/// What a save, an export, an import or a send that failed after its window was cancelled tells the
/// opener, never a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Failed {
    pub task: Task,
    /// The secret of a save.
    pub name: Option<String>,
    pub message: String,
}

/// What the window may be told: what is asked, never a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Info {
    pub task: Task,
    /// The names an export or a send can choose from.
    pub names: Vec<String>,
    /// Those of them that are chosen when the window opens.
    pub ticked: Vec<String>,
    /// The fixed name, or `None` when the window asks for it.
    pub name: Option<String>,
    pub suggested: Option<String>,
    /// A value came with the request (it is kept here and never sent back to any page).
    pub has_prefill: bool,
    /// The value is for the agent (in one project, shown as its folder, or in every one).
    pub agent: bool,
    pub folder: Option<String>,
    /// The value is a built-in feature's own secret (the feature's id).
    pub feature: Option<String>,
    /// The value, or what is sent, goes to this server (its name), for the server's agent.
    pub server: Option<String>,
    /// Where that server is: two servers can have the same name.
    pub server_address: Option<String>,
    /// A secret of this name is stored: saving replaces it.
    pub replaces: bool,
    /// The value is kept in memory until the person sends it to that server.
    pub held: bool,
    /// What to know of its form, or of the value that is held. Never a part of a value.
    pub note: Option<String>,
}

/// What a submit needs from the app: the store, the dialog and the agent's consumer.
pub struct Ctx<'a> {
    pub store: &'a PluginSecrets,
    pub confirm: &'a dyn Confirm,
    pub agent: Option<&'a Consumer>,
    /// Stores a feature's declared secret `(id, key, value)`: the one write path of Settings >
    /// Features (`features::secrets`, which refuses a key the manifest does not declare).
    pub feature_set: &'a dyn Fn(&str, &str, &str) -> Result<(), String>,
    /// Tells the opener (its label) of a save that failed after its window was cancelled.
    pub failed: &'a dyn Fn(&str, &Failed),
}

/// A request, and how far it is.
struct Open {
    request: Request,
    /// Other windows that asked for the same server while this one was open: they hear what the opener
    /// does.
    joined: Vec<String>,
    /// Work is under way (a save, a file dialog): its result settles the request, also after a cancel.
    busy: bool,
    /// The window was cancelled or closed during the work.
    cancelled: bool,
    /// The file an import chose, and what the page was shown of it once its password opened it.
    file: Option<Arc<[u8]>>,
    previewed: Option<transfer::Previewed>,
}

impl Open {
    fn new(request: Request) -> Self {
        Self {
            request,
            joined: Vec::new(),
            busy: false,
            cancelled: false,
            file: None,
            previewed: None,
        }
    }

    /// Every window that hears how it ends.
    fn openers(&self) -> Vec<String> {
        let opener = std::iter::once(&self.request.opener);
        opener.chain(&self.joined).cloned().collect()
    }
}

/// The windows that are open and what each was opened for.
#[derive(Default)]
pub struct Entries {
    open: Mutex<HashMap<String, Open>>,
}

/// Ends the request of `label`. A save under way goes on: what it stores cannot be taken back, so
/// the request stays until its result is known and the opener is told.
fn cancel_in(open: &mut HashMap<String, Open>, label: &str) {
    match open.get_mut(label) {
        Some(entry) if entry.busy => entry.cancelled = true,
        _ => {
            open.remove(label);
        }
    }
}

/// The message a window shows when the request is gone (answered, or not its own).
const GONE: &str = "This window is no longer in use";

impl Entries {
    pub fn new_label() -> String {
        format!("{LABEL_PREFIX}{}", uuid::Uuid::new_v4())
    }

    /// Registers `request` for the window `label`. A window the same opener left open is replaced,
    /// so one opener never stacks them: its label is returned for the caller to close.
    pub fn register(&self, label: String, request: Request) -> Vec<String> {
        let mut open = self.open.lock();
        let stale: Vec<String> = open
            .iter()
            .filter(|(_, o)| !o.cancelled && o.request.opener == request.opener)
            .map(|(l, _)| l.clone())
            .collect();
        for l in &stale {
            cancel_in(&mut open, l);
        }
        open.insert(label, Open::new(request));
        stale
    }

    /// Registers `request` for the window `label`, unless its opener has a window open or is opening
    /// one, or anybody has for the same server: then that one's label is returned, and its opener and
    /// this one both hear how it ends. One step, so of two that ask at once one opens it. A window that
    /// was cancelled is not one of them, also while its question is still up: a yes to it sends nothing.
    pub fn open_for(&self, label: String, request: Request) -> Option<String> {
        let server = request.purpose.receiver().map(|to| to.id.clone());
        let mut open = self.open.lock();
        let find = |is_it: &dyn Fn(&Request) -> bool| {
            open.iter()
                .find(|(_, o)| !o.cancelled && is_it(&o.request))
                .map(|(label, _)| label.clone())
        };
        let found = find(&|r| r.opener == request.opener).or_else(|| {
            let of = |r: &Request| r.purpose.receiver().map(|to| to.id.clone());
            find(&|r| server.is_some() && of(r) == server)
        });
        let Some(found) = found else {
            open.insert(label, Open::new(request));
            return None;
        };
        if let Some(entry) = open.get_mut(&found) {
            if !entry.openers().contains(&request.opener) {
                entry.joined.push(request.opener);
            }
        }
        Some(found)
    }

    /// Starts one piece of work for the window `label`: `accept` takes what it needs from the
    /// request, which stays registered while a dialog is up and while the work can fail. Refused
    /// while another is under way. Every start is followed by one [`Entries::end`].
    fn begin<A>(
        &self,
        label: &str,
        accept: impl FnOnce(&Open) -> Result<A, String>,
    ) -> Result<A, String> {
        let mut open = self.open.lock();
        let entry = open
            .get_mut(label)
            .filter(|entry| !entry.cancelled && !entry.busy)
            .ok_or(GONE)?;
        let accepted = accept(entry)?;
        entry.busy = true;
        Ok(accepted)
    }

    /// Ends the work of [`Entries::begin`]. The request is given back when it is over: `done`, or
    /// its window was cancelled meanwhile. Otherwise the window goes on asking, with what `keep`
    /// leaves in it.
    fn end(
        &self,
        label: &str,
        done: bool,
        keep: impl FnOnce(&mut Open),
    ) -> Result<Option<Open>, String> {
        let mut open = self.open.lock();
        let mut entry = open.remove(label).ok_or(GONE)?;
        if done || entry.cancelled {
            return Ok(Some(entry));
        }
        entry.busy = false;
        keep(&mut entry);
        open.insert(label.to_string(), entry);
        Ok(None)
    }

    /// [`Entries::end`] for work that closes the window when it did what was asked (`Ok(Some)`).
    /// `Ok(None)` changed nothing. A failure keeps the window asking, or is told to its openers as
    /// `failed` when the window is no longer there to show it.
    fn settle<T>(
        &self,
        label: &str,
        result: Result<Option<T>, String>,
        ctx: &Ctx<'_>,
        failed: impl FnOnce(String) -> Failed,
    ) -> Result<Option<(T, Open)>, String> {
        let over = self.end(label, matches!(result, Ok(Some(_))), |_| {})?;
        match (result, over) {
            (Ok(Some(what)), Some(open)) => Ok(Some((what, open))),
            (Ok(_), _) => Ok(None),
            (Err(message), Some(open)) => {
                let failed = failed(message);
                for opener in open.openers() {
                    (ctx.failed)(&opener, &failed);
                }
                Err(failed.message)
            }
            (Err(message), None) => Err(message),
        }
    }

    /// What the window `label` is asked to do. `Err` for any label that is not an open entry
    /// window (the main window, a stale window): nothing is told.
    pub fn info(&self, label: &str, store: &PluginSecrets) -> Result<Info, String> {
        // the keychain can wait for the user, and closing the window takes the same lock on the
        // main thread: the store is read with it let go
        let (name, suggested, has_prefill, purpose) = {
            let open = self.open.lock();
            let entry = open.get(label).filter(|entry| !entry.cancelled);
            let r = &entry.ok_or(GONE)?.request;
            (
                r.name.clone(),
                r.suggested.clone(),
                r.prefill.is_some(),
                r.purpose.clone(),
            )
        };
        let replaces = match (&name, &purpose) {
            (_, Purpose::Server { replaces, .. } | Purpose::Held { replaces, .. }) => *replaces,
            (Some(n), Purpose::Feature { .. }) => !store
                .feature_keys_set(std::slice::from_ref(n))
                .map_err(|_| unreadable())?
                .is_empty(),
            (Some(n), _) => store.list_ids().map_err(|_| unreadable())?.contains(n),
            (None, _) => false,
        };
        let (names, ticked) = match purpose.task() {
            Task::Export => {
                let names = store.list_ids().map_err(|_| unreadable())?;
                (names.clone(), names)
            }
            Task::Send => {
                let fit = store.fit_for_agent().map_err(|_| unreadable())?;
                let granted = fit.iter().filter(|(_, granted)| *granted);
                let ticked = granted.map(|(name, _)| name.clone()).collect();
                (fit.into_iter().map(|(name, _)| name).collect(), ticked)
            }
            Task::Save | Task::Import => Default::default(),
        };
        let mut info = Info {
            task: purpose.task(),
            names,
            ticked,
            name,
            suggested,
            has_prefill,
            agent: matches!(purpose, Purpose::Agent { .. } | Purpose::Server { .. }),
            folder: None,
            feature: None,
            server: None,
            server_address: None,
            replaces,
            held: matches!(purpose, Purpose::Held { .. }),
            note: None,
        };
        if let Purpose::Held { note, .. } = &purpose {
            info.note.clone_from(note);
        }
        match purpose {
            Purpose::Settings | Purpose::Export | Purpose::Import => {}
            Purpose::Agent { project } => {
                info.folder = project.as_deref().map(secret_confirm::folder_of);
            }
            Purpose::Feature { id } => info.feature = Some(id),
            Purpose::Server {
                server, address, ..
            }
            | Purpose::Held {
                server, address, ..
            } => {
                info.server = Some(server);
                info.server_address = Some(address);
            }
            Purpose::SendTo(to) | Purpose::ImportTo(to) => {
                info.server = Some(to.name);
                info.server_address = Some(to.address);
            }
        }
        Ok(info)
    }

    /// Stores the value. `typed_name` counts only when the request fixed none; `typed_value`
    /// replaces a value that came with the request. A declined dialog, a name or value the
    /// consumer refuses or a store that cannot be written is an `Err` that never carries the
    /// value, and the request stays open for another try. On success the request is closed, its
    /// `done` runs and the opener's [`Saved`] is returned. A window cancelled meanwhile changes
    /// neither: `done` runs for a value that was stored, and the opener is told why one was not.
    pub fn submit(
        &self,
        label: &str,
        typed_name: Option<String>,
        typed_value: Option<String>,
        ctx: &Ctx<'_>,
    ) -> Result<Saved, String> {
        let (name, value, purpose) = self.begin(label, |open| {
            let r = &open.request;
            let name = match (&r.name, typed_name) {
                (Some(n), _) => n.clone(),
                (None, Some(n)) if !n.trim().is_empty() => n.trim().to_string(),
                _ => return Err("Enter a name.".into()),
            };
            let value = match (typed_value.filter(|v| !v.is_empty()), &r.prefill) {
                (Some(v), _) => v,
                (None, Some(p)) => p.0.clone(),
                (None, None) => return Err("Enter a value.".into()),
            };
            Ok((name, value, r.purpose.clone()))
        })?;
        let written = contained("Writer could not save the value", || {
            write(&name, &value, &purpose, ctx).map(Some)
        });
        let settled = self.settle(label, written, ctx, |message| Failed {
            task: Task::Save,
            name: Some(name.clone()),
            message,
        })?;
        let (replaced, open) = settled.ok_or(GONE)?;
        let saved = Saved { name, replaced };
        (open.request.done)(&saved);
        Ok(saved)
    }

    /// The window was cancelled or closed: the request goes, nothing is stored, and the value it
    /// held goes with it. Cancelling is not an answer: the card that asked stays as it was. A save
    /// already under way is not undone; [`Entries::submit`] tells the opener how it ended.
    pub fn cancel(&self, label: &str) {
        cancel_in(&mut self.open.lock(), label);
    }

    /// Is the window `label` still asked for something?
    pub fn is_open(&self, label: &str) -> bool {
        let open = self.open.lock();
        open.get(label).is_some_and(|entry| !entry.cancelled)
    }
}

/// Runs `work`; a panic is a failure too (`broke`), as the request must be settled whatever happens.
fn contained<T>(broke: &str, work: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
        .unwrap_or_else(|_| Err(broke.into()))
}

/// Stores the value where `purpose` says; returns whether it replaced one.
fn write(name: &str, value: &str, purpose: &Purpose, ctx: &Ctx<'_>) -> Result<bool, String> {
    match purpose {
        Purpose::Settings => {
            let existed = ctx.store.list_ids()?.iter().any(|id| id == name);
            ctx.store.user_set(name, value)?;
            Ok(existed)
        }
        Purpose::Feature { id } => {
            let existed = !ctx.store.feature_keys_set(&[name.to_string()])?.is_empty();
            (ctx.feature_set)(id, name, value)?;
            Ok(existed)
        }
        Purpose::Server { replaces, put, .. } | Purpose::Held { replaces, put, .. } => {
            put(name, value)?;
            Ok(*replaces)
        }
        Purpose::Agent { project } => {
            let consumer = ctx
                .agent
                .ok_or_else(|| "The agent cannot use secrets right now".to_string())?;
            (consumer.check)(name, value)?;
            secret_confirm::save_from_card(
                ctx.store,
                ctx.confirm,
                name,
                value,
                consumer,
                project.as_deref(),
            )
        }
        // they ask for no value
        Purpose::Export | Purpose::Import | Purpose::SendTo(_) | Purpose::ImportTo(_) => {
            Err(GONE.into())
        }
    }
}

fn unreadable() -> String {
    "Writer could not read its secrets from the system keychain".into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pysandbox::testkit::Keychain;

    const SENTINEL: &str = "sentinel-Zq93-VALUE";
    const PROJECT: &str = "/vault/Work";

    struct Dialog {
        yes: bool,
        asked: Mutex<Vec<String>>,
    }

    impl Confirm for Dialog {
        fn confirm(&self, _: &str, m: &str, _: &str) -> bool {
            self.asked.lock().push(m.to_string());
            self.yes
        }
    }

    fn dialog(yes: bool) -> Dialog {
        Dialog {
            yes,
            asked: Mutex::default(),
        }
    }

    fn store() -> (PluginSecrets, Keychain) {
        let kc = Keychain::default();
        (PluginSecrets::new(Box::new(kc.clone())), kc)
    }

    fn doc(kc: &Keychain) -> String {
        kc.inner.documents().concat()
    }

    /// A request whose `done` records what the opener was told.
    fn request(name: Option<&str>, purpose: Purpose, told: &Arc<Mutex<Vec<Saved>>>) -> Request {
        let told = told.clone();
        Request {
            name: name.map(str::to_string),
            suggested: Some("GITHUB_TOKEN".into()),
            purpose,
            opener: "main".into(),
            prefill: None,
            done: Box::new(move |s| told.lock().push(s.clone())),
        }
    }

    fn agent() -> &'static Consumer {
        &crate::pysandbox::secrets::CONSUMER
    }

    fn ctx<'a>(s: &'a PluginSecrets, d: &'a Dialog) -> Ctx<'a> {
        Ctx {
            store: s,
            confirm: d,
            agent: Some(agent()),
            feature_set: &|_, _, _| Err("no feature here".into()),
            failed: &|_, failed| panic!("the opener is told: {failed:?}"),
        }
    }

    fn agent_purpose() -> Purpose {
        Purpose::Agent {
            project: Some(PROJECT.into()),
        }
    }

    #[test]
    fn a_value_goes_from_the_window_to_the_store_and_the_opener_hears_only_a_name() {
        let (s, kc) = store();
        let entries = Entries::default();
        let told = Arc::new(Mutex::new(Vec::new()));
        let label = Entries::new_label();
        assert!(label.starts_with(LABEL_PREFIX));
        entries.register(
            label.clone(),
            request(Some("JIRA_TOKEN"), agent_purpose(), &told),
        );
        let d = dialog(true);
        let saved = entries
            .submit(&label, None, Some(SENTINEL.into()), &ctx(&s, &d))
            .unwrap();
        assert_eq!(
            saved,
            Saved {
                name: "JIRA_TOKEN".into(),
                replaced: false
            }
        );
        // the opener's `done` got a name and a flag
        assert_eq!(told.lock().as_slice(), std::slice::from_ref(&saved));
        assert!(!format!("{:?} {:?}", told.lock(), saved).contains(SENTINEL));
        // the value is in the keychain document and nowhere in what the dialog said
        assert!(doc(&kc).contains(SENTINEL));
        assert!(!d.asked.lock().join(" ").contains(SENTINEL));
        // for the agent, in that project only, after the dialog named the secret and the folder
        let asked = d.asked.lock().join(" ");
        assert!(asked.contains("JIRA_TOKEN") && asked.contains("\"Work\""));
        assert_eq!(s.load_granted("agent").unwrap().len(), 1);
        assert!(s
            .values_for(agent(), Some(PROJECT), &["JIRA_TOKEN".into()])
            .unwrap()
            .refused
            .is_empty());
        assert_eq!(
            s.values_for(agent(), Some("/vault/Other"), &["JIRA_TOKEN".into()])
                .unwrap()
                .refused,
            ["JIRA_TOKEN"]
        );
        // answered: the window cannot submit again
        assert!(!entries.is_open(&label));
        assert!(entries
            .submit(&label, None, Some("x".repeat(9)), &ctx(&s, &d))
            .is_err());
    }

    #[test]
    fn only_the_window_a_request_was_opened_for_can_answer_or_read_it() {
        let (s, kc) = store();
        let entries = Entries::default();
        let told = Arc::new(Mutex::new(Vec::new()));
        entries.register(
            "secret-entry-a".into(),
            request(Some("JIRA_TOKEN"), agent_purpose(), &told),
        );
        let d = dialog(true);
        // the main window, and another entry window, are not it
        for other in ["main", "w-1234", "secret-entry-b"] {
            assert!(entries.info(other, &s).is_err(), "{other}");
            assert!(entries
                .submit(other, None, Some(SENTINEL.into()), &ctx(&s, &d))
                .is_err());
        }
        assert!(doc(&kc).is_empty() && told.lock().is_empty());
        assert!(d.asked.lock().is_empty());
    }

    #[test]
    fn what_the_window_is_told_never_carries_a_value() {
        let (s, _) = store();
        let entries = Entries::default();
        let told = Arc::new(Mutex::new(Vec::new()));
        let mut r = request(None, agent_purpose(), &told);
        r.prefill = Some(Prefill::new(SENTINEL.into()));
        entries.register("secret-entry-a".into(), r);
        let info = entries.info("secret-entry-a", &s).unwrap();
        assert!(info.has_prefill && info.name.is_none() && info.agent);
        assert_eq!(info.folder.as_deref(), Some("Work"));
        assert_eq!(info.suggested.as_deref(), Some("GITHUB_TOKEN"));
        let json = serde_json::to_string(&info).unwrap();
        assert!(!json.contains(SENTINEL), "{json}");
    }

    /// The keychain can ask the user for as long as they like: the window can be closed meanwhile.
    #[test]
    fn a_window_closes_while_the_keychain_still_answers_for_it() {
        let slow = crate::plugin_secrets::Flaky::default();
        let store = PluginSecrets::new(Box::new(slow.clone()));
        let entries = Entries::default();
        let told = Arc::new(Mutex::new(Vec::new()));
        let label = "secret-entry-a";
        entries.register(
            label.into(),
            request(Some("JIRA_TOKEN"), Purpose::Settings, &told),
        );
        let prompt = slow.gets.lock();
        let (closed, is_closed) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| entries.info(label, &store));
            std::thread::sleep(std::time::Duration::from_millis(200));
            scope.spawn(|| {
                entries.cancel(label);
                closed.send(()).unwrap();
            });
            let in_time = is_closed.recv_timeout(std::time::Duration::from_secs(5));
            drop(prompt);
            assert!(in_time.is_ok(), "the close waited for the keychain");
        });
    }

    #[test]
    fn a_value_that_came_with_the_request_is_stored_under_the_typed_name() {
        let (s, kc) = store();
        let entries = Entries::default();
        let told = Arc::new(Mutex::new(Vec::new()));
        let mut r = request(None, agent_purpose(), &told);
        r.prefill = Some(Prefill::new(SENTINEL.into()));
        entries.register("secret-entry-a".into(), r);
        let d = dialog(true);
        // no name, no store
        assert!(entries
            .submit("secret-entry-a", None, None, &ctx(&s, &d))
            .is_err());
        assert!(doc(&kc).is_empty());
        // a name the agent may not use is refused before any dialog, the request stays
        assert!(entries
            .submit(
                "secret-entry-a",
                Some("jira-token".into()),
                None,
                &ctx(&s, &d)
            )
            .is_err());
        assert!(d.asked.lock().is_empty());
        let saved = entries
            .submit(
                "secret-entry-a",
                Some("GITHUB_TOKEN".into()),
                None,
                &ctx(&s, &d),
            )
            .unwrap();
        assert_eq!(saved.name, "GITHUB_TOKEN");
        assert!(doc(&kc).contains(SENTINEL));
    }

    #[test]
    fn a_declined_dialog_or_a_failed_write_stores_nothing_and_keeps_the_window_asking() {
        let (s, kc) = store();
        let entries = Entries::default();
        let told = Arc::new(Mutex::new(Vec::new()));
        entries.register(
            "secret-entry-a".into(),
            request(Some("JIRA_TOKEN"), agent_purpose(), &told),
        );
        let no = dialog(false);
        let e = entries
            .submit("secret-entry-a", None, Some(SENTINEL.into()), &ctx(&s, &no))
            .unwrap_err();
        assert_eq!(e, secret_confirm::DECLINED);
        assert!(!e.contains(SENTINEL));
        assert!(doc(&kc).is_empty() && told.lock().is_empty());
        assert!(entries.is_open("secret-entry-a"));
        // a locked keychain: the error is the store's, without the value
        *kc.fail.lock() = Some("keychain locked".into());
        let yes = dialog(true);
        let e = entries
            .submit(
                "secret-entry-a",
                None,
                Some(SENTINEL.into()),
                &ctx(&s, &yes),
            )
            .unwrap_err();
        assert!(!e.contains(SENTINEL));
        assert!(entries.is_open("secret-entry-a") && told.lock().is_empty());
    }

    #[test]
    fn a_settings_entry_is_the_users_own_secret_and_grants_nothing() {
        let (s, _) = store();
        let entries = Entries::default();
        let told = Arc::new(Mutex::new(Vec::new()));
        entries.register(
            "secret-entry-a".into(),
            request(Some("openai-key"), Purpose::Settings, &told),
        );
        let no = dialog(false);
        // Settings' own value entry is not a grant: no native dialog
        let saved = entries
            .submit("secret-entry-a", None, Some(SENTINEL.into()), &ctx(&s, &no))
            .unwrap();
        assert!(no.asked.lock().is_empty());
        assert!(!saved.replaced);
        assert_eq!(s.list_entries().unwrap()[0].consumers, Vec::<String>::new());
        // the same name again replaces and keeps what was granted
        s.set_access(
            "openai-key",
            &crate::secret_consumers::Consumer {
                id: "plugins",
                label: "Plugins",
                check: crate::secret_consumers::any_secret,
                scoped_by_project: false,
            },
            true,
        )
        .unwrap();
        entries.register(
            "secret-entry-b".into(),
            request(Some("openai-key"), Purpose::Settings, &told),
        );
        let again = entries
            .submit(
                "secret-entry-b",
                None,
                Some("another-value-9".into()),
                &ctx(&s, &no),
            )
            .unwrap();
        assert!(again.replaced);
        assert_eq!(s.list_entries().unwrap()[0].consumers, ["plugins"]);
    }

    #[test]
    fn one_opener_never_stacks_windows_and_cancelling_stores_nothing() {
        let (s, kc) = store();
        let entries = Entries::default();
        let told = Arc::new(Mutex::new(Vec::new()));
        assert!(entries
            .register(
                "secret-entry-a".into(),
                request(Some("A_KEY"), agent_purpose(), &told)
            )
            .is_empty());
        // a second window from the same opener replaces the first
        let stale = entries.register(
            "secret-entry-b".into(),
            request(Some("B_KEY"), agent_purpose(), &told),
        );
        assert_eq!(stale, ["secret-entry-a"]);
        assert!(!entries.is_open("secret-entry-a") && entries.is_open("secret-entry-b"));
        let mut other = request(Some("C_KEY"), agent_purpose(), &told);
        other.opener = "w-2".into();
        assert!(entries.register("secret-entry-c".into(), other).is_empty());
        entries.cancel("secret-entry-b");
        assert!(!entries.is_open("secret-entry-b"));
        assert!(doc(&kc).is_empty() && told.lock().is_empty());
        let _ = s;
    }

    /// The New skill form is the user's own: the value is granted to the agent in every project.
    #[test]
    fn the_users_own_skill_form_grants_the_agent_every_project() {
        let (s, kc) = store();
        let (d, entries, told) = (dialog(true), Entries::default(), Arc::default());
        entries.register(
            "w".into(),
            request(Some("JIRA_TOKEN"), Purpose::Agent { project: None }, &told),
        );
        let info = entries.info("w", &s).unwrap();
        assert!(info.agent && info.folder.is_none() && info.feature.is_none());
        entries
            .submit("w", None, Some(SENTINEL.into()), &ctx(&s, &d))
            .unwrap();
        assert!(
            d.asked.lock()[0].ends_with("use it?"),
            "{:?}",
            d.asked.lock()
        );
        assert!(!doc(&kc).contains("agent_projects"));
        assert!(s
            .values_for(agent(), None, &["JIRA_TOKEN".into()])
            .unwrap()
            .refused
            .is_empty());
    }

    /// A server's secret goes to the server and nowhere else: no keychain, no grant dialog. While
    /// the server refuses it the window goes on asking, and no error carries the value.
    #[test]
    fn a_servers_secret_goes_to_the_server_and_never_to_this_keychain() {
        let (s, kc) = store();
        let (d, entries, told) = (dialog(false), Entries::default(), Arc::default());
        let sent = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let (sink, away) = (sent.clone(), Arc::new(Mutex::new(true)));
        let gone = away.clone();
        entries.register(
            "w".into(),
            request(
                Some("JIRA_TOKEN"),
                Purpose::Server {
                    server: "Studio".into(),
                    address: "studio.example:8443".into(),
                    replaces: true,
                    put: Arc::new(move |name, value| {
                        if *gone.lock() {
                            return Err("the server is away".into());
                        }
                        sink.lock().push((name.into(), value.into()));
                        Ok(())
                    }),
                },
                &told,
            ),
        );
        // a keychain that cannot be read does not matter here
        *kc.fail.lock() = Some("keychain locked".into());
        let info = entries.info("w", &s).unwrap();
        assert_eq!(info.server.as_deref(), Some("Studio"));
        // where the value goes, not only what the server is called
        assert_eq!(info.server_address.as_deref(), Some("studio.example:8443"));
        assert!(info.agent && info.replaces && info.folder.is_none() && info.feature.is_none());
        let submit = || entries.submit("w", None, Some(SENTINEL.into()), &ctx(&s, &d));
        assert_eq!(submit().unwrap_err(), "the server is away");
        assert!(entries.is_open("w") && told.lock().is_empty());
        *away.lock() = false;
        let saved = submit().unwrap();
        assert!(saved.replaced && saved.name == "JIRA_TOKEN");
        assert_eq!(
            *sent.lock(),
            [("JIRA_TOKEN".to_string(), SENTINEL.to_string())]
        );
        assert_eq!(told.lock().as_slice(), [saved]);
        assert!(doc(&kc).is_empty() && d.asked.lock().is_empty());
    }

    /// The window is cancelled or closed while its value is being saved: the opener hears how the
    /// save ended, once, and never the value. Cancelled with no save under way it hears nothing.
    #[test]
    fn a_save_that_outlives_its_window_tells_the_opener_how_it_ended() {
        enum Ends {
            Stored,
            Fails,
            Panics,
        }
        for (ends, replaced_window) in [
            (Ends::Stored, false),
            (Ends::Fails, false),
            (Ends::Panics, false),
            (Ends::Stored, true),
            (Ends::Fails, true),
        ] {
            let (s, _) = store();
            let (d, told) = (dialog(false), Arc::default());
            let entries = Arc::new(Entries::default());
            let failures = Mutex::new(Vec::new());
            let stored = matches!(ends, Ends::Stored);
            let (inner, other) = (entries.clone(), Arc::default());
            let put: Put = Arc::new(move |_, _| {
                if replaced_window {
                    // the same opener asks for something else
                    let next = request(Some("OTHER"), Purpose::Settings, &other);
                    assert_eq!(inner.register("next".into(), next), ["w"]);
                } else {
                    inner.cancel("w");
                }
                assert!(!inner.is_open("w"));
                match ends {
                    Ends::Stored => Ok(()),
                    Ends::Fails => Err("the server is away".into()),
                    Ends::Panics => panic!("the store broke"),
                }
            });
            entries.register(
                "w".into(),
                request(
                    Some("JIRA_TOKEN"),
                    Purpose::Server {
                        server: "Studio".into(),
                        address: "studio.example:8443".into(),
                        replaces: true,
                        put,
                    },
                    &told,
                ),
            );
            let failed = |opener: &str, failed: &Failed| {
                failures.lock().push((opener.to_string(), failed.clone()));
            };
            let ctx = Ctx {
                failed: &failed,
                ..ctx(&s, &d)
            };
            let answer = entries.submit("w", None, Some(SENTINEL.into()), &ctx);
            assert_eq!(answer.is_ok(), stored);
            assert_eq!(told.lock().len(), usize::from(stored));
            assert_eq!(failures.lock().len(), usize::from(!stored));
            for (opener, failed) in failures.lock().iter() {
                assert_eq!(
                    (opener.as_str(), failed.task, failed.name.as_deref()),
                    ("main", Task::Save, Some("JIRA_TOKEN"))
                );
                assert_eq!(Err(failed.message.clone()), answer.clone().map(|_| ()));
                assert!(!format!("{failed:?}").contains(SENTINEL));
            }
            // settled: nothing of it is left, and what came after it still asks
            assert!(entries.info("w", &s).is_err());
            assert_eq!(entries.open.lock().len(), usize::from(replaced_window));
            assert_eq!(entries.is_open("next"), replaced_window);
        }
    }

    /// A window whose save is under way takes no second one.
    #[test]
    fn a_value_is_saved_once_at_a_time() {
        let (s, _) = store();
        let (d, told) = (dialog(false), Arc::default());
        let entries = Arc::new(Entries::default());
        let (inner, calls) = (entries.clone(), Arc::new(Mutex::new(0)));
        let counted = calls.clone();
        let put: Put = Arc::new(move |_, _| {
            *counted.lock() += 1;
            let (s, _) = store();
            let d = dialog(false);
            let again = inner.submit("w", None, Some("another".into()), &ctx(&s, &d));
            assert_eq!(again.unwrap_err(), GONE);
            Ok(())
        });
        let purpose = Purpose::Server {
            server: "Studio".into(),
            address: "studio.example:8443".into(),
            replaces: false,
            put,
        };
        entries.register("w".into(), request(Some("JIRA_TOKEN"), purpose, &told));
        entries
            .submit("w", None, Some(SENTINEL.into()), &ctx(&s, &d))
            .unwrap();
        assert_eq!((*calls.lock(), told.lock().len()), (1, 1));
    }

    /// A feature's own secret goes to the feature's write path under its key and nowhere else, and
    /// the window says it is the feature's.
    #[test]
    fn a_feature_entry_stores_the_declared_key_through_the_features_write_path() {
        let (s, _) = store();
        let (d, entries, told) = (dialog(true), Entries::default(), Arc::default());
        entries.register(
            "w".into(),
            request(
                Some("features.git.token"),
                Purpose::Feature { id: "git".into() },
                &told,
            ),
        );
        let info = entries.info("w", &s).unwrap();
        assert_eq!(info.feature.as_deref(), Some("git"));
        assert!(!info.agent && !info.replaces);
        let written = Mutex::new(Vec::<(String, String)>::new());
        let set = |id: &str, key: &str, value: &str| {
            assert_eq!(id, "git");
            written.lock().push((key.to_string(), value.to_string()));
            s.feature_set(key, value)
        };
        let ctx = Ctx {
            feature_set: &set,
            ..ctx(&s, &d)
        };
        let saved = entries
            .submit("w", None, Some(SENTINEL.into()), &ctx)
            .unwrap();
        assert_eq!(
            saved,
            Saved {
                name: "features.git.token".into(),
                replaced: false
            }
        );
        assert_eq!(
            *written.lock(),
            [("features.git.token".to_string(), SENTINEL.to_string())]
        );
        assert!(
            d.asked.lock().is_empty(),
            "the feature path has no agent grant to confirm"
        );
        // a feature key is not a plugin secret: Settings > Secrets never lists it
        assert!(s
            .list_ids()
            .unwrap()
            .iter()
            .all(|i| i != "features.git.token"));
    }
}
