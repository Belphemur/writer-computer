//! Tests of the CLI-to-app socket (ADR 2026-11-18, "Tests"; MessagePack frames ADR 2026-12-20).
//! The protocol and the guards run through `handle_connection` over an in-memory duplex stream and
//! a fake `Host`; the endpoint (permissions, stale socket, token rotation) and the client over a
//! real Unix socket. Fixture vaults live in temp dirs; nothing touches a real vault or the real
//! app data dir. The Windows pipe (`windows.rs`) has no test: it cannot run here.

use super::bridge::WindowBridge;
use super::client::{self, ClientError};
use super::endpoint;
use super::host::BoxFuture;
use super::protocol::{self, ErrorCode, IpcError, Request, Response, Routing};
use super::registry::{
    boxed, Adapted, Call, CommandDescriptor, IpcCommand, Registry, Rpc, VaultRule,
};
use super::server::{self, admit, handle_connection, Shared};
use super::Host;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const TOKEN: &str = "T0KEN-0123456789";

fn vectors() -> Value {
    serde_json::from_str(include_str!("../../../shared/ipc-vectors.json")).unwrap()
}

fn hex_bytes(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

fn wire(json: Value) -> rmpv::Value {
    protocol::to_wire(&json).unwrap()
}

fn wire_json(value: rmpv::Value) -> Value {
    crate::cli::cmd_app::wire_to_json(value)
}

fn response_json(response: &Response) -> Value {
    let mut out = json!({ "v": response.v, "id": response.id });
    match &response.outcome {
        Ok(result) => {
            out["ok"] = json!(true);
            out["result"] = wire_json(result.clone());
        }
        Err(e) => {
            out["ok"] = json!(false);
            out["error"] = json!({ "code": e.code, "message": e.message });
        }
    }
    out
}

fn request_frame(
    token: &str,
    id: &str,
    cmd: &str,
    vault: Option<&str>,
    routing: Routing,
    args: Value,
) -> Vec<u8> {
    let request = Request {
        v: protocol::VERSION,
        id: id.to_string(),
        token: token.to_string(),
        cmd: cmd.to_string(),
        vault: vault.map(str::to_string),
        routing,
        args: wire(args),
    };
    protocol::encode_frame(&request).unwrap()
}

// ---------- a fake app ----------

#[derive(Default)]
struct FakeHost {
    vaults: Mutex<Vec<PathBuf>>,
    /// Feature ids that are live.
    live: Mutex<Vec<String>>,
    /// What each topic answers.
    answers: Mutex<HashMap<String, Value>>,
    /// Every call, in order, as `(what, detail)`.
    calls: Mutex<Vec<(String, Value)>>,
    panicked: Mutex<Vec<Option<&'static str>>>,
}

impl FakeHost {
    fn with_vault(root: &Path) -> Arc<FakeHost> {
        let h = FakeHost::default();
        h.vaults.lock().push(root.to_path_buf());
        Arc::new(h)
    }
    fn answer(&self, topic: &str, value: Value) {
        self.answers.lock().insert(topic.into(), value);
    }
    fn calls(&self) -> Vec<(String, Value)> {
        self.calls.lock().clone()
    }
}

impl Host for FakeHost {
    fn app_version(&self) -> String {
        "9.9.9".into()
    }
    fn open_vaults(&self) -> Vec<PathBuf> {
        self.vaults.lock().clone()
    }
    fn feature_live(&self, id: &str) -> bool {
        self.live.lock().iter().any(|l| l == id)
    }
    fn command_panicked(&self, feature: Option<&'static str>) {
        self.panicked.lock().push(feature);
    }
    fn open_vault_window<'a>(
        &'a self,
        root: &'a Path,
        focus: bool,
    ) -> BoxFuture<'a, Result<(), IpcError>> {
        Box::pin(async move {
            self.calls
                .lock()
                .push(("open_window".into(), json!({ "focus": focus })));
            let mut vaults = self.vaults.lock();
            if !vaults.iter().any(|v| v == root) {
                vaults.push(root.to_path_buf());
            }
            Ok(())
        })
    }
    fn ask_window<'a>(
        &'a self,
        _root: &'a Path,
        topic: &'a str,
        payload: Value,
    ) -> BoxFuture<'a, Result<Value, IpcError>> {
        Box::pin(async move {
            self.calls.lock().push((format!("ask:{topic}"), payload));
            Ok(self.answers.lock().get(topic).cloned().unwrap_or(json!({})))
        })
    }
}

// ---------- extra commands: the fixture feature's contribution, a slow one, a panicking one ----------

use crate::features::fixture::IPC_COMMANDS as FEATURE_COMMANDS;

static GONE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyArgs {}

struct Slow;
impl Rpc for Slow {
    type Args = EmptyArgs;
    type Reply = Value;
    fn name(&self) -> &'static str {
        "test:slow"
    }
    fn call(&self, _: Call, _: EmptyArgs) -> BoxFuture<'static, Result<Value, IpcError>> {
        boxed(std::future::pending())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Pick {
    First,
    Nth(u8),
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PickArgs {
    pick: Pick,
    also: Option<Pick>,
}

struct Picks;
impl Rpc for Picks {
    type Args = PickArgs;
    type Reply = PickArgs;
    fn name(&self) -> &'static str {
        "test:picks"
    }
    fn call(&self, _: Call, args: PickArgs) -> BoxFuture<'static, Result<PickArgs, IpcError>> {
        boxed(async { Ok(args) })
    }
}

struct Holds;
impl Rpc for Holds {
    type Args = EmptyArgs;
    type Reply = Value;
    fn name(&self) -> &'static str {
        "test:holds"
    }
    fn call(&self, _: Call, _: EmptyArgs) -> BoxFuture<'static, Result<Value, IpcError>> {
        boxed(async {
            let (_tx, waiter) = super::CardWaiter::new(Box::new(|| {
                GONE.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }));
            let _ = waiter.wait(Duration::from_secs(60)).await;
            Ok(json!({}))
        })
    }
}

struct Panic;
impl Rpc for Panic {
    type Args = EmptyArgs;
    type Reply = Value;
    fn name(&self) -> &'static str {
        "test:panic"
    }
    fn call(&self, _: Call, _: EmptyArgs) -> BoxFuture<'static, Result<Value, IpcError>> {
        boxed(async { panic!("boom") })
    }
}

struct Big;
impl Rpc for Big {
    type Args = EmptyArgs;
    type Reply = String;
    fn name(&self) -> &'static str {
        "test:big"
    }
    fn call(&self, _: Call, _: EmptyArgs) -> BoxFuture<'static, Result<String, IpcError>> {
        boxed(async { Ok("x".repeat(protocol::MAX_MESSAGE_BYTES)) })
    }
}

const fn test_descriptor(
    vault: VaultRule,
    timeout_ms: u64,
    feature: Option<&'static str>,
) -> CommandDescriptor {
    CommandDescriptor {
        vault,
        timeout: Duration::from_millis(timeout_ms),
        feature,
        tools: &[],
    }
}

static SLOW: Adapted<Slow> = Adapted::new(Slow, test_descriptor(VaultRule::Optional, 100, None));
static HOLDS: Adapted<Holds> = Adapted::new(
    Holds,
    CommandDescriptor {
        timeout: Duration::from_secs(60),
        ..test_descriptor(VaultRule::Optional, 60_000, None)
    },
);
static PANIC: Adapted<Panic> = Adapted::new(
    Panic,
    test_descriptor(VaultRule::Optional, 5_000, Some("fixture-hello")),
);
static BIG: Adapted<Big> = Adapted::new(Big, test_descriptor(VaultRule::Optional, 5_000, None));

static PICKS: Adapted<Picks> =
    Adapted::new(Picks, test_descriptor(VaultRule::Optional, 5_000, None));

static TEST_COMMANDS: &[IpcCommand] = &[
    IpcCommand { endpoint: &PICKS },
    IpcCommand { endpoint: &SLOW },
    IpcCommand { endpoint: &HOLDS },
    IpcCommand { endpoint: &PANIC },
    IpcCommand { endpoint: &BIG },
];

fn shared_with(host: Arc<FakeHost>, extra: &'static [IpcCommand]) -> Arc<Shared> {
    let mut shared = Shared::new(Registry::new(extra.iter()), host, TOKEN.into());
    shared.read_timeout = Duration::from_millis(150);
    Arc::new(shared)
}

