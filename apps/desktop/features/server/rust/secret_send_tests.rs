//! "Send secrets…" and "Import file…" from the window's core to a real control server over its
//! pinned TLS: a host with a store of its own, paired with this desktop.

use super::tests::{app_lock, server_app, server_registry, stub_identity, wait_for, ControlStub};
use super::*;
use crate::control::protocol::{ControlError, ControlErrorCode};
use crate::control::{commands::ControlHost, devices, server::ControlServer};
use crate::ipc::host::BoxFuture;
use crate::ipc::protocol::{ErrorCode, IpcError};
use crate::plugin_secrets::{Flaky, Import, ImportPlan, PluginSecrets};
use crate::secret_entry::{Ctx, Entries, FileDialogs, Purpose, Request};
use crate::secret_export::{seal_cheaply, Password};
use parking_lot::Mutex;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tauri::test::MockRuntime;

const SENTINEL: &str = "sentinel-Zq93-VALUE";
const PASSWORD: &str = "correct horse battery";
const W: &str = "secret-entry-w";

struct StoreHost(PluginSecrets);

impl crate::ipc::host::Host for StoreHost {
    fn app_version(&self) -> String {
        "9.9.9".into()
    }
    fn open_vaults(&self) -> Vec<PathBuf> {
        Vec::new()
    }
    fn feature_live(&self, _: &str) -> bool {
        false
    }
    fn command_panicked(&self, _: Option<&'static str>) {}
    fn open_vault_window<'a>(
        &'a self,
        _: &'a Path,
        _: bool,
    ) -> BoxFuture<'a, Result<(), IpcError>> {
        Box::pin(async { Err(IpcError::new(ErrorCode::Unavailable, "test host")) })
    }
    fn ask_window<'a>(
        &'a self,
        _: &'a Path,
        _: &'a str,
        _: serde_json::Value,
    ) -> BoxFuture<'a, Result<serde_json::Value, IpcError>> {
        Box::pin(async { Err(IpcError::new(ErrorCode::Unavailable, "test host")) })
    }
    fn secrets(&self) -> Option<&PluginSecrets> {
        Some(&self.0)
    }
}

/// A server that runs until it is dropped.
struct Running {
    host: Arc<StoreHost>,
    kc: Flaky,
    data: PathBuf,
    address: String,
    stop: Arc<Mutex<Option<tokio::sync::oneshot::Sender<()>>>>,
    thread: Option<std::thread::JoinHandle<()>>,
    _dir: tempfile::TempDir,
}

impl Drop for Running {
    fn drop(&mut self) {
        drop(self.stop.lock().take());
        let _ = self.thread.take().unwrap().join();
    }
}

/// This desktop with a secret the agent may use, paired with a server.
struct Paired {
    app: tauri::App<MockRuntime>,
    server: Running,
    entries: Entries,
    file: PathBuf,
    person: Person,
}

/// Says yes, unless told to say no.
#[derive(Default)]
struct Person {
    no: Mutex<bool>,
    asked: Mutex<Vec<String>>,
    /// Runs once, while they are asked.
    during: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Drop for Paired {
    fn drop(&mut self) {
        server_registry(&self.app).unwrap().stop_all();
    }
}

impl FileDialogs for Paired {
    fn save_as(&self, _: &str) -> Option<PathBuf> {
        panic!("nothing is written to a disk")
    }
    fn choose(&self) -> Option<PathBuf> {
        Some(self.file.clone())
    }
}

impl crate::secret_confirm::Confirm for Person {
    fn confirm(&self, _: &str, message: &str, _: &str) -> bool {
        self.asked.lock().push(message.into());
        if let Some(during) = self.during.lock().take() {
            during();
        }
        !*self.no.lock()
    }
}

fn run_server(token: &str) -> (Running, crate::control::identity::ControlIdentity) {
    let dir = tempfile::tempdir().unwrap();
    let (data, vault) = (dir.path().join("data"), dir.path().join("vault"));
    for folder in [&data, &vault] {
        std::fs::create_dir_all(folder).unwrap();
    }
    let identity = stub_identity(&data);
    devices::add(&data, "any", "Desk", token, 1).unwrap();
    let kc = Flaky::default();
    let host = Arc::new(StoreHost(PluginSecrets::new(Box::new(kc.clone()))));
    let control = ControlHost::over(host.clone(), data.clone(), vault);
    let (address, stop, thread) = listen(control, &identity);
    let running = Running {
        host,
        kc,
        data,
        address,
        stop: Arc::new(Mutex::new(Some(stop))),
        thread: Some(thread),
        _dir: dir,
    };
    (running, identity)
}

/// A control server over `control`, until what it gives is sent to or dropped.
pub(super) fn listen(
    control: ControlHost,
    identity: &crate::control::identity::ControlIdentity,
) -> (
    String,
    tokio::sync::oneshot::Sender<()>,
    std::thread::JoinHandle<()>,
) {
    let any = "127.0.0.1:0".parse().unwrap();
    let limits = Default::default();
    let server = ControlServer::bind(any, Arc::new(control), limits, identity).unwrap();
    let address = server.local_addr().to_string();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let thread = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _ = rt.block_on(server.run(async move {
            let _ = stopped.await;
        }));
    });
    (address, stop, thread)
}

