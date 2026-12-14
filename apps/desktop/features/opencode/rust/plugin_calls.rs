//! The plugin tool calls Writer saw running (ADR 2026-12-02, decision D6).
//!
//! One OpenCode server runs every chat, and the agent's own shell is a launcher child of it, so
//! neither the process tree nor the key file tells the plugin's `writer tool` from a `writer`
//! command typed in a shell. What does: the plugin runs inside a tool call, and the app already
//! reads the server's event stream. A call of the plugin carries the call id (`context.id`, the
//! `id` of the tool part in `session.tool.*`), the tool it runs and the digest of its arguments
//! (`ipc::call_digest`, which the APP recomputes from the request's own command and arguments:
//! the client's claim decides nothing). The app serves it only
//! when that stream showed, for THAT session, a `writer_<tool>` part with exactly that id, whose
//! name and input (`session.tool.called`) give the same digest, that is still running, whose
//! permission (if one was asked) was answered "allow", and that was not served yet; it serves it
//! once. A shell has no such part, and a part of another tool or another input does not serve
//! another call made with its id.
//!
//! A codemode inner call has no part of its own: the stream shows it only in its `execute`
//! call's `metadata.toolCalls`. Those rows are tracked under the mapper's synthetic id
//! (`<execute>:<n>`, the digest from the entry's input when carried — captures often carry
//! none), and `serve` binds a presented call to such a row by that id, by the execute id when
//! it is the only candidate, or by digest when carried. Nothing matching stays refused.
//!
//! Fail closed: a part the stream missed (a gap in it) is not served, and the tool fails with a
//! refusal that says so; the model can call it again. Residuals, recorded in the ADR: who receives
//! the output of a served call is not bound (a shell that wins the race against the plugin's own
//! call, with the exact input, runs the same tool the model asked for); and a shell command that
//! runs while one of the session's plugin calls runs could present that call's id, but it must
//! learn the id and the exact input, and it must win the race against the plugin's own call, which
//! is then refused.
//! An inner row the stream never carried an input for (a tool with no arguments, whose entry
//! omits input) binds only an argument-free call, only as its tool's one unserved row
//! in the session, and never once finished: still one use, still permission-bound, still
//! never over a carried digest. An inner row the stream never carried an input for (a tool with no
//! arguments, whose entry omits input) binds only as its tool's one unserved row in the
//! session: still one use, still permission-bound, still never over a carried digest.

use crate::ipc::call_digest::{call_digest, digest_of_tool_input};
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tokio::sync::Notify;

/// The prefix of the plugin's tools in the stream: its namespace and `_`.
const TOOL_PREFIX: &str = "writer_";

/// A call is not remembered for longer than this: a tool part whose end event was missed is
/// forgotten (it could not be served any more anyway: its tool has long returned).
const KEEP: Duration = Duration::from_secs(3600);
/// The most calls held at once.
const MAX: usize = 4096;
/// How long an unseen call is waited for: the event stream and the plugin's own call race, and
/// the part starts well before the tool runs, so a moment is enough.
pub const WAIT: Duration = Duration::from_millis(1000);

/// What the stream showed of a call's permission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Permission {
    /// Never asked (a rule allowed it, or none applies).
    None,
    /// Asked and not answered: the plugin itself is waiting, so no other process may go first.
    Asked,
    Allowed,
    Refused,
}

struct Entry {
    since: Instant,
    /// The part's tool name without the namespace (`skill_run`).
    tool: String,
    /// `digest_of_tool_input(tool, input)` once `session.tool.called` showed the input.
    digest: Option<String>,
    permission: Permission,
    served: bool,
}

#[derive(Default)]
pub struct PluginCalls {
    /// `(session, call id)` of a running Writer tool part.
    running: Mutex<HashMap<(String, String), Entry>>,
    /// Permission request id to `(session, call id)`, to find the call a reply is for.
    asked: Mutex<HashMap<String, Vec<(String, String)>>>,
    /// Signalled by every frame that changes a call, so a waiting call re-checks.
    changed: Notify,
}

fn s<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

