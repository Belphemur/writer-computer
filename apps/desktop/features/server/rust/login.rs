//! The desktop's interactive login runner (`SPECs/server-mode-spec.md` §5.2 step 4): runs a local
//! CLI login (`claude setup-token`) in a terminal of its own (`terminal.rs`), streams its output
//! to the dialog as `server:login-output` events (plain text, redacted and bounded), scans the same
//! text for the `sk-ant-…` token, accepts typed lines (`server_login_input`) and can be killed at once
//! (`server_login_stop`, dialog close, feature stop). On a clean exit with a token it hands the
//! token to the caller's callback (the host `credentials.put` + keychain path) and emits
//! `server:login-finished`. No token ever reaches an event, a log or the error text.

use super::terminal;
use crate::features::scope::{CancelToken, ScopedChild, Spawner};
use crate::plain_text::{self, PlainText};
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Runtime};

pub(crate) const LOGIN_OUTPUT_EVENT: &str = "server:login-output";
pub(crate) const LOGIN_FINISHED_EVENT: &str = "server:login-finished";

/// How long after a typed line its Enter follows: a program that takes a burst of characters as a
/// paste would take an Enter in it as text.
const ENTER_AFTER: Duration = Duration::from_millis(50);
/// Most output sent to the dialog for one login.
const MAX_LOGIN_OUTPUT: usize = 64 * 1024;
/// Most text in one output event chunk.
const MAX_CHUNK_BYTES: usize = 2048;
const TOKEN_PREFIX: &str = "sk-ant-";
const REDACTED: &str = "[redacted]";

/// Where a captured login token goes (the desktop's `put_credential`: host `credentials.put` only;
/// no desktop keychain copy is kept, only `features.server.host-tokens` is stored locally).
pub(crate) type TokenHandler = Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>;

#[derive(Debug, Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct LoginOutput {
    pub login_id: String,
    pub stream: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct LoginFinished {
    pub login_id: String,
    pub backend: String,
    pub ok: bool,
    pub error: Option<String>,
}

/// One login to run: the CLI, its args, its timeout and where a captured token goes.
pub(crate) struct LoginLaunch {
    pub backend: String,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub timeout: Duration,
    pub on_token: TokenHandler,
}

struct LoginSession {
    stop: CancelToken,
    /// Our end of the login's terminal, to type into.
    keys: Mutex<Option<File>>,
    /// The window that started the login: events go to it alone.
    window: String,
}

impl LoginSession {
    fn send_input(&self, line: &str) -> Result<(), String> {
        let mut guard = self.keys.lock();
        let keys = guard
            .as_mut()
            .ok_or_else(|| "the login is not accepting input".to_string())?;
        keys.write_all(line.as_bytes())
            .and_then(|_| {
                std::thread::sleep(ENTER_AFTER);
                keys.write_all(b"\r")
            })
            .map_err(|_| "the login input could not be sent".to_string())
    }
}

/// The active interactive logins of the server feature (`scope.manage`d from `start`; every
/// process and thread runs through the feature scope, so stopping the feature kills them).
pub(crate) struct LoginRegistry {
    spawner: Spawner,
    next: AtomicU64,
    active: Mutex<HashMap<String, Arc<LoginSession>>>,
}

impl LoginRegistry {
    pub fn new(spawner: Spawner) -> Self {
        Self {
            spawner,
            next: AtomicU64::new(0),
            active: Mutex::new(HashMap::new()),
        }
    }