impl Paired {
    fn new() -> Self {
        let app = server_app();
        let app_data = app.path().app_data_dir().unwrap();
        let token = devices::new_token();
        let (server, identity) = run_server(&token);
        // paired under the id this desktop says it has
        let desktop = crate::device::desktop_id(&app_data).unwrap();
        devices::revoke(&server.data, "any").unwrap();
        devices::add(&server.data, &desktop, "Desk", &token, 1).unwrap();
        super::tests::put_host(
            &app,
            &server.address,
            &identity.host_id,
            &token,
            &identity.pin,
        )
        .unwrap();
        let store = app.state::<PluginSecrets>();
        store.user_set("JIRA_TOKEN", SENTINEL).unwrap();
        store.user_set("OTHER", "other-value").unwrap();
        let file = server.data.with_file_name("mine.writer-secrets");
        let paired = Self {
            app,
            server,
            entries: Entries::default(),
            file,
            person: Person::default(),
        };
        paired.connected();
        paired
    }

    fn while_asked(&self, during: impl FnOnce() + Send + 'static) {
        *self.person.during.lock() = Some(Box::new(during));
    }

    fn asked(&self) -> Vec<String> {
        self.person.asked.lock().clone()
    }

    fn set_address(&self, address: &str) {
        let patch = serde_json::json!({"id": "host-1", "patch": {"address": address}});
        super::tests::call(&self.app, "server_host_update", patch).unwrap();
    }

    fn connected(&self) {
        let registry = server_registry(&self.app).unwrap();
        let connected = || registry.is_connected("host-1");
        assert!(wait_for(Duration::from_secs(10), connected));
    }

    fn open(&self, purpose: fn(crate::secret_entry::Receiver) -> Purpose) {
        let to = secret_send::receiver(self.app.handle(), "host-1").unwrap();
        let request = Request::transfer(purpose(to), "main".into());
        self.entries.register(W.into(), request);
    }

    fn with<T>(&self, work: impl FnOnce(&Ctx<'_>) -> T) -> T {
        work(&Ctx {
            store: &self.app.state::<PluginSecrets>(),
            confirm: &self.person,
            agent: None,
            feature_set: &|_, _, _| Err("no feature here".into()),
            failed: &|_, failed| panic!("the opener is told: {failed:?}"),
        })
    }

    fn preview_send(&self, names: &[&str]) -> Result<ImportPlan, String> {
        let names = names.iter().map(|n| n.to_string()).collect();
        self.with(|ctx| self.entries.preview_send(W, names, ctx))
    }

    fn import(&self) -> Result<Import, String> {
        self.with(|ctx| self.entries.import(W, ctx).map(|(import, _)| import))
    }

    fn stored(&self) -> Vec<String> {
        self.server.host.0.list_ids().unwrap()
    }

    fn document(&self) -> String {
        self.server.kc.inner.documents().concat()
    }
}

/// The whole way over the real channel, and a second time: what was new is replaced then.
#[test]
fn secrets_are_sent_to_the_paired_server() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let p = Paired::new();
    p.open(Purpose::SendTo);
    let plan = p.preview_send(&["JIRA_TOKEN", "OTHER"]).unwrap();
    assert_eq!(plan.added, ["JIRA_TOKEN", "OTHER"]);
    assert!(p.stored().is_empty(), "a preview writes nothing");
    assert_eq!(p.import().unwrap(), Import::Done(plan));
    assert_eq!(p.stored(), ["JIRA_TOKEN", "OTHER"]);
    assert_eq!(
        p.server.host.0.load_granted("agent").unwrap()["JIRA_TOKEN"],
        SENTINEL
    );
    p.open(Purpose::SendTo);
    let plan = p.preview_send(&["OTHER"]).unwrap();
    assert_eq!(plan.replaced, ["OTHER"]);
    assert!(matches!(p.import().unwrap(), Import::Done(_)));
    let at = &p.server.address;
    assert_eq!(
        p.asked(),
        [
            format!("Send 2 secrets to \"Studio\" at {at}? Its agent can use them in every project."),
            format!("Send 1 secret to \"Studio\" at {at}? Its agent can use it. 1 is replaced and keeps any project limit; a chat waiting for it can use it too.")
        ]
    );
}