/// Tracks the inner calls of one `execute` frame's `metadata.toolCalls` under their
/// synthetic ids, the mapper's rows writ small: a `writer.`/`writer_` entry becomes a running
/// entry for its short tool name, its digest taken from the entry's input when carried.
/// The id of the `n`th inner call of the Code Mode script `exec`: the id the pane's row carries
/// (the mapper starts the row under it) and the one a served call is bound to, so a card the
/// call raises names that row. The one place that builds it.
pub(super) fn inner_row_id(exec: &str, n: usize) -> String {
    format!("{exec}:{n}")
}

fn track_inner(
    running: &mut HashMap<(String, String), Entry>,
    session: &str,
    exec: &str,
    data: &Value,
) {
    let Some(calls) = data
        .get("metadata")
        .and_then(|m| m.get("toolCalls"))
        .and_then(|c| c.as_array())
    else {
        return;
    };
    for (n, entry) in calls.iter().enumerate() {
        let Some(raw) = entry.get("tool").and_then(Value::as_str) else {
            continue;
        };
        let Some(tool) = raw
            .strip_prefix("writer.")
            .or_else(|| raw.strip_prefix("writer_"))
        else {
            continue;
        };
        if tool.is_empty() {
            continue;
        }
        let key = (session.to_string(), inner_row_id(exec, n));
        // a finished inner call is no longer running: its row goes, so it can neither
        // authorize a later request nor make a live row ambiguous in the fallback below
        if matches!(
            entry.get("status").and_then(Value::as_str),
            Some("completed" | "error" | "failed"),
        ) {
            running.remove(&key);
            continue;
        }
        let digest = entry
            .get("input")
            .and_then(|input| digest_of_tool_input(tool, input));
        match running.get_mut(&key) {
            Some(e) => {
                if e.digest.is_none() {
                    e.digest = digest;
                }
            }
            None => {
                running.retain(|_, e| e.since.elapsed() < KEEP);
                if running.len() < 4096 {
                    running.insert(
                        key,
                        Entry {
                            since: Instant::now(),
                            tool: tool.to_string(),
                            digest,
                            permission: Permission::None,
                            served: false,
                        },
                    );
                }
            }
        }
    }
}

