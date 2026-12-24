//! A fake window for the tests of a feature's image commands (`ipc::render`).

use super::registry::{call_endpoint_json, InAppCaller, Registry, Vault};
use super::server::Dispatcher;
use super::{BoxFuture, Host, IpcCommand, IpcError};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct FakeWindow {
    root: PathBuf,
    topic: &'static str,
    answer: Value,
    asked: Mutex<Vec<Value>>,
    /// What happens while the window draws.
    meanwhile: Box<dyn Fn() + Send + Sync>,
}

impl Host for FakeWindow {
    fn app_version(&self) -> String {
        "test".into()
    }
    fn open_vaults(&self) -> Vec<PathBuf> {
        vec![self.root.clone()]
    }
    fn feature_live(&self, _: &str) -> bool {
        true
    }
    fn command_panicked(&self, _: Option<&'static str>) {}
    fn open_vault_window<'a>(
        &'a self,
        _: &'a Path,
        _: bool,
    ) -> BoxFuture<'a, Result<(), IpcError>> {
        Box::pin(async { Ok(()) })
    }
    fn ask_window<'a>(
        &'a self,
        _: &'a Path,
        topic: &'a str,
        payload: Value,
    ) -> BoxFuture<'a, Result<Value, IpcError>> {
        assert_eq!(topic, self.topic);
        self.asked.lock().unwrap().push(payload);
        Box::pin(async move {
            (self.meanwhile)();
            Ok(self.answer.clone())
        })
    }
}

/// A one-pixel PNG, base64.
const PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";

pub(crate) fn png_answer() -> Value {
    json!({"format": "png", "data": PNG_B64})
}

/// A window of the vault at `root` that answers `answer` to `topic`, after `meanwhile`.
fn window(
    root: &Path,
    topic: &'static str,
    answer: Value,
    meanwhile: impl Fn() + Send + Sync + 'static,
) -> Arc<FakeWindow> {
    Arc::new(FakeWindow {
        root: root.canonicalize().unwrap(),
        topic,
        answer,
        asked: Default::default(),
        meanwhile: Box::new(meanwhile),
    })
}

/// Runs the command `name` of `commands` on the vault at `root` against a window that answers
/// `answer` to `topic`. Returns the result and what the window was asked.
pub(crate) fn run(
    commands: &'static [IpcCommand],
    name: &str,
    topic: &'static str,
    root: &Path,
    answer: Value,
    args: Value,
) -> (Result<Value, IpcError>, Vec<Value>) {
    run_while(commands, name, topic, root, answer, args, || {})
}

/// [`run`] with something that happens while the window draws.
pub(crate) fn run_while(
    commands: &'static [IpcCommand],
    name: &str,
    topic: &'static str,
    root: &Path,
    answer: Value,
    args: Value,
    meanwhile: impl Fn() + Send + Sync + 'static,
) -> (Result<Value, IpcError>, Vec<Value>) {
    let window = window(root, topic, answer, meanwhile);
    let host: Arc<dyn Host> = window.clone();
    let command = commands.iter().find(|c| c.name() == name).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let out = rt.block_on(call_endpoint_json(
        command.endpoint,
        host,
        Some(Vault {
            root: window.root.clone(),
            open: true,
        }),
        super::peer::testkit::agent_peer().into(),
        args,
    ));
    let asked = window.asked.lock().unwrap().clone();
    (out, asked)
}

/// The one command of `commands` through the dispatch, whose deadline passes while the window
/// draws for `drawing`. Returns once the command's own work is over too.
pub(crate) fn run_late(
    commands: &'static [IpcCommand],
    topic: &'static str,
    root: &Path,
    answer: Value,
    args: Value,
    drawing: Duration,
) -> Result<(), IpcError> {
    let host = window(root, topic, answer, move || std::thread::sleep(drawing));
    let vault = host.root.to_string_lossy().into_owned();
    let dispatcher = Dispatcher::new(Registry::new(commands.iter()), host);
    // two threads: the one the window holds does not stop the deadline
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let out = rt.block_on(async {
        let out = dispatcher
            .call_in_app(
                commands[0].name(),
                Some(vault),
                Default::default(),
                super::protocol::to_wire(&args).unwrap(),
                InAppCaller {
                    chat: "c".into(),
                    tool_call: None,
                },
                std::future::pending(),
            )
            .await;
        tokio::time::sleep(drawing * 3).await;
        out
    });
    // waits for what runs on the blocking pool
    drop(rt);
    out.map(|_| ())
}