/// What a server received of `secrets.import`, each opened with the password that came with it:
/// whether it was to write, and the values.
fn opened(stub: &ControlStub) -> Vec<(bool, Vec<String>)> {
    let calls = stub.call_args.lock().unwrap();
    let imports = calls.iter().filter(|(cmd, _)| cmd == "secrets.import");
    imports
        .map(|(_, args)| {
            let text = |key: &str| args[key].as_str().unwrap();
            let password = Password::typed(text("password"));
            let secrets = crate::secret_export::open(text("file").as_bytes(), &password).unwrap();
            let apply = args["apply"].as_bool().unwrap();
            (apply, secrets.0.into_values().collect())
        })
        .collect()
}

/// On the wire: no frame before the yes opens to a value, and after a no the server never had one. So
/// "Nothing was sent" is true wherever it is said.
#[test]
fn no_frame_before_the_yes_holds_a_value() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let p = Paired::new();
    let identity = crate::control::identity::load_or_create(&p.server.data).unwrap();
    let stub = ControlStub::start(&identity, None);
    p.set_address(&stub.addr.to_string());
    p.connected();
    let secrets = [("JIRA_TOKEN".to_string(), SENTINEL.to_string())];
    let secrets = crate::plugin_secrets::SecretValues(secrets.into());
    let file = seal_cheaply(&secrets, &Password::typed(PASSWORD));
    std::fs::write(&p.file, file).unwrap();
    for (nth, purpose) in [Purpose::SendTo, Purpose::ImportTo].into_iter().enumerate() {
        let before = opened(&stub).len();
        p.open(purpose);
        if nth == 0 {
            p.preview_send(&["JIRA_TOKEN"]).unwrap();
        } else {
            p.entries.choose_file(W, &p).unwrap();
            p.with(|ctx| p.entries.preview(W, PASSWORD, ctx)).unwrap();
        }
        *p.person.no.lock() = true;
        assert_eq!(p.import().unwrap_err(), crate::secret_confirm::DECLINED);
        let got = opened(&stub).split_off(before);
        assert_eq!(got.len(), 2, "the preview and the look before the question");
        for (write, values) in got {
            assert!(!write);
            // by its truth: the failure would print it
            assert!(values.iter().all(|value| value == "********"), "a value");
        }
        *p.person.no.lock() = false;
        assert!(matches!(p.import().unwrap(), Import::Done(_)));
        let (write, values) = opened(&stub).pop().unwrap();
        assert!(write && values == [SENTINEL]);
    }
}

/// "Nothing was sent", when the server went while the person was asked: all it ever received opens to
/// stand-ins.
#[test]
fn nothing_was_sent_is_true_where_it_is_said() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let p = Paired::new();
    let identity = crate::control::identity::load_or_create(&p.server.data).unwrap();
    let stub = ControlStub::start(&identity, None);
    p.set_address(&stub.addr.to_string());
    p.connected();
    p.open(Purpose::SendTo);
    p.preview_send(&["JIRA_TOKEN"]).unwrap();
    let (stop, registry) = (stub.stop.clone(), server_registry(&p.app).unwrap());
    p.while_asked(move || {
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let gone = || !registry.is_connected("host-1");
        assert!(wait_for(Duration::from_secs(10), gone));
    });
    let error = p.import().unwrap_err();
    assert_eq!(error, "The server is not connected. Nothing was sent.");
    let got = opened(&stub);
    assert_eq!(got.len(), 2, "the preview and the look before the question");
    for (write, values) in got {
        assert!(!write && values == ["********"], "a value or a write");
    }
}

