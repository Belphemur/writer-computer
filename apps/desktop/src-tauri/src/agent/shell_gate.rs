//! The one decision about an agent's shell call, made before it runs (ADR 2026-12-02 "Gate every
//! agent shell call through one Writer decision", with its three addenda of 2026-12-03). Pure and
//! Tauri-free: [`decide`] reads the command text and a [`GateCtx`] of plain data, and both
//! backends ask it (Claude's `PreToolUse` hook, OpenCode's plugin), so the rules and the notes
//! are written once and pinned by `shared/shell-gate-vectors.json`.
//!
//! The outcomes: [`Decision::Allow`] (a read-only command, answered at once), [`Decision::Ask`]
//! (the backend's own card), [`Decision::Deny`] (the reason is what the agent reads, `redirect`
//! the Writer tool to use) and [`Decision::Rewrite`] (the command to run instead, and the note
//! that starts the output). Rules, in order:
//!
//! 1. **A skill's script** (a file under a listed skill folder, run by an interpreter, executed,
//!    or after a `cd` into the folder): a plain run of `scripts/<file>.py`, alone or after `cd`,
//!    is rewritten to `writer skill_run skill=<name> script=<file> [args=<json>]`; anything else
//!    under a skill folder (a pipe, a list, a redirection, a script outside `scripts/`, an
//!    interpreter that is not Python) is denied with the `skill_run` redirect.
//! 2. **Python**: every simple command that runs `python`, `python3`, `python3.N` (any path, behind
//!    `env`, `time`, `exec`, `nohup`, `command`, inside `bash -c '...'`) or `uv run` is replaced
//!    by `writer run_python online=true ...` (offline while `network_on` is false). Only that
//!    command is replaced, by byte range: the list around it (`&&`, `||`, `;`, `|`), the
//!    redirections and a here-document stay as the agent wrote them. `pip`, `uvx`, `-m pip` and
//!    `uv pip` are denied ("Declare packages in run_python"), and so is Python Writer cannot read
//!    (a `$(...)`, `eval`, a variable as the program, a function or loop body, an expanded
//!    argument, a here-document the shell expands).
//! 3. **Secrets**: Writer's IPC folder, the keychain tools, and the shell commands a feature
//!    replaces (`GateCtx::denied`) are denied. Checked on every command of a line, so a rewrite
//!    never carries one through.
//! 4. **Read-only** commands (`shell_readonly`) are allowed.
//! 5. Everything else asks.
//!
//! The text is read by the one shell scanner (`bash_rules::scan_gate`); a command it cannot read
//! is denied only when its text names a skill folder or a program the gate replaces, else it asks.
//! Every value the gate writes into a command is single-quoted when it holds anything but plain
//! characters ([`quote`]). Logs carry the rule's id and the program's name, never the command.
//!
//! What text analysis cannot see (a script that writes a copy of a skill's script elsewhere, a
//! link made at run time) is the ADR's recorded limit.

use super::bash_rules::{scan_gate, Segment};
use super::mcp_wiring::KEYCHAIN_CLI_DENIED;
use super::shell_readonly;
use crate::skills_run;
use std::path::{Component, Path, PathBuf};

/// What the notes say where the run's folder will be: the app fills it in when the run is made.
pub const RUN_FOLDER: &str = "<run folder>";

/// The reason that comes with `pip`, `uvx` and the other installers.
pub const DECLARE_PACKAGES: &str = "Declare packages in run_python";
/// The reason of Python the gate cannot read.
pub const UNREADABLE: &str =
    "Run Python with run_python; this command hides or builds the Python call, so the shell does not run it";

/// A listed skill folder, as data (the Skills feature's listing, taken by the caller).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillFolder {
    /// The folder, canonical: `<vault>/.agents/skills/x`. Its name is the skill's.
    pub dir: PathBuf,
    /// Other paths that lead to it (a link in `.claude/skills`, the sandbox's `vault/...`).
    pub links: Vec<PathBuf>,
    /// What `skill_run place=` takes, handed over only when the name is in more than one place.
    pub place: String,
    /// The skill declares `writer-network: online`.
    pub online: bool,
}

/// Reads a script's text (the packages its header declares).
pub type ScriptText<'a> = dyn Fn(&Path) -> Option<String> + 'a;

/// What the gate knows. Plain data: the caller fills it from the app's state.
#[derive(Default)]
pub struct GateCtx<'a> {
    /// The vault, canonical.
    pub root: PathBuf,
    /// The directory the shell starts in.
    pub cwd: PathBuf,
    pub home: Option<PathBuf>,
    /// The app data folder (its `ipc/` holds the token).
    pub data_dir: Option<PathBuf>,
    pub skills: Vec<SkillFolder>,
    /// `run_python` is there to take shell Python: it is rewritten (or refused where it cannot be
    /// read). False leaves Python to the usual rules; skill scripts keep theirs.
    pub python: bool,
    /// `agent.python.network` allows the network: a rewritten run is online, else offline.
    pub network_on: bool,
    /// The shell commands features replace (`McpWiring::shell_denied` patterns, `*` the wildcard).
    /// The Python ones are ignored here: Python is rewritten, not denied.
    pub denied: Vec<String>,
    /// The text of a skill's script, to name the `--with` packages its header does not declare.
    pub script_text: Option<&'a ScriptText<'a>>,
}

/// The Writer tool a refusal points at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Redirect {
    SkillRun,
    RunPython,
}

impl Redirect {
    pub fn tool(self) -> &'static str {
        match self {
            Redirect::SkillRun => "skill_run",
            Redirect::RunPython => "run_python",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Ask,
    Deny {
        reason: String,
        redirect: Option<Redirect>,
    },
    Rewrite {
        command: String,
        note: String,
    },
}

impl Decision {
    fn deny(reason: impl Into<String>, redirect: Option<Redirect>) -> Self {
        Decision::Deny {
            reason: reason.into(),
            redirect,
        }
    }

    /// The decision as the JSON a plugin copies (`writer shell_gate`): `kind` and, by kind, the
    /// command and note of a rewrite, the reason and Writer tool of a deny.
    pub fn to_json(&self) -> String {
        let v = match self {
            Decision::Allow | Decision::Ask => serde_json::json!({"kind": self.kind()}),
            Decision::Deny { reason, redirect } => serde_json::json!({
                "kind": "deny",
                "reason": reason,
                "redirect": redirect.map(Redirect::tool),
            }),
            Decision::Rewrite { command, note } => serde_json::json!({
                "kind": "rewrite",
                "command": command,
                "note": note,
            }),
        };
        v.to_string()
    }

