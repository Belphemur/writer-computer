//! A canned Matrix client API on loopback for the adapter's tests: just enough of the key,
//! sync and room endpoints for the real SDK client to run its own code paths, plus a record of
//! what it was asked. It keeps no history and checks nothing: a fake, not a homeserver.
//!
//! An access token here is `<user id>/<device id>`, so the caller of a request is in its token.

use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Default)]
struct State {
    /// `<method> <path without the client prefix>` of every request, in order.
    requests: Vec<String>,
    /// user -> device -> its uploaded keys.
    devices: HashMap<String, Map<String, Value>>,
    /// `<user>/<device>` -> one-time keys left.
    one_time: HashMap<String, VecDeque<(String, Value)>>,
    /// user -> the published cross-signing keys, as uploaded.
    identities: HashMap<String, Value>,
    /// (event type, user, device) of every to-device message.
    to_device: Vec<(String, String, String)>,
    /// Every to-device message for one device that nobody has synced yet: `(user, device, event)`.
    to_device_events: Vec<(String, String, Value)>,
    /// What was uploaded, or put there by [`TestApi::put_media`], by the id in its address.
    media: HashMap<String, Media>,
    /// The header lines of the last download, in small letters.
    last_download: Vec<String>,
    /// Sync answers waiting for the bot.
    syncs: VecDeque<Value>,
    /// `(event id, event type, content)` of every message sent to a room.
    sent: Vec<(String, String, Value)>,
    members: Vec<Value>,
    lose_create: bool,
    slow_syncs: std::time::Duration,
    /// `(part of the path, status, body)`: such a request is answered with it.
    failure: Option<(String, u16, String)>,
}

/// How a download is answered.
#[derive(Clone)]
pub enum Media {
    Bytes(Vec<u8>),
    /// The bytes, with no word of how many they are.
    Unsized(Vec<u8>),
    /// A first byte, and then nothing until the client goes.
    Stalled,
    /// These, with no word of how many they are, and then nothing until the client goes.
    Endless(Vec<u8>),
    /// One byte, said to be this many.
    Says(u64),
    /// No file: this status and body.
    Status(u16, String),
    /// The head as it is, then these bytes, then these again and again until the client goes.
    Raw(String, Vec<u8>, Vec<u8>),
    /// Each answer once, in order; the last one again and again.
    Turns(Vec<Media>),
}

pub struct TestApi {
    pub url: String,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
    addr: std::net::SocketAddr,
}

/// One state event of `room`, shaped as the server sends it.
pub fn state_event(kind: &str, state_key: &str, sender: &str, content: Value) -> Value {
    json!({
        "type": kind, "state_key": state_key, "sender": sender, "content": content,
        "event_id": format!("${kind}{state_key}"), "origin_server_ts": 1,
    })
}

pub fn member(user: &str) -> Value {
    state_event("m.room.member", user, user, json!({"membership": "join"}))
}

/// A sync answer with one joined encrypted room made by `creator`.
pub fn joined_room(room: &str, creator: &str, members: &[Value]) -> Value {
    let mut state = vec![
        state_event(
            "m.room.create",
            "",
            creator,
            json!({"creator": creator, "room_version": "10"}),
        ),
        state_event(
            "m.room.encryption",
            "",
            creator,
            json!({"algorithm": "m.megolm.v1.aes-sha2"}),
        ),
    ];
    state.extend(members.iter().cloned());
    json!({"rooms": {"join": {room: {
        "state": {"events": state},
        "timeline": {"events": [], "limited": false, "prev_batch": "p"},
    }}}})
}

/// A sync answer with an invitation of `inviter` to an encrypted direct room.
pub fn invited_room(room: &str, inviter: &str, bot: &str) -> Value {
    let stripped = |kind: &str, key: &str, content: Value| json!({"type": kind, "state_key": key, "sender": inviter, "content": content});
    json!({"rooms": {"invite": {room: {"invite_state": {"events": [
        stripped("m.room.encryption", "", json!({"algorithm": "m.megolm.v1.aes-sha2"})),
        stripped("m.room.member", bot, json!({"membership": "invite", "is_direct": true})),
        stripped("m.room.member", inviter, json!({"membership": "join"})),
    ]}}}}})
}