fn shared(host: Arc<FakeHost>) -> Arc<Shared> {
    shared_with(host, &[])
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn decode_response_bytes(out: &[u8]) -> (Value, Vec<u8>) {
    assert!(out.len() >= 4, "an answer frame");
    let header: [u8; 4] = out[..4].try_into().unwrap();
    let len = u32::from_le_bytes(header) as usize;
    assert!(out.len() >= 4 + len, "a complete answer frame");
    let value = protocol::decode_frame_bytes(&out[..4 + len]).expect("a valid answer frame");
    let response: Response = protocol::from_wire(value).expect("a response");
    (response_json(&response), out[4 + len..].to_vec())
}

/// Send `bytes` as one connection and return the answer frame as JSON, and any bytes after it.
async fn exchange_bytes(shared: &Arc<Shared>, bytes: &[u8]) -> (Value, Vec<u8>) {
    exchange(shared, bytes, false).await
}

/// [`exchange_bytes`] where the client closes its end after the bytes.
async fn exchange(shared: &Arc<Shared>, bytes: &[u8], close: bool) -> (Value, Vec<u8>) {
    let (mut client, server) = tokio::io::duplex(2 << 20);
    let task = tokio::spawn(handle_connection(server, shared.clone(), None));
    client.write_all(bytes).await.unwrap();
    // a client keeps its end open until it has the answer: the server reads a close as "gone"
    if close {
        client.shutdown().await.unwrap();
    }
    let mut out = Vec::new();
    client.read_to_end(&mut out).await.unwrap();
    task.await.unwrap();
    decode_response_bytes(&out)
}

async fn ask(shared: &Arc<Shared>, cmd: &str, vault: Option<&Path>, args: Value) -> Value {
    let frame = request_frame(
        TOKEN,
        "1",
        cmd,
        vault.map(|v| v.to_str().unwrap()),
        Routing::default(),
        args,
    );
    exchange_bytes(shared, &frame).await.0
}

fn code_of(answer: &Value) -> &str {
    assert_eq!(answer["ok"], false, "{answer}");
    answer["error"]["code"].as_str().unwrap()
}

/// A vault in a temp dir with `Note.md`, `Projects/Alpha.md` and a symlink out of it.
struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    outside: PathBuf,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let root = base.join("vault");
    let outside = base.join("outside");
    std::fs::create_dir_all(root.join("Projects")).unwrap();
    std::fs::create_dir_all(root.join(".obsidian")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(root.join("Note.md"), "private text\n").unwrap();
    std::fs::write(root.join("Projects/Alpha.md"), "# Alpha\n").unwrap();
    std::fs::write(root.join(".obsidian/app.json"), "{}").unwrap();
    std::fs::write(outside.join("secret.md"), "secret\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, root.join("out")).unwrap();
    Fixture {
        _dir: dir,
        root,
        outside,
    }
}

// ---------- the shared vectors ----------

#[test]
fn the_server_admits_every_vector_request_and_the_client_encodes_it_exactly() {
    let v = vectors();
    assert_eq!(v["version"], protocol::VERSION);
    assert_eq!(v["maxMessageBytes"], protocol::MAX_MESSAGE_BYTES);
    let s = shared(Arc::new(FakeHost::default()));
    assert_eq!(s.token, v["token"].as_str().unwrap());
    for case in v["requests"].as_array().unwrap() {
        let frame = hex_bytes(case["frameHex"].as_str().unwrap());
        let value = protocol::decode_frame_bytes(&frame).expect("a frame");
        let request: Request = protocol::from_wire(value.clone()).unwrap();
        let admitted =
            admit(&s, value).unwrap_or_else(|r| panic!("{}: {:?}", case["name"], r.error));
        assert_eq!(admitted.command.name(), case["cmd"].as_str().unwrap());
        assert_eq!(
            admitted.request.vault,
            case["vault"].as_str().map(str::to_string)
        );
        assert_eq!(
            request.routing,
            serde_json::from_value::<Routing>(case.get("routing").cloned().unwrap_or(json!({})))
                .unwrap()
        );
        // the client's own encoder produces the same bytes for the same fields
        let args = match &request.args {
            rmpv::Value::Map(_) => request.args.clone(),
            _ => unreachable!(),
        };
        let encoded = client::encode_request(
            TOKEN,
            case["cmd"].as_str().unwrap(),
            case["vault"].as_str(),
            &request.routing,
            args,
        )
        .unwrap();
        assert_eq!(encoded, frame, "{}", case["name"]);
    }
}

#[test]
fn the_server_encodes_every_vector_response_and_the_client_decodes_it() {
    for case in vectors()["responses"].as_array().unwrap() {
        let frame = hex_bytes(case["frameHex"].as_str().unwrap());
        let value = protocol::decode_frame_bytes(&frame).expect("a frame");
        let response: Response = protocol::from_wire(value).unwrap();
        assert_eq!(response.id, case["id"].as_str().unwrap());
        match (&response.outcome, case["ok"].as_bool().unwrap()) {
            (Ok(result), true) => assert_eq!(wire_json(result.clone()), case["result"]),
            (Err(e), false) => {
                assert_eq!(e.code, case["code"].as_str().unwrap());
                assert_eq!(e.message, case["message"].as_str().unwrap());
            }
            _ => panic!("{}: ok does not match", case["name"]),
        }
        let outcome = match &response.outcome {
            Ok(r) => Ok(r.clone()),
            Err(e) => Err(IpcError::new(
                match e.code.as_str() {
                    "unauthorized" => ErrorCode::Unauthorized,
                    other => panic!("add {other} to the test"),
                },
                e.message.clone(),
            )),
        };
        let rebuilt = Response::from_outcome(&response.id, outcome);
        assert_eq!(
            protocol::encode_frame(&rebuilt).unwrap(),
            frame,
            "{}",
            case["name"]
        );
    }
}

#[test]
fn the_vector_refusals_are_refused_with_their_codes() {
    let v = vectors();
    rt().block_on(async {
        let s = shared(Arc::new(FakeHost::default()));
        for case in v["refusals"].as_array().unwrap() {
            let code = case["code"].as_str().unwrap();
            let name = case["name"].as_str().unwrap();
            if let Some(hex) = case["frameHex"].as_str() {
                let bytes = hex_bytes(hex);
                let value = protocol::decode_frame_bytes(&bytes).unwrap();
                let refused = admit(&s, value).expect_err(name);
                assert_eq!(refused.error.code.as_str(), code, "{name}");
            } else {
                let raw = hex_bytes(case["rawHex"].as_str().unwrap());
                let (answer, _) = exchange_bytes(&s, &raw).await;
                assert_eq!(code_of(&answer), code, "{name}");
            }
        }
    });
}

#[cfg(unix)]
#[test]
fn a_foreign_answer_is_not_trusted_by_the_client() {
    let dir = tempfile::tempdir().unwrap();
    // a socket that answers with garbage, an older JSON answer, or another version
    let _ = std::fs::create_dir_all(endpoint::ipc_dir(dir.path()));
    std::fs::write(endpoint::token_path(dir.path()), TOKEN).unwrap();
    let not_a_response = protocol::encode_frame(&json!([1, 2, 3])).unwrap();
    // a positional Response envelope and a positional outcome are both refused
    let positional_response = protocol::encode_frame(&json!([1, "1", { "Ok": {} }])).unwrap();
    let positional_outcome =
        protocol::encode_frame(&json!({ "v": 1, "id": "1", "outcome": ["Ok", {}] })).unwrap();
    // a v=2 whose envelope changed: the version is read before `Response` is decoded
    let foreign_shape = protocol::encode_frame(&json!({ "v": 2, "id": "1", "ok": true })).unwrap();
    let v2_result = protocol::encode_frame(&json!({ "v": 2, "id": "1", "result": {} })).unwrap();
    let other_version = protocol::encode_frame(&Response {
        v: 2,
        id: "1".into(),
        outcome: Ok(wire(json!({}))),
    })
    .unwrap();
    for (bytes, expect) in [
        (
            b"not a frame".to_vec(),
            "the answer is too large".to_string(),
        ),
        (not_a_response, "the answer is not a response".to_string()),
        (
            positional_response,
            "the answer is not a response".to_string(),
        ),
        (
            positional_outcome,
            "the answer is not a response".to_string(),
        ),
        (
            br#"{"v":1,"id":"1","ok":true}"#.to_vec(),
            "different version of the protocol".to_string(),
        ),
        (
            foreign_shape,
            "different version of the protocol".to_string(),
        ),
        (v2_result, "different version of the protocol".to_string()),
        (
            other_version,
            "different version of the protocol".to_string(),
        ),
    ] {
        let socket = endpoint::socket_path(dir.path());
        let _ = std::fs::remove_file(&socket);
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let bytes2 = bytes.clone();
        let t = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut req = [0u8; 256];
            let _ = std::io::Read::read(&mut conn, &mut req);
            let _ = std::io::Write::write_all(&mut conn, &bytes2);
        });
        let err = client::call(
            dir.path(),
            "status",
            None,
            &Routing::default(),
            wire(json!({})),
            Duration::from_secs(1),
        )
        .unwrap_err();
        t.join().unwrap();
        let text = err.to_string();
        assert!(text.contains(&expect), "{expect}: {err:?}");
        if expect.contains("different version") {
            assert!(matches!(err, ClientError::VersionMismatch), "{err:?}");
            assert!(text.contains("restart the app"), "{text}");
        } else {
            assert!(matches!(err, ClientError::Protocol(_)), "{err:?}");
        }
    }
}

/// A valid answer whose payload length low byte is `{` (0x7b) is not an older JSON answer.
#[cfg(unix)]
#[test]
fn a_valid_answer_whose_length_low_byte_is_a_brace_is_accepted() {
    // the exact payload length whose low byte is 0x7b (`{`)
    let response_frame = |len: usize| {
        let build = |pad: usize| {
            let response = Response {
                v: protocol::VERSION,
                id: "1".into(),
                outcome: Ok(wire(json!({ "pad": "x".repeat(pad) }))),
            };
            protocol::encode_frame_unchecked(&response).unwrap()
        };
        let mut pad = len;
        loop {
            let frame = build(pad);
            let got = frame.len() - 4;
            if got == len {
                return frame;
            }
            pad = if got < len {
                pad + (len - got)
            } else {
                pad.saturating_sub(got - len)
            };
            assert!(pad > 0, "cannot reach payload length {len}");
        }
    };
    for len in [123usize, 379] {
        let dir = tempfile::tempdir().unwrap();
        let _ = std::fs::create_dir_all(endpoint::ipc_dir(dir.path()));
        std::fs::write(endpoint::token_path(dir.path()), TOKEN).unwrap();
        let bytes = response_frame(len);
        assert_eq!(bytes[0], b'{', "the low length byte is 0x7b at {len}");
        let socket = endpoint::socket_path(dir.path());
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let t = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut req = [0u8; 256];
            let _ = std::io::Read::read(&mut conn, &mut req);
            let _ = std::io::Write::write_all(&mut conn, &bytes);
        });
        let ok = client::call(
            dir.path(),
            "status",
            None,
            &Routing::default(),
            wire(json!({})),
            Duration::from_secs(1),
        );
        t.join().unwrap();
        assert!(ok.is_ok(), "{len}: {ok:?}");
    }
}

