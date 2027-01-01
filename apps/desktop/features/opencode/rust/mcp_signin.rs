//! Signing in to an MCP server of OpenCode through its integration routes (ADR 2026-12-31 "Give a
//! server the desktop's MCP servers", section 4; `fixtures/global-c17-mcp-sign-in.json`). The server of
//! the vault asks for the sign-in, keeps it and gives it to every chat: nothing of it is restarted.
//!
//! OpenCode chooses where the page comes back to, and listens there itself on its own machine, which is
//! not the one of the browser: the address the browser ends on is handed to it instead.
//!
//! What it reads has an address with a state in it: nothing here logs, and no text of OpenCode's leaves.

use super::client::ApiError;
use super::opencode_api::{
    self as api, CompleteOauthBody, ConnectOauthBody, Route, Unprinted, WireBody,
};
use super::server::OpencodeServer;
use crate::agent::events::McpState;
use crate::agent::mcp_auth::{Begun, Failure, SignIn, SignInAsk};
use crate::agent::mcp_wiring::server_key;
use crate::features::scope::CancelToken;
use serde_json::Value;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long a start or an answer may take, all its requests together.
const WAIT: Duration = Duration::from_secs(45);
/// How long it may take to be told that nobody waits any more.
const CANCEL_WAIT: Duration = Duration::from_secs(5);
/// How long a server that was signed in may take to say so.
const SETTLES: Duration = Duration::from_secs(5);
/// How long one waits whose times are not numbers.
const UNSAID_MS: f64 = 300_000.0;
/// Between two looks at what it works on.
const LOOK: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 250 });

/// The server, until this sign-in is over or its time is.
struct Asked<'a> {
    server: &'a OpencodeServer,
    until: Instant,
    cancel: &'a CancelToken,
}

/// What an error status means is the caller's to say.
enum No {
    Status(u16),
    Failed(Failure),
}

impl No {
    fn or(self, of_status: impl FnOnce(u16) -> Failure) -> Failure {
        match self {
            Self::Status(status) => of_status(status),
            Self::Failed(why) => why,
        }
    }
}

impl Asked<'_> {
    fn request(
        &self,
        route: &'static Route,
        args: &[(&'static str, &str)],
        body: Option<Value>,
    ) -> Result<Value, No> {
        if self.cancel.is_cancelled() {
            return Err(No::Failed(Failure::Over));
        }
        let left = self.until.saturating_duration_since(Instant::now());
        request(self.server, route, args, body, left)
    }

    fn get(&self, route: &'static Route, args: &[(&'static str, &str)]) -> Result<Value, No> {
        self.request(route, args, None)
    }

    /// The row of `name`, once it is in none of the states `passing` or when the time is over.
    fn row(&self, name: &str, passing: &[McpState]) -> Result<(McpState, Option<String>), Failure> {
        loop {
            let reply = self.get(&api::MCP, &[]);
            let reply = reply.map_err(|no| no.or(|_| Failure::NoAnswer))?;
            let mut rows = reply["data"].as_array().into_iter().flatten();
            let of_it = |row: &&Value| {
                let named = row["name"].as_str().map(server_key);
                named.is_some_and(|key| key == server_key(name))
            };
            let row = rows.find(of_it).ok_or(Failure::NoSignIn)?;
            let state = McpState::parse(row["status"]["status"].as_str().unwrap_or_default());
            if !passing.contains(&state) || !self.wait()? {
                return Ok((state, row["integrationID"].as_str().map(String::from)));
            }
        }
    }

    /// `false`: there is no time for another look.
    fn wait(&self) -> Result<bool, Failure> {
        if !self.cancel.sleep(LOOK) {
            return Err(Failure::Over);
        }
        Ok(Instant::now() < self.until)
    }
}