    /// Spawn the login process and its coordinator, returning the login id at once. The child is
    /// spawned before returning so its terminal is ready for the first `input` call.
    pub fn start<R: Runtime>(
        self: &Arc<Self>,
        app: AppHandle<R>,
        window: String,
        launch: LoginLaunch,
    ) -> Result<String, String> {
        let n = self.next.fetch_add(1, Ordering::SeqCst) + 1;
        let id = format!("login-{n}");
        let mut cmd = Command::new(&launch.program);
        crate::host_env::apply(&mut cmd);
        cmd.args(&launch.args)
            .env_clear()
            .envs(crate::agent::env::current_with(None, &[], None));
        let screen = terminal::attach(&mut cmd)
            .map_err(|_| "a terminal for the login could not be opened".to_string())?;
        let keys = screen
            .try_clone()
            .map_err(|_| "a terminal for the login could not be opened".to_string())?;
        let child = self.spawner.process(&mut cmd).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                "the program was not found".to_string()
            } else {
                "the login command could not start".to_string()
            }
        })?;
        // it holds the child's end of the terminal: the screen would never end
        drop(cmd);
        let stop = self.spawner.token().child();
        let session = Arc::new(LoginSession {
            stop: stop.clone(),
            keys: Mutex::new(Some(keys)),
            window,
        });
        self.active.lock().insert(id.clone(), session.clone());
        let registry = Arc::clone(self);
        let spawner = self.spawner.clone();
        let id_for_thread = id.clone();
        let spawned = self.spawner.spawn("server-login", move |_scope_token| {
            run_login(
                &spawner,
                &registry,
                &app,
                &id_for_thread,
                launch,
                session,
                child,
                screen,
                stop,
            );
        });
        if spawned.is_err() {
            self.active.lock().remove(&id);
            return Err("the login could not start".to_string());
        }
        Ok(id)
    }

    pub fn input(&self, id: &str, line: &str) -> Result<(), String> {
        let session = self
            .active
            .lock()
            .get(id)
            .cloned()
            .ok_or_else(|| "the login is not running".to_string())?;
        session.send_input(line)
    }

    /// Killer at once: the coordinator sees the cancelled token and kills the process group.
    pub fn stop(&self, id: &str) {
        if let Some(session) = self.active.lock().get(id) {
            session.stop.cancel();
        }
    }

    pub fn kill_all(&self) {
        for session in self.active.lock().values() {
            session.stop.cancel();
        }
    }
}

enum ScreenMsg {
    Shown(Vec<u8>),
    Closed,
}

/// Decodes one stream's bytes in read chunks without corrupting a multibyte UTF-8 character split
/// across a chunk boundary: an incomplete trailing sequence (at most 3 bytes) waits for the next
/// chunk. A genuinely invalid byte yields `U+FFFD` and advances one byte.
#[derive(Default)]
pub(crate) struct Utf8Carry {
    carry: Vec<u8>,
}

impl Utf8Carry {
    pub(crate) fn push(&mut self, bytes: &[u8]) -> String {
        self.carry.extend_from_slice(bytes);
        let mut out = String::new();
        loop {
            match std::str::from_utf8(&self.carry) {
                Ok(text) => {
                    out.push_str(text);
                    self.carry.clear();
                    break;
                }
                Err(e) => {
                    let valid = e.valid_up_to();
                    if let Ok(text) = std::str::from_utf8(&self.carry[..valid]) {
                        out.push_str(text);
                    }
                    if e.error_len().is_some() {
                        out.push('\u{FFFD}');
                        self.carry.drain(..valid + 1);
                    } else {
                        self.carry.drain(..valid);
                        break;
                    }
                }
            }
        }
        out
    }

    pub(crate) fn finish(&mut self) -> String {
        if self.carry.is_empty() {
            return String::new();
        }
        let text = String::from_utf8_lossy(&self.carry).into_owned();
        self.carry.clear();
        text
    }
}

/// Sends what the terminal shows until no program holds it any more (an error on Linux, an end of
/// file on macOS).
fn read_screen(mut screen: File, tx: mpsc::Sender<ScreenMsg>) {
    let mut buf = [0u8; 4096];
    loop {
        match screen.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if tx.send(ScreenMsg::Shown(buf[..n].to_vec())).is_err() {
                    break;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    let _ = tx.send(ScreenMsg::Closed);
}

/// One login's output on its way to the dialog: characters, plain text, no token, bounded.
struct Output<'a, R: Runtime> {
    app: &'a AppHandle<R>,
    window: &'a str,
    id: &'a str,
    carry: Utf8Carry,
    plain: PlainText,
    scanner: LoginStreamScanner,
    used: usize,
    truncated: bool,
}

impl<R: Runtime> Output<'_, R> {
    fn feed(&mut self, bytes: &[u8]) {
        let text = self.carry.push(bytes);
        self.show(text);
    }

    fn finish(&mut self) {
        let rest = self.carry.finish();
        self.show(rest);
        let rest = self.scanner.finish();
        self.emit(&rest);
    }

    fn show(&mut self, text: String) {
        let plain = self.plain.push(&text);
        let safe = self.scanner.feed(&plain);
        self.emit(&safe);
    }

    fn emit(&mut self, text: &str) {
        let mut rest = text;
        while !rest.is_empty() && !self.truncated {
            let left = MAX_LOGIN_OUTPUT.saturating_sub(self.used);
            let mut take = rest.len().min(left).min(MAX_CHUNK_BYTES);
            while !rest.is_char_boundary(take) {
                take -= 1;
            }
            if take == 0 {
                self.truncated = true;
                self.send("\n[output truncated]");
                return;
            }
            let (piece, tail) = rest.split_at(take);
            self.used += take;
            self.send(piece);
            rest = tail;
        }
    }

    fn send(&self, text: &str) {
        let _ = self.app.emit_to(
            self.window,
            LOGIN_OUTPUT_EVENT,
            LoginOutput {
                login_id: self.id.to_string(),
                // a terminal has one stream
                stream: "stdout".to_string(),
                text: text.to_string(),
            },
        );
    }
}