// ---------- the guards ----------

#[test]
fn a_wrong_or_missing_token_gets_one_generic_error_and_the_connection_closes() {
    rt().block_on(async {
        let s = shared(Arc::new(FakeHost::default()));
        for (token, id) in [("nope", "5"), ("", "6")] {
            let frame = request_frame(token, id, "status", None, Routing::default(), json!({}));
            let (answer, rest) = exchange_bytes(&s, &frame).await;
            assert_eq!(code_of(&answer), "unauthorized");
            assert_eq!(answer["id"], id);
            assert_eq!(answer["error"]["message"], "unauthorized", "no detail");
            assert!(rest.is_empty(), "the connection closed after one answer");
        }
    });
}

#[test]
fn an_oversized_frame_is_refused_before_allocation_and_one_at_the_limit_is_read() {
    rt().block_on(async {
        let s = shared(Arc::new(FakeHost::default()));
        let make = |payload_len: usize| {
            let mut pad = String::new();
            // solve the MessagePack string length by growing until the whole frame fits exactly
            let build = |pad: String| {
                let request = Request {
                    v: protocol::VERSION,
                    id: "1".into(),
                    token: TOKEN.into(),
                    cmd: "status".into(),
                    vault: None,
                    routing: Routing::default(),
                    args: wire(json!({ "pad": pad })),
                };
                protocol::encode_frame_unchecked(&request)
            };
            let overhead = build(String::new()).unwrap().len();
            assert!(payload_len > overhead);
            pad.push_str(&"x".repeat(payload_len - overhead));
            let frame = build(pad).unwrap();
            assert_eq!(frame.len(), 4 + payload_len, "exact payload length");
            frame
        };
        // exactly at the limit: past the size check; `status` takes no `pad`, so refused for that
        let (answer, _) = exchange_bytes(&s, &make(protocol::MAX_MESSAGE_BYTES)).await;
        assert_eq!(code_of(&answer), "invalid_args");
        // one byte more: the declared length is refused before a buffer is allocated
        let (answer, _) = exchange_bytes(&s, &make(protocol::MAX_MESSAGE_BYTES + 1)).await;
        assert_eq!(code_of(&answer), "too_large");
        // a declared length over the cap with no payload at all is refused too
        let header = ((protocol::MAX_MESSAGE_BYTES + 1) as u32)
            .to_le_bytes()
            .to_vec();
        let (answer, _) = exchange_bytes(&s, &header).await;
        assert_eq!(code_of(&answer), "too_large");
    });
}

#[test]
fn a_request_that_does_not_arrive_in_time_times_out() {
    rt().block_on(async {
        let s = shared(Arc::new(FakeHost::default()));
        let (mut client, server) = tokio::io::duplex(1024);
        let task = tokio::spawn(handle_connection(server, s, None));
        // the client holds the connection open and sends nothing
        let mut out = Vec::new();
        client.read_to_end(&mut out).await.unwrap();
        task.await.unwrap();
        let (answer, _) = decode_response_bytes(&out);
        assert_eq!(code_of(&answer), "timeout");
    });
}

#[test]
fn garbage_is_a_bad_request() {
    rt().block_on(async {
        let s = shared(Arc::new(FakeHost::default()));
        let (answer, _) = exchange(&s, &[1, 0, 0, 0], true).await;
        assert_eq!(code_of(&answer), "bad_request");
        let (answer, _) = exchange(&s, &[0xff; 3], true).await;
        assert_eq!(code_of(&answer), "bad_request");
        assert_eq!(answer["id"], "");
    });
}

/// A caller that closes while its call waits (ADR 2026-12-02, addendum D8): the command's future is
/// dropped, so its wait ends (the session then sends a later answer as a note) and the connection
/// is finished at once, not at the command's own deadline.
#[test]
fn a_caller_that_closes_during_a_wait_ends_the_wait() {
    rt().block_on(async {
        let host = Arc::new(FakeHost::default());
        let s = shared_with(host, TEST_COMMANDS);
        let before = GONE.load(std::sync::atomic::Ordering::SeqCst);
        let (mut client, server) = tokio::io::duplex(1 << 20);
        let task = tokio::spawn(handle_connection(server, s.clone(), None));
        let frame = request_frame(
            TOKEN,
            "1",
            "test:holds",
            None,
            Routing::default(),
            json!({}),
        );
        client.write_all(&frame).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!task.is_finished(), "the call is waiting");
        drop(client);
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("the connection ended with the caller")
            .unwrap();
        assert_eq!(GONE.load(std::sync::atomic::Ordering::SeqCst), before + 1);
    });
}

#[test]
fn a_command_that_overruns_its_deadline_times_out_and_one_that_panics_fails_its_feature() {
    rt().block_on(async {
        let host = Arc::new(FakeHost::default());
        host.live.lock().push("fixture-hello".into());
        let s = shared_with(host.clone(), TEST_COMMANDS);
        let answer = ask(&s, "test:slow", None, json!({})).await;
        assert_eq!(code_of(&answer), "timeout");
        let answer = ask(&s, "test:panic", None, json!({})).await;
        assert_eq!(code_of(&answer), "internal");
        assert_eq!(*host.panicked.lock(), vec![Some("fixture-hello")]);
    });
}

/// A client writes an enum as its name, or as its name over its value: that is what a command reads.
#[test]
fn an_enum_in_a_commands_arguments_round_trips() {
    rt().block_on(async {
        let s = shared_with(Arc::new(FakeHost::default()), TEST_COMMANDS);
        for (pick, also) in [
            (Pick::First, Some(Pick::Nth(3))),
            (Pick::Nth(7), None),
            (Pick::Nth(1), Some(Pick::First)),
        ] {
            let args = serde_json::to_value(PickArgs { pick, also }).unwrap();
            let answer = ask(&s, "test:picks", None, args.clone()).await;
            assert_eq!(answer["ok"], true, "{answer}");
            assert_eq!(answer["result"], args);
        }
        let answer = ask(&s, "test:picks", None, json!({ "pick": "last" })).await;
        assert_eq!(code_of(&answer), "invalid_args");
    });
}

// ---------- the commands ----------

#[test]
fn status_reports_the_version_the_open_vaults_and_whether_the_vault_is_open() {
    rt().block_on(async {
        let f = fixture();
        let host = FakeHost::with_vault(&f.root);
        let s = shared(host);
        let answer = ask(&s, "status", None, json!({})).await;
        assert_eq!(answer["ok"], true);
        assert_eq!(answer["result"]["version"], "9.9.9");
        assert_eq!(
            answer["result"]["vaults"],
            json!([f.root.to_str().unwrap()])
        );
        assert_eq!(answer["result"]["vaultOpen"], Value::Null);
        let answer = ask(&s, "status", Some(&f.root), json!({})).await;
        assert_eq!(answer["result"]["vaultOpen"], true);
        let closed = f.outside.clone();
        let answer = ask(&s, "status", Some(&closed), json!({})).await;
        assert_eq!(answer["result"]["vaultOpen"], false);
    });
}

/// ADR 2026-12-15: a tool served in-process asks the app through the same dispatcher as the
/// socket, with no connection and no token; its errors read as the socket's, and a chat whose
/// process is gone ends the wait of its command.
#[test]
fn the_in_app_link_dispatches_like_the_socket_and_a_gone_chat_ends_its_wait() {
    use crate::cli::AppLink;
    use std::sync::atomic::{AtomicBool, Ordering};
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(1)
        .build()
        .unwrap();
    let f = fixture();
    let host = FakeHost::with_vault(&f.root);
    let dispatcher = Arc::new(server::Dispatcher::new(
        Registry::new(TEST_COMMANDS.iter()),
        host,
    ));
    let alive = Arc::new(AtomicBool::new(true));
    let link = server::DirectLink::new(
        dispatcher,
        rt.handle().clone(),
        crate::agent::ports::InAppCall {
            chat: "chat-a".into(),
            tool_call: None,
            alive: {
                let alive = Arc::clone(&alive);
                Arc::new(move || alive.load(Ordering::SeqCst))
            },
        },
    );
    let data = tempfile::tempdir().unwrap();
    let env = crate::cli::Env::for_chat(
        data.path().to_path_buf(),
        "chat-a",
        crate::features::scope::Spawner::detached(),
        Arc::new(crate::cli::SocketLink),
    );
    let v = wire_json(
        link.call(
            &env,
            "status",
            Some(&f.root),
            Routing::default(),
            wire(json!({})),
        )
        .unwrap(),
    );
    assert_eq!(v["version"], "9.9.9");
    assert_eq!(v["vaultOpen"], true);
    let remote = |e: ClientError| match e {
        ClientError::Remote(r) => r.code,
        other => panic!("{other:?}"),
    };
    let unknown = link
        .call(&env, "test:nope", None, Routing::default(), wire(json!({})))
        .unwrap_err();
    assert_eq!(remote(unknown), ErrorCode::UnknownCommand.as_str());
    // a wait of a minute ends as soon as the chat's process is gone
    let flip = Arc::clone(&alive);
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        flip.store(false, Ordering::SeqCst);
    });
    let started = std::time::Instant::now();
    let e = link
        .call(
            &env,
            "test:holds",
            None,
            Routing::default(),
            wire(json!({})),
        )
        .unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(remote(e), ErrorCode::Unavailable.as_str());
}