    /// The stable id of the kind, for a log line.
    pub fn kind(&self) -> &'static str {
        match self {
            Decision::Allow => "allow",
            Decision::Ask => "ask",
            Decision::Deny { .. } => "deny",
            Decision::Rewrite { .. } => "rewrite",
        }
    }
}

/// The decision and what a log may say about it.
struct Verdict {
    decision: Decision,
    /// The rule: `skill`, `python`, `secrets`, `readonly`, `ask`, `unreadable`.
    rule: &'static str,
    program: Option<String>,
}

impl Verdict {
    fn new(decision: Decision, rule: &'static str, program: Option<String>) -> Self {
        Verdict {
            decision,
            rule,
            program,
        }
    }
}

/// Decide what to do with the shell command `command`. Logs the rule and the program, never the
/// text.
pub fn decide(command: &str, ctx: &GateCtx) -> Decision {
    let v = judge(command, ctx, &ctx.cwd, 0);
    if !matches!(v.decision, Decision::Allow | Decision::Ask) {
        log::info!(
            target: "agent",
            "shell gate: {} by rule {} (program {})",
            v.decision.kind(),
            v.rule,
            v.program.as_deref().unwrap_or("-")
        );
    }
    v.decision
}

/// What the gate needs from the app, read at each call: a listing is a directory scan, cheap, and
/// a skill switched on or off is seen at once.
#[derive(Debug, Clone, Default)]
pub struct GateData {
    pub data_dir: Option<PathBuf>,
    pub home: Option<PathBuf>,
    pub skills: Vec<SkillFolder>,
    pub network_on: bool,
}

/// Where [`ShellGate`] reads its [`GateData`] (the app answers it; the core has none).
pub trait GateSource: Send + Sync {
    fn data(&self, root: &Path) -> GateData;
}

/// The default source: no skills, no data folder, no network.
#[derive(Debug, Default)]
pub struct NoGateData;

impl GateSource for NoGateData {
    fn data(&self, _root: &Path) -> GateData {
        GateData::default()
    }
}

/// The gate of one chat: what a backend asks with the command text.
#[derive(Clone)]
pub struct ShellGate {
    source: std::sync::Arc<dyn GateSource>,
    root: PathBuf,
    cwd: PathBuf,
    python: bool,
    denied: Vec<String>,
}

impl std::fmt::Debug for ShellGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShellGate")
            .field("python", &self.python)
            .finish_non_exhaustive()
    }
}

/// The largest script read to name the packages its header lacks.
const MAX_HEADER_BYTES: u64 = 256 * 1024;

impl ShellGate {
    pub fn new(
        source: std::sync::Arc<dyn GateSource>,
        root: PathBuf,
        cwd: PathBuf,
        python: bool,
        denied: Vec<String>,
    ) -> Self {
        ShellGate {
            source,
            root,
            cwd,
            python,
            denied,
        }
    }

    /// Whether this gate rewrites shell Python.
    pub fn python(&self) -> bool {
        self.python
    }

    pub fn decide(&self, command: &str) -> Decision {
        let data = self.source.data(&self.root);
        let read = |p: &Path| {
            let meta = std::fs::metadata(p).ok()?;
            (meta.len() <= MAX_HEADER_BYTES)
                .then(|| std::fs::read_to_string(p).ok())
                .flatten()
        };
        let ctx = GateCtx {
            root: self.root.clone(),
            cwd: self.cwd.clone(),
            home: data.home,
            data_dir: data.data_dir,
            skills: data.skills,
            python: self.python,
            network_on: data.network_on,
            denied: self.denied.clone(),
            script_text: Some(&read),
        };
        decide(command, &ctx)
    }
}

/// Whether a deny pattern's command is one the gate rewrites or denies itself (Python and its
/// installers): a backend that gates keeps these patterns only as the backstop for a run with no
/// gate.
pub fn is_gated_pattern(pattern: &str) -> bool {
    let first = pattern.split_whitespace().next().unwrap_or("");
    is_python(first) || is_pip(first) || first == "uvx" || first == "uv"
}

// ---- small helpers ----------------------------------------------------------------------------

fn basename(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

/// `python`, `python3`, `python3.12`.
fn is_python(name: &str) -> bool {
    let base = basename(name);
    base.strip_prefix("python").is_some_and(|rest| {
        rest.chars().all(|c| c.is_ascii_digit() || c == '.')
            && !rest.starts_with('.')
            && !rest.ends_with('.')
    })
}

/// `pip`, `pip3`, `pip3.12`, `pipx`.
fn is_pip(name: &str) -> bool {
    let base = basename(name);
    base == "pipx"
        || base.strip_prefix("pip").is_some_and(|rest| {
            rest.chars().all(|c| c.is_ascii_digit() || c == '.')
                && !rest.starts_with('.')
                && !rest.ends_with('.')
        })
}

/// A word the shell takes as one plain word.
pub fn quote(value: &str) -> String {
    let plain = !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c));
    if plain {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

/// `*` is any run of characters: the one wildcard of the backends' rule syntaxes.
fn glob(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    let [first, middle @ .., last] = parts.as_slice() else {
        return pattern == text;
    };
    let Some(mut rest) = text.strip_prefix(first) else {
        return false;
    };
    for part in middle {
        match rest.find(part) {
            Some(i) => rest = &rest[i + part.len()..],
            None => return false,
        }
    }
    rest.ends_with(last)
}

/// `.` and `..` resolved by text: nothing is read, no link is followed.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Where the word `word` points when the shell is in `cwd`, `None` when that is not known.
fn resolve(word: &str, cwd: Option<&Path>, ctx: &GateCtx) -> Option<PathBuf> {
    if word.is_empty() || word.contains('\0') {
        return None;
    }
    if let Some(rest) = word.strip_prefix("~/").or((word == "~").then_some("")) {
        return Some(lexical(&ctx.home.as_ref()?.join(rest)));
    }
    if word.starts_with('~') {
        return None;
    }
    let p = Path::new(word);
    if p.is_absolute() {
        return Some(lexical(p));
    }
    Some(lexical(&cwd?.join(p)))
}

/// A skill and the path under its folder that `path` is.
struct InSkill<'a> {
    skill: &'a SkillFolder,
    rel: String,
}

