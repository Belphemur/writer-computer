//! A fake window for the tests of a feature's image commands (`ipc::render`).

use super::registry::{call_endpoint_json, Vault};
use super::{BoxFuture, Host, IpcCommand, IpcError};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

struct FakeWindow {
    root: PathBuf,
    topic: &'static str,
    answer: Value,
    asked: Mutex<Vec<Value>>,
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
        let answer = self.answer.clone();
        Box::pin(async move { Ok(answer) })
    }
}

/// A one-pixel PNG, base64.
const PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";

pub(crate) fn png_answer() -> Value {
    json!({"format": "png", "data": PNG_B64})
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
    let root = root.canonicalize().unwrap();
    let window = Arc::new(FakeWindow {
        root: root.clone(),
        topic,
        answer,
        asked: Default::default(),
    });
    let host: Arc<dyn Host> = window.clone();
    let command = commands.iter().find(|c| c.name() == name).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let out = rt.block_on(call_endpoint_json(
        command.endpoint,
        host,
        Some(Vault { root, open: true }),
        super::peer::testkit::agent_peer().into(),
        args,
    ));
    let asked = window.asked.lock().unwrap().clone();
    (out, asked)
}
