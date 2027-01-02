//! What the routes of a sign-in answer, as they were recorded (`fixtures/global-c17-mcp-sign-in.json`).
//! The whole of it on a host: `host_tests.rs`.

use super::*;
use crate::features::opencode::events_tests::fixtures_dir;
use crate::features::opencode::fake_server_tests::{FakeServer, Req};
use parking_lot::Mutex;
use serde_json::json;
use std::collections::HashMap;

/// Answers as OpenCode did: each request with what the recording has for it, the last of several for
/// good. `/api/mcp` says connected once a code was taken.
pub(in crate::features::opencode) fn replay(server: &FakeServer) {
    let text = std::fs::read_to_string(fixtures_dir().join("global-c17-mcp-sign-in.json")).unwrap();
    // no fixture has a port: the page comes back to one that can be listened on
    let text = text
        .replace("127.0.0.1:0/callback", "127.0.0.1:41999/callback")
        .replace("127.0.0.1%3A0%2Fcallback", "127.0.0.1%3A41999%2Fcallback");
    let doc: Value = serde_json::from_str(&text).unwrap();
    let exchanges = doc["exchanges"].as_array().unwrap().clone();
    let (taken, asked) = (
        Mutex::new(false),
        Mutex::new(HashMap::<String, usize>::new()),
    );
    let polled = Mutex::new(false);
    *server.shared.handler.lock() = Some(Box::new(move |req: &Req| {
        if !req.path.starts_with("/api/mcp") && !req.path.starts_with("/api/integration") {
            return None;
        }
        // the other server was not asked about its methods: it has the same ones
        if req.method == "GET" && req.path == "/api/integration/mcp_fake0002" {
            let methods = json!([{"id": "mcp_fake0002", "type": "oauth", "label": "pinned"}]);
            return Some((200, json!({"data": {"methods": methods}})));
        }
        let same = |e: &&Value| {
            e["method"] == req.method && e["path"] == req.path && e["body"] == req.body
        };
        let of_it: Vec<&Value> = exchanges.iter().filter(same).collect();
        let found = if req.path == "/api/mcp" {
            of_it[usize::from(*taken.lock())]
        } else {
            let mut asked = asked.lock();
            let n = asked
                .entry(format!("{} {}", req.method, req.path))
                .or_default();
            let found = of_it.get(*n).or(of_it.last())?;
            *n += 1;
            found
        };
        if req.path.ends_with("/complete") && found["status"] == 204 {
            *taken.lock() = true;
        }
        let mut answer = found["answer"].clone();
        // the first look found it still at work; it was not asked again once it was done
        if req.method == "GET" && req.path.ends_with("con_attempt1") && *taken.lock() {
            if std::mem::replace(&mut *polled.lock(), true) {
                answer["data"]["status"] = json!("complete");
            } else {
                assert_eq!(answer["data"]["status"], "pending", "as it was recorded");
            }
        }
        let status = found["status"].as_u64().unwrap();
        Some((status.try_into().unwrap(), answer))
    }));
}

#[test]
fn the_body_with_the_address_does_not_print() {
    let body = CompleteOauthBody {
        code: Unprinted("http://localhost/?code=sentinel".into()),
    };
    assert!(!format!("{body:?}").contains("sentinel"));
    let sent = json(&body).unwrap();
    assert_eq!(sent, json!({"code": "http://localhost/?code=sentinel"}));
}