fn in_skill<'a>(ctx: &'a GateCtx, path: &Path) -> Option<InSkill<'a>> {
    ctx.skills.iter().find_map(|s| {
        std::iter::once(&s.dir)
            .chain(&s.links)
            .find_map(|d| skills_run::within(std::slice::from_ref(d), path))
            .map(|(_, rel)| InSkill { skill: s, rel })
    })
}

fn skill_name(s: &SkillFolder) -> String {
    s.dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_string()
}

/// Does the text name a program the gate replaces, or a skill folder? (For a command the scanner
/// cannot read.)
fn names_gated(text: &str, ctx: &GateCtx) -> bool {
    (ctx.python && names_python(text)) || names_skill(text, ctx)
}

fn names_python(text: &str) -> bool {
    let tokens = text
        .split(|c: char| {
            c.is_whitespace() || "'\"`$(){}<>|&;=,:".contains(c) || c == '\\' || c == '!'
        })
        .filter(|t| !t.is_empty());
    for t in tokens {
        if is_python(t) || is_pip(t) || basename(t) == "uvx" || basename(t) == "uv" {
            return true;
        }
    }
    false
}

fn names_skill(text: &str, ctx: &GateCtx) -> bool {
    text.contains(".agents/skills") || text.contains(".claude/skills") || {
        let flat = unquote(text);
        ctx.skills
            .iter()
            .flat_map(|s| std::iter::once(&s.dir).chain(&s.links))
            .any(|d| d.to_str().is_some_and(|d| flat.contains(d)))
    }
}

/// `text` without quotes and backslashes: how a path written with escapes or quotes reads.
fn unquote(text: &str) -> String {
    text.chars()
        .filter(|c| !matches!(c, '\\' | '\'' | '"'))
        .collect()
}

// ---- the secret rules -------------------------------------------------------------------------

/// Writer's IPC folder or a keychain tool, named anywhere in the text.
fn touches_secrets(text: &str, ctx: &GateCtx) -> bool {
    let flat = unquote(text);
    if KEYCHAIN_CLI_DENIED.iter().any(|p| glob(p, &flat)) {
        return true;
    }
    let Some(data) = &ctx.data_dir else {
        return false;
    };
    let Some(data) = data.to_str() else {
        return false;
    };
    let mut forms = vec![format!("{data}/ipc")];
    if let Some(rel) = ctx
        .home
        .as_ref()
        .and_then(|h| Path::new(data).strip_prefix(h).ok())
        .and_then(|r| r.to_str())
    {
        for home in ["~", "$HOME", "${HOME}"] {
            forms.push(format!("{home}/{rel}/ipc"));
        }
    }
    forms.iter().any(|f| flat.contains(f.as_str()))
}

/// Does a word, resolved from `cwd`, lead into Writer's IPC folder (`../ipc`, a relative form)?
fn word_in_ipc(word: &str, cwd: Option<&Path>, ctx: &GateCtx) -> bool {
    let Some(data) = &ctx.data_dir else {
        return false;
    };
    let ipc = data.join("ipc");
    let value = word.split_once('=').map_or(word, |(_, v)| v);
    [word, value]
        .iter()
        .any(|w| resolve(w, cwd, ctx).is_some_and(|p| p.starts_with(&ipc)))
}

// ---- reading a segment ------------------------------------------------------------------------

/// Words that open a part of a compound command; what follows is a command inside a loop, an
/// `if` or a function body.
const KEYWORDS: &[&str] = &[
    "do", "then", "else", "elif", "if", "while", "until", "!", "{", "}", "time", "for", "case",
    "select", "function",
];
/// Wrappers dropped with the command they start (they only start it).
const PLAIN_WRAPPERS: &[&str] = &["exec", "command", "builtin", "nohup", "time"];
/// Programs that run another command from their arguments: Python behind one cannot be rewritten.
const OPAQUE: &[&str] = &[
    "eval", "sudo", "su", "doas", "xargs", "timeout", "nice", "watch", "script", "stdbuf",
    "setsid", "ionice", "chroot", "parallel", "ssh", "find", "awk", "gawk",
];
const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh"];
/// Interpreters that would run a file of a skill folder.
const INTERPRETERS: &[&str] = &[
    "sh", "bash", "zsh", "dash", "ksh", "node", "perl", "ruby", "php", "deno", "bun", "source",
    ".", "uv", "tsx", "npx",
];

/// What one word-range edit does to the text: replace `(start, end)` with `text`.
type Edit = (usize, usize, String);

/// What a segment contributes.
enum Part {
    Plain,
    /// Replace this command: the edits, the note, and whether it is a skill's script.
    Python {
        edits: Vec<Edit>,
        note: String,
    },
    Skill {
        run: SkillRun,
    },
    Deny(Decision),
    /// A command that runs Python in a form the gate does not rewrite and does not refuse
    /// (`python3 --version`): it asks.
    Asks,
}

#[derive(Clone)]
struct SkillRun {
    edits: Vec<Edit>,
    note: String,
    /// The segment has no redirection: only a plain run is rewritten.
    plain: bool,
    /// What the line is refused with when it is not a plain run.
    denied: Decision,
}

/// The first word index of the command: past assignments.
fn first_command(seg: &Segment) -> usize {
    seg.words
        .iter()
        .take_while(|w| super::bash_rules::is_assignment(w))
        .count()
}

/// Replace words `from..` of the segment by `text`: the first word's range takes the text, the
/// others are removed (a redirection between them stays).
fn replace_words(seg: &Segment, from: usize, to: usize, text: String) -> Vec<Edit> {
    let mut edits = Vec::new();
    for i in from..to {
        let (s, e) = seg.spans[i];
        if i == from {
            edits.push((s, e, text.clone()));
            continue;
        }
        // the space before the word goes with it, unless a redirection sits in between
        let before = seg.spans[i - 1].1;
        let start = if seg
            .redirects
            .iter()
            .any(|r| r.start >= before && r.start < s)
        {
            s
        } else {
            before
        };
        edits.push((start, e, String::new()));
    }
    edits
}