/// The redactor and token scanner of a login's text ([`PlainText`]), one character at a time.
/// Nothing from `sk-ant-` on is ever shown. A token is taken only when it was printed in one
/// piece: a character that is in no token, or more of it after a cursor move or a line end
/// ([`After`]), refuses it whole and hides what follows up to a blank line.
#[derive(Default)]
pub(crate) struct LoginStreamScanner {
    at: Scan,
    /// The last character shown.
    before: Option<char>,
    token: Option<String>,
    broken: bool,
}

enum Scan {
    /// Plain text; `held` may still become `sk-ant-`, also over a break.
    Text { held: String },
    /// In a token, past `sk-ant-`.
    Word(Word),
    /// After a token that may go on.
    After(After),
    /// After a token that is refused; `lines` counts the line ends with nothing between them.
    Hiding { lines: u8 },
}

impl Default for Scan {
    fn default() -> Self {
        Scan::Text {
            held: String::new(),
        }
    }
}

#[derive(Default)]
struct Word {
    /// `sk-ant-` and what is read of the token.
    text: String,
    /// The end of a word before it: redacted, and no token.
    glued: bool,
    /// Punctuation after it.
    ended: bool,
    /// A character that no token has, or more text after the punctuation.
    foreign: bool,
}

/// What follows a token. The next run of token characters is more of the token when it is long,
/// or when it stands alone on its line after a move or a line end. One short word there is refused
/// too: a retry costs less than a cut token, which fails at the first message on the server.
#[derive(Default)]
struct After {
    token: Option<String>,
    broke: bool,
    lines: u8,
    run: String,
    /// The spaces after the run.
    gap: String,
}

/// Most text held back while it is undecided. Only blanks can fill it: the rest of them is dropped.
const MAX_HELD_BYTES: usize = 4096;
/// A run this long is no word of a sentence.
const LONG_RUN: usize = 16;

fn token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_')
}

fn is_break(c: char) -> bool {
    c.is_whitespace() || matches!(c, plain_text::RIGHT | plain_text::BACK | plain_text::MOVED)
}

/// Nothing to read: a break, or the border of a box.
fn is_gap(c: char) -> bool {
    is_break(c) || c == '|' || ('\u{2500}'..='\u{257f}').contains(&c)
}

impl LoginStreamScanner {
    pub(crate) fn feed(&mut self, chunk: &str) -> String {
        let mut out = String::with_capacity(chunk.len());
        for c in chunk.chars() {
            self.step(c, &mut out);
        }
        out
    }

    pub(crate) fn finish(&mut self) -> String {
        let mut out = String::new();
        match std::mem::take(&mut self.at) {
            Scan::Text { held } => self.show(&held, &mut out),
            Scan::Word(word) => {
                self.end_word(word, &mut out);
                self.finish();
            }
            Scan::After(after) if after.broke && !after.run.is_empty() => self.refuse(),
            Scan::After(after) => {
                self.keep(after.token);
                self.show(&after.run, &mut out);
                self.show(&after.gap, &mut out);
            }
            Scan::Hiding { .. } => {}
        }
        out
    }

    /// The token, as far as the text goes.
    pub(crate) fn token(&self) -> Option<&str> {
        self.token.as_deref().or(match &self.at {
            Scan::After(after) => after.token.as_deref(),
            _ => None,
        })
    }

    /// A token was printed that could not be read.
    pub(crate) fn broken(&self) -> bool {
        self.broken
    }