impl TestApi {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(State::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let (serving, stopped) = (Arc::clone(&state), Arc::clone(&stop));
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if stopped.load(Ordering::SeqCst) {
                    break;
                }
                let state = Arc::clone(&serving);
                std::thread::spawn(move || {
                    let _ = answer(stream, &state);
                });
            }
        });
        Self {
            url: format!("http://{addr}"),
            state,
            stop,
            addr,
        }
    }

    pub fn queue_sync(&self, answer: Value) {
        self.state.lock().syncs.push_back(answer);
    }

    pub fn last_sent(&self) -> String {
        self.state.lock().sent.last().unwrap().0.clone()
    }

    /// A sync answer with the message `id` that `sender` sent to `room`, as it was sent.
    pub fn timeline(&self, room: &str, sender: &str, id: &str) -> Value {
        let state = self.state.lock();
        let (_, kind, content) = state.sent.iter().find(|(at, ..)| at == id).unwrap();
        json!({"rooms": {"join": {room: {"timeline": {
            "events": [{"type": kind, "sender": sender, "content": content, "event_id": id,
                "origin_server_ts": 2}],
            "limited": false, "prev_batch": "p",
        }}}}})
    }

    pub fn set_members(&self, members: Vec<Value>) {
        self.state.lock().members = members;
    }

    /// From now on `createRoom` is received and never answered (the SDK's own retry included).
    pub fn lose_create_answers(&self) {
        self.state.lock().lose_create = true;
    }

    /// From now on a request with `part` in its path is answered `status` and `body` (as a proxy
    /// or a homeserver would); `None` answers normally again.
    pub fn fail(&self, failure: Option<(&str, u16, &str)>) {
        self.state.lock().failure =
            failure.map(|(part, status, body)| (part.to_string(), status, body.to_string()));
    }

    /// Every sync is answered only after `delay`.
    pub fn slow_syncs(&self, delay: std::time::Duration) {
        self.state.lock().slow_syncs = delay;
    }

    pub fn put_media(&self, id: &str, media: Media) {
        self.state.lock().media.insert(id.to_string(), media);
    }

    pub fn last_download(&self) -> Vec<String> {
        self.state.lock().last_download.clone()
    }

    /// The ids of what was uploaded, in no order.
    pub fn media_ids(&self) -> Vec<String> {
        self.state.lock().media.keys().cloned().collect()
    }

    /// The to-device messages that wait for one device, for its next sync.
    pub fn to_device_events(&self, user: &str, device: &str) -> Vec<Value> {
        let mut events = Vec::new();
        self.state.lock().to_device_events.retain(|(u, d, event)| {
            let hit = u == user && d == device;
            if hit {
                events.push(event.clone());
            }
            !hit
        });
        events
    }

    /// How many requests had `part` in their method and path.
    pub fn count(&self, part: &str) -> usize {
        let state = self.state.lock();
        state.requests.iter().filter(|r| r.contains(part)).count()
    }

    /// The types of the to-device messages sent to one device since the last call.
    pub fn take_to_device(&self, user: &str, device: &str) -> Vec<String> {
        let mut kinds = Vec::new();
        self.state.lock().to_device.retain(|(kind, u, d)| {
            let hit = u == user && d == device;
            if hit {
                kinds.push(kind.clone());
            }
            !hit
        });
        kinds
    }
}

impl Drop for TestApi {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
    }
}