fn run_python_command(ctx: &GateCtx, params: &[String]) -> String {
    let mut c = String::from("writer run_python");
    if ctx.network_on {
        c.push_str(" online=true");
    }
    for p in params {
        c.push(' ');
        c.push_str(p);
    }
    c
}

fn note_python(ctx: &GateCtx) -> String {
    if ctx.network_on {
        format!(
            "Ran in Writer's Python sandbox (online, asked in the app; writes go to {RUN_FOLDER})."
        )
    } else {
        format!(
            "Ran in Writer's Python sandbox (offline: network is off in Settings > Agent > Python; writes go to {RUN_FOLDER})."
        )
    }
}

/// Where a Python call's code comes from.
enum Code {
    Stdin,
    Text(String),
    File(String),
}

struct PyCall {
    code: Code,
    args: Vec<String>,
    packages: Vec<String>,
}

enum PyParse {
    Call(PyCall),
    /// `--version`, `-h`: runs no program of the agent's.
    Info,
    Refuse(Decision),
}

fn unreadable() -> PyParse {
    PyParse::Refuse(Decision::deny(UNREADABLE, Some(Redirect::RunPython)))
}

fn refuse_packages() -> PyParse {
    PyParse::Refuse(Decision::deny(DECLARE_PACKAGES, Some(Redirect::RunPython)))
}

/// Read the words after a Python program (`words[from..]`): flags are dropped, then `-c code`,
/// `-` (standard input), a file, or nothing (standard input).
fn parse_python(seg: &Segment, from: usize, packages: Vec<String>) -> PyParse {
    let words = &seg.words;
    // an expanded word cannot be read
    if seg.word_live[from.min(words.len())..].iter().any(|l| *l) {
        return unreadable();
    }
    let n = words.len();
    let mut i = from;
    while i < n {
        let w = words[i].as_str();
        if w == "-" {
            return PyParse::Call(PyCall {
                code: Code::Stdin,
                args: words[i + 1..].to_vec(),
                packages,
            });
        }
        if w == "--" {
            i += 1;
            return match words.get(i) {
                Some(f) => PyParse::Call(PyCall {
                    code: Code::File(f.clone()),
                    args: words[i + 1..].to_vec(),
                    packages,
                }),
                None => PyParse::Call(PyCall {
                    code: Code::Stdin,
                    args: vec![],
                    packages,
                }),
            };
        }
        if let Some(long) = w.strip_prefix("--") {
            match long.split_once('=').map_or(long, |(n, _)| n) {
                "version" | "help" => return PyParse::Info,
                "check-hash-based-pycs" if !long.contains('=') => i += 2,
                "check-hash-based-pycs" => i += 1,
                _ => return unreadable(),
            }
            continue;
        }
        if let Some(letters) = w.strip_prefix('-').filter(|l| !l.is_empty()) {
            let mut taken = 1;
            let chars = letters.char_indices();
            for (k, ch) in chars {
                match ch {
                    'b' | 'B' | 'd' | 'E' | 'i' | 'I' | 'O' | 'P' | 'q' | 'R' | 's' | 'S' | 'u'
                    | 'v' | 'x' => {}
                    'V' | 'h' => return PyParse::Info,
                    'c' | 'm' | 'W' | 'X' => {
                        let rest = &letters[k + ch.len_utf8()..];
                        let value = if rest.is_empty() {
                            taken = 2;
                            words.get(i + 1).cloned()
                        } else {
                            Some(rest.to_string())
                        };
                        let Some(value) = value else {
                            return unreadable();
                        };
                        match ch {
                            'c' => {
                                return PyParse::Call(PyCall {
                                    code: Code::Text(value),
                                    args: words[(i + taken).min(n)..].to_vec(),
                                    packages,
                                })
                            }
                            'm' => {
                                return if value == "pip" || value.starts_with("pip.") {
                                    refuse_packages()
                                } else {
                                    PyParse::Refuse(Decision::deny(
                                        format!(
                                            "Run Python with run_python; the sandbox can't run `-m {value}`"
                                        ),
                                        Some(Redirect::RunPython),
                                    ))
                                };
                            }
                            _ => break, // -W / -X: the value is consumed, the flags go on
                        }
                    }
                    _ => return unreadable(),
                }
            }
            i += taken;
            continue;
        }
        return PyParse::Call(PyCall {
            code: Code::File(w.to_string()),
            args: words[i + 1..].to_vec(),
            packages,
        });
    }
    PyParse::Call(PyCall {
        code: Code::Stdin,
        args: vec![],
        packages,
    })
}

/// The `uv run` options this reads: `--with` packages are kept, the rest dropped. Returns the index
/// of the target and the packages, or the refusal.
fn parse_uv_run(seg: &Segment, from: usize) -> Result<(usize, Vec<String>), Decision> {
    let words = &seg.words;
    let mut packages = Vec::new();
    let mut i = from;
    let refuse = || Decision::deny(UNREADABLE, Some(Redirect::RunPython));
    while i < words.len() {
        let w = words[i].as_str();
        let split = |v: &str| {
            v.split(',')
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        };
        match w {
            "--with" => {
                packages.extend(split(words.get(i + 1).ok_or_else(refuse)?));
                i += 2;
            }
            "-p" | "--python" => i += 2,
            "-q" | "--quiet" | "-v" | "--verbose" | "--no-project" | "--isolated" | "--no-sync"
            | "--frozen" | "--locked" | "--script" | "-s" | "--no-env-file" | "--no-cache" => {
                i += 1
            }
            "--" => {
                i += 1;
                break;
            }
            _ => {
                if let Some(v) = w.strip_prefix("--with=") {
                    packages.extend(split(v));
                    i += 1;
                } else if w.starts_with("--python=") {
                    i += 1;
                } else if w.starts_with('-') && w.len() > 1 {
                    return Err(refuse());
                } else {
                    break;
                }
            }
        }
    }
    if i >= words.len() {
        return Err(refuse());
    }
    Ok((i, packages))
}

/// The package's name as a header or `--with` spells it, compared the way Python does.
fn package_key(spec: &str) -> String {
    let name: String = spec
        .trim()
        .chars()
        .take_while(|c| !"<>=!~[ ;@".contains(*c))
        .collect();
    name.to_lowercase().replace(['_', '.'], "-")
}