    fn step(&mut self, c: char, out: &mut String) {
        match std::mem::take(&mut self.at) {
            Scan::Text { held } => self.text(held, c, out),
            Scan::Word(word) => self.word(word, c, out),
            Scan::After(after) => self.after(after, c, out),
            Scan::Hiding { lines } => {
                let lines = match c {
                    '\n' => lines + 1,
                    c if is_gap(c) => lines,
                    _ => 0,
                };
                if lines < 2 {
                    self.at = Scan::Hiding { lines };
                } else {
                    self.show("\n\n", out);
                }
            }
        }
    }

    fn text(&mut self, mut held: String, c: char, out: &mut String) {
        let read = held.chars().filter(|c| !is_gap(*c)).count();
        if read > 0 && is_gap(c) {
            if held.len() < MAX_HELD_BYTES {
                held.push(c);
            }
        } else if TOKEN_PREFIX[read..].starts_with(c) {
            held.push(c);
            if read + 1 == TOKEN_PREFIX.len() {
                if held != TOKEN_PREFIX {
                    out.push_str(REDACTED);
                    self.refuse();
                    return;
                }
                self.at = Scan::Word(Word {
                    text: held,
                    glued: self.before.is_some_and(token_char),
                    ..Word::default()
                });
                return;
            }
        } else {
            // `s` is only at the start of the prefix: no part of `held` can begin another
            self.show(&held, out);
            held.clear();
            if TOKEN_PREFIX.starts_with(c) {
                held.push(c);
            } else {
                self.show(c.encode_utf8(&mut [0; 4]), out);
            }
        }
        self.at = Scan::Text { held };
    }

    fn word(&mut self, mut word: Word, c: char, out: &mut String) {
        if is_break(c) {
            self.end_word(word, out);
            return self.step(c, out);
        }
        if token_char(c) && !word.ended {
            // one byte over the limit is enough to refuse it
            if word.text.len() <= crate::plugin_secrets::MAX_SECRET_BYTES {
                word.text.push(c);
            }
        } else if matches!(c, ',' | ';' | '.' | '"' | '\'' | ')' | ']') {
            word.ended = true;
        } else {
            word.foreign = true;
        }
        self.at = Scan::Word(word);
    }

    fn end_word(&mut self, word: Word, out: &mut String) {
        out.push_str(REDACTED);
        self.before = None;
        let bare = word.text == TOKEN_PREFIX;
        // `sk-ant-...` in a sentence is no token
        if bare && (word.foreign || word.ended) {
            return;
        }
        if word.foreign {
            return self.refuse();
        }
        let token = crate::serve::agents::normalize_credential("oauth-token", &word.text).ok();
        self.at = Scan::After(After {
            token: token.filter(|_| !word.glued),
            ..After::default()
        });
    }

    fn after(&mut self, mut after: After, c: char, out: &mut String) {
        let line_end = matches!(c, '\n' | plain_text::MOVED | plain_text::BACK);
        if after.run.is_empty() && is_gap(c) {
            after.broke |= line_end || c == plain_text::RIGHT;
            after.lines += u8::from(c == '\n');
            self.show(c.encode_utf8(&mut [0; 4]), out);
            if after.lines < 2 {
                self.at = Scan::After(after);
            } else {
                self.keep(after.token);
            }
            return;
        }
        if after.gap.is_empty() && token_char(c) {
            after.run.push(c);
            // another token, not more of this one
            if after.run != TOKEN_PREFIX {
                if after.run.len() < LONG_RUN {
                    self.at = Scan::After(after);
                } else {
                    self.refuse();
                }
                return;
            }
            after.run.pop();
        } else if after.broke && line_end {
            self.refuse();
            return self.step(c, out);
        } else if is_gap(c) && !line_end {
            if after.gap.len() < MAX_HELD_BYTES {
                after.gap.push(c);
            }
            self.at = Scan::After(after);
            return;
        }
        // the token was whole: the run is text
        self.keep(after.token);
        for c in after.run.chars().chain(after.gap.chars()).chain([c]) {
            self.step(c, out);
        }
    }

    fn keep(&mut self, token: Option<String>) {
        self.token = self.token.take().or(token);
    }

    fn refuse(&mut self) {
        self.broken = true;
        self.at = Scan::Hiding { lines: 0 };
    }

