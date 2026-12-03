//! Writer's binary as a git credential helper (ADR 2026-11-18 point 3 and its addendum
//! 2026-12-03, spec "Credentials"): `writer git-credential get` speaks git's credential protocol
//! (key=value lines on stdin, a blank line ends the request) but holds no secret and reads no
//! keychain and no forge CLI. It forwards the request over the private socket named by
//! `WRITER_GIT_CREDENTIAL`, with the nonce in `WRITER_GIT_NONCE` (both set by the Writer process
//! that started git, for that git child only: `vouch.rs`), and prints what that process answers.
//! Without the environment, a reachable socket or an answer it prints nothing and exits 0, so git
//! falls through to "authentication failed".
//!
//! The rules of an answer ([`answer`]) run in the process that vouches, not here: only `get`,
//! only over `https`, for the token only the host it was saved for (recorded when the token was
//! saved), and for a forge source only the hosts that forge's entry accepts
//! (`forge::Forge::accepts`: GitHub's hosts for `gh`, the host the user bound the vault to for
//! `fj`). The helper is registered as git's only helper for Writer's calls
//! (`transport::Helper::config_args`), so git never offers the token to the user's helpers.
//!
//! The answer is a [`Lookup`] away from the keychain and from the forge CLIs, so tests drive
//! [`answer`] with plain closures. Nothing here logs.

use super::forge::Forge;
use super::transport::Source;
use super::vouch;
use std::io::{BufRead, Write};
use std::path::Path;

/// What git asked about.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Request {
    pub protocol: String,
    pub host: String,
    pub username: Option<String>,
}

/// The key=value lines of a request, up to the blank line.
pub fn parse_request(input: impl BufRead) -> Request {
    let mut r = Request::default();
    for line in input.lines().map_while(Result::ok) {
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        match line.split_once('=') {
            Some(("protocol", v)) => r.protocol = v.to_string(),
            Some(("host", v)) => r.host = v.to_string(),
            Some(("username", v)) if !v.is_empty() => r.username = Some(v.to_string()),
            _ => {}
        }
    }
    r
}

/// Where passwords come from.
pub struct Lookup<'a> {
    /// The secret `features.git.token`.
    pub token: &'a dyn Fn() -> Option<String>,
    /// The forge CLI's token for a host: [`Forge::token`].
    pub cli: &'a dyn Fn(&Forge, &str) -> Option<String>,
}

/// Not empty and no control character: safe to put on one line of git's credential protocol.
fn line_safe(value: &str) -> bool {
    !value.is_empty() && !value.chars().any(char::is_control)
}

/// The helper's reply to `op` for `req`, or nothing (git then tries the next helper or fails).
/// `bound` is the host the token was saved for: the token answers that host only.
pub fn answer(
    op: &str,
    req: &Request,
    source: Source,
    bound: Option<&str>,
    lookup: &Lookup<'_>,
) -> Option<String> {
    if op != "get" || req.protocol != "https" || req.host.is_empty() {
        return None;
    }
    let password = match source {
        Source::Token if bound.is_some_and(|h| h.eq_ignore_ascii_case(&req.host)) => {
            (lookup.token)()
        }
        Source::Token => None,
        Source::Cli(f) if (f.accepts)(&req.host, bound) => (lookup.cli)(f, &req.host),
        Source::Cli(_) => None,
    }?;
    let username = req.username.as_deref().unwrap_or("git");
    // a value with a newline or another control character would add lines to git's protocol
    // (`protocol=http`, a second `host=`): whatever its source, such an answer is no answer
    (line_safe(&password) && line_safe(username))
        .then(|| format!("username={username}\npassword={password}\n\n"))
}

/// The lines of a request that are forwarded: what identifies the server, never a secret
/// (`password`, a refresh token) or anything else a caller could add.
const FORWARDED: &[&str] = &["protocol", "host", "username"];

/// The helper process: forwards the request on `input` to the socket `env` names and writes the
/// answer to `out`. Exit code 0, whatever happens. `args` end with git's operation: only `get`
/// is relayed (`store` and `erase` carry the password git just used, and the socket could by then
/// be anyone's), and only [`FORWARDED`] lines go with it.
pub fn run(
    args: &[String],
    env: impl Fn(&str) -> Option<String>,
    input: impl BufRead,
    out: &mut impl Write,
) -> u8 {
    if args.last().map(String::as_str) != Some("get") {
        return 0;
    }
    let (Some(socket), Some(nonce)) = (env(vouch::ENV_SOCKET), env(vouch::ENV_NONCE)) else {
        return 0;
    };
    let mut request = String::new();
    for line in input.lines().map_while(Result::ok) {
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if line
            .split_once('=')
            .is_some_and(|(k, _)| FORWARDED.contains(&k))
        {
            request.push_str(line);
            request.push('\n');
        }
    }
    request.push('\n');
    if let Some(reply) = vouch::ask(Path::new(&socket), &nonce, "get", &request) {
        let _ = out.write_all(reply.as_bytes());
    }
    0
}

/// Entry of the real helper process (`main.rs`).
pub fn run_process(args: &[String]) -> u8 {
    let stdin = std::io::stdin();
    run(
        args,
        |k| std::env::var(k).ok(),
        stdin.lock(),
        &mut std::io::stdout(),
    )
}

#[cfg(test)]
#[path = "credential_tests.rs"]
mod tests;