/// The packages the `# /// script` header (PEP 723) of `text` declares, by key.
fn declared_packages(text: &str) -> Vec<String> {
    let mut inside = false;
    let mut block = String::new();
    for line in text.lines() {
        let t = line.trim_end();
        if t == "# /// script" {
            inside = true;
            continue;
        }
        if inside {
            if t == "# ///" {
                break;
            }
            block.push_str(t.strip_prefix("# ").or(t.strip_prefix('#')).unwrap_or(t));
            block.push('\n');
        }
    }
    let Some(at) = block.find("dependencies") else {
        return Vec::new();
    };
    let rest = &block[at..];
    let (Some(open), Some(close)) = (rest.find('['), rest.find(']')) else {
        return Vec::new();
    };
    if close < open {
        return Vec::new();
    }
    rest[open + 1..close]
        .split(['"', '\''])
        .enumerate()
        .filter(|(i, _)| i % 2 == 1)
        .map(|(_, s)| package_key(s))
        .collect()
}

/// The `code=` parameter (and the others) of a rewritten `run_python`, or the refusal.
fn python_params(
    call: &PyCall,
    cwd: Option<&Path>,
    ctx: &GateCtx,
) -> Result<Vec<String>, Decision> {
    let refuse = |reason: &str| Decision::deny(reason, Some(Redirect::RunPython));
    let mut params = Vec::new();
    match &call.code {
        Code::Stdin => {
            if !call.args.is_empty() {
                return Err(refuse(
                    "run_python takes no arguments: put them in the code",
                ));
            }
            params.push("code=-".to_string());
        }
        Code::Text(text) => {
            let blank = text.trim().is_empty();
            let single = !text.contains('\n');
            // `-` and `@file` would be read by run_python as stdin and a file
            if blank || (single && (text.trim() == "-" || text.starts_with('@'))) {
                return Err(refuse(UNREADABLE));
            }
            let mut code = text.clone();
            if !call.args.is_empty() {
                let argv: Vec<String> = std::iter::once("-c".to_string())
                    .chain(call.args.iter().cloned())
                    .map(|a| serde_json::to_string(&a).expect("a string is JSON"))
                    .collect();
                code = format!("import sys\nsys.argv = [{}]\n{code}", argv.join(", "));
            }
            params.push(format!("code={}", quote(&code)));
        }
        Code::File(file) => {
            if !call.args.is_empty() {
                return Err(refuse(
                    "run_python takes no arguments: put them in the code",
                ));
            }
            let Some(path) = resolve(file, cwd, ctx) else {
                return Err(refuse(UNREADABLE));
            };
            let Ok(rel) = path.strip_prefix(&ctx.root) else {
                return Err(refuse(
                    "Run Python with run_python; the sandbox reads scripts from the vault only, pass the code with code=",
                ));
            };
            let rel = rel.to_str().ok_or_else(|| refuse(UNREADABLE))?;
            if rel.is_empty() || rel.contains('\n') {
                return Err(refuse(UNREADABLE));
            }
            params.push(format!("code={}", quote(&format!("@{rel}"))));
        }
    }
    if !call.packages.is_empty() {
        params.push(format!("dependencies={}", quote(&call.packages.join("\n"))));
    }
    Ok(params)
}

fn skill_redirect_reason(skill: Option<&InSkill>) -> String {
    let (name, script) = match skill {
        Some(s) => (
            skill_name(s.skill),
            if skills_run::plain(&s.rel) && skills_run::python_only(&s.rel).is_ok() {
                s.rel.clone()
            } else {
                "scripts/<file>.py".to_string()
            },
        ),
        None => ("<name>".to_string(), "scripts/<file>.py".to_string()),
    };
    format!("Run skill scripts with skill_run (skill: {name}, script: {script}); the shell refuses them")
}

fn skill_denied(skill: Option<&InSkill>) -> Decision {
    Decision::deny(skill_redirect_reason(skill), Some(Redirect::SkillRun))
}

/// The `writer skill_run` call for a script run, with the note.
fn skill_rewrite(
    hit: &InSkill,
    call: &PyCall,
    ctx: &GateCtx,
) -> Result<(String, String), Decision> {
    let name = skill_name(hit.skill);
    let mut parts = vec![
        "writer".to_string(),
        "skill_run".to_string(),
        format!("skill={}", quote(&name)),
        format!("script={}", quote(&hit.rel)),
    ];
    let same_name = ctx.skills.iter().filter(|s| skill_name(s) == name).count();
    if same_name > 1 && !hit.skill.place.is_empty() {
        parts.push(format!("place={}", quote(&hit.skill.place)));
    }
    if !call.args.is_empty() {
        let json = serde_json::to_string(&call.args).expect("strings are JSON");
        parts.push(format!("args={}", quote(&json)));
    }
    let net = if hit.skill.online && ctx.network_on {
        "online, asked in the app"
    } else {
        "offline"
    };
    let mut note = format!(
        "Ran {name}'s {} with skill_run (Writer's Python sandbox; {net}; writes go to {RUN_FOLDER}).",
        hit.rel
    );
    if !call.packages.is_empty() {
        let declared = ctx
            .script_text
            .and_then(|f| f(&hit.skill.dir.join(&hit.rel)))
            .map(|t| declared_packages(&t))
            .unwrap_or_default();
        let missing: Vec<&String> = call
            .packages
            .iter()
            .filter(|p| !declared.contains(&package_key(p)))
            .collect();
        if !missing.is_empty() {
            let list: Vec<&str> = missing.iter().map(|s| s.as_str()).collect();
            note.push_str(&format!(
                " Add {} to the script's own `# /// script` dependencies: skill_run installs only those.",
                list.join(", ")
            ));
        }
    }
    Ok((parts.join(" "), note))
}