fn answer(stream: TcpStream, state: &Mutex<State>) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut words = line.split_whitespace();
    let (method, target) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
    let (mut token, mut length, mut headers) = (String::new(), 0usize, Vec::new());
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 || header.trim().is_empty() {
            break;
        }
        headers.push(header.trim().to_ascii_lowercase());
        let Some((name, value)) = header.split_once(':') else {
            continue;
        };
        match name.to_ascii_lowercase().as_str() {
            "content-length" => length = value.trim().parse().unwrap_or(0),
            "authorization" => token = value.trim().trim_start_matches("Bearer ").to_string(),
            _ => {}
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let raw = body;
    let body: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    let path = target.split('?').next().unwrap_or("");
    let path = path
        .trim_start_matches("/_matrix/client/")
        .replace("%21", "!")
        .replace("%3A", ":");
    if path.contains("media/download/") || path.contains("media/v3/download/") {
        state.lock().last_download = headers;
        return download(stream, &mut reader, state, &path);
    }
    if method == "POST" && path.ends_with("media/v3/upload") {
        let mut s = state.lock();
        let id = format!("up{}", s.requests.len());
        s.media.insert(id, Media::Bytes(raw));
    }
    let Some(reply) = reply(state, method, &path, &token, &body) else {
        return Ok(()); // the answer is lost
    };
    if path.ends_with("/sync") {
        let delay = state.lock().slow_syncs;
        std::thread::sleep(delay);
    }
    let failure = state.lock().failure.clone();
    let (status, text) = match failure {
        Some((part, status, body)) if path.contains(&part) => (status, body),
        _ => (200, reply.to_string()),
    };
    let mut stream = stream;
    write!(
        stream,
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{text}",
        text.len()
    )
}

fn download(
    mut stream: TcpStream,
    reader: &mut BufReader<TcpStream>,
    state: &Mutex<State>,
    path: &str,
) -> std::io::Result<()> {
    let media = {
        let mut s = state.lock();
        s.requests.push(format!("GET {path}"));
        match s.media.get_mut(path.rsplit('/').next().unwrap_or("")) {
            Some(Media::Turns(turns)) if turns.len() > 1 => Some(turns.remove(0)),
            Some(Media::Turns(turns)) => turns.first().cloned(),
            other => other.cloned(),
        }
    };
    let none = || {
        Media::Status(
            404,
            r#"{"errcode":"M_NOT_FOUND","error":"no such file"}"#.into(),
        )
    };
    let head = "HTTP/1.1 200 X\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n";
    match media.unwrap_or_else(none) {
        Media::Bytes(bytes) => {
            write!(stream, "{head}Content-Length: {}\r\n\r\n", bytes.len())?;
            stream.write_all(&bytes)
        }
        Media::Unsized(bytes) => {
            write!(stream, "{head}\r\n")?;
            stream.write_all(&bytes)
        }
        Media::Stalled => {
            write!(stream, "{head}Content-Length: 1000\r\n\r\nx")?;
            until_it_goes(stream, reader)
        }
        Media::Endless(bytes) => {
            write!(stream, "{head}\r\n")?;
            stream.write_all(&bytes)?;
            until_it_goes(stream, reader)
        }
        Media::Says(size) => write!(stream, "{head}Content-Length: {size}\r\n\r\nx"),
        Media::Raw(head, start, again) => {
            stream.write_all(head.as_bytes())?;
            stream.write_all(&start)?;
            while !again.is_empty() {
                stream.write_all(&again)?;
            }
            Ok(())
        }
        Media::Turns(_) => unreachable!("no turns in turns"),
        Media::Status(status, text) => write!(
            stream,
            "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{text}",
            text.len()
        ),
    }
}

fn until_it_goes(mut stream: TcpStream, reader: &mut BufReader<TcpStream>) -> std::io::Result<()> {
    stream.flush()?;
    let _ = reader.read(&mut [0; 1]);
    Ok(())
}