/// The connection goes after the write left: it may be there, and the window says so.
#[test]
fn a_write_that_lost_its_connection_may_have_been_stored() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let p = Paired::new();
    let identity = crate::control::identity::load_or_create(&p.server.data).unwrap();
    let stub = ControlStub::start(&identity, None);
    p.set_address(&stub.addr.to_string());
    p.connected();
    p.open(Purpose::SendTo);
    p.preview_send(&["JIRA_TOKEN"]).unwrap();
    let replies = stub.replies.clone();
    p.while_asked(move || {
        replies.lock().unwrap().insert("secrets.import", None);
    });
    let error = p.import().unwrap_err();
    assert!(error.starts_with("ETIMEDOUT: "), "{error}");
    let writes = opened(&stub).iter().filter(|(write, _)| *write).count();
    assert_eq!(writes, 1, "and not again when it is back");
}

/// A name that came to the server, or was made again there for another project, after the preview:
/// nothing is written, and the window has the new plan to show. Shown, it is replaced.
#[test]
fn what_changed_on_the_server_since_the_preview_is_shown_first() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    for made_again in [false, true] {
        let p = Paired::new();
        let there = &p.server.host.0;
        if made_again {
            there.host_agent_set("OTHER", "first-value", None).unwrap();
        }
        p.open(Purpose::SendTo);
        p.preview_send(&["JIRA_TOKEN", "OTHER"]).unwrap();
        if made_again {
            there.user_delete("OTHER").unwrap();
        }
        let project = Some("/vault/Work");
        there
            .host_agent_set("OTHER", "theirs-now", project)
            .unwrap();
        let before = p.document();
        let Import::Changed(plan) = p.import().unwrap() else {
            panic!("{made_again}: the person was shown something else");
        };
        assert_eq!(plan.replaced, ["OTHER"]);
        assert_eq!(p.document(), before, "{made_again}");
        assert!(p.asked().is_empty(), "{made_again}");
        assert!(matches!(p.import().unwrap(), Import::Done(_)));
        assert_eq!(there.load_granted("agent").unwrap()["OTHER"], "other-value");
        let entry = there.list_entries().unwrap().pop().unwrap();
        assert_eq!(entry.agent_projects, Some(vec!["/vault/Work".into()]));
    }
}

/// The server could not write its store: it holds what it held, the window says why and can send again.
#[test]
fn a_server_that_cannot_write_keeps_what_it_had() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let p = Paired::new();
    let there = &p.server.host.0;
    there.host_agent_set("OTHER", "first-value", None).unwrap();
    p.open(Purpose::SendTo);
    p.preview_send(&["JIRA_TOKEN", "OTHER"]).unwrap();
    let before = p.document();
    *p.server.kc.fail_set.lock() = Some("the store is locked".into());
    let error = p.import().unwrap_err();
    assert!(!error.starts_with("ETIMEDOUT"), "it said no: {error}");
    assert_eq!(p.document(), before);
    assert_eq!(p.stored(), ["OTHER"]);
    assert_eq!(there.load_granted("agent").unwrap()["OTHER"], "first-value");
    *p.server.kc.fail_set.lock() = None;
    assert!(matches!(p.import().unwrap(), Import::Done(_)));
    assert_eq!(p.stored(), ["JIRA_TOKEN", "OTHER"]);
}

#[test]
fn a_file_is_imported_on_the_paired_server() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let p = Paired::new();
    let secrets = [("NEW_A", SENTINEL), ("lower-case", "for-no-agent")]
        .map(|(name, value)| (name.to_string(), value.to_string()));
    let secrets = crate::plugin_secrets::SecretValues(secrets.into());
    let file = seal_cheaply(&secrets, &Password::typed(PASSWORD));
    std::fs::write(&p.file, file).unwrap();
    p.open(Purpose::ImportTo);
    p.entries.choose_file(W, &p).unwrap();
    let preview = |password: &str| p.with(|ctx| p.entries.preview(W, password, ctx));
    assert_eq!(
        preview("another password").unwrap_err(),
        "Wrong password or damaged file"
    );
    let plan = preview(PASSWORD).unwrap();
    assert_eq!(plan.skipped, ["lower-case"]);
    p.import().unwrap();
    assert_eq!(p.stored(), ["NEW_A"]);
    let here = p.app.state::<PluginSecrets>().list_ids().unwrap();
    assert_eq!(here, ["JIRA_TOKEN", "OTHER"], "nothing of it stays here");
}