/// What one segment is. `cwd` is where the shell is when it runs (`None`: not known).
fn segment_part(
    seg: &Segment,
    whole: &str,
    ctx: &GateCtx,
    cwd: Option<&Path>,
    depth: usize,
) -> Part {
    let words = &seg.words;
    let start = first_command(seg);
    if words.get(start).is_none() {
        return Part::Plain;
    }
    // what follows the program, with env and the plain wrappers dropped
    let mut p = start;
    loop {
        let w = words[p].as_str();
        let base = basename(w);
        if PLAIN_WRAPPERS.contains(&base) {
            p += 1;
        } else if base == "env" {
            p += 1;
            while p < words.len()
                && (super::bash_rules::is_assignment(&words[p])
                    || words[p] == "-i"
                    || words[p] == "--ignore-environment")
            {
                p += 1;
            }
            if words.get(p).is_some_and(|w| w.starts_with('-')) {
                return opaque_part(seg, p, whole, ctx);
            }
        } else {
            break;
        }
        if p >= words.len() {
            return Part::Plain;
        }
    }
    let program = words[p].as_str();
    let base = basename(program);

    if seg.word_live[p] {
        // a variable as the program: only a problem when the line names Python or a skill
        return if names_gated(whole, ctx) {
            Part::Deny(Decision::deny(UNREADABLE, Some(Redirect::RunPython)))
        } else {
            Part::Plain
        };
    }
    if KEYWORDS.contains(&program) {
        // a command inside a loop, an `if` or a body: Python there is never rewritten
        let rest = Segment {
            words: words[p + 1..].to_vec(),
            live: seg.live.clone(),
            spans: seg.spans[p + 1..].to_vec(),
            word_live: seg.word_live[p + 1..].to_vec(),
            redirects: Vec::new(),
        };
        return match segment_part(&rest, whole, ctx, cwd, depth) {
            Part::Python { .. } | Part::Skill { .. } => {
                Part::Deny(Decision::deny(UNREADABLE, Some(Redirect::RunPython)))
            }
            Part::Plain => Part::Plain,
            other => other,
        };
    }
    if OPAQUE.contains(&base) {
        return opaque_part(seg, p, whole, ctx);
    }
    if ctx.python && is_pip(program) {
        return Part::Deny(Decision::deny(DECLARE_PACKAGES, Some(Redirect::RunPython)));
    }
    if ctx.python && base == "uvx" {
        return Part::Deny(Decision::deny(DECLARE_PACKAGES, Some(Redirect::RunPython)));
    }
    if SHELLS.contains(&base) {
        return shell_part(seg, p, ctx, cwd, depth);
    }
    // Python refusals only while the gate rewrites Python (`run_python` is there to take it)
    let py_deny = |d: Decision| {
        if ctx.python {
            Part::Deny(d)
        } else {
            Part::Plain
        }
    };
    // the interpreter and what it runs
    let (python, packages, target) = if is_python(program) {
        (true, Vec::new(), p + 1)
    } else if base == "uv" {
        match words.get(p + 1).map(String::as_str) {
            Some("run") => match parse_uv_run(seg, p + 2) {
                Ok((at, packages)) => {
                    if is_python(&words[at]) {
                        (true, packages, at + 1)
                    } else if words[at].ends_with(".py") {
                        // `uv run [--with] file.py`: the file is the target itself
                        (true, packages, at)
                    } else {
                        return py_deny(Decision::deny(
                            "Run Python with run_python; uv run runs here only a Python file or python",
                            Some(Redirect::RunPython),
                        ));
                    }
                }
                Err(d) => return py_deny(d),
            },
            Some("pip" | "add" | "remove" | "sync" | "tool" | "venv" | "lock" | "x") => {
                return py_deny(Decision::deny(DECLARE_PACKAGES, Some(Redirect::RunPython)))
            }
            _ => (false, Vec::new(), p + 1),
        }
    } else {
        (false, Vec::new(), p + 1)
    };

    if python {
        return match parse_python(seg, target, packages) {
            PyParse::Info => Part::Asks,
            PyParse::Refuse(d) => py_deny(d),
            PyParse::Call(call) => python_part(seg, call, ctx, cwd),
        };
    }

    // a program that is a file of a skill (executed), or an interpreter on one
    if program.contains('/') {
        if let Some(hit) = resolve_hit(program, cwd, ctx) {
            return skill_script_part(seg, &hit, words[p + 1..].to_vec(), Vec::new(), ctx);
        }
    }
    if INTERPRETERS.contains(&base) {
        for w in &words[p + 1..] {
            if let Some(hit) = resolve_hit(w, cwd, ctx) {
                return Part::Deny(skill_denied(Some(&hit)));
            }
        }
    }
    Part::Plain
}

fn resolve_hit<'a>(word: &str, cwd: Option<&Path>, ctx: &'a GateCtx) -> Option<InSkill<'a>> {
    in_skill(ctx, &resolve(word, cwd, ctx)?)
}

/// A wrapper the gate cannot read through: Python behind it is refused, anything else is judged
/// by the other rules.
fn opaque_part(seg: &Segment, from: usize, whole: &str, ctx: &GateCtx) -> Part {
    let tail = seg.words[from..].join(" ");
    if names_gated(&tail, ctx)
        || (names_gated(whole, ctx) && seg.word_live[from..].iter().any(|l| *l))
    {
        Part::Deny(Decision::deny(UNREADABLE, Some(Redirect::RunPython)))
    } else {
        Part::Plain
    }
}

/// `bash -c '<text>'`: the text is judged by the same rules and a rewrite is put back inside the
/// quotes.
fn shell_part(seg: &Segment, p: usize, ctx: &GateCtx, cwd: Option<&Path>, depth: usize) -> Part {
    let words = &seg.words;
    let mut i = p + 1;
    while let Some(w) = words.get(i) {
        let Some(letters) = w
            .strip_prefix('-')
            .filter(|l| !l.is_empty() && !l.starts_with('-'))
        else {
            break;
        };
        if letters.contains('c') && letters.chars().all(|c| "cleixup".contains(c)) {
            let Some(text) = words.get(i + 1) else {
                return Part::Plain;
            };
            if seg.word_live[i + 1] || depth >= 4 {
                return if names_gated(text, ctx) {
                    Part::Deny(Decision::deny(UNREADABLE, Some(Redirect::RunPython)))
                } else {
                    Part::Plain
                };
            }
            let inner = judge(text, ctx, cwd.unwrap_or(&ctx.cwd), depth + 1);
            return match inner.decision {
                Decision::Deny { .. } => Part::Deny(inner.decision),
                Decision::Rewrite { command, note } => Part::Python {
                    edits: {
                        let (s, e) = seg.spans[i + 1];
                        vec![(s, e, quote(&command))]
                    },
                    note,
                },
                _ => Part::Plain,
            };
        }
        if letters.chars().all(|c| "leixup".contains(c)) {
            i += 1;
        } else {
            break;
        }
    }
    // `bash file`: a skill's script by an interpreter that is not Python
    for w in &words[p + 1..] {
        if let Some(hit) = resolve_hit(w, cwd, ctx) {
            return Part::Deny(skill_denied(Some(&hit)));
        }
    }
    Part::Plain
}