fn reply(
    state: &Mutex<State>,
    method: &str,
    path: &str,
    token: &str,
    body: &Value,
) -> Option<Value> {
    let mut s = state.lock();
    s.requests.push(format!("{method} {path}"));
    let (user, device) = token.split_once('/').unwrap_or((token, ""));
    let parts: Vec<&str> = path.split('/').collect();
    let has = |part: &str| parts.contains(&part);
    Some(if has("versions") {
        json!({"versions": ["v1.1", "v1.5", "v1.11"]})
    } else if has("whoami") {
        json!({"user_id": user, "device_id": device})
    } else if has("login") {
        // a password login names no device: every one gets a new device
        let user = body["identifier"]["user"].as_str().unwrap_or("");
        let device = format!("NEW{}", s.requests.len());
        json!({"user_id": user, "device_id": device, "access_token": format!("{user}/{device}")})
    } else if path.ends_with("keys/upload") {
        if body["device_keys"].is_object() {
            s.devices
                .entry(user.to_string())
                .or_default()
                .insert(device.to_string(), body["device_keys"].clone());
        }
        let left = s.one_time.entry(token.to_string()).or_default();
        for (id, key) in body["one_time_keys"].as_object().into_iter().flatten() {
            left.push_back((id.clone(), key.clone()));
        }
        json!({"one_time_key_counts": {"signed_curve25519": left.len()}})
    } else if path.ends_with("keys/query") {
        let mut found = json!({"failures": {}, "device_keys": {}, "master_keys": {},
            "self_signing_keys": {}, "user_signing_keys": {}});
        for asked in body["device_keys"].as_object().into_iter().flatten() {
            let who = asked.0;
            found["device_keys"][who] = json!(s.devices.get(who).cloned().unwrap_or_default());
            let Some(identity) = s.identities.get(who) else {
                continue;
            };
            for part in ["master_key", "self_signing_key", "user_signing_key"] {
                if identity[part].is_object() {
                    found[format!("{part}s")][who] = identity[part].clone();
                }
            }
        }
        found
    } else if path.ends_with("keys/claim") {
        let mut claimed = json!({});
        for (who, devices) in body["one_time_keys"].as_object().into_iter().flatten() {
            for device in devices.as_object().into_iter().flatten().map(|(d, _)| d) {
                let left = s.one_time.entry(format!("{who}/{device}")).or_default();
                if let Some((id, key)) = left.pop_front() {
                    claimed[who][device] = json!({id: key});
                }
            }
        }
        json!({"failures": {}, "one_time_keys": claimed})
    } else if path.ends_with("device_signing/upload") {
        s.identities.insert(user.to_string(), body.clone());
        json!({})
    } else if has("sendToDevice") {
        let kind = parts[parts.len() - 2].to_string();
        for (who, devices) in body["messages"].as_object().into_iter().flatten() {
            for (device, content) in devices.as_object().into_iter().flatten() {
                s.to_device
                    .push((kind.clone(), who.clone(), device.clone()));
                let event = json!({"type": kind, "sender": user, "content": content});
                s.to_device_events
                    .push((who.clone(), device.clone(), event));
            }
        }
        json!({})
    } else if has("filter") {
        json!({"filter_id": "1"})
    } else if has("sync") {
        // the SDK skips an answer whose batch it already has
        let mut answer = s.syncs.pop_front().unwrap_or(json!({}));
        answer["next_batch"] = json!(format!("s{}", s.requests.len()));
        answer
    } else if path.ends_with("state/m.room.encryption") || path.ends_with("m.room.encryption/") {
        json!({"algorithm": "m.megolm.v1.aes-sha2"})
    } else if has("join") {
        json!({"room_id": parts.iter().find(|part| part.starts_with('!'))})
    } else if has("members") {
        let mut members = s.members.clone();
        for member in &mut members {
            member["room_id"] = json!(parts.iter().find(|part| part.starts_with('!')));
        }
        json!({"chunk": members})
    } else if has("send") {
        let id = format!("$sent{}", s.requests.len());
        let kind = parts[parts.len() - 2].to_string();
        s.sent.push((id.clone(), kind, body.clone()));
        json!({"event_id": id})
    } else if has("upload") {
        // stored just before, under the number of requests there were then
        json!({"content_uri": format!("mxc://m.example/up{}", s.requests.len() - 1)})
    } else if path.contains("media/") && has("config") {
        json!({"m.upload.size": 50_000_000})
    } else if has("createRoom") {
        if s.lose_create {
            return None;
        }
        json!({"room_id": "!made:m.example"})
    } else {
        json!({})
    })
}
