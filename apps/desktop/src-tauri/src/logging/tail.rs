//! A view onto the log pipeline for one target (ADR 2026-11-23 "Show a feature's log lines live
//! in its settings page"): the last lines of a target from today's file ([`tail`]) and a live feed
//! of the lines that follow ([`Hub`]). Both read what the pipeline already redacted: the tail
//! parses the file, the feed is fed by the writer thread with the very line it writes, so the view
//! and the file can never differ. Nothing here names a feature; the targets a view may ask for
//! are the allowlist [`WATCHABLE_TARGETS`], owned by core. A headless host's log is the one that
//! may be read whole ([`tail_all`]): the lines that explain a broken host carry the target of
//! whatever broke, and the file holds only that host's lines.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// The targets a view may ask for. A feature with logs worth seeing adds its target here; the
/// host logs (`serve`, `agent`, `gateway`, `control`) are read from `<data-dir>/logs` through the
/// same pipeline.
pub const WATCHABLE_TARGETS: &[&str] = &["git", "serve", "agent", "gateway", "control"];
/// Most lines one `tail` returns.
pub const TAIL_MAX_LINES: usize = 500;
/// How much of the end of the file `tail` reads, however large the file is.
const TAIL_BYTES: u64 = 4 * 1024 * 1024;
/// Live lines one subscriber gets per second; the rest are dropped and counted.
pub const LIVE_LINES_PER_SEC: u32 = 50;
/// Lines buffered for a subscriber that is slow to drain before the writer drops them.
const LIVE_QUEUE: usize = 256;
/// Feeds one window may hold at once.
pub const MAX_FEEDS_PER_OWNER: usize = 8;

pub fn watchable(target: &str) -> bool {
    WATCHABLE_TARGETS.contains(&target)
}

/// One log entry as a view shows it. The one type the host `logs.tail` reply serializes and the
/// desktop `server` feature's `server_logs_tail` command deserializes (re-exported through
/// `features/server/rust/control.rs`): a field added or renamed here reaches both sides.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, specta::Type)]
pub struct LogLine {
    /// RFC 3339 UTC, as written.
    pub ts: String,
    /// `error`, `warn`, `info`, `debug` or `trace`.
    pub level: String,
    pub target: String,
    pub message: String,
    /// The structured fields other than the message, when there are any. Free-form on the wire,
    /// `unknown` in the generated TypeScript.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(type = Option<specta_typescript::Unknown>)]
    pub fields: Option<serde_json::Value>,
}

/// The entry of one JSON line of the log, `None` for anything else.
pub fn parse_line(json_line: &str) -> Option<LogLine> {
    let v: serde_json::Value = serde_json::from_str(json_line).ok()?;
    let level = v.get("level")?.as_str()?.to_ascii_lowercase();
    let target = v.get("target")?.as_str()?.to_owned();
    let ts = v.get("timestamp")?.as_str()?.to_owned();
    let mut fields = v.get("fields")?.as_object()?.clone();
    let message = match fields.remove("message") {
        Some(serde_json::Value::String(s)) => s,
        _ => String::new(),
    };
    Some(LogLine {
        ts,
        level,
        target,
        message,
        fields: (!fields.is_empty()).then_some(serde_json::Value::Object(fields)),
    })
}

/// The last `limit` (at most [`TAIL_MAX_LINES`]) lines of `target` from the newest app file in
/// `dir`, oldest first. Reads the last [`TAIL_BYTES`] of the file only.
pub fn tail(dir: &Path, target: &str, limit: usize) -> Vec<LogLine> {
    tail_where(dir, limit, |l| l.target == target)
}

/// [`tail`] of every target: a headless host's own log, for the desktop paired with it.
pub fn tail_all(dir: &Path, limit: usize) -> Vec<LogLine> {
    tail_where(dir, limit, |_| true)
}

fn tail_where(dir: &Path, limit: usize, keep: impl Fn(&LogLine) -> bool) -> Vec<LogLine> {
    let limit = limit.min(TAIL_MAX_LINES);
    let Some(file) = super::log_files(dir).into_iter().rev().find(|p| {
        p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with(&format!("{}.", super::APP_PREFIX)))
    }) else {
        return Vec::new();
    };
    let Ok(mut f) = std::fs::File::open(file) else {
        return Vec::new();
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let cut = len > TAIL_BYTES;
    if cut && f.seek(SeekFrom::Start(len - TAIL_BYTES)).is_err() {
        return Vec::new();
    }
    let mut bytes = Vec::new();
    if f.take(TAIL_BYTES).read_to_end(&mut bytes).is_err() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut lines = text.lines();
    if cut {
        // the first line starts before the window
        lines.next();
    }
    let mut found: Vec<LogLine> = lines.filter_map(parse_line).filter(keep).collect();
    let skip = found.len().saturating_sub(limit);
    found.drain(..skip);
    found
}