fn python_part(seg: &Segment, call: PyCall, ctx: &GateCtx, cwd: Option<&Path>) -> Part {
    // a script of a skill, named as the file: the skill's rule is first
    if let Code::File(file) = &call.code {
        if let Some(hit) = resolve_hit(file, cwd, ctx) {
            return skill_script_part(seg, &hit, call.args.clone(), call.packages.clone(), ctx);
        }
    }
    if !ctx.python {
        return Part::Plain;
    }
    // a here-document the shell expands is not the text Python gets
    if seg
        .redirects
        .iter()
        .any(|r| r.heredoc.as_ref().is_some_and(|h| h.expands))
    {
        return Part::Deny(Decision::deny(UNREADABLE, Some(Redirect::RunPython)));
    }
    if seg.redirects.iter().any(|r| r.live) {
        return Part::Deny(Decision::deny(UNREADABLE, Some(Redirect::RunPython)));
    }
    let params = match python_params(&call, cwd, ctx) {
        Ok(p) => p,
        Err(d) => return Part::Deny(d),
    };
    Part::Python {
        edits: replace_words(seg, 0, seg.words.len(), run_python_command(ctx, &params)),
        note: note_python(ctx),
    }
}

/// A skill's script found in this segment: a plain run of `scripts/<file>.py` is a candidate for
/// `skill_run`; the whole line decides whether it is rewritten.
fn skill_script_part(
    seg: &Segment,
    hit: &InSkill,
    args: Vec<String>,
    packages: Vec<String>,
    ctx: &GateCtx,
) -> Part {
    let denied = skill_denied(Some(hit));
    if seg.word_live.iter().any(|l| *l)
        || !skills_run::plain(&hit.rel)
        || skills_run::python_only(&hit.rel).is_err()
    {
        return Part::Deny(denied);
    }
    let call = PyCall {
        code: Code::Stdin,
        args,
        packages,
    };
    match skill_rewrite(hit, &call, ctx) {
        Ok((command, note)) => Part::Skill {
            run: SkillRun {
                edits: replace_words(seg, 0, seg.words.len(), command),
                note,
                plain: seg.redirects.is_empty(),
                denied,
            },
        },
        Err(d) => Part::Deny(d),
    }
}

fn apply(command: &str, mut edits: Vec<Edit>) -> String {
    edits.sort_by_key(|e| std::cmp::Reverse(e.0));
    let mut out = command.to_string();
    for (s, e, text) in edits {
        out.replace_range(s..e, &text);
    }
    out
}

fn is_cd(seg: &Segment) -> bool {
    seg.words.first().is_some_and(|w| w == "cd")
}

/// Where the shell is after `cd ...` (`None` when the target is not a plain word).
fn after_cd(seg: &Segment, cwd: Option<&Path>, ctx: &GateCtx) -> Option<PathBuf> {
    let args: Vec<usize> = (1..seg.words.len())
        .filter(|&i| seg.words[i] != "--")
        .collect();
    match args.as_slice() {
        [] => ctx.home.clone(),
        [i] if !seg.word_live[*i] && seg.words[*i] != "-" => resolve(&seg.words[*i], cwd, ctx),
        _ => None,
    }
}