#[test]
fn open_confines_the_path_and_asks_the_window_through_its_open_path() {
    rt().block_on(async {
        let f = fixture();
        let host = FakeHost::with_vault(&f.root);
        let s = shared(host.clone());
        let answer = ask(
            &s,
            "open",
            Some(&f.root),
            json!({"path":"Projects/Alpha.md","newTab":true,"line":4}),
        )
        .await;
        assert_eq!(answer["ok"], true, "{answer}");
        assert_eq!(answer["result"]["path"], "Projects/Alpha.md");
        let calls = host.calls();
        assert_eq!(calls[0].0, "open_window");
        assert_eq!(calls[0].1["focus"], true);
        assert_eq!(calls[1].0, "ask:open");
        assert_eq!(
            calls[1].1["path"],
            f.root.join("Projects/Alpha.md").to_str().unwrap()
        );
        assert_eq!(calls[1].1["newTab"], true);
        assert_eq!(calls[1].1["line"], 4);
        // a vault that is not open yet is opened by `open`
        let closed = tempfile::tempdir().unwrap();
        let closed_root = closed.path().canonicalize().unwrap();
        std::fs::write(closed_root.join("A.md"), "a").unwrap();
        let answer = ask(&s, "open", Some(&closed_root), json!({"path":"A.md"})).await;
        assert_eq!(answer["ok"], true, "{answer}");
        assert!(host.vaults.lock().contains(&closed_root));
    });
}

#[test]
fn open_refuses_both_line_and_anchor_and_unknown_or_missing_arguments() {
    rt().block_on(async {
        let f = fixture();
        let s = shared(FakeHost::with_vault(&f.root));
        let both = ask(
            &s,
            "open",
            Some(&f.root),
            json!({"path":"Note.md","line":2,"anchor":"x"}),
        )
        .await;
        assert_eq!(code_of(&both), "invalid_args");
        let zero = ask(
            &s,
            "open",
            Some(&f.root),
            json!({"path":"Note.md","line":0}),
        )
        .await;
        assert_eq!(code_of(&zero), "invalid_args");
        let extra = ask(
            &s,
            "open",
            Some(&f.root),
            json!({"path":"Note.md","eval":"1"}),
        )
        .await;
        assert_eq!(code_of(&extra), "invalid_args");
        let none = ask(&s, "open", Some(&f.root), json!({})).await;
        assert_eq!(code_of(&none), "invalid_args");
        let no_vault = ask(&s, "open", None, json!({"path":"Note.md"})).await;
        assert_eq!(code_of(&no_vault), "invalid_args");
    });
}

#[test]
fn every_path_argument_is_confined_to_the_vault_and_must_exist() {
    rt().block_on(async {
        let f = fixture();
        let host = FakeHost::with_vault(&f.root);
        let s = shared(host.clone());
        let secret = f.outside.join("secret.md");
        let hostile = [
            ("../outside/secret.md", "invalid_path"),
            (secret.to_str().unwrap(), "invalid_path"),
            ("out/secret.md", "invalid_path"), // a symlink out of the vault
            (".obsidian/app.json", "invalid_path"),
            ("", "invalid_path"),
            ("missing.md", "not_found"),
            ("Projects", "not_found"), // a folder is not a file for `open`
        ];
        for cmd in ["open", "reveal"] {
            for (path, code) in hostile {
                // `reveal` takes folders too
                let expected = if cmd == "reveal" && path == "Projects" {
                    "ok"
                } else {
                    code
                };
                let answer = ask(&s, cmd, Some(&f.root), json!({ "path": path })).await;
                if expected == "ok" {
                    assert_eq!(answer["ok"], true, "{cmd} {path}");
                } else {
                    assert_eq!(code_of(&answer), expected, "{cmd} {path:?}");
                }
            }
        }
        // nothing reached the window for a refused path
        assert!(
            host.calls()
                .iter()
                .all(|(_, d)| !d.to_string().contains("secret")),
            "{:?}",
            host.calls()
        );
    });
}

#[test]
fn reveal_and_active_need_the_vault_to_be_open() {
    rt().block_on(async {
        let f = fixture();
        let s = shared(Arc::new(FakeHost::default())); // no vault open
        let answer = ask(&s, "reveal", Some(&f.root), json!({"path":"Note.md"})).await;
        assert_eq!(code_of(&answer), "vault_not_open");
        let answer = ask(&s, "active", Some(&f.root), json!({})).await;
        assert_eq!(code_of(&answer), "vault_not_open");
        let answer = ask(&s, "active", None, json!({})).await;
        assert_eq!(code_of(&answer), "invalid_args");
    });
}

#[test]
fn active_returns_the_path_kind_and_line_and_never_text() {
    rt().block_on(async {
        let f = fixture();
        let host = FakeHost::with_vault(&f.root);
        // a web handler that wrongly answers with text, a selection and a path outside the vault
        host.answer(
            "active",
            json!({
                "path": f.root.join("Projects/Alpha.md").to_str().unwrap(),
                "kind": "markdown",
                "line": 7,
                "text": "the whole note",
                "selection": "chosen words",
                "extra": {"content": "x"}
            }),
        );
        let s = shared(host.clone());
        let answer = ask(&s, "active", Some(&f.root), json!({})).await;
        assert_eq!(answer["ok"], true, "{answer}");
        let result = answer["result"].as_object().unwrap();
        let mut keys: Vec<_> = result.keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, ["kind", "line", "path"], "exactly these fields");
        assert_eq!(result["path"], "Projects/Alpha.md");
        assert_eq!(result["kind"], "markdown");
        assert_eq!(result["line"], 7);
        assert!(!answer.to_string().contains("whole note"));
        assert!(!answer.to_string().contains("chosen words"));

        host.answer(
            "active",
            json!({"path": f.outside.join("secret.md").to_str().unwrap(), "kind": "not a kind!"}),
        );
        let answer = ask(&s, "active", Some(&f.root), json!({})).await;
        assert_eq!(
            answer["result"],
            json!({"path": null, "kind": null, "line": null})
        );
    });
}

#[test]
fn a_feature_command_is_registered_with_its_feature_and_gone_without_it() {
    rt().block_on(async {
        let host = Arc::new(FakeHost::default());
        let frame = request_frame(
            TOKEN,
            "1",
            "fixture-hello:greet",
            None,
            Routing::default(),
            json!({"name": "Ada"}),
        );
        // the feature is running and live: it works and uses the shared plumbing
        let with = shared_with(host.clone(), FEATURE_COMMANDS);
        host.live.lock().push("fixture-hello".into());
        let (answer, _) = exchange_bytes(&with, &frame).await;
        assert_eq!(answer["result"]["greeting"], "hello Ada");
        // its switch is off or it failed: the command says so
        host.live.lock().clear();
        let (answer, _) = exchange_bytes(&with, &frame).await;
        assert_eq!(code_of(&answer), "feature_off");
        // the feature is not running at all: the command does not exist
        let without = shared(host.clone());
        let (answer, _) = exchange_bytes(&without, &frame).await;
        assert_eq!(code_of(&answer), "unknown_command");
    });
}

#[test]
fn a_contributed_command_cannot_replace_a_core_one() {
    struct Clash;
    impl Rpc for Clash {
        type Args = EmptyArgs;
        type Reply = String;
        fn name(&self) -> &'static str {
            "status"
        }
        fn call(&self, _: Call, _: EmptyArgs) -> BoxFuture<'static, Result<String, IpcError>> {
            boxed(async { Ok("clash".into()) })
        }
    }
    static CLASH_EP: Adapted<Clash> = Adapted::new(
        Clash,
        test_descriptor(VaultRule::Optional, 5_000, Some("fixture-hello")),
    );
    static CLASH: &[IpcCommand] = &[IpcCommand {
        endpoint: &CLASH_EP,
    }];
    let registry = Registry::new(CLASH.iter());
    let status = registry.find("status").unwrap();
    assert_eq!(status.descriptor().feature, None, "the core command stays");
    assert_eq!(
        registry.names().iter().filter(|n| **n == "status").count(),
        1
    );
    assert_eq!(registry.names(), ["status", "open", "reveal", "active"]);
}

/// Every command the socket serves on its token alone, with no chat behind it. ADR 2026-12-02 (shell
/// gate, addenda of 2026-12-08 and 2026-12-23) says what each may do: a new one is a decision
/// recorded there, or is bound to a chat.
#[test]
fn the_commands_served_on_the_token_alone_are_the_ones_the_adr_lists() {
    let registry = Registry::new(crate::features::ipc_commands());
    let mut unbound: Vec<&str> = registry
        .commands()
        .filter(|c| c.descriptor().tools.is_empty())
        .map(|c| c.name())
        .collect();
    unbound.sort_unstable();
    assert_eq!(
        unbound,
        [
            "active",
            "charts:export",
            "charts:preview",
            "excalidraw:export",
            "excalidraw:preview",
            "git:resolve",
            "git:sync",
            "git:tool",
            "open",
            "reveal",
            "status",
        ]
    );
}