impl PluginCalls {
    /// Reads one frame of the stream.
    pub fn observe(&self, kind: &str, data: &Value) {
        let (session, id) = (s(data, "sessionID"), s(data, "id"));
        {
            let mut running = self.running.lock();
            match (kind, session, id) {
                ("session.tool.input.started", Some(session), Some(id)) => {
                    if let Some(tool) = s(data, "name").and_then(|n| n.strip_prefix(TOOL_PREFIX)) {
                        running.retain(|_, e| e.since.elapsed() < KEEP);
                        if running.len() < MAX {
                            running.insert(
                                (session.into(), id.into()),
                                Entry {
                                    since: Instant::now(),
                                    tool: tool.into(),
                                    digest: None,
                                    permission: Permission::None,
                                    served: false,
                                },
                            );
                        }
                    }
                }
                ("session.tool.called", Some(session), Some(id)) => {
                    if let (Some(e), Some(input)) = (
                        running.get_mut(&(session.into(), id.into())),
                        data.get("input"),
                    ) {
                        e.digest = digest_of_tool_input(&e.tool, input);
                    }
                }
                ("session.tool.input.ended", Some(session), Some(id)) => {
                    // the input as text, before `called`: the same value, parsed
                    if let (Some(e), Some(text)) = (
                        running.get_mut(&(session.into(), id.into())),
                        s(data, "text"),
                    ) {
                        if let Ok(input) = serde_json::from_str::<Value>(text) {
                            if e.digest.is_none() {
                                e.digest = digest_of_tool_input(&e.tool, &input);
                            }
                        }
                    }
                }
                ("session.tool.progress", Some(session), Some(id)) => {
                    track_inner(&mut running, session, id, data);
                }
                ("session.tool.success" | "session.tool.failed", Some(session), Some(id)) => {
                    // the final metadata settles rows progress omitted; the rows themselves
                    // stay until the execution ends, as a direct part's serve raced ahead of it
                    track_inner(&mut running, session, id, data);
                    running.remove(&(session.into(), id.into()));
                }
                (
                    "session.execution.succeeded"
                    | "session.execution.failed"
                    | "session.execution.interrupted",
                    Some(session),
                    _,
                ) => running.retain(|(sess, _), _| sess != session),
                ("permission.asked", Some(session), _) => {
                    let source = data.get("source");
                    let call = source
                        .filter(|src| s(src, "type") == Some("tool"))
                        .and_then(|src| s(src, "id"));
                    if let (Some(call), Some(request)) = (call, s(data, "id")) {
                        // this request covers exactly one row: the part itself, or the first
                        // still-unmarked inner row of its execute call (lowest suffix) — a
                        // reply for it must never move a sibling row's state
                        let mut keys: Vec<(String, String)> = Vec::new();
                        if let Some(e) = running.get_mut(&(session.into(), call.into())) {
                            e.permission = Permission::Asked;
                            keys.push((session.into(), call.into()));
                        } else {
                            let prefix = format!("{call}:");
                            let mut candidates: Vec<String> = running
                                .iter()
                                .filter(|((sess, eid), e)| {
                                    *sess == session
                                        && eid.starts_with(&prefix)
                                        && !e.served
                                        && e.permission == Permission::None
                                })
                                .map(|((_, eid), _)| eid.clone())
                                .collect();
                            candidates.sort_by_key(|eid| {
                                eid.rsplit(':')
                                    .next()
                                    .and_then(|n| n.parse::<usize>().ok())
                                    .unwrap_or(0)
                            });
                            if let Some(eid) = candidates.into_iter().next() {
                                if let Some(e) = running.get_mut(&(session.into(), eid.clone())) {
                                    e.permission = Permission::Asked;
                                }
                                keys.push((session.into(), eid));
                            }
                        }
                        if !keys.is_empty() {
                            self.asked.lock().insert(request.into(), keys);
                        }
                    }
                }
                ("permission.replied", Some(session), _) => {
                    if let (Some(request), Some(reply)) = (s(data, "requestID"), s(data, "reply")) {
                        if let Some(keys) = self.asked.lock().remove(request) {
                            let permission = if matches!(reply, "allow" | "once" | "always") {
                                Permission::Allowed
                            } else {
                                Permission::Refused
                            };
                            for (sess, call) in keys {
                                if sess == session {
                                    if let Some(e) = running.get_mut(&(sess, call)) {
                                        e.permission = permission;
                                    }
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        self.changed.notify_waiters();
    }

    /// When the stream omits an empty input, an argument-free call can bind to the
    /// session's only unserved inner row for the tool. Count rows awaiting permission
    /// and rows with a carried digest too, so we never guess between candidates.
    fn argument_free_fallback<'a>(
        running: &'a HashMap<(String, String), Entry>,
        session: &str,
        tool: &str,
        digest: &str,
    ) -> Option<&'a String> {
        if digest != call_digest(tool, &serde_json::json!({})) {
            return None;
        }
        let mut only = None;
        for ((sess, eid), e) in running {
            if sess != session || e.served || e.tool != tool || !eid.contains(':') {
                continue;
            }
            if only.is_some()
                || e.digest.is_some()
                || !matches!(e.permission, Permission::None | Permission::Allowed)
            {
                return None;
            }
            only = Some(eid);
        }
        only
    }

    /// Is the call's part known and complete enough to decide (its input seen, no permission
    /// waiting)? Only then is waiting over: the answer is final yes or no.
    fn settled(&self, session: &str, call: &str, presented: Option<(&str, &str)>) -> bool {
        let running = self.running.lock();
        if let Some(e) = running.get(&(session.to_string(), call.to_string())) {
            return e.digest.is_some() && e.permission != Permission::Asked;
        }
        // an inner call presented by its execute id: settled once its rows are seen and none
        // waits on permission (their digest may never arrive; `serve` decides)
        let prefix = format!("{call}:");
        let mut any = false;
        for ((sess, eid), e) in running.iter() {
            if sess == session && eid.starts_with(&prefix) {
                if e.permission == Permission::Asked {
                    return false;
                }
                any = true;
            }
        }
        if any {
            return true;
        }
        presented.is_some_and(|(tool, digest)| {
            Self::argument_free_fallback(&running, session, tool, digest).is_some()
        })
    }

    /// Serves the call once: the bound entry's id when it is running in `session` as the tool
    /// `tool` with the arguments that digest to `digest`, its permission (if asked) was allowed,
    /// and it was not served yet; `None` otherwise. The id returned is the one the pane's rows
    /// carry (a direct part's own, or an inner row's synthetic `<execute>:<n>`), so a card the
    /// call raises can name its exact row instead of the presented id. Never waits.
    pub fn serve(&self, session: &str, call: &str, tool: &str, digest: &str) -> Option<String> {
        let mut running = self.running.lock();
        let key = (session.to_string(), call.to_string());
        // the direct part, or an inner row by its synthetic id: the digest must match when
        // the stream carried an input; an inner row without one (the usual capture shape)
        // binds by its exact id alone — one use, like every entry here
        if let Some(e) = running.get_mut(&key) {
            let ok = !e.served
                && e.tool == tool
                && (e.digest.as_deref() == Some(digest)
                    || (key.1.contains(':') && e.digest.is_none()))
                && matches!(e.permission, Permission::None | Permission::Allowed);
            if ok {
                e.served = true;
            }
            return ok.then(|| key.1.clone());
        }
        // no exact row: by the execute call's id, or by digest among inner rows — serve only
        // when exactly one candidate could be this call, never guess between two
        let prefix = format!("{call}:");
        let mut found: Option<String> = None;
        for ((sess, eid), e) in running.iter() {
            if sess != session
                || e.served
                || e.tool != tool
                || !matches!(e.permission, Permission::None | Permission::Allowed)
            {
                continue;
            }
            let by_exec = eid.starts_with(&prefix)
                && (e.digest.is_none() || e.digest.as_deref() == Some(digest));
            let by_digest = eid.contains(':') && e.digest.as_deref() == Some(digest);
            if !by_exec && !by_digest {
                continue;
            }
            if found.is_some() {
                return None;
            }
            found = Some(eid.clone());
        }
        let found = found
            .or_else(|| Self::argument_free_fallback(&running, session, tool, digest).cloned());
        let eid = found?;
        let e = running.get_mut(&(session.to_string(), eid.clone()))?;
        e.served = true;
        Some(eid)
    }

    /// Waits, without blocking a thread, until the call is settled (see [`Self::settled`]) or
    /// `wait` has passed. It decides nothing: [`Self::serve`] does, once.
    pub async fn ready(
        &self,
        session: &str,
        call: &str,
        presented: Option<(&str, &str)>,
        wait: Duration,
    ) {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            // registered before the check, so a frame between them is not lost
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.settled(session, call, presented) {
                return;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::call_digest::call_digest;
    use serde_json::json;

    const X: fn() -> Value = || json!({"skill": "demo"});

    fn started(p: &PluginCalls, session: &str, call: &str, name: &str) {
        p.observe(
            "session.tool.input.started",
            &json!({"sessionID": session, "id": call, "name": name, "assistantMessageID": "m"}),
        );
    }

    fn called(p: &PluginCalls, session: &str, call: &str, input: Value) {
        p.observe(
            "session.tool.called",
            &json!({"sessionID": session, "id": call, "input": input}),
        );
    }

    /// A running `writer_skill_run` part with input X in `session`.
    fn running(p: &PluginCalls, session: &str, call: &str) {
        started(p, session, call, "writer_skill_run");
        called(p, session, call, X());
    }

    fn dx() -> String {
        call_digest("skill_run", &X())
    }

    #[test]
    fn a_running_call_is_served_once_and_the_second_is_refused() {
        let p = PluginCalls::default();
        running(&p, "ses_a", "call-1");
        assert!(p.serve("ses_a", "call-1", "skill_run", &dx()).is_some());
        assert!(
            p.serve("ses_a", "call-1", "skill_run", &dx()).is_none(),
            "one use per call id"
        );
        p.observe(
            "session.tool.success",
            &json!({"sessionID": "ses_a", "id": "call-1"}),
        );
        assert!(p.serve("ses_a", "call-1", "skill_run", &dx()).is_none());
    }

    #[test]
    fn a_call_nobody_saw_running_is_refused() {
        let p = PluginCalls::default();
        assert!(p.serve("ses_b", "call-9", "skill_run", &dx()).is_none());
        // a part that is not Writer's plugin tool (the shell, a read) authorises nothing
        for (call, name) in [("call-2", "shell"), ("call-3", "read")] {
            started(&p, "ses_b", call, name);
            called(&p, "ses_b", call, X());
            assert!(
                p.serve("ses_b", call, "skill_run", &dx()).is_none(),
                "{name}"
            );
        }
    }

    /// F1: the call is bound to exactly what the model asked for.
    #[test]
    fn a_running_skill_run_part_with_input_x_serves_neither_another_tool_nor_another_input() {
        let p = PluginCalls::default();
        running(&p, "ses_a", "call-1");
        // run_python with the very same input
        assert!(p
            .serve(
                "ses_a",
                "call-1",
                "run_python",
                &call_digest("run_python", &X())
            )
            .is_none());
        // skill_run with input Y
        assert!(p
            .serve(
                "ses_a",
                "call-1",
                "skill_run",
                &call_digest("skill_run", &json!({"skill": "other"}))
            )
            .is_none());
        // a tool name that claims skill_run but a digest of another tool
        assert!(p
            .serve(
                "ses_a",
                "call-1",
                "skill_run",
                &call_digest("run_python", &X())
            )
            .is_none());
        // none of those spent it: the exact call is still served
        assert!(p.serve("ses_a", "call-1", "skill_run", &dx()).is_some());
    }

    #[test]
    fn the_input_text_of_input_ended_gives_the_same_digest_as_called() {
        let p = PluginCalls::default();
        started(&p, "ses_a", "call-1", "writer_skill_run");
        assert!(
            p.serve("ses_a", "call-1", "skill_run", &dx()).is_none(),
            "input not seen yet"
        );
        p.observe(
            "session.tool.input.ended",
            &json!({"sessionID": "ses_a", "id": "call-1", "text": "{ \"skill\" : \"demo\" }"}),
        );
        assert!(p.serve("ses_a", "call-1", "skill_run", &dx()).is_some());
    }

    #[test]
    fn a_running_part_of_another_session_does_not_authorise_this_one() {
        let p = PluginCalls::default();
        running(&p, "ses_a", "call-1");
        assert!(p.serve("ses_b", "call-1", "skill_run", &dx()).is_none());
        assert!(p.serve("ses_a", "call-1", "skill_run", &dx()).is_some());
    }

    /// An inner call of a codemode script (2026-12-07): no part of its own, only its
    /// execute call's progress metadata. Tracked under the synthetic id; served once by it
    /// when the entry carried its input (digest checked), by the execute id when it is the
    /// only candidate, and refused when two candidates compete for the execute id.
    #[test]
    fn an_inner_codemode_call_is_served_once_by_its_synthetic_id_or_uniquely_by_its_execute_id() {
        let p = PluginCalls::default();
        let prog = |calls: Value| {
            p.observe(
                "session.tool.progress",
                &json!({"sessionID": "ses_a", "id": "call-exec", "metadata": {"toolCalls": calls}}),
            );
        };
        prog(json!([{"tool": "writer.run_python", "status": "running", "input": {"code": "x"}}]));
        let d = call_digest("run_python", &json!({"code": "x"}));
        assert!(p
            .serve(
                "ses_a",
                "call-exec:0",
                "run_python",
                &call_digest("run_python", &json!({"code": "y"}))
            )
            .is_none());
        assert_eq!(
            p.serve("ses_a", "call-exec:0", "run_python", &d).as_deref(),
            Some("call-exec:0"),
            "bound by its synthetic id"
        );
        assert!(
            p.serve("ses_a", "call-exec:0", "run_python", &d).is_none(),
            "one use"
        );

        let q = PluginCalls::default();
        q.observe(
            "session.tool.progress",
            &json!({"sessionID": "ses_a", "id": "call-exec", "metadata": {"toolCalls": [
                {"tool": "writer.run_python", "status": "running"},
                {"tool": "writer.run_python", "status": "running"},
            ]}}),
        );
        assert!(
            q.serve("ses_a", "call-exec", "run_python", &d).is_none(),
            "two candidates for the execute id: refuse rather than guess"
        );
        assert_eq!(
            q.serve("ses_a", "call-exec:1", "run_python", &d).as_deref(),
            Some("call-exec:1")
        );
        assert_eq!(
            q.serve("ses_a", "call-exec", "run_python", &d).as_deref(),
            Some("call-exec:0"),
            "one candidate left for the execute id: bound to that row's synthetic id"
        );
    }

    /// An inner call's permission (asked on its execute call) holds serving until answered.
    #[test]
    fn an_inner_codemode_call_waits_for_its_permission() {
        let p = PluginCalls::default();
        p.observe(
            "session.tool.progress",
            &json!({"sessionID": "ses_a", "id": "call-exec", "metadata": {"toolCalls": [
                {"tool": "writer.run_python", "status": "running", "input": {"code": "x"}},
            ]}}),
        );
        p.observe(
            "permission.asked",
            &json!({"sessionID": "ses_a", "id": "per_1", "source": {"type": "tool", "id": "call-exec"}}),
        );
        let d = call_digest("run_python", &json!({"code": "x"}));
        assert!(p.serve("ses_a", "call-exec:0", "run_python", &d).is_none());
        p.observe(
            "permission.replied",
            &json!({"sessionID": "ses_a", "requestID": "per_1", "reply": "once"}),
        );
        assert!(p.serve("ses_a", "call-exec:0", "run_python", &d).is_some());
    }

    /// Two inner calls of one execute call, each with its own permission request: a reply
    /// moves only its own row (2026-12-07 review).
    #[test]
    fn each_inner_permission_reply_moves_only_its_own_row() {
        let p = PluginCalls::default();
        p.observe(
            "session.tool.progress",
            &json!({"sessionID": "ses_a", "id": "call-exec", "metadata": {"toolCalls": [
                {"tool": "writer.run_python", "status": "running", "input": {"code": "a"}},
                {"tool": "writer.run_python", "status": "running", "input": {"code": "b"}},
            ]}}),
        );
        for req in ["per_1", "per_2"] {
            p.observe(
                "permission.asked",
                &json!({"sessionID": "ses_a", "id": req, "source": {"type": "tool", "id": "call-exec"}}),
            );
        }
        let da = call_digest("run_python", &json!({"code": "a"}));
        assert!(p.serve("ses_a", "call-exec:0", "run_python", &da).is_none());
        p.observe(
            "permission.replied",
            &json!({"sessionID": "ses_a", "requestID": "per_2", "reply": "reject"}),
        );
        // the refusal was row 1's alone: row 0 still waits on per_1
        assert!(p.serve("ses_a", "call-exec:0", "run_python", &da).is_none());
        assert!(p
            .serve(
                "ses_a",
                "call-exec:1",
                "run_python",
                &call_digest("run_python", &json!({"code": "b"}))
            )
            .is_none());
        p.observe(
            "permission.replied",
            &json!({"sessionID": "ses_a", "requestID": "per_1", "reply": "once"}),
        );
        assert!(p.serve("ses_a", "call-exec:0", "run_python", &da).is_some());
        assert!(p
            .serve(
                "ses_a",
                "call-exec:1",
                "run_python",
                &call_digest("run_python", &json!({"code": "b"}))
            )
            .is_none());
    }

    /// The execute-id fallback never spends a row whose carried digest differs.
    #[test]
    fn the_execute_id_fallback_requires_the_digest_when_the_row_carries_one() {
        let p = PluginCalls::default();
        p.observe(
            "session.tool.progress",
            &json!({"sessionID": "ses_a", "id": "call-exec", "metadata": {"toolCalls": [
                {"tool": "writer.run_python", "status": "running", "input": {"code": "x"}},
            ]}}),
        );
        assert!(p
            .serve(
                "ses_a",
                "call-exec",
                "run_python",
                &call_digest("run_python", &json!({"code": "y"}))
            )
            .is_none());
        assert!(p
            .serve(
                "ses_a",
                "call-exec",
                "run_python",
                &call_digest("run_python", &json!({"code": "x"}))
            )
            .is_some());
    }

    #[test]
    fn a_permission_that_is_pending_or_was_refused_does_not_serve_and_an_allowed_one_does() {
        let p = PluginCalls::default();
        for (call, reply, ok) in [
            ("c-allow", "allow", true),
            ("c-once", "once", true),
            ("c-always", "always", true),
            ("c-reject", "reject", false),
            ("c-other", "whatever", false),
            ("c-pending", "", false),
        ] {
            running(&p, "ses_a", call);
            p.observe(
                "permission.asked",
                &json!({"id": format!("per_{call}"), "sessionID": "ses_a", "action": "writer_skill_run",
                        "source": {"type": "tool", "messageID": "m", "id": call}}),
            );
            if !reply.is_empty() {
                p.observe(
                    "permission.replied",
                    &json!({"sessionID": "ses_a", "requestID": format!("per_{call}"), "reply": reply}),
                );
            }
            assert_eq!(
                p.serve("ses_a", call, "skill_run", &dx()).is_some(),
                ok,
                "{call}"
            );
        }
        // a reply naming another session's request changes nothing
        running(&p, "ses_a", "c-x");
        p.observe(
            "permission.asked",
            &json!({"id": "per_x", "sessionID": "ses_a", "source": {"type": "tool", "id": "c-x"}}),
        );
        p.observe(
            "permission.replied",
            &json!({"sessionID": "ses_b", "requestID": "per_x", "reply": "allow"}),
        );
        assert!(p.serve("ses_a", "c-x", "skill_run", &dx()).is_none());
    }

    #[test]
    fn the_end_of_a_session_execution_forgets_its_calls_only() {
        let p = PluginCalls::default();
        running(&p, "ses_a", "call-1");
        running(&p, "ses_b", "call-2");
        p.observe(
            "session.execution.interrupted",
            &json!({"sessionID": "ses_a"}),
        );
        assert!(p.serve("ses_a", "call-1", "skill_run", &dx()).is_none());
        assert!(p.serve("ses_b", "call-2", "skill_run", &dx()).is_some());
    }

    /// An inner row whose entry carries no input (list_secrets: the stream omits an empty
    /// input) binds by elimination - exactly one unserved row for the tool in the session -
    /// but only an argument-free call: presented arguments are never verified by a
    /// digest-less row, a parallel row makes the match ambiguous, and a finished row is gone.
    #[test]
    fn an_inner_row_without_an_input_binds_when_it_is_the_only_candidate() {
        let p = PluginCalls::default();
        p.observe(
            "session.tool.progress",
            &json!({"sessionID": "ses_a", "id": "call-exec", "metadata": {"toolCalls": [
                {"tool": "writer.list_secrets", "status": "running"},
            ]}}),
        );
        let d = call_digest("list_secrets", &json!({}));
        assert!(p.settled("ses_a", "presented-id", Some(("list_secrets", &d))));
        assert!(p
            .serve("ses_a", "presented-id", "list_secrets", &d)
            .is_some());
        assert!(
            p.serve("ses_a", "presented-id", "list_secrets", &d)
                .is_none(),
            "one use"
        );
        // two digest-less candidates for one tool: never guess
        let p = PluginCalls::default();
        p.observe(
            "session.tool.progress",
            &json!({"sessionID": "ses_a", "id": "call-exec", "metadata": {"toolCalls": [
                {"tool": "writer.list_secrets", "status": "running"},
                {"tool": "writer.list_secrets", "status": "running"},
            ]}}),
        );
        assert!(p
            .serve("ses_a", "presented-id", "list_secrets", &d)
            .is_none());
        // a digest-less row never binds a call that carries arguments
        let p = PluginCalls::default();
        p.observe(
            "session.tool.progress",
            &json!({"sessionID": "ses_a", "id": "call-exec", "metadata": {"toolCalls": [
                {"tool": "writer.skill_run", "status": "running"},
            ]}}),
        );
        assert!(p
            .serve(
                "ses_a",
                "presented-id",
                "skill_run",
                &call_digest("skill_run", &json!({"skill": "demo"})),
            )
            .is_none());
        // a finished row is gone: terminal metadata drops it, served or not
        let p = PluginCalls::default();
        p.observe(
            "session.tool.progress",
            &json!({"sessionID": "ses_a", "id": "call-exec", "metadata": {"toolCalls": [
                {"tool": "writer.list_secrets", "status": "error"},
            ]}}),
        );
        assert!(p
            .serve("ses_a", "presented-id", "list_secrets", &d)
            .is_none());
    }

    #[tokio::test]
    async fn arguments_keep_a_call_waiting_past_an_unrelated_row_without_input() {
        use std::future::Future;
        use std::task::{Context, Waker};

        let p = PluginCalls::default();
        p.observe(
            "session.tool.progress",
            &json!({"sessionID": "ses_a", "id": "call-exec", "metadata": {"toolCalls": [
                {"tool": "writer.skill_run", "status": "running"},
            ]}}),
        );
        let d = dx();
        let mut ready = std::pin::pin!(p.ready(
            "ses_a",
            "presented-id",
            Some(("skill_run", &d)),
            Duration::from_secs(5),
        ));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(ready.as_mut().poll(&mut cx).is_pending());

        running(&p, "ses_a", "presented-id");
        assert!(ready.as_mut().poll(&mut cx).is_ready());
        assert!(p.serve("ses_a", "presented-id", "skill_run", &d).is_some());
    }

    #[tokio::test]
    async fn a_call_the_stream_has_not_shown_yet_is_waited_for() {
        let p = std::sync::Arc::new(PluginCalls::default());
        let late = std::sync::Arc::clone(&p);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            running(&late, "ses_a", "call-1");
        });
        p.ready(
            "ses_a",
            "call-1",
            Some(("skill_run", &dx())),
            Duration::from_secs(5),
        )
        .await;
        assert!(p.serve("ses_a", "call-1", "skill_run", &dx()).is_some());
        // never shown: the wait ends at the deadline and serves nothing
        let begun = Instant::now();
        p.ready(
            "ses_a",
            "call-x",
            Some(("skill_run", &dx())),
            Duration::from_millis(60),
        )
        .await;
        assert!(begun.elapsed() >= Duration::from_millis(50));
        assert!(p.serve("ses_a", "call-x", "skill_run", &dx()).is_none());
    }

    /// F3: a call that waits (and is then refused) holds no thread: on a runtime with ONE worker, a
    /// concurrent call that is ready is not delayed by it.
    #[tokio::test(flavor = "current_thread")]
    async fn a_waiting_refused_call_does_not_delay_a_concurrent_one() {
        let p = std::sync::Arc::new(PluginCalls::default());
        running(&p, "ses_ok", "call-ok");
        let waiting = std::sync::Arc::clone(&p);
        let slow = tokio::spawn(async move {
            waiting
                .ready(
                    "ses_b",
                    "never",
                    Some(("skill_run", &dx())),
                    Duration::from_secs(2),
                )
                .await;
        });
        let begun = Instant::now();
        // let the waiting task start, then run the ready call
        tokio::task::yield_now().await;
        p.ready(
            "ses_ok",
            "call-ok",
            Some(("skill_run", &dx())),
            Duration::from_secs(2),
        )
        .await;
        assert!(p.serve("ses_ok", "call-ok", "skill_run", &dx()).is_some());
        assert!(
            begun.elapsed() < Duration::from_millis(500),
            "{:?}",
            begun.elapsed()
        );
        assert!(!slow.is_finished(), "the other call is still waiting");
        slow.abort();
    }
}
