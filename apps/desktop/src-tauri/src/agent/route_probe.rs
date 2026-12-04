//! The startup check of the route of Writer's tools (ADR 2026-12-02, addendum "when the policy
//! blocks the server, Claude is never told of Writer's MCP tools"): would the backend connect
//! Writer's MCP server, or does a managed policy (or anything else) keep it out? Asked with no
//! model call: a process of the backend's own CLI is started with Writer's server entry (the same
//! command and arguments an allowlist matches) and asked for its servers' states before any user
//! message (`claude_stream::probe_args`, `encode_mcp_status`: the argv and the protocol are
//! Claude's and live there). The answer settles like `init`'s list, stricter: only a connected
//! server is the MCP route, only an explicit not-connected state (or an absence from a list that
//! parsed fully) is the shell, and anything unknown is a failure that changes nothing. The process
//! is killed at once and its scratch folder removed. Tauri-free; the output is never logged.

use super::backend;
use super::claude_stream::{
    encode_initialize, encode_mcp_status, parse_mcp_status, probe_args, StatusAnswer,
};
use super::events::{McpServerStatus, McpState};
use super::mcp_wiring;
use super::stdio_transport::{server_blocked_by_policy, PolicyBlock};
use super::tool_route::{Reason, Route};
use crate::features::scope::Spawner;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// What the check needs.
#[derive(Debug, Clone)]
pub struct Target {
    pub program: PathBuf,
    /// The `writer` launcher Writer hands the CLI as its server.
    pub launcher: PathBuf,
    /// The app data folder: the check's scratch folder is made in it and removed.
    pub app_data: PathBuf,
    /// The environment the CLI runs with (login PATH, the person's own credentials).
    pub env: Vec<(String, String)>,
}

/// Asks the CLI. A port, so tests use a fake.
pub trait RouteProbe: Send + Sync {
    /// The route the CLI would give Writer's tools, or why that is not known. A failure never
    /// says "blocked" or "allowed".
    fn probe(&self, t: &Target, timeout: Duration, spawner: &Spawner) -> Result<Route, String>;
}

/// What a list of states says about Writer's server, for the check.
#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    Route(Route),
    /// Still connecting: ask again.
    Pending,
}

/// The strict reading: `Connected` is MCP; `Failed`, `NeedsAuth`, `Disconnected` and `Disabled` are
/// the shell; a missing entry in a list that parsed fully is the shell (the CLI dropped it); a
/// status the check does not know is an `Err`, never a guess. The reason of the shell is the
/// caller's (the stderr says "policy").
pub fn verdict(
    servers: &[McpServerStatus],
    reason: impl FnOnce() -> Reason,
) -> Result<Verdict, String> {
    let Some(w) = servers
        .iter()
        .find(|s| s.name == crate::cli::mcp::SERVER_NAME)
    else {
        return Ok(Verdict::Route(Route::Shell(reason())));
    };
    match w.status {
        McpState::Connected => Ok(Verdict::Route(Route::Mcp)),
        McpState::Pending => Ok(Verdict::Pending),
        McpState::Failed | McpState::NeedsAuth | McpState::Disconnected | McpState::Disabled => {
            Ok(Verdict::Route(Route::Shell(reason())))
        }
        McpState::Unknown => Err("an unknown state of the server".into()),
    }
}

/// The check's scratch folder: an empty vault for the server to serve. Owner only, removed when
/// the check ends (the config file is the run folder's, deleted with it).
struct Scratch(PathBuf);