fn request(
    server: &OpencodeServer,
    route: &'static Route,
    args: &[(&'static str, &str)],
    body: Option<Value>,
    wait: Duration,
) -> Result<Value, No> {
    let gone = || No::Failed(Failure::NoAnswer);
    let client = server.connection().ok_or_else(gone)?.client;
    let args: Vec<(&'static str, String)> = args.iter().map(|(k, v)| (*k, v.to_string())).collect();
    let call = async move {
        let args: Vec<(&str, &str)> = args.iter().map(|(k, v)| (*k, v.as_str())).collect();
        client.request(route, &args, &[], body, wait).await
    };
    match server.io().call(call, wait).ok_or_else(gone)? {
        Ok(reply) => Ok(reply),
        Err(ApiError::Status { status, .. }) => Err(No::Status(status)),
        Err(_) => Err(gone()),
    }
}

fn json(body: &impl WireBody) -> Option<Value> {
    serde_json::to_value(body).ok()
}

/// Starts a sign-in. One that the server has goes on until the new one is there. Blocking.
pub fn start(server: Arc<OpencodeServer>, ask: &SignInAsk<'_>) -> Result<Begun, Failure> {
    let asked = Asked {
        server: &server,
        until: Instant::now() + WAIT,
        cancel: ask.cancel,
    };
    let (_, integration) = asked.row(&ask.def.name, &[McpState::Pending])?;
    let integration = integration.ok_or(Failure::NoSignIn)?;
    let of_it = [("integrationID", integration.as_str())];
    let reply = asked.get(&api::INTEGRATION, &of_it);
    let reply = reply.map_err(|no| no.or(|_| Failure::NoSignIn))?;
    let mut methods = reply["data"]["methods"].as_array().into_iter().flatten();
    let method = methods.find(|m| m["type"] == "oauth");
    let method = method.and_then(|m| m["id"].as_str());
    let body = ConnectOauthBody {
        methodID: method.ok_or(Failure::NoSignIn)?.to_string(),
    };
    let reply = asked.request(&api::OAUTH_START, &of_it, json(&body));
    let reply = reply.map_err(|no| no.or(|_| Failure::NotStarted))?;
    let data = &reply["data"];
    let (Some(attempt), Some(url)) = (data["attemptID"].as_str(), data["url"].as_str()) else {
        return Err(Failure::NotStarted);
    };
    // its own clock said both
    let time = |key: &str| data["time"][key].as_f64();
    let lives = time("expires").zip(time("created"));
    let lives = lives.map_or(UNSAID_MS, |(expires, created)| expires - created);
    let lives = Duration::from_millis(lives.clamp(0.0, 3_600_000.0) as u64);
    let attempt = attempt.to_string();
    Ok(Begun {
        url: url.to_string(),
        lives,
        sign_in: Box::new(OpencodeSignIn {
            name: ask.def.name.clone(),
            cancel: ask.cancel.clone(),
            server,
            integration,
            attempt,
        }),
    })
}

struct OpencodeSignIn {
    server: Arc<OpencodeServer>,
    name: String,
    integration: String,
    attempt: String,
    cancel: CancelToken,
}

impl OpencodeSignIn {
    fn of_it(&self) -> [(&'static str, &str); 2] {
        [
            ("integrationID", &self.integration),
            ("attemptID", &self.attempt),
        ]
    }
}

impl SignIn for OpencodeSignIn {
    fn finish(&self, callback: &str) -> Result<McpState, Failure> {
        let asked = Asked {
            server: &self.server,
            until: Instant::now() + WAIT,
            cancel: &self.cancel,
        };
        let body = CompleteOauthBody {
            code: Unprinted(callback.to_string()),
        };
        let taken = asked.request(&api::OAUTH_COMPLETE, &self.of_it(), json(&body));
        taken.map_err(|no| {
            no.or(|status| match status {
                // it waits on for the right one
                400 => Failure::OtherAddress,
                404 => Failure::Over,
                _ => Failure::NotTaken,
            })
        })?;
        loop {
            let reply = asked.get(&api::OAUTH_STATUS, &self.of_it());
            let reply = reply.map_err(|no| no.or(|_| Failure::Over))?;
            match reply["data"]["status"].as_str() {
                Some("complete") => break,
                Some("pending") if asked.wait()? => {}
                Some("expired") => return Err(Failure::Over),
                _ => return Err(Failure::NotTaken),
            }
        }
        // it is signed in: how the server does after it is another matter
        let asked = Asked {
            until: asked.until.min(Instant::now() + SETTLES),
            ..asked
        };
        match asked.row(&self.name, &[McpState::Pending, McpState::NeedsAuth]) {
            Err(Failure::Over) => Err(Failure::Over),
            row => Ok(row.map_or(McpState::Unknown, |(state, _)| state)),
        }
    }

    fn cancel(&self) {
        let _ = request(
            &self.server,
            &api::OAUTH_CANCEL,
            &self.of_it(),
            None,
            CANCEL_WAIT,
        );
    }
}

#[cfg(test)]
#[path = "mcp_signin_tests.rs"]
pub(crate) mod tests;