struct Feed {
    id: u64,
    owner: String,
    target: String,
    /// `"target":"<target>"` as the JSON line spells it: a line without it is not this feed's, and
    /// is not even parsed.
    needle: String,
    tx: SyncSender<LogLine>,
    /// Start of the current one-second window, lines sent in it and whether the window has said
    /// that lines were skipped.
    window: Instant,
    sent: u32,
    noted: bool,
}

/// The live subscribers of the pipeline. `publish` runs on the log writer thread, so it never
/// blocks: a lock held for a loop over a few feeds, a target compare and a `try_send` each.
pub struct Hub {
    feeds: Mutex<Vec<Feed>>,
    next: AtomicU64,
    /// Feeds open, read without the lock so a line costs nothing while nobody watches.
    open: AtomicUsize,
    /// Lines parsed for the feeds (a line no feed's target names is not).
    parsed: AtomicUsize,
}

impl Hub {
    pub const fn new() -> Hub {
        Hub {
            feeds: Mutex::new(Vec::new()),
            next: AtomicU64::new(1),
            open: AtomicUsize::new(0),
            parsed: AtomicUsize::new(0),
        }
    }

    fn feeds(&self) -> std::sync::MutexGuard<'_, Vec<Feed>> {
        self.feeds.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Opens a feed of `target` for `owner` (a window label). `None` past
    /// [`MAX_FEEDS_PER_OWNER`]. The feed ends when the receiver is dropped, on [`Hub::close`] or
    /// on [`Hub::close_owner`].
    pub fn open(&self, owner: &str, target: &str) -> Option<(u64, Receiver<LogLine>)> {
        let mut feeds = self.feeds();
        if feeds.iter().filter(|f| f.owner == owner).count() >= MAX_FEEDS_PER_OWNER {
            return None;
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = sync_channel(LIVE_QUEUE);
        feeds.push(Feed {
            id,
            owner: owner.to_owned(),
            target: target.to_owned(),
            needle: format!("\"target\":{}", serde_json::Value::from(target)),
            tx,
            window: Instant::now(),
            sent: 0,
            noted: false,
        });
        self.open.store(feeds.len(), Ordering::Release);
        Some((id, rx))
    }

    /// Ends feed `id` if `owner` opened it.
    pub fn close(&self, owner: &str, id: u64) -> bool {
        let mut feeds = self.feeds();
        let before = feeds.len();
        feeds.retain(|f| !(f.id == id && f.owner == owner));
        self.open.store(feeds.len(), Ordering::Release);
        feeds.len() != before
    }

    /// Ends every feed of a window that is gone.
    pub fn close_owner(&self, owner: &str) {
        let mut feeds = self.feeds();
        feeds.retain(|f| f.owner != owner);
        self.open.store(feeds.len(), Ordering::Release);
    }

    pub fn len(&self) -> usize {
        self.open.load(Ordering::Acquire)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Lines parsed so far (tests: a line of no feed's target costs no parse).
    #[cfg(test)]
    fn parsed(&self) -> usize {
        self.parsed.load(Ordering::Relaxed)
    }

    /// Hands one written (already redacted) JSON line to the feeds of its target.
    pub fn publish(&self, json_line: &str, now: Instant) {
        if self.is_empty() {
            return;
        }
        let mut feeds = self.feeds();
        if !feeds.iter().any(|f| json_line.contains(&f.needle)) {
            return;
        }
        self.parsed.fetch_add(1, Ordering::Relaxed);
        let Some(line) = parse_line(json_line) else {
            return;
        };
        feeds.retain_mut(|f| {
            if f.target != line.target {
                return true;
            }
            if now.duration_since(f.window) >= Duration::from_secs(1) {
                f.window = now;
                f.sent = 0;
                f.noted = false;
            }
            if f.sent >= LIVE_LINES_PER_SEC {
                // said once, at the first line over the cap, so a burst followed by silence
                // still ends with the marker
                if !f.noted {
                    f.noted = true;
                    let note = LogLine {
                        ts: line.ts.clone(),
                        level: "warn".into(),
                        target: line.target.clone(),
                        message: format!("Lines skipped (over {LIVE_LINES_PER_SEC} a second)"),
                        fields: None,
                    };
                    return !matches!(f.tx.try_send(note), Err(TrySendError::Disconnected(_)));
                }
                return true;
            }
            match f.tx.try_send(line.clone()) {
                Ok(()) => {
                    f.sent += 1;
                    true
                }
                Err(TrySendError::Full(_)) => true,
                Err(TrySendError::Disconnected(_)) => false,
            }
        });
        self.open.store(feeds.len(), Ordering::Release);
    }
}

impl Default for Hub {
    fn default() -> Self {
        Hub::new()
    }
}

/// The process's hub, fed by the writer thread of the one pipeline.
pub fn hub() -> &'static Hub {
    static HUB: OnceLock<Hub> = OnceLock::new();
    HUB.get_or_init(Hub::new)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json(level: &str, target: &str, message: &str) -> String {
        serde_json::json!({
            "pid": 1,
            "timestamp": "2026-11-23T10:00:00.000Z",
            "level": level,
            "fields": {"message": message},
            "target": target
        })
        .to_string()
    }

    fn write_log(dir: &Path, name: &str, lines: &[String]) {
        std::fs::write(dir.join(name), lines.join("\n") + "\n").unwrap();
    }

    #[test]
    fn tail_returns_only_the_target_newest_last_and_not_the_cli_file() {
        let tmp = tempfile::tempdir().unwrap();
        let lines: Vec<String> = (0..10)
            .flat_map(|i| {
                [
                    json("INFO", "git", &format!("git {i}")),
                    json("INFO", "app", &format!("app {i}")),
                ]
            })
            .collect();
        write_log(tmp.path(), "writer.2026-11-23.log", &lines);
        write_log(
            tmp.path(),
            "cli.2026-11-24.log",
            &[json("ERROR", "git", "from the cli")],
        );
        write_log(
            tmp.path(),
            "writer.2026-11-22.log",
            &[json("ERROR", "git", "yesterday")],
        );
        let got = tail(tmp.path(), "git", 3);
        let messages: Vec<&str> = got.iter().map(|l| l.message.as_str()).collect();
        assert_eq!(messages, ["git 7", "git 8", "git 9"]);
        assert!(got.iter().all(|l| l.target == "git" && l.level == "info"));
        assert_eq!(tail(tmp.path(), "git", 10_000).len(), 10);
        assert!(tail(tmp.path(), "nothing", 5).is_empty());
    }

    #[test]
    fn tail_reads_a_bounded_end_of_a_large_file() {
        let tmp = tempfile::tempdir().unwrap();
        let filler = json("INFO", "app", &"x".repeat(900));
        let mut text = String::new();
        // well over the window: the old git lines at the start must not be read
        text.push_str(&(json("INFO", "git", "ancient") + "\n"));
        while (text.len() as u64) < TAIL_BYTES * 2 {
            text.push_str(&filler);
            text.push('\n');
        }
        text.push_str(&(json("WARN", "git", "newest") + "\n"));
        std::fs::write(tmp.path().join("writer.2026-11-23.log"), text).unwrap();
        let got = tail(tmp.path(), "git", 500);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].message, "newest");
        assert_eq!(got[0].level, "warn");
    }