impl Scratch {
    fn new(app_data: &std::path::Path) -> std::io::Result<Self> {
        let dir = app_data.join("route-probe");
        // a leftover of a check that was cut: removed itself, never followed
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        }
        std::fs::create_dir(dir.join("vault"))?;
        Ok(Scratch(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The real check: the CLI over stream-json with Writer's server entry.
pub struct CliRouteProbe;

impl RouteProbe for CliRouteProbe {
    fn probe(&self, t: &Target, timeout: Duration, spawner: &Spawner) -> Result<Route, String> {
        let scratch = Scratch::new(&t.app_data).map_err(|e| format!("no scratch folder: {e}"))?;
        let vault = scratch.0.join("vault");
        // the server's entry goes through the one path that writes a config file (0600, in the
        // run folder), and is deleted with the process
        let wiring =
            mcp_wiring::wiring_for_chat(backend::claude().mcp(), &t.launcher, &vault, None)
                .ok_or("no server entry")?;
        let (wiring, config) = wiring.materialize(&t.app_data)?;
        let config = Config(config);
        let mut cmd = std::process::Command::new(&t.program);
        cmd.args(probe_args(&wiring)?)
            .current_dir(&vault)
            .env_clear()
            .envs(
                t.env
                    .iter()
                    .map(|(k, v)| (OsString::from(k), OsString::from(v))),
            )
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = spawner
            .process(&mut cmd)
            .map_err(|e| format!("could not start: {e}"))?;
        let mut stdin = child.take_stdin().ok_or("no stdin")?;
        let stdout = child.take_stdout().ok_or("no stdout")?;
        let stderr = child.take_stderr().ok_or("no stderr")?;
        let (lines_tx, lines) = channel::<String>();
        spawner
            .spawn("agent-route-read", move |_| {
                for line in BufReader::new(stdout.take(1 << 20))
                    .lines()
                    .map_while(Result::ok)
                {
                    if lines_tx.send(line).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| format!("no reader: {e}"))?;
        let warned = Arc::new(parking_lot::Mutex::new(String::new()));
        let sink = Arc::clone(&warned);
        spawner
            .spawn("agent-route-err", move |_| {
                // incrementally: the policy warning is read while the process still runs
                let mut stderr = stderr.take(64 * 1024);
                let mut buf = [0u8; 1024];
                while let Ok(n) = stderr.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    sink.lock().push_str(&String::from_utf8_lossy(&buf[..n]));
                }
            })
            .map_err(|e| format!("no reader: {e}"))?;
        let mut write = |line: String| -> Result<(), String> {
            writeln!(stdin, "{line}").map_err(|e| format!("could not write: {e}"))
        };
        write(encode_initialize("route_init"))?;
        let deadline = Instant::now() + timeout;
        let mut n = 0u32;
        let mut ask = |write: &mut dyn FnMut(String) -> Result<(), String>| {
            n += 1;
            let id = format!("route_status_{n}");
            write(encode_mcp_status(&id)).map(|()| id)
        };
        let mut current = ask(&mut write)?;
        let outcome = loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break Err("timed out".to_string());
            }
            match lines.recv_timeout(left.min(Duration::from_millis(200))) {
                Ok(line) => match parse_mcp_status(&line, &current) {
                    StatusAnswer::NotOurs => {}
                    StatusAnswer::Refused => break Err("the CLI refused mcp_status".to_string()),
                    StatusAnswer::Unreadable => {
                        break Err("an answer that is not known".to_string())
                    }
                    StatusAnswer::Servers(servers) => {
                        // the CLI prints the policy warning at spawn, before this answer
                        let reason = || {
                            std::thread::sleep(Duration::from_millis(200));
                            if server_blocked_by_policy(&format!("{}\n", warned.lock()))
                                .contains(&PolicyBlock::WriterServer)
                            {
                                Reason::Policy
                            } else {
                                Reason::Failed
                            }
                        };
                        match verdict(&servers, reason) {
                            Ok(Verdict::Route(r)) => break Ok(r),
                            Err(e) => break Err(e),
                            // still connecting: ask again until it settles or the time is up
                            Ok(Verdict::Pending) => {
                                if !spawner.sleep(Duration::from_millis(500)) {
                                    break Err("stopped".to_string());
                                }
                                current = ask(&mut write)?;
                            }
                        }
                    }
                },
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break Err("the CLI exited".to_string()),
            }
        };
        child.kill();
        drop(config);
        outcome
    }
}

/// The config file of the check: deleted when the check ends, whatever way.
struct Config(Option<PathBuf>);

impl Drop for Config {
    fn drop(&mut self) {
        if let Some(p) = &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The answer of a real claude 2.1.335 in a fresh HOME to `mcp_status` before any message, with
    /// a server entry whose command does not exist (scrubbed: no path, no error text).
    const REAL_FAILED: &str = include_str!("fixtures/claude-mcp-status-failed.json");

    fn list(states: &[(&str, McpState)]) -> Vec<McpServerStatus> {
        states
            .iter()
            .map(|(n, s)| McpServerStatus {
                name: (*n).into(),
                status: *s,
            })
            .collect()
    }

    #[test]
    fn a_recorded_real_status_answer_is_a_failed_writer_server_and_the_shell() {
        let line = REAL_FAILED.lines().collect::<String>();
        let StatusAnswer::Servers(servers) = parse_mcp_status(&line, "mcp_1") else {
            panic!("the list")
        };
        assert_eq!(servers, list(&[("writer", McpState::Failed)]));
        assert_eq!(
            verdict(&servers, || Reason::Failed),
            Ok(Verdict::Route(Route::Shell(Reason::Failed)))
        );
    }

    /// Fails closed: only connected is MCP, only an explicit not-connected state is the shell, and
    /// anything the check does not know changes nothing.
    #[test]
    fn the_verdict_never_guesses() {
        let shell = Ok(Verdict::Route(Route::Shell(Reason::Policy)));
        let v = |s: McpState| verdict(&list(&[("writer", s)]), || Reason::Policy);
        assert_eq!(v(McpState::Connected), Ok(Verdict::Route(Route::Mcp)));
        assert_eq!(v(McpState::Pending), Ok(Verdict::Pending));
        for s in [
            McpState::Failed,
            McpState::NeedsAuth,
            McpState::Disconnected,
            McpState::Disabled,
        ] {
            assert_eq!(v(s), shell, "{s:?}");
        }
        assert!(v(McpState::Unknown).is_err());
        // absent from a list that parsed: dropped by the CLI; present among others: still its own
        assert_eq!(verdict(&[], || Reason::Policy), shell);
        assert_eq!(
            verdict(&list(&[("notes", McpState::Connected)]), || Reason::Policy),
            shell
        );
        assert_eq!(
            verdict(
                &list(&[("notes", McpState::Failed), ("writer", McpState::Connected)]),
                || Reason::Policy
            ),
            Ok(Verdict::Route(Route::Mcp))
        );
    }

    #[test]
    fn an_answer_that_does_not_parse_fully_reads_nothing() {
        let answer = |body: &str| {
            format!(
                r#"{{"type":"control_response","response":{{"subtype":"success","request_id":"a","response":{body}}}}}"#
            )
        };
        // an entry without a name, no list, an unknown word: none is a verdict
        assert_eq!(
            parse_mcp_status(&answer(r#"{"mcpServers":[{"status":"connected"}]}"#), "a"),
            StatusAnswer::Unreadable
        );
        assert_eq!(
            parse_mcp_status(&answer(r#"{}"#), "a"),
            StatusAnswer::Unreadable
        );
        let StatusAnswer::Servers(s) = parse_mcp_status(
            &answer(r#"{"mcpServers":[{"name":"writer","status":"quantum"}]}"#),
            "a",
        ) else {
            panic!("a list")
        };
        assert!(verdict(&s, || Reason::Policy).is_err());
        // another request, an error answer, a different line
        assert_eq!(parse_mcp_status(&answer("{}"), "b"), StatusAnswer::NotOurs);
        assert_eq!(
            parse_mcp_status(
                r#"{"type":"control_response","response":{"subtype":"error","request_id":"x","error":"no"}}"#,
                "x"
            ),
            StatusAnswer::Refused
        );
        assert_eq!(
            parse_mcp_status("{\"type\":\"system\"}", "a"),
            StatusAnswer::NotOurs
        );
        assert_eq!(parse_mcp_status("not json", "a"), StatusAnswer::NotOurs);
    }
}
