//! A Claude process with this server's MCP servers and no chat: it says how they do and signs in to one
//! (ADR 2026-12-31 "Give a server the desktop's MCP servers", section 4). It gets the servers, the
//! values, the home and the folder a chat gets, because Claude keeps a sign-in by the server's name and
//! its whole definition; what a chat has beyond that changes nothing of it. No message is ever written,
//! so there is no turn. The requests are `claude_stream`'s, pinned by `fixtures/k-k11-mcp-sign-in.json`.
//!
//! What it reads has an address with a state in it: nothing here logs, and no text of Claude's leaves.

use super::backend::HelperCtx;
use super::claude_stream::{
    build_control_args, encode_initialize, encode_mcp_request, parse_control_answer,
    parse_mcp_status, ControlAnswer, McpRequest,
};
use super::env;
use super::events::{McpServerStatus, McpState};
use super::mcp_auth::{settle, Begun, Failure, GivenNow, NotBegun, SignIn, SignInAsk, LOOK};
use super::mcp_wiring::Launch;
use super::stdio_transport::{LineBuf, LineItem};
use crate::features::scope::{CancelToken, ScopedChild};
use parking_lot::Mutex;
use serde_json::Value;
use std::io::{Read, Write};
use std::process::{ChildStdin, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

/// How long Claude waits for the person: Writer's own limit, as it says none.
const LIVES: Duration = Duration::from_secs(5 * 60);
/// How long a start, an answer or a look at the servers may take, all its requests together.
const WAIT: Duration = Duration::from_secs(45);
/// What a start keeps of it for the one request that ends a sign-in the server has: a request is never
/// made with no time left for its answer.
const TO_ANSWER: Duration = Duration::from_secs(15);
/// What the last look at the servers has for its answer.
const TO_LOOK: Duration = Duration::from_secs(1);
/// How long a process that did its work may take to end by itself.
const ENDS: Duration = Duration::from_secs(5);

struct Control {
    child: Mutex<ScopedChild>,
    /// `None` once it was told to end.
    stdin: Mutex<Option<ChildStdin>>,
    answers: Mutex<Answers>,
    cancel: CancelToken,
}

struct Answers {
    from: Receiver<ControlAnswer>,
    asked: u64,
}

impl Control {
    fn open(
        ctx: &HelperCtx<'_>,
        given: GivenNow<'_>,
        cancel: CancelToken,
    ) -> Result<Self, Failure> {
        let given = given().map_err(|_| Failure::NotGiven)?;
        let Some((Launch::Argv(servers), values)) = given else {
            return Err(Failure::NoSignIn);
        };
        let injected: Vec<_> = ctx.injected_env.iter().cloned().chain(values).collect();
        let mut cmd = ctx.spawner.command(ctx.program);
        cmd.args(build_control_args())
            .args(servers)
            .current_dir(ctx.cwd)
            .env_clear()
            .envs(env::for_chat(ctx.spawner, &injected, None, ctx.root))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = ctx
            .spawner
            .process(&mut cmd)
            .map_err(|_| Failure::NoAnswer)?;
        let (stdin, stdout) = (child.take_stdin(), child.take_stdout());
        let (tx, from) = channel();
        let mut stdout = stdout.ok_or(Failure::NoAnswer)?;
        let read = move |_| {
            let (mut lines, mut buf) = (LineBuf::default(), [0; 8192]);
            while let Ok(n @ 1..) = stdout.read(&mut buf) {
                for line in lines.push(&buf[..n]) {
                    let LineItem::Line(line) = line else { continue };
                    let answer = parse_control_answer(&line);
                    if answer.is_some_and(|a| tx.send(a).is_err()) {
                        return;
                    }
                }
            }
        };
        ctx.spawner
            .spawn("agent-mcp-sign-in", read)
            .map_err(|_| Failure::NoAnswer)?;
        Ok(Self {
            child: Mutex::new(child),
            stdin: Mutex::new(stdin),
            answers: Mutex::new(Answers { from, asked: 0 }),
            cancel,
        })
    }

    /// One request at a time. `Ok(Err(code))`: Claude answers that it does not, with the code if there
    /// is one.
    fn ask(
        &self,
        line: impl FnOnce(&str) -> String,
        until: Instant,
    ) -> Result<Result<Value, String>, Failure> {
        let mut answers = self.answers.lock();
        let goes_on = || {
            if self.cancel.is_cancelled() {
                return Err(Failure::Over);
            }
            (Instant::now() < until)
                .then_some(())
                .ok_or(Failure::NoAnswer)
        };
        goes_on()?;
        answers.asked += 1;
        let id = format!("mcp-{}", answers.asked);
        let line = line(&id) + "\n";
        {
            let mut stdin = self.stdin.lock();
            let stdin = stdin.as_mut().ok_or(Failure::Over)?;
            stdin
                .write_all(line.as_bytes())
                .and_then(|()| stdin.flush())
                .map_err(|_| Failure::NoAnswer)?;
        }
        loop {
            goes_on()?;
            match answers.from.recv_timeout(LOOK) {
                Ok(answer) if answer.request_id == id => return Ok(answer.result),
                // of a request that was given up
                Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err(Failure::NoAnswer),
            }
        }
    }

    fn mcp(
        &self,
        request: &McpRequest<'_>,
        until: Instant,
    ) -> Result<Result<Value, String>, Failure> {
        self.ask(|id| encode_mcp_request(id, request), until)
    }

    /// Ready for a request of its servers.
    fn greet(&self, until: Instant) -> Result<(), Failure> {
        let answer = self.ask(|id| encode_initialize(id, &[], &[]), until)?;
        answer.map(drop).map_err(|_| Failure::NoAnswer)
    }

    /// How its servers do, once `settled` or when the time is over.
    fn servers(
        &self,
        settled: impl Fn(&[McpServerStatus]) -> bool,
        until: Instant,
    ) -> Result<Vec<McpServerStatus>, Failure> {
        let look = || {
            let answer = self.mcp(&McpRequest::Status, until)?;
            Ok(parse_mcp_status(&answer.map_err(refused)?))
        };
        let settled = |servers: &Vec<McpServerStatus>| settled(servers);
        settle(&self.cancel, until - TO_LOOK, settled, look)
    }

    fn state_of(&self, name: &str, until: Instant) -> Result<McpState, Failure> {
        let of = |servers: &[McpServerStatus]| {
            let server = servers.iter().find(|s| s.name == name);
            server.map_or(McpState::Unknown, |s| s.status)
        };
        let servers = self.servers(|s| of(s) != McpState::Pending, until)?;
        Ok(of(&servers))
    }

    /// Ends it as the end of its input does, so that it writes what it has to.
    fn close(&self) {
        self.stdin.lock().take();
        let (until, mut child) = (Instant::now() + ENDS, self.child.lock());
        while matches!(child.try_wait(), Ok(None)) && Instant::now() < until {
            if !self.cancel.sleep(LOOK) {
                break;
            }
        }
    }
}

/// Why Claude does not, by the code it gives: what it says beside it stays here.
fn refused(code: String) -> Failure {
    match code.as_str() {
        "unsupported_request" => Failure::Unsupported,
        "mcp_client_registration_unavailable" => Failure::NeedsClient,
        _ => Failure::NotTaken,
    }
}

/// How the servers a desktop gave this server do, asked of Claude now. Blocking.
pub fn check(ctx: &HelperCtx<'_>, given: GivenNow<'_>) -> Result<Vec<McpServerStatus>, String> {
    let until = Instant::now() + WAIT;
    let read = || {
        let control = Control::open(ctx, given, ctx.spawner.token().child())?;
        control.greet(until)?;
        let connecting = |s: &McpServerStatus| s.status == McpState::Pending;
        control.servers(|servers| !servers.iter().any(connecting), until)
    };
    match read() {
        // every one of them is off or cannot run here
        Err(Failure::NoSignIn) => Ok(Vec::new()),
        read => read.map_err(|why| match why {
            Failure::Unsupported => "this version of Claude does not say it".into(),
            why => why.text().into(),
        }),
    }
}

/// Starts a sign-in. Claude drops the one a server has before it asks for another, so that is asked only
/// of a server that says it needs one, or that works and whose sign-in the person agreed to lose. Any
/// other may have one that its next connection uses, and could not make a new one now. Blocking.
pub fn start(ctx: &HelperCtx<'_>, ask: &SignInAsk<'_>) -> Result<Begun, NotBegun> {
    let known_by = Instant::now() + WAIT - TO_ANSWER;
    start_by(ctx, ask, known_by)
}

/// `known_by`: until when the server may take to say how it does.
fn start_by(
    ctx: &HelperCtx<'_>,
    ask: &SignInAsk<'_>,
    known_by: Instant,
) -> Result<Begun, NotBegun> {
    let port = ask.def.oauth.as_ref().and_then(|o| o.callback_port);
    let port = port.or(ask.port).ok_or(Failure::NoPort)?;
    let control = Control::open(ctx, ask.given, ask.cancel.clone())?;
    control.greet(known_by)?;
    let name = ask.def.name.clone();
    let lost = match control.state_of(&name, known_by)? {
        McpState::NeedsAuth => false,
        McpState::Connected if ask.again => true,
        McpState::Connected => return Err(Failure::Connected.into()),
        _ => return Err(Failure::Unreachable.into()),
    };
    let none = |why| NotBegun { why, lost };
    let request = McpRequest::Authenticate {
        server: &name,
        redirect: &format!("http://localhost:{port}/callback"),
    };
    let answer = control.mcp(&request, known_by + TO_ANSWER).map_err(none)?;
    let answer = answer.map_err(|code| match refused(code) {
        Failure::NotTaken => none(Failure::NotStarted),
        why => none(why),
    })?;
    let url = answer["authUrl"].as_str();
    Ok(Begun {
        url: url.ok_or(none(Failure::NotStarted))?.to_string(),
        lives: LIVES,
        lost,
        sign_in: Box::new(ClaudeSignIn { control, name }),
    })
}

struct ClaudeSignIn {
    control: Control,
    name: String,
}

impl SignIn for ClaudeSignIn {
    fn finish(&self, callback: &str) -> Result<McpState, Failure> {
        let until = Instant::now() + WAIT;
        let (control, server) = (&self.control, self.name.as_str());
        let request = McpRequest::Callback {
            server,
            url: callback,
        };
        control.mcp(&request, until)?.map_err(refused)?;
        // it is signed in: how the server does after it is another matter, and no reason to say it is not
        let connected = control.mcp(&McpRequest::Reconnect { server }, until);
        let state = connected.and_then(|_| control.state_of(server, until));
        control.close();
        match state {
            Err(Failure::Over) => Err(Failure::Over),
            Ok(McpState::NeedsAuth) => Err(Failure::NotTaken),
            state => Ok(state.unwrap_or(McpState::Unknown)),
        }
    }
}

#[cfg(test)]
#[path = "claude_signin_tests.rs"]
mod tests;