    #[test]
    fn parse_line_keeps_extra_fields_and_refuses_junk() {
        let line =
            r#"{"timestamp":"t","level":"ERROR","fields":{"message":"m","code":2},"target":"git"}"#;
        let l = parse_line(line).unwrap();
        assert_eq!(l.level, "error");
        assert_eq!(l.fields.unwrap()["code"], 2);
        assert!(parse_line("not json").is_none());
        assert!(parse_line(r#"{"level":"INFO"}"#).is_none());
    }

    #[test]
    fn a_feed_gets_the_lines_of_its_target_only_and_ends_on_close() {
        let hub = Hub::new();
        let (id, rx) = hub.open("main", "git").unwrap();
        let (_other, other_rx) = hub.open("main", "agent").unwrap();
        let now = Instant::now();
        hub.publish(&json("INFO", "git", "one"), now);
        hub.publish(&json("INFO", "app", "two"), now);
        assert_eq!(rx.try_recv().unwrap().message, "one");
        assert!(rx.try_recv().is_err());
        assert!(other_rx.try_recv().is_err());
        assert_eq!(hub.len(), 2);
        // another window cannot close it
        assert!(!hub.close("second", id));
        assert!(hub.close("main", id));
        assert_eq!(hub.len(), 1);
        hub.publish(&json("INFO", "git", "three"), now);
        assert!(matches!(
            rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        ));
    }

    #[test]
    fn a_window_closing_ends_all_its_feeds_and_a_dropped_receiver_is_removed() {
        let hub = Hub::new();
        let a = hub.open("w1", "git").unwrap();
        let _b = hub.open("w1", "git").unwrap();
        let _c = hub.open("w2", "git").unwrap();
        hub.close_owner("w1");
        assert_eq!(hub.len(), 1);
        drop(a);
        let d = hub.open("w3", "git").unwrap();
        drop(d.1);
        hub.publish(&json("INFO", "git", "x"), Instant::now());
        assert_eq!(hub.len(), 1, "the feed whose receiver is gone is removed");
        for _ in 0..MAX_FEEDS_PER_OWNER {
            hub.open("w4", "git").unwrap();
        }
        assert!(hub.open("w4", "git").is_none());
    }

    #[test]
    fn a_feed_is_capped_per_second_and_says_how_many_lines_it_skipped() {
        let hub = Hub::new();
        let (_id, rx) = hub.open("main", "git").unwrap();
        let t0 = Instant::now();
        for i in 0..80 {
            hub.publish(&json("INFO", "git", &format!("l{i}")), t0);
        }
        let first: Vec<LogLine> = rx.try_iter().collect();
        assert_eq!(first.len(), LIVE_LINES_PER_SEC as usize + 1);
        // the marker came with the first line over the cap, no later line was needed
        assert!(first.last().unwrap().message.starts_with("Lines skipped"));
        assert!(rx.try_recv().is_err(), "said once per window");
        // the next second sends lines again
        hub.publish(
            &json("INFO", "git", "later"),
            t0 + Duration::from_millis(1100),
        );
        let next: Vec<String> = rx.try_iter().map(|l| l.message).collect();
        assert_eq!(next, ["later"]);
    }

    #[test]
    fn a_line_no_feed_names_is_not_parsed() {
        let hub = Hub::new();
        let (_id, rx) = hub.open("main", "git").unwrap();
        let now = Instant::now();
        for i in 0..20 {
            hub.publish(&json("INFO", "app", &format!("not {i}")), now);
        }
        assert_eq!(hub.parsed(), 0);
        hub.publish(&json("INFO", "git", "yes"), now);
        assert_eq!(hub.parsed(), 1);
        assert_eq!(rx.try_recv().unwrap().message, "yes");
        // nobody watching: nothing at all
        let idle = Hub::new();
        idle.publish(&json("INFO", "git", "x"), now);
        assert_eq!(idle.parsed(), 0);
    }

    #[test]
    fn every_host_log_target_is_watchable_and_tailed_from_a_host_log_dir() {
        for target in ["git", "serve", "agent", "gateway", "control"] {
            assert!(watchable(target), "{target}");
        }
        assert!(!watchable("bogus"));
        let tmp = tempfile::tempdir().unwrap();
        let host_dir = tmp.path().join("writer-data").join("logs");
        std::fs::create_dir_all(&host_dir).unwrap();
        let lines: Vec<String> = ["serve", "agent", "gateway", "control", "git"]
            .iter()
            .map(|t| json("INFO", t, &format!("{t} line")))
            .collect();
        write_log(&host_dir, "writer.2026-12-22.log", &lines);
        for target in ["git", "serve", "agent", "gateway", "control"] {
            let got = tail(&host_dir, target, 10);
            assert_eq!(got.len(), 1, "{target}");
            assert_eq!(got[0].message, format!("{target} line"));
        }
    }

    /// P12-N6: the lines that explain a broken host carry their module's path as target.
    #[test]
    fn the_host_view_returns_every_line_and_a_target_only_its_own() {
        let tmp = tempfile::tempdir().unwrap();
        let lines = [
            json("INFO", "serve", "starting"),
            json(
                "ERROR",
                "desktop_lib::workspace",
                "Failed to start file watcher",
            ),
            json("WARN", "gateway", "signed out"),
        ];
        write_log(tmp.path(), "writer.2026-12-22.log", &lines);
        let messages = |l: Vec<LogLine>| l.into_iter().map(|l| l.message).collect::<Vec<_>>();
        assert_eq!(
            messages(tail_all(tmp.path(), 2)),
            ["Failed to start file watcher", "signed out"]
        );
        assert_eq!(messages(tail(tmp.path(), "serve", 100)), ["starting"]);
        assert!(!watchable("desktop_lib::workspace"));
    }

    #[test]
    fn a_reload_closes_the_feeds_of_the_window() {
        // the page-load hook calls `close_owner` with the window label
        let hub = Hub::new();
        let _a = hub.open("main", "git").unwrap();
        let _b = hub.open("other", "git").unwrap();
        hub.close_owner("main");
        assert_eq!(hub.len(), 1);
        assert!(
            hub.open("main", "git").is_some(),
            "the reloaded page opens its own again"
        );
    }
}