/// Every command's `Args` derives `deny_unknown_fields`, and every `ToolBinding.keys` entry is a
/// field of that command's `Args` (ADR 2026-12-20).
#[test]
fn every_commands_args_denies_unknown_fields_and_its_tool_bindings_name_its_fields() {
    let registry = Registry::new(crate::features::ipc_commands());
    let mut checked = 0;
    for endpoint in registry
        .commands()
        .chain(FEATURE_COMMANDS.iter().map(|c| c.endpoint))
    {
        endpoint
            .check_arg_keys(&[])
            .unwrap_or_else(|e| panic!("{}", e));
        for binding in endpoint.descriptor().tools {
            endpoint
                .check_arg_keys(binding.keys)
                .unwrap_or_else(|e| panic!("{}", e));
            checked += 1;
        }
    }
    assert!(checked >= 5, "the agent's tools are checked too: {checked}");
}

#[test]
fn a_missing_required_argument_is_invalid_args() {
    rt().block_on(async {
        let host = Arc::new(FakeHost::default());
        host.live.lock().push("fixture-hello".into());
        let s = shared_with(host, FEATURE_COMMANDS);
        let answer = ask(&s, "fixture-hello:greet", None, json!({})).await;
        assert_eq!(code_of(&answer), "invalid_args");
        let answer = ask(&s, "fixture-hello:greet", None, json!({"name": 7})).await;
        assert_eq!(code_of(&answer), "invalid_args");
    });
}

/// The raw token and version are checked before the typed `Request` decode, so a future
/// version whose envelope shape changed still gets `unsupported_version`, a bad token gets
/// `unauthorized` (token first), and only a valid-shape request reaches the command checks.
#[test]
fn admit_checks_the_raw_token_and_version_before_decoding_the_request() {
    let s = shared(Arc::new(FakeHost::default()));
    for (value, code) in [
        (json!({"v": 2, "token": TOKEN}), "unsupported_version"),
        (json!({"v": 1, "token": "wrong"}), "unauthorized"),
        (
            json!({"v": 2, "id": "1", "token": TOKEN, "cmd": "status", "routing": {}, "args": {}}),
            "unsupported_version",
        ),
        (json!({"v": 2, "token": "wrong"}), "unauthorized"),
        (
            json!({"v": 1, "id": "1", "token": "wrong", "cmd": "status", "routing": {}, "args": {}}),
            "unauthorized",
        ),
    ] {
        let refused = admit(&s, wire(value.clone())).expect_err(&value.to_string());
        assert_eq!(refused.error.code.as_str(), code, "{value}");
    }
}

#[test]
fn a_wrong_typed_routing_field_is_a_bad_request() {
    rt().block_on(async {
        let s = shared(Arc::new(FakeHost::default()));
        let value = wire(json!({
            "v": protocol::VERSION,
            "id": "1",
            "token": TOKEN,
            "cmd": "status",
            "routing": {"chat_key": 7},
            "args": {},
        }));
        let refused = admit(&s, value).expect_err("an integer routing key");
        assert_eq!(refused.error.code, ErrorCode::BadRequest);
        assert_eq!(refused.id, "");
    });
}

/// Named maps only (ADR 2026-12-20): positional arrays are refused at the envelope, at the
/// nested `routing` struct and at the command's `Args` boundary.
#[test]
fn positional_arrays_are_refused_at_the_envelope_routing_and_args_boundaries() {
    rt().block_on(async {
        let s = shared(Arc::new(FakeHost::default()));
        let positional = protocol::encode_frame(&json!([
            protocol::VERSION,
            "1",
            TOKEN,
            "status",
            null,
            {},
            {}
        ]))
        .unwrap();
        let (answer, _) = exchange_bytes(&s, &positional).await;
        assert_eq!(code_of(&answer), "bad_request");
        let args = request_frame(TOKEN, "1", "status", None, Routing::default(), json!([]));
        let (answer, _) = exchange_bytes(&s, &args).await;
        assert_eq!(code_of(&answer), "invalid_args");
        let routing = wire(json!({
            "v": protocol::VERSION,
            "id": "1",
            "token": TOKEN,
            "cmd": "status",
            "routing": ["chat-a"],
            "args": {},
        }));
        let frame = protocol::encode_frame(&routing).unwrap();
        let (answer, _) = exchange_bytes(&s, &frame).await;
        assert_eq!(code_of(&answer), "bad_request");
        let refused = admit(&s, routing).expect_err("a positional routing");
        assert_eq!(refused.error.code, ErrorCode::BadRequest);
    });
}

#[test]
fn a_reserved_routing_key_in_arguments_is_refused_for_a_core_and_a_feature_command() {
    rt().block_on(async {
        let host = Arc::new(FakeHost::default());
        host.live.lock().push("fixture-hello".into());
        let s = shared_with(host.clone(), &[]);
        let answer = ask(&s, "status", None, json!({"chat": "chat-a"})).await;
        assert_eq!(code_of(&answer), "invalid_args");
        assert_eq!(answer["id"], "1");
        let s = shared_with(host, FEATURE_COMMANDS);
        let answer = ask(
            &s,
            "fixture-hello:greet",
            None,
            json!({"name": "Ada", "session": "ses_1"}),
        )
        .await;
        assert_eq!(code_of(&answer), "invalid_args");
        assert_eq!(answer["id"], "1");
    });
}

// ---------- logging ----------