    fn show(&mut self, text: &str, out: &mut String) {
        out.extend(text.chars().filter_map(plain_text::shown));
        self.before = text.chars().last().or(self.before);
    }
}

/// Extract the first `sk-ant-…` token from captured output (tests and the parser path).
#[cfg(test)]
pub(crate) fn claude_token_from_stdout(stdout: &str) -> Option<String> {
    let mut scanner = LoginStreamScanner::default();
    scanner.feed(&PlainText::default().push(stdout));
    scanner.finish();
    scanner.token().map(str::to_string)
}

#[allow(clippy::too_many_arguments)]
fn run_login<R: Runtime>(
    spawner: &Spawner,
    registry: &Arc<LoginRegistry>,
    app: &AppHandle<R>,
    id: &str,
    launch: LoginLaunch,
    session: Arc<LoginSession>,
    mut child: ScopedChild,
    screen: File,
    stop: CancelToken,
) {
    let window = session.window.clone();
    let (tx, rx) = mpsc::channel::<ScreenMsg>();
    if spawner
        .spawn("server-login-screen", move |_| read_screen(screen, tx))
        .is_err()
    {
        child.kill();
        finish_login(
            registry,
            app,
            &window,
            id,
            &launch.backend,
            Err("the login command could not start".to_string()),
        );
        return;
    }

    let mut output = Output {
        app,
        window: &window,
        id,
        carry: Utf8Carry::default(),
        plain: PlainText::default(),
        scanner: LoginStreamScanner::default(),
        used: 0,
        truncated: false,
    };
    let deadline = Instant::now() + launch.timeout;
    let mut exit_code: Option<Option<i32>> = None;
    let mut open = true;
    let mut stopped = false;
    let mut timed_out = false;

    loop {
        if stop.is_cancelled() {
            stopped = true;
            child.kill();
            break;
        }
        if Instant::now() >= deadline {
            timed_out = true;
            child.kill();
            break;
        }
        match rx.recv_timeout(Duration::from_millis(10)) {
            Ok(ScreenMsg::Shown(bytes)) => output.feed(&bytes),
            Ok(ScreenMsg::Closed) => open = false,
            Err(RecvTimeoutError::Timeout) => {}
            // the reader is gone and the program still runs: wait for its exit
            Err(RecvTimeoutError::Disconnected) => std::thread::sleep(Duration::from_millis(10)),
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                exit_code = Some(status.code());
                break;
            }
            Ok(None) => {}
            Err(_) => {
                exit_code = Some(None);
                break;
            }
        }
    }

    // Drain what is left on the screen after the exit (bounded); after a kill it ends almost at once.
    let drain_deadline =
        Instant::now() + Duration::from_millis(if stopped || timed_out { 500 } else { 2000 });
    while open && Instant::now() < drain_deadline {
        match rx.recv_timeout(Duration::from_millis(20)) {
            Ok(ScreenMsg::Shown(bytes)) => output.feed(&bytes),
            Ok(ScreenMsg::Closed) | Err(RecvTimeoutError::Disconnected) => open = false,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
    *session.keys.lock() = None;
    output.finish();

    let result = if stopped {
        Err("the login was stopped".to_string())
    } else if timed_out {
        Err("the login command timed out".to_string())
    } else if !matches!(exit_code, Some(Some(0))) {
        Err("the login command did not finish".to_string())
    } else {
        match output.scanner.token() {
            Some(token) => (launch.on_token)(token),
            None if output.scanner.broken() => Err(
                "The token could not be read. Run claude setup-token in a terminal and paste it."
                    .to_string(),
            ),
            None => Err("no sk-ant- login token was produced".to_string()),
        }
    };
    finish_login(registry, app, &window, id, &launch.backend, result);
}

fn finish_login<R: Runtime>(
    registry: &Arc<LoginRegistry>,
    app: &AppHandle<R>,
    window: &str,
    id: &str,
    backend: &str,
    result: Result<(), String>,
) {
    registry.active.lock().remove(id);
    let (ok, error) = match result {
        Ok(()) => (true, None),
        Err(message) => (false, Some(message)),
    };
    let _ = app.emit_to(
        window,
        LOGIN_FINISHED_EVENT,
        LoginFinished {
            login_id: id.to_string(),
            backend: backend.to_string(),
            ok,
            error,
        },
    );
}