fn judge(command: &str, ctx: &GateCtx, cwd: &Path, depth: usize) -> Verdict {
    let secrets = || {
        Decision::deny(
            "Writer's secrets and its IPC token are not read from the shell; use the Writer tools (list_secrets, run_python secrets=)",
            None,
        )
    };
    if touches_secrets(command, ctx) {
        return Verdict::new(secrets(), "secrets", None);
    }
    let Some(segments) = scan_gate(command) else {
        return if names_skill(command, ctx) {
            Verdict::new(skill_denied(None), "unreadable", None)
        } else if ctx.python && names_python(command) {
            Verdict::new(
                Decision::deny(UNREADABLE, Some(Redirect::RunPython)),
                "unreadable",
                None,
            )
        } else {
            Verdict::new(Decision::Ask, "ask", None)
        };
    };
    let mut at: Option<PathBuf> = Some(cwd.to_path_buf());
    let mut edits: Vec<Edit> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    let mut skills: Vec<(usize, SkillRun)> = Vec::new();
    let mut asks = false;
    let mut program: Option<String> = None;
    let mut rule = "ask";
    for (index, seg) in segments.iter().enumerate() {
        let start = first_command(seg);
        let name = seg.words.get(start).map(|w| basename(w).to_string());
        if program.is_none() {
            program = name.clone();
        }
        let words_in_ipc = seg
            .words
            .iter()
            .chain(seg.redirects.iter().map(|r| &r.target))
            .any(|w| word_in_ipc(w, at.as_deref(), ctx));
        if words_in_ipc {
            return Verdict::new(secrets(), "secrets", name);
        }
        let text = seg.words[start.min(seg.words.len())..].join(" ");
        if let Some(pattern) = ctx
            .denied
            .iter()
            .filter(|p| !is_gated_pattern(p))
            .find(|p| glob(p, &text))
        {
            let _ = pattern;
            return Verdict::new(
                Decision::deny(
                    format!(
                        "`{}` is replaced by a Writer tool here; see your instructions",
                        name.clone().unwrap_or_default()
                    ),
                    None,
                ),
                "denied",
                name,
            );
        }
        match segment_part(seg, command, ctx, at.as_deref(), depth) {
            Part::Plain => {}
            Part::Asks => asks = true,
            Part::Deny(d) => {
                let rule = if matches!(
                    d,
                    Decision::Deny {
                        redirect: Some(Redirect::SkillRun),
                        ..
                    }
                ) {
                    "skill"
                } else {
                    "python"
                };
                return Verdict::new(d, rule, name);
            }
            Part::Python { edits: e, note } => {
                edits.extend(e);
                if !notes.contains(&note) {
                    notes.push(note);
                }
                rule = "python";
            }
            Part::Skill { run } => skills.push((index, run)),
        }
        if is_cd(seg) {
            at = after_cd(seg, at.as_deref(), ctx);
        }
    }
    if let Some((index, run)) = skills.first() {
        // a plain run: alone, or after `cd` commands, with no redirection and nothing else
        let cds = segments.iter().filter(|s| is_cd(s)).count();
        let alone = skills.len() == 1 && edits.is_empty() && segments.len() == cds + 1;
        let last = *index == segments.len() - 1;
        if !(alone && last && run.plain) {
            return Verdict::new(run.denied.clone(), "skill", program);
        }
        let SkillRun { edits, note, .. } = run.clone();
        return Verdict::new(
            Decision::Rewrite {
                command: apply(command, edits),
                note,
            },
            "skill",
            program,
        );
    }
    if !edits.is_empty() {
        return Verdict::new(
            Decision::Rewrite {
                command: apply(command, edits),
                note: notes.join(" "),
            },
            rule,
            program,
        );
    }
    if !asks && shell_readonly::is_read_only(command, Some(&ctx.root)) {
        return Verdict::new(Decision::Allow, "readonly", program);
    }
    Verdict::new(Decision::Ask, "ask", program)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use std::collections::HashMap;

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct SkillJson {
        dir: String,
        #[serde(default)]
        links: Vec<String>,
        #[serde(default)]
        place: String,
        #[serde(default)]
        online: bool,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct CtxJson {
        root: String,
        cwd: String,
        home: String,
        data_dir: String,
        skills: Vec<SkillJson>,
        network_on: bool,
        python: bool,
        denied: Vec<String>,
        scripts: HashMap<String, String>,
    }

    #[derive(Deserialize, Debug, Default)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Expect {
        kind: String,
        command: Option<String>,
        reason: Option<String>,
        redirect: Option<String>,
        note: Option<String>,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Case {
        name: String,
        input: String,
        network_on: Option<bool>,
        python: Option<bool>,
        cwd: Option<String>,
        #[serde(default)]
        expect: Option<Expect>,
    }

    #[derive(Deserialize)]
    struct Vectors {
        ctx: CtxJson,
        cases: Vec<Case>,
    }

    const FILE: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../shared/shell-gate-vectors.json"
    );

    /// `WRITER_UPDATE_GATE_VECTORS=1 cargo test shell_gate` writes what the gate answers as each
    /// case's `expect`: review the diff, it is the whole contract.
    fn update(v: &Vectors) {
        let mut doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(FILE).unwrap()).unwrap();
        for (slot, case) in doc["cases"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .zip(&v.cases)
        {
            let d = describe(&run(v, case));
            let mut e = serde_json::Map::new();
            e.insert("kind".into(), d.kind.into());
            for (k, val) in [
                ("command", d.command),
                ("reason", d.reason),
                ("redirect", d.redirect),
                ("note", d.note),
            ] {
                if let Some(val) = val {
                    e.insert(k.into(), val.into());
                }
            }
            slot["expect"] = e.into();
        }
        std::fs::write(FILE, serde_json::to_string_pretty(&doc).unwrap() + "\n").unwrap();
    }

    fn vectors() -> Vectors {
        serde_json::from_str(include_str!("../../../shared/shell-gate-vectors.json"))
            .expect("shared/shell-gate-vectors.json is valid")
    }

    fn run(v: &Vectors, case: &Case) -> Decision {
        let scripts = &v.ctx.scripts;
        let read = |p: &Path| scripts.get(p.to_str()?).cloned();
        let ctx = GateCtx {
            root: v.ctx.root.clone().into(),
            cwd: case.cwd.clone().unwrap_or_else(|| v.ctx.cwd.clone()).into(),
            home: Some(v.ctx.home.clone().into()),
            data_dir: Some(v.ctx.data_dir.clone().into()),
            skills: v
                .ctx
                .skills
                .iter()
                .map(|s| SkillFolder {
                    dir: s.dir.clone().into(),
                    links: s.links.iter().map(PathBuf::from).collect(),
                    place: s.place.clone(),
                    online: s.online,
                })
                .collect(),
            network_on: case.network_on.unwrap_or(v.ctx.network_on),
            python: case.python.unwrap_or(v.ctx.python),
            denied: v.ctx.denied.clone(),
            script_text: Some(&read),
        };
        decide(&case.input, &ctx)
    }

    fn describe(d: &Decision) -> Expect {
        match d {
            Decision::Allow => Expect {
                kind: "allow".into(),
                ..Expect::default()
            },
            Decision::Ask => Expect {
                kind: "ask".into(),
                ..Expect::default()
            },
            Decision::Deny { reason, redirect } => Expect {
                kind: "deny".into(),
                reason: Some(reason.clone()),
                redirect: redirect.map(|r| r.tool().to_string()),
                ..Expect::default()
            },
            Decision::Rewrite { command, note } => Expect {
                kind: "rewrite".into(),
                command: Some(command.clone()),
                note: Some(note.clone()),
                ..Expect::default()
            },
        }
    }

    /// The one table of the gate (`shared/shell-gate-vectors.json`): every case's outcome, the
    /// exact rewritten command, reason and note.
    #[test]
    fn the_vectors_pin_every_outcome() {
        let v = vectors();
        if std::env::var_os("WRITER_UPDATE_GATE_VECTORS").is_some() {
            update(&v);
        }
        let v = vectors();
        assert!(v.cases.len() >= 60, "{} cases", v.cases.len());
        let mut dump = Vec::new();
        for case in &v.cases {
            let got = describe(&run(&v, case));
            let Some(want) = &case.expect else {
                dump.push(format!("{:?}: {:?}", case.name, got));
                continue;
            };
            assert_eq!(got.kind, want.kind, "{}: {got:?}", case.name);
            assert_eq!(got.command, want.command, "{}", case.name);
            assert_eq!(got.reason, want.reason, "{}", case.name);
            assert_eq!(got.redirect, want.redirect, "{}", case.name);
            assert_eq!(got.note, want.note, "{}", case.name);
        }
        assert!(dump.is_empty(), "no expectation:\n{}", dump.join("\n"));
    }
}