#[derive(Clone, Default)]
struct LogBuf(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for LogBuf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuf {
    type Writer = LogBuf;
    fn make_writer(&'a self) -> LogBuf {
        self.clone()
    }
}

#[test]
fn the_log_has_the_command_name_outcome_and_duration_and_never_args_paths_or_the_token() {
    let f = fixture();
    let host = FakeHost::with_vault(&f.root);
    std::fs::write(f.root.join("Quiet secret title.md"), "x").unwrap();
    let s = shared(host);
    // tracing caches, per call site, whether any subscriber wants it; tests running in parallel
    // reach the same call site without one and can leave it cached as "never" for a moment. An
    // empty capture is that race, not a missing log line: a new subscriber rebuilds the cache.
    let log = (0..10)
        .find_map(|_| {
            let buf = LogBuf::default();
            let subscriber = tracing_subscriber::fmt()
                .with_writer(buf.clone())
                .with_max_level(tracing::Level::INFO)
                .finish();
            tracing::subscriber::with_default(subscriber, || {
                rt().block_on(async {
                    ask(
                        &s,
                        "open",
                        Some(&f.root),
                        json!({"path":"Quiet secret title.md","anchor":"private-heading"}),
                    )
                    .await;
                    ask(
                        &s,
                        "open",
                        Some(&f.root),
                        json!({"path":"../outside/secret.md"}),
                    )
                    .await;
                    // an unauthorized request that names a command of its own invention
                    let frame = request_frame(
                        "guess-1234",
                        "9",
                        "evil-command-name",
                        None,
                        Routing::default(),
                        json!({}),
                    );
                    exchange_bytes(&s, &frame).await;
                });
            });
            let log = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
            (!log.is_empty()).then_some(log)
        })
        .expect("the server logged nothing");
    assert!(
        log.contains("command=\"open\"") || log.contains("command=open"),
        "{log}"
    );
    assert!(
        log.contains("outcome=\"ok\"") || log.contains("outcome=ok"),
        "{log}"
    );
    assert!(
        log.contains("outcome=\"invalid_path\"") || log.contains("outcome=invalid_path"),
        "{log}"
    );
    assert!(log.contains("duration_ms"), "{log}");
    assert!(log.contains("unauthorized"), "{log}");
    for secret in [
        "Quiet secret title",
        "private-heading",
        "outside",
        f.root.to_str().unwrap(),
        TOKEN,
        "guess-1234",
        "evil-command-name",
    ] {
        assert!(!log.contains(secret), "the log must not leak secrets");
    }
}

// ---------- the window bridge ----------

#[test]
fn the_bridge_waits_for_a_ready_window_and_only_that_window_can_answer() {
    rt().block_on(async {
        let bridge = Arc::new(WindowBridge::default());
        let sent = Arc::new(Mutex::new(Vec::<(String, String, Value)>::new()));
        let asker = {
            let (bridge, sent) = (bridge.clone(), sent.clone());
            tokio::spawn(async move {
                bridge
                    .ask("w-1", "open", json!({"a": 1}), |id, topic, payload| {
                        sent.lock().push((id.into(), topic.into(), payload));
                        Ok(())
                    })
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            sent.lock().is_empty(),
            "nothing is sent to a window that is not ready"
        );
        bridge.mark_ready("w-1");
        tokio::time::sleep(Duration::from_millis(50)).await;
        let (id, topic, payload) = sent.lock()[0].clone();
        assert_eq!((topic.as_str(), payload), ("open", json!({"a": 1})));
        assert!(
            !bridge.reply("w-2", &id, Ok(json!("spoofed"))),
            "another window is not heard"
        );
        assert!(!bridge.reply("w-1", "unknown-id", Ok(json!(1))));
        assert!(bridge.reply("w-1", &id, Ok(json!({"done": true}))));
        assert_eq!(asker.await.unwrap().unwrap(), json!({"done": true}));
        assert!(!bridge.reply("w-1", &id, Ok(json!(2))), "answered once");
    });
}

#[test]
fn a_window_that_closes_fails_what_it_owed_and_a_dropped_ask_leaves_nothing_behind() {
    rt().block_on(async {
        let bridge = Arc::new(WindowBridge::default());
        bridge.mark_ready("w-1");
        let asker = {
            let bridge = bridge.clone();
            tokio::spawn(async move {
                bridge
                    .ask("w-1", "active", json!({}), |_, _, _| Ok(()))
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(30)).await;
        bridge.forget("w-1");
        let err = asker.await.unwrap().unwrap_err();
        assert_eq!(err.code, ErrorCode::Unavailable);

        // a timed-out command drops its ask: the pending entry goes with it
        bridge.mark_ready("w-1");
        let id = Arc::new(Mutex::new(String::new()));
        let id2 = id.clone();
        let slow = bridge.ask("w-1", "x", json!({}), move |i, _, _| {
            *id2.lock() = i.into();
            Ok(())
        });
        let _ = tokio::time::timeout(Duration::from_millis(30), slow).await;
        assert!(
            !bridge.reply("w-1", &id.lock(), Ok(json!(1))),
            "no pending request is left"
        );

        // an emit that fails is reported as unavailable
        let err = bridge
            .ask("w-1", "x", json!({}), |_, _, _| Err("gone".into()))
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Unavailable);
    });
}

#[test]
fn tokens_compare_whole_and_in_constant_shape() {
    assert!(protocol::token_matches("abc", "abc"));
    assert!(!protocol::token_matches("abc", "abd"));
    assert!(!protocol::token_matches("abc", "ab"));
    assert!(!protocol::token_matches("abc", ""));
    assert_ne!(endpoint::new_token(), endpoint::new_token());
    assert_eq!(endpoint::new_token().len(), 32);
}

#[test]
fn an_answer_too_large_for_the_wire_becomes_an_error_not_a_truncation() {
    rt().block_on(async {
        let host = Arc::new(FakeHost::default());
        let s = shared_with(host, TEST_COMMANDS);
        let answer = ask(&s, "test:big", None, json!({})).await;
        assert_eq!(code_of(&answer), "too_large");
    });
}

/// A near-limit request whose `id` holds most of its bytes still gets its `too_large` refusal: the
/// fallback uses an empty id so its own frame cannot exceed the cap and panic the connection.
#[test]
fn an_answer_too_large_with_a_huge_request_id_answers_too_large_not_a_panic() {
    rt().block_on(async {
        let host = Arc::new(FakeHost::default());
        let s = shared_with(host, TEST_COMMANDS);
        let build = |id_len: usize| Request {
            v: protocol::VERSION,
            id: "x".repeat(id_len),
            token: TOKEN.into(),
            cmd: "test:big".into(),
            vault: None,
            routing: Routing::default(),
            args: wire(json!({})),
        };
        let sample = protocol::encode_frame_unchecked(&build(70_000)).unwrap();
        let overhead = sample.len() - 4 - 70_000;
        let id_len = protocol::MAX_MESSAGE_BYTES - overhead;
        let frame = protocol::encode_frame_unchecked(&build(id_len)).unwrap();
        assert_eq!(
            frame.len(),
            4 + protocol::MAX_MESSAGE_BYTES,
            "the request is at the cap"
        );
        let (answer, _) = exchange_bytes(&s, &frame).await;
        assert_eq!(code_of(&answer), "too_large");
        assert_eq!(
            answer["id"], "",
            "the refusal does not echo a near-limit id"
        );
    });
}

// ---------- the endpoint and the client, over a real Unix socket ----------

#[cfg(unix)]
mod unix {
    use super::*;
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};

    fn mode(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    /// A runtime that runs on its own thread, so the blocking client can talk to it.
    pub struct Runtime {
        pub handle: tokio::runtime::Handle,
        stop: Option<tokio::sync::oneshot::Sender<()>>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Runtime {
        pub fn new() -> Runtime {
            let (tx, rx) = std::sync::mpsc::channel();
            let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
            let thread = std::thread::spawn(move || {
                let rt = rt();
                tx.send(rt.handle().clone()).unwrap();
                rt.block_on(async {
                    let _ = stopped.await;
                });
            });
            Runtime {
                handle: rx.recv().unwrap(),
                stop: Some(stop),
                thread: Some(thread),
            }
        }
    }

    impl Drop for Runtime {
        fn drop(&mut self) {
            let _ = self.stop.take().unwrap().send(());
            self.thread.take().unwrap().join().unwrap();
        }
    }

    /// A running server in `dir`, the way the app starts it.
    pub fn serve(dir: &Path, host: Arc<FakeHost>, rt: &Runtime) -> server::ServerHandle {
        server::start(
            &rt.handle,
            dir,
            Arc::new(server::Dispatcher::new(Registry::new([]), host)),
        )
        .unwrap()
    }

    #[test]
    fn the_endpoint_is_owner_only_and_a_stale_socket_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        // a previous launch crashed and left a socket nobody listens on
        std::fs::create_dir_all(endpoint::ipc_dir(&data)).unwrap();
        drop(std::os::unix::net::UnixListener::bind(endpoint::socket_path(&data)).unwrap());
        assert!(endpoint::socket_path(&data).exists());

        let data_mode = mode(&data);
        let (listener, token) = endpoint::bind_unix(&data).unwrap();
        assert_eq!(mode(&endpoint::ipc_dir(&data)), 0o700, "the ipc dir");
        assert_eq!(
            mode(&data),
            data_mode,
            "the app data dir itself is not touched"
        );
        assert_eq!(mode(&endpoint::socket_path(&data)), 0o600, "the socket");
        assert_eq!(mode(&endpoint::token_path(&data)), 0o600, "the token");
        assert!(std::fs::metadata(endpoint::socket_path(&data))
            .unwrap()
            .file_type()
            .is_socket());
        assert_eq!(
            std::fs::read_to_string(endpoint::token_path(&data)).unwrap(),
            token
        );
        assert_eq!(endpoint::read_token(&data).as_deref(), Some(token.as_str()));
        // no temp file is left beside it
        let names: Vec<_> = std::fs::read_dir(endpoint::ipc_dir(&data))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names.len(), 2, "{names:?}");
        drop(listener);
    }

    #[test]
    fn a_live_socket_and_a_file_that_is_not_a_socket_are_never_taken_over() {
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join("live");
        let (_listener, token) = endpoint::bind_unix(&live).unwrap();
        let err = endpoint::bind_unix(&live).unwrap_err();
        assert!(matches!(err, endpoint::EndpointError::InUse(_)), "{err}");
        assert_eq!(
            std::fs::read_to_string(endpoint::token_path(&live)).unwrap(),
            token,
            "the live server keeps its token"
        );

        let other = dir.path().join("other");
        std::fs::create_dir_all(endpoint::ipc_dir(&other)).unwrap();
        std::fs::write(endpoint::socket_path(&other), "mine").unwrap();
        assert!(endpoint::bind_unix(&other).is_err());
        assert_eq!(
            std::fs::read_to_string(endpoint::socket_path(&other)).unwrap(),
            "mine"
        );
    }

    #[test]
    fn every_launch_gets_a_new_token() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("d");
        let (first_listener, first) = endpoint::bind_unix(&data).unwrap();
        drop(first_listener); // the first launch is gone; its socket file stays behind
        let (_second_listener, second) = endpoint::bind_unix(&data).unwrap();
        assert_ne!(first, second);
        assert_eq!(
            endpoint::read_token(&data).unwrap(),
            second,
            "the file holds the newest token"
        );
    }

    #[test]
    fn a_socket_path_too_long_for_the_os_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let long = dir.path().join("x".repeat(120));
        let err = endpoint::bind_unix(&long).unwrap_err();
        assert!(err.to_string().contains("too long"), "{err}");
    }

    #[test]
    fn the_real_default_socket_path_fits_the_os_limit() {
        // the macOS default is `~/Library/Application Support/com.writer-computer/ipc/ipc.sock`;
        // a 24-character user name is already longer than most real ones
        let home = format!("/Users/{}", "u".repeat(24));
        let data = PathBuf::from(&home)
            .join("Library/Application Support")
            .join(crate::index::RELEASE_IDENTIFIER);
        let len = endpoint::socket_path(&data).as_os_str().len();
        assert!(len < endpoint::MAX_SOCKET_PATH, "{len}");
        // and the actual one of this machine
        if let Ok(real) = crate::index::cli_app_data_dir() {
            assert!(endpoint::socket_path(&real).as_os_str().len() < endpoint::MAX_SOCKET_PATH);
        }
    }

    #[test]
    fn the_ipc_folder_is_created_and_a_wrong_mode_is_corrected() {
        let dir = tempfile::tempdir().unwrap();
        let ipc = endpoint::ipc_dir(dir.path());
        std::fs::create_dir_all(&ipc).unwrap();
        std::fs::set_permissions(&ipc, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (_l, _t) = endpoint::bind_unix(dir.path()).unwrap();
        assert_eq!(mode(&ipc), 0o700);
    }

    #[test]
    fn the_client_talks_to_the_server_and_a_stopped_server_is_not_running() {
        let f = fixture();
        let data = tempfile::tempdir().unwrap();
        let host = FakeHost::with_vault(&f.root);
        host.answer("active", json!({"path": f.root.join("Note.md").to_str().unwrap(), "kind": "markdown", "line": 3}));
        let rt = Runtime::new();
        let handle = serve(data.path(), host.clone(), &rt);
        let vault = f.root.to_str().unwrap();
        let wait = Duration::from_secs(5);

        let status = wire_json(
            client::call(
                data.path(),
                "status",
                Some(vault),
                &Routing::default(),
                wire(json!({})),
                wait,
            )
            .unwrap(),
        );
        assert_eq!(status["version"], "9.9.9");
        assert_eq!(status["vaultOpen"], true);

        let opened = wire_json(
            client::call(
                data.path(),
                "open",
                Some(vault),
                &Routing::default(),
                wire(json!({"path": "Note.md"})),
                wait,
            )
            .unwrap(),
        );
        assert_eq!(opened["path"], "Note.md");

        let active = wire_json(
            client::call(
                data.path(),
                "active",
                Some(vault),
                &Routing::default(),
                wire(json!({})),
                wait,
            )
            .unwrap(),
        );
        assert_eq!(
            active,
            json!({"path": "Note.md", "kind": "markdown", "line": 3})
        );

        match client::call(
            data.path(),
            "open",
            Some(vault),
            &Routing::default(),
            wire(json!({"path": "../outside/secret.md"})),
            wait,
        ) {
            Err(ClientError::Remote(e)) => assert_eq!(e.code, "invalid_path"),
            other => panic!("{other:?}"),
        }

        // the token the app rotated is picked up: a stale one is re-read once
        std::fs::write(endpoint::token_path(data.path()), "stale").unwrap();
        assert!(matches!(
            client::call(
                data.path(),
                "status",
                None,
                &Routing::default(),
                wire(json!({})),
                wait
            ),
            Err(ClientError::Remote(e)) if e.code == "unauthorized"
        ));

        handle.stop();
        assert!(!endpoint::socket_path(data.path()).exists());
        assert!(!endpoint::token_path(data.path()).exists());
        assert_eq!(
            client::call(
                data.path(),
                "status",
                None,
                &Routing::default(),
                wire(json!({})),
                wait
            ),
            Err(ClientError::NotRunning)
        );
    }

    #[test]
    fn no_token_or_a_socket_nobody_listens_on_is_not_running() {
        let data = tempfile::tempdir().unwrap();
        let wait = Duration::from_secs(1);
        assert_eq!(
            client::call(
                data.path(),
                "status",
                None,
                &Routing::default(),
                wire(json!({})),
                wait
            ),
            Err(ClientError::NotRunning),
            "no token file"
        );
        // a crashed app: token and socket file remain, nothing listens
        std::fs::create_dir_all(endpoint::ipc_dir(data.path())).unwrap();
        std::fs::write(endpoint::token_path(data.path()), TOKEN).unwrap();
        assert_eq!(
            client::call(
                data.path(),
                "status",
                None,
                &Routing::default(),
                wire(json!({})),
                wait
            ),
            Err(ClientError::NotRunning),
            "no socket"
        );
        drop(std::os::unix::net::UnixListener::bind(endpoint::socket_path(data.path())).unwrap());
        assert_eq!(
            client::call(
                data.path(),
                "status",
                None,
                &Routing::default(),
                wire(json!({})),
                wait
            ),
            Err(ClientError::NotRunning),
            "a stale socket"
        );
    }

    #[test]
    fn a_server_that_never_answers_makes_the_client_report_the_restart_hint() {
        let data = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(endpoint::ipc_dir(data.path())).unwrap();
        std::fs::write(endpoint::token_path(data.path()), TOKEN).unwrap();
        let listener =
            std::os::unix::net::UnixListener::bind(endpoint::socket_path(data.path())).unwrap();
        let keep = std::thread::spawn(move || {
            let (_conn, _) = listener.accept().unwrap();
            std::thread::sleep(Duration::from_millis(600));
        });
        let started = std::time::Instant::now();
        let r = client::call(
            data.path(),
            "status",
            None,
            &Routing::default(),
            wire(json!({})),
            Duration::from_millis(200),
        );
        assert_eq!(r, Err(ClientError::NoAnswer));
        let text = r.unwrap_err().to_string();
        assert!(
            text.contains("did not answer in time") && text.contains("restart the app"),
            "{text}"
        );
        assert!(started.elapsed() < Duration::from_millis(550));
        keep.join().unwrap();
    }

    /// A frame that started arriving and then stalls is a plain timeout, never the restart hint.
    #[test]
    fn a_stalled_answer_after_one_byte_is_a_plain_timeout() {
        let data = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(endpoint::ipc_dir(data.path())).unwrap();
        std::fs::write(endpoint::token_path(data.path()), TOKEN).unwrap();
        let listener =
            std::os::unix::net::UnixListener::bind(endpoint::socket_path(data.path())).unwrap();
        let keep = std::thread::spawn(move || {
            use std::io::Write;
            let (mut conn, _) = listener.accept().unwrap();
            let _ = conn.write_all(b"{");
            std::thread::sleep(Duration::from_millis(600));
        });
        let r = client::call(
            data.path(),
            "status",
            None,
            &Routing::default(),
            wire(json!({})),
            Duration::from_millis(200),
        );
        assert_eq!(r, Err(ClientError::Timeout));
        let text = r.unwrap_err().to_string();
        assert!(!text.contains("restart"), "{text}");
        keep.join().unwrap();
    }

    /// A client that connected before the stop and sends its request after it gets no command run.
    #[test]
    fn a_connection_made_before_the_stop_begins_no_command_after_it() {
        use std::io::{Read, Write};
        let data = tempfile::tempdir().unwrap();
        let f = fixture();
        let rt = Runtime::new();
        let handle = serve(data.path(), FakeHost::with_vault(&f.root), &rt);
        let token = endpoint::read_token(data.path()).unwrap();
        let socket = endpoint::socket_path(data.path());
        let frame =
            client::encode_request(&token, "status", None, &Routing::default(), wire(json!({})))
                .unwrap();
        let connect = || std::os::unix::net::UnixStream::connect(&socket).unwrap();
        let ask = |mut s: std::os::unix::net::UnixStream| {
            s.write_all(&frame).unwrap();
            let mut out = Vec::new();
            s.read_to_end(&mut out).unwrap();
            decode_response_bytes(&out).0
        };
        let early = connect();
        // connections are taken in order: once this one is answered, the first is taken
        assert_eq!(ask(connect())["ok"], true);
        handle.stop();
        assert_eq!(code_of(&ask(early)), "unavailable");
    }

    #[test]
    fn a_new_launch_serves_with_a_new_token_and_the_old_one_is_refused() {
        let data = tempfile::tempdir().unwrap();
        let f = fixture();
        let host = FakeHost::with_vault(&f.root);
        let rt = Runtime::new();
        let first = serve(data.path(), host.clone(), &rt);
        let old = endpoint::read_token(data.path()).unwrap();
        first.stop();
        let _second = serve(data.path(), host, &rt);
        let new = endpoint::read_token(data.path()).unwrap();
        assert_ne!(old, new);
        // a raw request with the old token
        use std::io::{Read, Write};
        let mut s =
            std::os::unix::net::UnixStream::connect(endpoint::socket_path(data.path())).unwrap();
        let frame =
            client::encode_request(&old, "status", None, &Routing::default(), wire(json!({})))
                .unwrap();
        s.write_all(&frame).unwrap();
        let mut out = Vec::new();
        s.read_to_end(&mut out).unwrap();
        let (answer, _) = decode_response_bytes(&out);
        assert_eq!(code_of(&answer), "unauthorized");
    }
}

// ---------- the CLI over the socket ----------

#[cfg(unix)]
mod cli {
    use super::unix::{serve, Runtime};
    use super::*;
    use crate::cli::{
        execute, Clipboard, Env, Outcome, EXIT_FAIL, EXIT_NOT_RUNNING, EXIT_OK, EXIT_USAGE,
    };
    use crate::writer_cli::{LaunchError, Launcher};
    use std::cell::RefCell;
    use std::rc::Rc;

    struct NoClipboard;
    impl Clipboard for NoClipboard {
        fn copy(&self, _: &str) -> Result<(), String> {
            Err("no clipboard in tests".into())
        }
    }

    /// Records what it was asked to launch; `on_launch` plays the app coming up.
    struct FakeLauncher {
        launched: Rc<RefCell<Vec<Option<PathBuf>>>>,
        on_launch: Box<dyn Fn()>,
        fail: bool,
    }

    impl Launcher for FakeLauncher {
        fn launch(&self, target: Option<&Path>) -> Result<(), LaunchError> {
            self.launched
                .borrow_mut()
                .push(target.map(Path::to_path_buf));
            if self.fail {
                return Err(LaunchError::AppNotFound("Writer is not installed".into()));
            }
            (self.on_launch)();
            Ok(())
        }
    }

    struct Cli {
        vault: Fixture,
        data: tempfile::TempDir,
        launched: Rc<RefCell<Vec<Option<PathBuf>>>>,
    }

    impl Cli {
        fn new() -> Cli {
            Cli {
                vault: fixture(),
                data: tempfile::tempdir().unwrap(),
                launched: Rc::default(),
            }
        }

        fn run_with(&self, line: &[&str], launcher: FakeLauncher, wait: Duration) -> Outcome {
            let env = Env {
                clipboard: Box::new(NoClipboard),
                launcher: Box::new(launcher),
                launch_wait: wait,
                ..Env::for_tests(Some(self.data.path().to_path_buf()))
            };
            let argv: Vec<String> = line.iter().map(|s| s.to_string()).collect();
            execute(&argv, &self.vault.root, &env)
        }

        fn launcher(&self, on_launch: impl Fn() + 'static) -> FakeLauncher {
            FakeLauncher {
                launched: self.launched.clone(),
                on_launch: Box::new(on_launch),
                fail: false,
            }
        }

        fn run(&self, line: &[&str]) -> Outcome {
            self.run_with(line, self.launcher(|| {}), Duration::from_millis(300))
        }
    }

    #[test]
    fn without_the_app_every_app_command_says_so_with_its_own_exit_code() {
        let c = Cli::new();
        for line in [
            &["status"][..],
            &["open", "path=Note.md"],
            &["reveal", "path=Note.md"],
            &["active"],
        ] {
            let o = c.run(line);
            assert_eq!(o.code, EXIT_NOT_RUNNING, "{line:?}");
            assert_eq!(o.stderr, "writer: Writer is not running\n", "{line:?}");
            assert!(o.stdout.is_empty());
        }
        assert_ne!(EXIT_NOT_RUNNING, EXIT_USAGE);
        assert_ne!(EXIT_NOT_RUNNING, EXIT_FAIL);
        assert!(
            c.launched.borrow().is_empty(),
            "nothing starts the app without --launch"
        );
        // a bad invocation is still a usage error, before the app is looked for
        assert_eq!(c.run(&["open"]).code, EXIT_USAGE);
        assert_eq!(c.run(&["open", "path=Note.md", "line=0"]).code, EXIT_USAGE);
        assert_eq!(
            c.run(&["files", "--launch"]).code,
            EXIT_USAGE,
            "--launch only where listed"
        );
    }

    #[test]
    fn the_app_commands_reach_the_running_app() {
        let c = Cli::new();
        let host = FakeHost::with_vault(&c.vault.root);
        host.answer("active", json!({"path": c.vault.root.join("Projects/Alpha.md").to_str().unwrap(), "kind": "markdown", "line": 12}));
        let rt = Runtime::new();
        let _server = serve(c.data.path(), host.clone(), &rt);

        let o = c.run(&["status"]);
        assert_eq!(o.code, EXIT_OK, "{}", o.stderr);
        assert!(
            o.stdout.starts_with("Writer 9.9.9 is running\n"),
            "{}",
            o.stdout
        );
        assert!(o
            .stdout
            .contains(&format!("vault\t{}", c.vault.root.display())));
        assert!(o.stdout.contains("this vault is open"));
        let o = c.run(&["status", "format=json"]);
        let v: Value = serde_json::from_str(&o.stdout).unwrap();
        assert_eq!(v["vaultOpen"], true);

        let o = c.run(&["open", "path=Projects/Alpha.md", "line=3", "newtab"]);
        assert_eq!(o.code, EXIT_OK, "{}", o.stderr);
        assert_eq!(o.stdout, "Opened Projects/Alpha.md\n");
        let asked = host
            .calls()
            .into_iter()
            .find(|(w, _)| w == "ask:open")
            .unwrap()
            .1;
        assert_eq!(
            (asked["newTab"].clone(), asked["line"].clone()),
            (json!(true), json!(3))
        );

        let o = c.run(&["reveal", "path=Projects"]);
        assert_eq!(o.stdout, "Revealed Projects\n", "{}", o.stderr);

        let o = c.run(&["active"]);
        assert_eq!(
            o.stdout,
            "path\tProjects/Alpha.md\nkind\tmarkdown\nline\t12\n"
        );
        let o = c.run(&["active", "format=json"]);
        assert_eq!(
            serde_json::from_str::<Value>(&o.stdout).unwrap(),
            json!({"path": "Projects/Alpha.md", "kind": "markdown", "line": 12})
        );
        host.answer("active", json!({}));
        assert_eq!(c.run(&["active"]).stdout, "No active note\n");

        // an error from the app is a failure with its message
        let o = c.run(&["open", "path=nope.md"]);
        assert_eq!(o.code, EXIT_FAIL);
        assert!(o.stderr.contains("file not found"), "{}", o.stderr);
        let o = c.run(&["open", "path=../outside/secret.md"]);
        assert_eq!(o.code, EXIT_FAIL, "{}", o.stderr);
    }

    #[test]
    fn open_resolves_a_file_name_like_a_wikilink_before_asking_the_app() {
        let c = Cli::new();
        let host = FakeHost::with_vault(&c.vault.root);
        let rt = Runtime::new();
        let _server = serve(c.data.path(), host.clone(), &rt);
        let o = c.run(&["open", "file=Alpha"]);
        assert_eq!(o.code, EXIT_OK, "{}", o.stderr);
        assert_eq!(o.stdout, "Opened Projects/Alpha.md\n");
    }

    #[test]
    fn open_launch_starts_the_app_on_the_vault_waits_for_its_socket_and_opens() {
        let c = Cli::new();
        let host = FakeHost::with_vault(&c.vault.root);
        let rt = Runtime::new();
        let started: Rc<RefCell<Option<server::ServerHandle>>> = Rc::default();
        let (dir, host2, handle, started2) = (
            c.data.path().to_path_buf(),
            host.clone(),
            rt.handle.clone(),
            started.clone(),
        );
        // the app comes up a moment after it was launched
        let launcher = c.launcher(move || {
            let (dir, host, handle, started) =
                (dir.clone(), host2.clone(), handle.clone(), started2.clone());
            // `Rc` stays on this thread: start from here after a short pause the poll must bridge
            std::thread::sleep(Duration::from_millis(400));
            *started.borrow_mut() = Some(
                server::start(
                    &handle,
                    &dir,
                    Arc::new(server::Dispatcher::new(Registry::new([]), host)),
                )
                .unwrap(),
            );
        });
        let o = c.run_with(
            &["open", "path=Note.md", "--launch"],
            launcher,
            Duration::from_secs(10),
        );
        assert_eq!(o.code, EXIT_OK, "{}", o.stderr);
        assert_eq!(o.stdout, "Opened Note.md\n");
        assert_eq!(
            *c.launched.borrow(),
            [Some(c.vault.root.clone())],
            "launched once, on the vault"
        );
        assert!(host.calls().iter().any(|(w, _)| w == "ask:open"));
    }

    #[test]
    fn open_launch_when_the_app_is_already_running_does_not_launch() {
        let c = Cli::new();
        let host = FakeHost::with_vault(&c.vault.root);
        let rt = Runtime::new();
        let _server = serve(c.data.path(), host, &rt);
        let o = c.run(&["open", "path=Note.md", "--launch"]);
        assert_eq!(o.code, EXIT_OK, "{}", o.stderr);
        assert!(c.launched.borrow().is_empty());
    }

    #[test]
    fn open_launch_reports_a_launch_that_fails_and_an_app_that_never_comes_up() {
        let c = Cli::new();
        let failing = FakeLauncher {
            launched: c.launched.clone(),
            on_launch: Box::new(|| {}),
            fail: true,
        };
        let o = c.run_with(
            &["open", "path=Note.md", "--launch"],
            failing,
            Duration::from_millis(200),
        );
        assert_eq!(o.code, EXIT_FAIL);
        assert!(o.stderr.contains("not installed"), "{}", o.stderr);

        let o = c.run_with(
            &["open", "path=Note.md", "--launch"],
            c.launcher(|| {}),
            Duration::from_millis(300),
        );
        assert_eq!(
            o.code, EXIT_NOT_RUNNING,
            "it launched but no socket appeared"
        );
    }

    #[test]
    fn the_parity_refusals_stay_and_help_lists_the_app_commands() {
        let c = Cli::new();
        for cmd in ["search:open", "daily", "tabs", "eval"] {
            let o = c.run(&[cmd]);
            assert_eq!(o.code, EXIT_USAGE, "{cmd}");
            assert!(
                o.stderr.contains("Not available in the Writer CLI"),
                "{cmd}"
            );
        }
        let help = c.run(&["help", "open"]).stdout;
        assert!(
            help.contains("[--launch]") && help.contains("[newtab]"),
            "{help}"
        );
        let all = c.run(&["help"]).stdout;
        assert!(
            all.contains("App:") && all.contains("status") && all.contains("active"),
            "{all}"
        );
    }
}

#[test]
fn a_collection_typed_as_bytes_rides_as_messagepack_bin() {
    #[derive(Serialize, Deserialize)]
    struct Blob {
        #[serde(with = "serde_bytes")]
        bytes: Vec<u8>,
    }
    let blob = Blob {
        bytes: vec![0, 0xff, b'\n', b'"'],
    };
    let value = protocol::to_wire(&blob).unwrap();
    let rmpv::Value::Map(entries) = &value else {
        panic!("a named map");
    };
    assert!(matches!(
        entries.iter().find(|(k, _)| k.as_str() == Some("bytes")),
        Some((_, rmpv::Value::Binary(b))) if b == &vec![0, 0xff, b'\n', b'"']
    ));
    let decoded: Blob = protocol::from_wire(value).unwrap();
    assert_eq!(decoded.bytes, blob.bytes);
}

#[test]
fn a_wrong_protocol_version_maps_to_a_restart_message() {
    let e = crate::cli::cmd_app::map_error(ClientError::Remote(protocol::Error {
        code: ErrorCode::UnsupportedVersion.as_str().into(),
        message: "unsupported protocol version".into(),
    }));
    match e {
        crate::cli::CliError::Fail(m) => {
            assert!(m.contains("different version of the protocol"), "{m}");
            assert!(m.contains("restart the app"), "{m}");
        }
        other => panic!("{other:?}"),
    }
}

/// Both transports classify an expired wait by whether any answer byte arrived: nothing is the
/// restart hint, a partial frame is a plain timeout.
#[test]
fn a_timed_out_wait_is_the_restart_hint_only_when_no_byte_arrived() {
    assert_eq!(client::timed_out(false), ClientError::NoAnswer);
    assert_eq!(client::timed_out(true), ClientError::Timeout);
}

/// The CLI's own error text for no answer names the restart; a plain timeout keeps its wording,
/// both from the one `ClientError::Display`.
#[test]
fn the_cli_error_text_for_no_answer_names_the_restart() {
    match crate::cli::cmd_app::map_error(ClientError::NoAnswer) {
        crate::cli::CliError::Fail(m) => {
            assert!(m.contains("restart the app"), "{m}");
            assert_eq!(m, ClientError::NoAnswer.to_string());
        }
        other => panic!("{other:?}"),
    }
    match crate::cli::cmd_app::map_error(ClientError::Timeout) {
        crate::cli::CliError::Fail(m) => {
            assert_eq!(m, "Writer did not answer in time");
            assert_eq!(m, ClientError::Timeout.to_string());
        }
        other => panic!("{other:?}"),
    }
}