/// The server no longer knows this desktop: it answers nothing, and nothing is stored.
#[test]
fn a_revoked_desktop_sends_nothing() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let p = Paired::new();
    p.open(Purpose::SendTo);
    p.preview_send(&["OTHER"]).unwrap();
    let data = p.app.path().app_data_dir().unwrap();
    let desktop = crate::device::desktop_id(&data).unwrap();
    devices::revoke(&p.server.data, &desktop).unwrap();
    let error = p.import().unwrap_err();
    assert!(!error.contains(SENTINEL), "{error}");
    assert!(p.asked().is_empty() && p.stored().is_empty());
}

/// The record is rewritten while the window is open: what was chosen there goes to neither address,
/// before the yes or after it, and to the first again once the record names it.
#[test]
fn sent_secrets_never_follow_a_rewritten_server() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let p = Paired::new();
    p.open(Purpose::SendTo);
    let identity = crate::control::identity::load_or_create(&p.server.data).unwrap();
    let other = ControlStub::start(&identity, None);
    let elsewhere = other.addr.to_string();
    p.preview_send(&["OTHER"]).unwrap();
    p.set_address(&elsewhere);
    let error = p.import().unwrap_err();
    assert!(error.contains("changed meanwhile"), "{error}");
    assert!(p.asked().is_empty());
    p.set_address(&p.server.address);
    p.connected();
    let data = p.app.path().app_data_dir().unwrap();
    p.while_asked(move || {
        store::update_host(&data, "host-1", |h| h.address = elsewhere).unwrap();
    });
    let error = p.import().unwrap_err();
    assert!(error.contains("changed meanwhile"), "{error}");
    let got = other.calls.lock().unwrap().clone();
    assert!(!got.contains(&"secrets.import".to_string()), "{got:?}");
    assert!(p.stored().is_empty());
    p.set_address(&p.server.address);
    p.connected();
    p.import().unwrap();
    assert_eq!(p.stored(), ["OTHER"]);
}

/// The server went while the person was asked: nothing is sent, now or when it is back, and the error
/// does not say that it may have it.
#[test]
fn a_server_that_went_meanwhile_gets_nothing() {
    let _g = app_lock();
    let _device = crate::device::GlobalsGuard::new();
    let p = Paired::new();
    p.open(Purpose::SendTo);
    p.preview_send(&["OTHER"]).unwrap();
    let (stop, registry) = (p.server.stop.clone(), server_registry(&p.app).unwrap());
    p.while_asked(move || {
        drop(stop.lock().take());
        let gone = || !registry.is_connected("host-1");
        assert!(wait_for(Duration::from_secs(10), gone));
    });
    let error = p.import().unwrap_err();
    assert_eq!(error, "The server is not connected. Nothing was sent.");
    assert!(p.stored().is_empty() && p.entries.is_open(W));
}

/// The write left and nothing answered for it, or the server gave up waiting for it: it may be
/// there. What it refused, or was only asked, is not. An older server does not know the command.
#[test]
fn only_a_write_that_was_not_answered_may_have_been_stored() {
    use ControlErrorCode::{Internal, InvalidArgs, Timeout, Unavailable, UnknownCommand};
    let error = |code, answered: bool| {
        let error = ControlError::new(code, "why");
        if answered {
            error.answered()
        } else {
            error
        }
    };
    let said = |code, answered, wrote| {
        let error = error(code, answered);
        if wrote {
            let of_a_typed_one = super::commands::write_failed(error.clone());
            let known = code != UnknownCommand;
            assert_eq!(
                of_a_typed_one == secret_send::said(error.clone(), true),
                known
            );
        }
        secret_send::said(error, wrote)
    };
    for code in [Timeout, Unavailable] {
        let never_left = error(code, false).unsent();
        assert_eq!(secret_send::said(never_left, true), "why", "{code:?}");
    }
    for (code, answered) in [(Timeout, false), (Timeout, true), (Unavailable, false)] {
        assert_eq!(said(code, answered, true), "ETIMEDOUT: why", "{code:?}");
        assert_eq!(said(code, answered, false), "why", "{code:?}");
    }
    for code in [InvalidArgs, Internal] {
        assert_eq!(said(code, true, true), "why", "{code:?}");
    }
    for wrote in [false, true] {
        let error = said(UnknownCommand, true, wrote);
        assert_eq!(error, "Update the server first.");
    }
}
