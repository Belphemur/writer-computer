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
//!    argument, a here-document the shell expands). Two readings make a call runnable that looks
//!    dynamic: a variable assigned a literal earlier on the line reads as that literal
//!    (`f="a.md" && python3 - "$f"`, [`super::shell_vars`], run once over the scanned segments
//!    so every rule judges the value as a written word); and `python3 - a b <<'EOF'` becomes a
//!    `run_python` whose code is the here-document and whose `sys.argv` is `["-", "a", "b"]`
//!    ([`inline_stdin`], [`with_argv`], the wrapping `-c` shares; the operator, body and delimiter
//!    line are taken out of the line). `python3 file.py arg` stays refused.
//! 3. **Secrets**: Writer's IPC folder, the keychain tools, and the shell commands a feature
//!    replaces (`GateCtx::denied`) are denied. Checked on every command of a line, so a rewrite
//!    never carries one through.
//! 4. **Read-only** commands (`shell_readonly`) are allowed.
//! 5. Everything else asks.
//!
//! The text is read by the one shell scanner (`bash_rules::scan_gate`); a command it cannot read
//! is denied only when its text names a skill folder or a program the gate replaces, else it asks.
//! The denial says what blocked the line ([`Unreadable`], one text per cause), never that it runs
//! a skill script unless it does: `skill_run` is the reason only where the skill and script are
//! named, or a skill's file is fed to an interpreter.
//!
//! A `writer ...` segment is Writer's own tool ([`is_writer`]): its arguments (`files=` a skill's
//! folder) are that tool's data, so the skill-folder rules skip it; the rest of the line is judged
//! as before, and `code=-` read from a skill's file is refused ([`writer_part`]). `bash -c`,
//! `zsh -lc` and the other shells are read through to a small depth; `fish -c` is not parsed, a
//! `(`, backtick or backslash in it is unreadable ([`Unreadable::FishSyntax`]).
//! Every value the gate writes into a command is single-quoted when it holds anything but plain
//! characters ([`quote`]). Logs carry the rule's id and the program's name, never the command.
//!
//! What text analysis cannot see (a script that writes a copy of a skill's script elsewhere, a
//! link made at run time) is the ADR's recorded limit.

use super::bash_rules::{
    glob, in_either_reading, join_continued_lines, scan_gate, Joint, Segment, OPAQUE_WRAPPERS,
    PLAIN_WRAPPERS, SHELLS,
};
use super::mcp_wiring::KEYCHAIN_CLI_DENIED;
use super::shell_readonly;
use crate::skills_run;
use std::path::{Path, PathBuf};

/// The reason that comes with `pip`, `uvx` and the other installers.
pub const DECLARE_PACKAGES: &str = "Declare packages in run_python";

/// Why the gate cannot read a command line: the one set of causes and the one text of each (ADR
/// 2026-12-02, addendum 2026-12-04). A refusal for a line it cannot read says which cause blocked
/// it, never that the line "runs a skill script" unless it does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unreadable {
    /// A `( ... )` group, `$( ... )` or a backtick.
    Substitution,
    /// The same (and the rest of fish's syntax) inside `fish -c`, which the gate does not parse.
    FishSyntax,
    /// A loop, `if`, `begin`, function body or `and`/`or` chain around the command.
    Compound,
    /// `eval`, `xargs`, `sudo` and the other programs that start a command from their arguments.
    Wrapper,
    /// A variable, glob or brace where the program, a Python argument or a redirection is.
    Expansion,
    /// `bash -c` inside `bash -c`, deeper than the gate follows.
    Nesting,
    /// A Python option the gate does not read.
    Option,
    /// Python code that is empty, or a script path the gate cannot place in the vault (a lost `cd`).
    Script,
    /// A `cd` to a place the gate cannot follow (`cd $D`, `popd`).
    Cwd,
    /// An unterminated quote or other syntax the scanner does not read.
    Syntax,
}

impl Unreadable {
    fn cause(self) -> &'static str {
        match self {
            Unreadable::Substitution => {
                "a `( ... )` group, a `$( ... )` substitution or a backtick"
            }
            Unreadable::FishSyntax => {
                "a `( ... )` or `$( ... )` substitution or other syntax inside fish -c"
            }
            Unreadable::Compound => "a loop, `if`, function body or `and`/`or` chain",
            Unreadable::Wrapper => {
                "a wrapper such as eval, xargs or sudo that starts another command"
            }
            Unreadable::Expansion => "a variable, glob or brace where the command is built",
            Unreadable::Nesting => "shell -c strings nested too deep",
            Unreadable::Option => "an option it does not read",
            Unreadable::Script => "empty Python code or a script path it cannot place in the vault",
            Unreadable::Cwd => "a cd to a place it cannot follow",
            Unreadable::Syntax => "an unterminated quote or syntax it does not read",
        }
    }

    /// The refusal. `python`: the line names Python, so the reason says where it goes.
    fn deny(self, python: bool) -> Decision {
        if python {
            Decision::deny(
                format!(
                    "Run Python with run_python; Writer can't read this command line ({})",
                    self.cause()
                ),
                Some(Redirect::RunPython),
            )
        } else {
            Decision::deny(
                format!(
                    "Writer can't read this command line ({}); run the command directly with plain arguments",
                    self.cause()
                ),
                None,
            )
        }
    }

    /// The refusal of a Python line.
    fn python(self) -> Decision {
        self.deny(true)
    }
}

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
    /// The folders of the home folder the skill declares (`writer-files`, ADR 2026-12-04), as
    /// lines. The rewrite is `skill_run`, which gives the run the skill's own: the note says so.
    pub folders: Vec<String>,
}

/// Reads a script's text (the packages its header declares).
pub type ScriptText<'a> = dyn Fn(&Path) -> Option<String> + 'a;

/// The shell policy a session's origin carries (SPECs/server-mode-spec.md §6.7):
/// `Normal` is the desktop's own rules and permission modes; `Gateway { command_approvals }`
/// is a host chat (Matrix gateway or control): every shell/command tool is denied before a
/// permission request when approvals are off, or asked (a card) when on, whatever the mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShellPolicy {
    #[default]
    Normal,
    Gateway {
        command_approvals: bool,
    },
    /// A host chat in auto mode ([`ShellGate::in_auto`]): what the gate does not refuse runs, with no
    /// card.
    GatewayAuto,
}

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
    /// Host mode: the folders no command may touch, read-only ones included: the data dir and what
    /// else the server keeps from its agents (`agent_confinement::Rule::protected`). Empty on the
    /// desktop.
    pub protected: Vec<PathBuf>,
    /// Host mode: the folder of the `writer` launcher the agents enter and cannot write
    /// (`cli_launcher::folder`), recognised alongside the desktop `<data>/bin/writer` spelling.
    pub launcher_dir: Option<PathBuf>,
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
    /// The session's shell policy (`Normal` desktop, `Gateway` host chats).
    pub policy: ShellPolicy,
}

impl GateCtx<'_> {
    /// Is this the gate of a server's agents?
    fn on_host(&self) -> bool {
        !self.protected.is_empty()
    }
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
    /// Run `command` instead, and tell the agent `note`. `rest` is what the commands that were not
    /// replaced still need: a line that also runs `curl` or `rm` is still a line that asks.
    Rewrite {
        command: String,
        note: String,
        rest: Rest,
    },
}

/// What the rest of a rewritten line, the commands the gate did not replace, needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rest {
    /// Every other command only reads (`shell_readonly`).
    Allow,
    /// Something else on the line writes, runs or reaches out: the backend's own permission applies.
    Ask,
}

impl Rest {
    fn or(self, other: Rest) -> Rest {
        if self == Rest::Ask || other == Rest::Ask {
            Rest::Ask
        } else {
            Rest::Allow
        }
    }

    pub fn kind(self) -> &'static str {
        match self {
            Rest::Allow => "allow",
            Rest::Ask => "ask",
        }
    }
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
            Decision::Rewrite {
                command,
                note,
                rest,
            } => serde_json::json!({
                "kind": "rewrite",
                "command": command,
                "note": note,
                "rest": rest.kind(),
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

/// What the gate decided for one codemode script (`execute` input `code`): run it as
/// written, or run `code` instead (deterministic literal rewrites, substituted into the
/// script's literal shell commands; every shell call is judged again at runtime).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodemodeDecision {
    Allow,
    Rewrite { code: String },
}

impl CodemodeDecision {
    /// The decision as the JSON a plugin copies (`writer codemode_gate`).
    pub fn to_json(&self) -> String {
        let v = match self {
            CodemodeDecision::Allow => serde_json::json!({"kind": "allow"}),
            CodemodeDecision::Rewrite { code } => {
                serde_json::json!({"kind": "rewrite", "code": code})
            }
        };
        v.to_string()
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

/// What the judge works with: the facts, and whether a word spelled through `HOME` means the
/// real home on this line (`home_pinned`). Passed down like `cwd` and `depth`, never stored.
struct Cx<'a, 'b> {
    ctx: &'a GateCtx<'b>,
    pinned: bool,
}

impl<'b> std::ops::Deref for Cx<'_, 'b> {
    type Target = GateCtx<'b>;
    fn deref(&self) -> &GateCtx<'b> {
        self.ctx
    }
}

/// Remove shell quotes and backslash escapes so concatenated spellings (`.ob""sidian`,
/// `'.obsidian'`, `.\obsidian`) read as the word the shell will execute.
pub(super) fn unquote_shell_words(command: &str) -> String {
    let mut out = String::with_capacity(command.len());
    let mut chars = command.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                for n in chars.by_ref() {
                    if n == '\'' {
                        break;
                    }
                    out.push(n);
                }
            }
            '"' => {
                while let Some(n) = chars.next() {
                    if n == '"' {
                        break;
                    }
                    if n == '\\' {
                        if let Some(esc) = chars.next() {
                            out.push(esc);
                        }
                    } else {
                        out.push(n);
                    }
                }
            }
            '\\' => {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            }
            _ => out.push(c),
        }
    }
    out
}

/// Does any path segment of the shell `word` name Writer's vault configuration
/// (`vault_ops::is_unattended_protected`)? For shell words only: a file tool's path is one path,
/// split on its separators alone.
/// Tokens break on anything outside `[A-Za-z0-9._-]` (path separators, shell quotes and
/// escapes, program punctuation like `,`, `+`, `:`), so a quoted or concatenated spelling inside
/// a program argument (`open('.git/hooks/x')`, `'.ob'+'sidian/app.json'`) still reads as the
/// directory name.
pub fn names_vault_config_path(word: &str) -> bool {
    fn token_hit(text: &str) -> bool {
        let names: Vec<&str> = text
            .split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')))
            .filter(|name| !name.is_empty())
            .collect();
        crate::vault_ops::is_unattended_protected(&names.join("/"))
    }
    let decoded = decode_guard_escapes(word);
    let word = decoded.as_str();
    if token_hit(word) {
        return true;
    }
    // quote/escape/concatenation characters join a split spelling (`'.ob'+'sidian'`,
    // `".ob"."sidian"`, `"\x2eobsidian"`)
    if word.contains(['\'', '"', '\\', '+', ',', '.']) {
        return token_hit(&joined_guard_view(word));
    }
    false
}

/// Decode the common program-level backslash escapes a quoted argument can hide a path behind:
/// `\xHH`, `\uHHHH`/`\UHHHHHHHH`, `\NNN` octal and `\<char>` (the shell's own escapes).
fn decode_guard_escapes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let Some(next) = chars.peek().copied() else {
            out.push('\\');
            break;
        };
        if next == 'x' {
            chars.next();
            let mut value = 0u32;
            let mut digits = 0;
            while digits < 2 {
                match chars.peek().and_then(|&h| h.to_digit(16)) {
                    Some(d) => {
                        chars.next();
                        value = value * 16 + d;
                        digits += 1;
                    }
                    None => break,
                }
            }
            if digits == 0 {
                out.push('x');
            } else {
                out.push(char::from_u32(value).unwrap_or('\u{fffd}'));
            }
            continue;
        }
        if next == 'u' || next == 'U' {
            let max = if next == 'u' { 4 } else { 8 };
            chars.next();
            let mut value = 0u32;
            let mut digits = 0;
            while digits < max {
                match chars.peek().and_then(|&h| h.to_digit(16)) {
                    Some(d) => {
                        chars.next();
                        value = value * 16 + d;
                        digits += 1;
                    }
                    None => break,
                }
            }
            if digits == 0 {
                out.push(next);
            } else {
                out.push(char::from_u32(value).unwrap_or('\u{fffd}'));
            }
            continue;
        }
        if let Some(first) = next.to_digit(8) {
            chars.next();
            let mut value = first;
            let mut digits = 1;
            while digits < 3 {
                match chars.peek().and_then(|&h| h.to_digit(8)) {
                    Some(d) => {
                        chars.next();
                        value = value * 8 + d;
                        digits += 1;
                    }
                    None => break,
                }
            }
            out.push(char::from_u32(value).unwrap_or('\u{fffd}'));
            continue;
        }
        chars.next();
        out.push(next);
    }
    out
}

/// The guard view of a concatenated spelling: quotes and program concatenation characters
/// removed, and a `.` that sits between two quoted fragments (`".ob"."sidian"`) dropped so the
/// fragments read as one path segment.
fn joined_guard_view(word: &str) -> String {
    let chars: Vec<char> = word.chars().collect();
    let mut out = String::with_capacity(word.len());
    for (i, &c) in chars.iter().enumerate() {
        if matches!(c, '\'' | '"' | '\\' | '+' | ',') {
            continue;
        }
        if c == '.' {
            let prev = chars[..i].iter().rev().find(|ch| !ch.is_whitespace());
            let next = chars[i + 1..].iter().find(|ch| !ch.is_whitespace());
            if prev.is_some_and(|&ch| ch == '\'' || ch == '"')
                && next.is_some_and(|&ch| ch == '\'' || ch == '"')
            {
                continue;
            }
        }
        out.push(c);
    }
    out
}

/// Does `command` name Writer's vault configuration folders (`.obsidian`, `.git`)? Used only by
/// the gateway policy: an unattended shell call must not change them. Judged on the scanner's
/// resolved words and redirect targets too, so literal variable concatenations and ANSI-C
/// quoting (`${a}${b}/app.json`, `$'\x2eobsidian/app.json'`) cannot hide the folder. A word that is
/// only text ([`text_words`]: what `echo` prints, a commit message) names no folder.
fn names_vault_config(command: &str, ctx: &GateCtx) -> bool {
    let named = |line: &str| {
        let line = unquote_shell_words(line);
        names_vault_config_path(&line) || builds_vault_config_name(&line)
    };
    let Some(segments) = scan_gate(command) else {
        return named(command);
    };
    let (segments, inspected) = super::shell_vars::resolve_literals_and_inspect(segments, command);
    let text = text_words(&segments, ctx);
    // the line itself (a here-document's body, a comment), without the words that are only text
    let mut rest = command.as_bytes().to_vec();
    for &(s, i) in &text {
        if let Some(span) = segments[s]
            .spans
            .get(i)
            .and_then(|&(a, b)| rest.get_mut(a..b))
        {
            span.fill(b' ');
        }
    }
    named(&String::from_utf8_lossy(&rest))
        || inspected.iter().enumerate().any(|(s, seg)| {
            seg.redirects.iter().any(|w| names_vault_config_path(w))
                || seg
                    .words
                    .iter()
                    .enumerate()
                    .any(|(i, w)| !text.contains(&(s, i)) && names_vault_config_path(w))
        })
}

/// Does a line with an expansion spell the start of one of the names, for the rest to be added
/// when it runs (`$(printf .ob)$(printf sidian)`)?
fn builds_vault_config_name(line: &str) -> bool {
    line.contains(['$', '`'])
        && line
            .split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')))
            .map(str::to_ascii_lowercase)
            .any(|part| {
                part.len() > 2
                    && crate::vault_ops::PROTECTED
                        .iter()
                        .any(|name| name.starts_with(&part))
            })
}

/// The words of a line (segment, index) that no program takes for a path to write: the arguments
/// of a read-only program (`echo`, `grep`), and the message of a `git commit` or `git tag`. Not
/// when a pipe follows: `echo .obsidian | xargs rm -rf`.
fn text_words(segments: &[Segment], ctx: &GateCtx) -> Vec<(usize, usize)> {
    let mut text = Vec::new();
    for (s, seg) in segments.iter().enumerate() {
        if segments[s..].iter().any(|s| s.next == Joint::Pipe) {
            continue;
        }
        let p = program_index(seg);
        if segment_is_read_only_program(seg, ctx) {
            text.extend((p + 1..seg.words.len()).map(|i| (s, i)));
            continue;
        }
        let word = |i: usize| seg.words.get(i).map(String::as_str).unwrap_or("");
        if basename(word(p)) == "git" && matches!(word(p + 1), "commit" | "tag") {
            text.extend(
                (p + 3..seg.words.len())
                    .filter(|&i| matches!(word(i - 1), "-m" | "-am" | "--message"))
                    .map(|i| (s, i)),
            );
        }
    }
    text
}

/// Can the pattern of a single path segment match `.obsidian` or `.git` (`.obsidi?n`, `.*`;
/// `temp[1].txt` cannot)? A pattern that starts with `*`, `?` or `[` never matches a dot name,
/// unless the line asks the shell for it (`dot_globs`). What a `$` or a backtick puts in a
/// segment is not known, so such a segment says nothing here.
fn segment_may_spell_vault_config(segment: &str, dot_globs: bool) -> bool {
    if names_vault_config_path(segment) {
        return true;
    }
    let glob = segment.contains(['*', '?', '[', ']']) && !segment.contains(['$', '`']);
    // the pattern as written and lowercased: a class may name the letters in either case
    let lower = segment.to_ascii_lowercase();
    glob && (dot_globs || !segment.starts_with(['*', '?', '[']))
        && crate::vault_ops::PROTECTED
            .iter()
            .any(|name| glob_segment_matches(segment, name) || glob_segment_matches(&lower, name))
}

/// Does the line touch what makes a leading `*` match dot names (bash's `dotglob`, `GLOBIGNORE`
/// and `BASHOPTS`, zsh's `globdots`)?
fn sets_dot_globs(command: &str) -> bool {
    let flat = fold(&unquote_shell_words(command)).replace('_', "");
    ["dotglob", "globdots", "globignore", "bashopts"]
        .iter()
        .any(|w| flat.contains(w))
}

/// Can the shell read a path segment as the parent folder: `..`, or a pattern that matches it
/// (`.?`, `.[.]`, `.*`)?
fn may_be_parent(segment: &str) -> bool {
    segment == ".."
        || (segment.starts_with('.')
            && !segment.contains(['$', '`'])
            && glob_segment_matches(segment, ".."))
}

/// Can a word hold a segment that is [`may_be_parent`] once its braces are expanded? For a list too
/// long to expand: a dot at the start of a part or an alternative, with no name after it.
fn may_build_parent(word: &str) -> bool {
    let chars: Vec<char> = word.chars().collect();
    (0..chars.len()).filter(|&i| chars[i] == '.').any(|i| {
        let starts = i == 0 || matches!(chars[i - 1], '/' | '{' | '}' | ',' | '=' | '.');
        let after = chars.get(i + 1);
        starts && after.is_none_or(|c| "./{},*?[".contains(*c))
    })
}

/// Does the shell glob `pattern` match `name` (`*`, `?`, `[...]` character classes)?
fn glob_segment_matches(pattern: &str, name: &str) -> bool {
    fn in_class(set: &[char], c: char) -> bool {
        let mut i = 0;
        while i < set.len() {
            if i + 2 < set.len() && set[i + 1] == '-' {
                if set[i] <= c && c <= set[i + 2] {
                    return true;
                }
                i += 3;
            } else {
                if set[i] == c {
                    return true;
                }
                i += 1;
            }
        }
        false
    }
    /// Where the set that opens `p` closes, and whether it holds a named class (`[:alpha:]`), an
    /// equivalence class or a collating symbol: those depend on the locale, so such a set is taken
    /// to match any character.
    fn set_end(p: &[char]) -> Option<(usize, bool)> {
        let (mut i, mut named) = (1, false);
        i += usize::from(matches!(p.get(i), Some('!' | '^')));
        // a `]` that comes first is one of the characters
        i += usize::from(p.get(i) == Some(&']'));
        while i < p.len() {
            let kind = p.get(i + 1).filter(|c| matches!(c, ':' | '=' | '.'));
            let inner = kind.filter(|_| p[i] == '[').and_then(|kind| {
                let rest = &p[i + 2..];
                rest.windows(2).position(|w| w[0] == *kind && w[1] == ']')
            });
            if let Some(len) = inner {
                named = true;
                i += len + 4;
            } else if p[i] == ']' {
                return Some((i, named));
            } else {
                i += 1;
            }
        }
        None
    }
    fn rec(p: &[char], n: &[char]) -> bool {
        if p.is_empty() {
            return n.is_empty();
        }
        match p[0] {
            '*' => (0..=n.len()).any(|i| rec(&p[1..], &n[i..])),
            '?' => !n.is_empty() && rec(&p[1..], &n[1..]),
            '[' => {
                let Some((close, named)) = set_end(p) else {
                    return !n.is_empty() && n[0] == '[' && rec(&p[1..], &n[1..]);
                };
                if n.is_empty() {
                    return false;
                }
                if named {
                    return rec(&p[close + 1..], &n[1..]);
                }
                let set = &p[1..close];
                let (negated, set) = match set.first() {
                    Some('!') | Some('^') => (true, &set[1..]),
                    _ => (false, set),
                };
                if in_class(set, n[0]) == negated {
                    return false;
                }
                rec(&p[close + 1..], &n[1..])
            }
            c => !n.is_empty() && n[0] == c && rec(&p[1..], &n[1..]),
        }
    }
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = name.chars().collect();
    rec(&p, &n)
}

/// The first `{` that is a brace expansion (not a `${...}` parameter expansion).
fn find_brace(word: &str) -> Option<usize> {
    let bytes = word.as_bytes();
    (0..bytes.len()).find(|&i| bytes[i] == b'{' && (i == 0 || bytes[i - 1] != b'$'))
}

/// The matching `}` of `word[open]` and its top-level comma alternatives (one alternative for a
/// brace without a comma, so `.{obsidian}` reads as `.obsidian` too).
fn matching_brace(word: &str, open: usize) -> Option<(usize, Vec<String>)> {
    let bytes = word.as_bytes();
    let mut depth = 0usize;
    let mut alts = Vec::new();
    let mut start = open + 1;
    let mut i = open + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'{' if i == 0 || bytes[i - 1] != b'$' => depth += 1,
            b'}' => {
                if depth == 0 {
                    alts.push(word[start..i].to_string());
                    return Some((i, alts));
                }
                depth -= 1;
            }
            b',' if depth == 0 => {
                alts.push(word[start..i].to_string());
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn brace_expansions(word: &str, budget: &mut usize) -> Option<Vec<String>> {
    let Some(open) = find_brace(word) else {
        return Some(vec![word.to_string()]);
    };
    let (close, alts) = matching_brace(word, open)?;
    let prefix = &word[..open];
    let suffix = &word[close + 1..];
    let mut out = Vec::new();
    for alt in alts {
        let combined = format!("{alt}{suffix}");
        for tail in brace_expansions(&combined, budget)? {
            if *budget == 0 {
                return None;
            }
            *budget -= 1;
            out.push(format!("{prefix}{tail}"));
        }
    }
    Some(out)
}

/// Replace the home expansions the shell resolves from the running environment (`$HOME`,
/// `${HOME}` and a leading `~`) with `home`; every other expansion stays as written.
fn resolve_home_expansions(word: &str, home: Option<&Path>) -> String {
    let Some(home) = home.and_then(|h| h.to_str()) else {
        return word.to_string();
    };
    let home = home.trim_end_matches('/');
    let mut out = String::with_capacity(word.len());
    let bytes = word.as_bytes();
    let mut i = 0usize;
    if word == "~" || word.starts_with("~/") {
        out.push_str(home);
        i = 1;
    }
    while i < bytes.len() {
        if bytes[i] == b'$' {
            if word[i..].starts_with("${HOME}") {
                out.push_str(home);
                i += "${HOME}".len();
                continue;
            }
            if word[i..].starts_with("$HOME") {
                let end = i + "$HOME".len();
                let continues = word[end..]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
                if !continues {
                    out.push_str(home);
                    i = end;
                    continue;
                }
            }
        }
        let c = word[i..].chars().next().expect("char boundary");
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// Can a word the shell expands (glob, brace) be seen to spell `.obsidian` or `.git` in one of its
/// path segments? A variable or a command substitution could spell anything: that is not seen
/// here, and the card, which shows the line as written, asks the user.
fn word_may_spell_vault_config(word: &str, home: Option<&Path>, dot_globs: bool) -> bool {
    let resolved = resolve_home_expansions(word, home);
    let mut budget = 64;
    brace_expansions(&resolved, &mut budget)
        .unwrap_or_else(|| vec![resolved])
        .iter()
        .flat_map(|alt| alt.split(['/', '\\']))
        .any(|segment| segment_may_spell_vault_config(segment, dot_globs))
}

/// Are this segment's own arguments a read-only command's (so only its redirections can write)?
/// The check ignores the segment's redirections and unquoted expansion markers, which
/// `is_read_only` refuses on their own.
fn segment_is_read_only_program(seg: &Segment, ctx: &GateCtx) -> bool {
    let mut synth = seg.clone();
    synth.live.clear();
    synth.redirects.clear();
    synth.word_live = vec![false; seg.words.len()];
    shell_readonly::segment_reads(&synth, Some(&ctx.root))
}

/// The raw words of a line the scanner cannot read (a command substitution, backtick or other
/// syntax): the words in write position only — output redirection targets and arguments of a
/// program that is not listed read-only.
fn unreadable_write_candidates(command: &str) -> Vec<String> {
    fn finish_word(
        word: &mut String,
        in_word: &mut bool,
        segment_words: &mut Vec<String>,
        out: &mut Vec<String>,
        expect_target: &mut Option<bool>,
    ) {
        if !*in_word {
            return;
        }
        let w = std::mem::take(word);
        *in_word = false;
        if let Some(write) = expect_target.take() {
            if write {
                out.push(w);
            }
            return;
        }
        segment_words.push(w);
    }
    fn finish_segment(
        segment_words: &mut Vec<String>,
        out: &mut Vec<String>,
        expect_target: &mut Option<bool>,
    ) {
        *expect_target = None;
        if let Some(program) = segment_words.first() {
            let base = basename(program.trim_matches(['"', '\'']));
            if !shell_readonly::is_read_only_program(base) {
                out.extend(
                    segment_words[1..]
                        .iter()
                        .filter(|w| !w.starts_with('-'))
                        .cloned(),
                );
            }
        }
        segment_words.clear();
    }
    let chars: Vec<char> = command.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    let mut segment_words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut expect_target: Option<bool> = None;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\'' => {
                in_word = true;
                i += 1;
                while i < chars.len() && chars[i] != '\'' {
                    word.push(chars[i]);
                    i += 1;
                }
                i += 1;
            }
            '"' => {
                in_word = true;
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    if chars[i] == '\\' && i + 1 < chars.len() {
                        word.push(chars[i + 1]);
                        i += 2;
                    } else {
                        word.push(chars[i]);
                        i += 1;
                    }
                }
                i += 1;
            }
            '\\' => {
                in_word = true;
                if i + 1 < chars.len() {
                    word.push(chars[i + 1]);
                    i += 2;
                } else {
                    i += 1;
                }
            }
            '$' if i + 1 < chars.len() && chars[i + 1] == '(' => {
                in_word = true;
                word.push('$');
                word.push('(');
                i += 2;
                let mut depth = 1usize;
                while i < chars.len() && depth > 0 {
                    match chars[i] {
                        '(' => depth += 1,
                        ')' => depth -= 1,
                        _ => {}
                    }
                    word.push(chars[i]);
                    i += 1;
                }
            }
            '`' => {
                in_word = true;
                word.push('`');
                i += 1;
                while i < chars.len() && chars[i] != '`' {
                    word.push(chars[i]);
                    i += 1;
                }
                if i < chars.len() {
                    word.push('`');
                    i += 1;
                }
            }
            '>' | '<' => {
                finish_word(
                    &mut word,
                    &mut in_word,
                    &mut segment_words,
                    &mut out,
                    &mut expect_target,
                );
                expect_target = Some(c == '>');
                i += 1;
                while i < chars.len() && matches!(chars[i], '>' | '<' | '&' | '|') {
                    i += 1;
                }
            }
            ';' | '&' | '|' | '\n' => {
                finish_word(
                    &mut word,
                    &mut in_word,
                    &mut segment_words,
                    &mut out,
                    &mut expect_target,
                );
                finish_segment(&mut segment_words, &mut out, &mut expect_target);
                i += 1;
            }
            c if c == ' ' || c == '\t' || c == '\r' => {
                finish_word(
                    &mut word,
                    &mut in_word,
                    &mut segment_words,
                    &mut out,
                    &mut expect_target,
                );
                i += 1;
            }
            c => {
                in_word = true;
                word.push(c);
                i += 1;
            }
        }
    }
    finish_word(
        &mut word,
        &mut in_word,
        &mut segment_words,
        &mut out,
        &mut expect_target,
    );
    finish_segment(&mut segment_words, &mut out, &mut expect_target);
    out
}

/// A write command whose write target (an output redirection target, or an argument of a
/// file-writing command) carries a glob or brace that matches `.obsidian`/`.git`: it never becomes
/// an approvable card. Expansions in plain arguments (`printf '2 * 3' > a`) are text the writing
/// program never turns into a path.
fn expands_to_vault_config(command: &str, ctx: &GateCtx) -> bool {
    let home = ctx.home.as_deref();
    let dots = sets_dot_globs(command);
    let Some(segments) = scan_gate(command) else {
        return unreadable_write_candidates(command)
            .iter()
            .any(|word| word_may_spell_vault_config(word, home, dots));
    };
    let (segments, inspected) = super::shell_vars::resolve_literals_and_inspect(segments, command);
    for (seg, view) in segments.iter().zip(&inspected) {
        for (redirect, target) in seg.redirects.iter().zip(&view.redirects) {
            let op = command.get(redirect.start..redirect.end).unwrap_or("");
            if redirect.heredoc.is_none()
                && op.contains('>')
                && redirect.live
                && word_may_spell_vault_config(target, home, dots)
            {
                return true;
            }
        }
        if segment_is_read_only_program(seg, ctx) {
            continue;
        }
        let p = program_index(seg);
        for (i, word) in view.words.iter().enumerate().skip(p + 1) {
            if seg.word_live.get(i).copied().unwrap_or(false)
                && !seg.words[i].starts_with('-')
                && word_may_spell_vault_config(word, home, dots)
            {
                return true;
            }
        }
    }
    false
}

/// The gateway's vault-config guard: a command that writes and names `.obsidian`/`.git` (or the
/// start of one beside an expansion), or a write
/// whose target is a pattern that matches one. What the gate cannot tell (a variable, a command
/// substitution) is a card like any other line.
fn changes_vault_config(command: &str, ctx: &GateCtx) -> bool {
    !shell_readonly::is_read_only_with_home(command, Some(&ctx.root), ctx.home.as_deref())
        && (names_vault_config(command, ctx) || expands_to_vault_config(command, ctx))
}

/// What an agent reads when a file tool names a protected folder of the server.
const PROTECTED_FILES_DENY: &str =
    "This is the server's own folder (its settings and secrets); an agent cannot open it";

const VAULT_CONFIG_DENY: &str = "Writer's vault configuration (.obsidian, .git, .claude settings) cannot be changed from an unattended chat; run it on the desktop";

/// Decide what to do with the shell command `command`. Logs the rule and the program, never the
/// text. The origin policy is composed on top of the normal gate: a hard `Deny` always wins,
/// a gateway call only turns what the normal gate allows or asks into an approval card.
pub fn decide(command: &str, ctx: &GateCtx) -> Decision {
    let cx = Cx {
        ctx,
        pinned: home_pinned(command, ctx),
    };
    let v = judge(command, &cx, &ctx.cwd, 0);
    let normal = v.decision;
    let decision = match ctx.policy {
        ShellPolicy::Normal => normal,
        ShellPolicy::Gateway {
            command_approvals: false,
        } => Decision::Deny {
            reason: "Shell commands are disabled for unattended chats; run it on the desktop"
                .into(),
            redirect: None,
        },
        ShellPolicy::Gateway {
            command_approvals: true,
        } => match normal {
            // hard rules stay hard: the policy never turns a deny into an approvable card
            odd @ Decision::Deny { .. } => odd,
            // a rewrite yielding a vault-config write is denied too; other rewrites stay shown
            // on the card, and every shell call asks
            Decision::Rewrite { command, note, .. } => {
                if changes_vault_config(&command, ctx) {
                    Decision::deny(VAULT_CONFIG_DENY, None)
                } else {
                    Decision::Rewrite {
                        command,
                        note,
                        rest: Rest::Ask,
                    }
                }
            }
            _ if changes_vault_config(command, ctx) => Decision::deny(VAULT_CONFIG_DENY, None),
            _ => Decision::Ask,
        },
        ShellPolicy::GatewayAuto => match normal {
            odd @ Decision::Deny { .. } => odd,
            Decision::Rewrite { command, note, .. } if !changes_vault_config(&command, ctx) => {
                Decision::Rewrite {
                    command,
                    note,
                    rest: Rest::Allow,
                }
            }
            Decision::Allow | Decision::Ask if !changes_vault_config(command, ctx) => {
                Decision::Allow
            }
            _ => Decision::deny(VAULT_CONFIG_DENY, None),
        },
    };
    if !matches!(decision, Decision::Allow | Decision::Ask) {
        log::info!(
            target: "agent",
            "shell gate: {} by rule {} (program {})",
            decision.kind(),
            v.rule,
            v.program.as_deref().unwrap_or("-")
        );
    }
    decision
}

/// What the gate needs from the app, read at each call: a listing is a directory scan, cheap, and
/// a skill switched on or off is seen at once.
#[derive(Debug, Clone, Default)]
pub struct GateData {
    pub data_dir: Option<PathBuf>,
    pub home: Option<PathBuf>,
    pub skills: Vec<SkillFolder>,
    pub network_on: bool,
    /// Host mode: the folders no command may touch ([`GateCtx::protected`]).
    pub protected: Vec<PathBuf>,
    /// Host mode: the folder of the `writer` launcher (`cli_launcher::folder`).
    pub launcher_dir: Option<PathBuf>,
    /// The configured `gateway.command-approvals` (host settings), read at each call.
    pub gateway_command_approvals: bool,
    /// Set by the per-session origin wrapper: `Normal` on the desktop, `Gateway` on host chats.
    pub policy: ShellPolicy,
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

/// A session's origin wrapper: turns the base facts into the origin's shell policy
/// (`Desktop` keeps `Normal`; `HostGateway`/`HostControl` get the gateway policy).
pub struct OriginGateSource {
    pub inner: std::sync::Arc<dyn GateSource>,
    pub origin: super::session::SessionOrigin,
}

impl GateSource for OriginGateSource {
    fn data(&self, root: &Path) -> GateData {
        let mut data = self.inner.data(root);
        data.policy = match self.origin {
            super::session::SessionOrigin::Desktop => ShellPolicy::Normal,
            super::session::SessionOrigin::HostGateway
            | super::session::SessionOrigin::HostControl => ShellPolicy::Gateway {
                command_approvals: data.gateway_command_approvals,
            },
        };
        data
    }
}

/// The facts of a chat in auto mode ([`ShellGate::in_auto`]).
struct InAuto(std::sync::Arc<dyn GateSource>);

impl GateSource for InAuto {
    fn data(&self, root: &Path) -> GateData {
        let mut data = self.0.data(root);
        if matches!(data.policy, ShellPolicy::Gateway { .. }) {
            data.policy = ShellPolicy::GatewayAuto;
        }
        data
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
    /// The user's saved "Always allow" rules for this chat's project (Writer's own store).
    saved: Option<SavedRules>,
    /// The user's "For this chat" rules (kept in memory by the chat, gone with it).
    chat: Option<ChatRules>,
}

/// Reads the saved shell rules of the chat's project, at each call.
pub type SavedRules = std::sync::Arc<dyn Fn() -> Vec<String> + Send + Sync>;

/// Reads the shell rules the user allowed for this chat only (the chat owns them), at each call.
pub type ChatRules = std::sync::Arc<dyn Fn() -> Vec<String> + Send + Sync>;

/// What a backend whose permission ask comes after the pre-run seam (OpenCode: its plugin has
/// already rewritten the command) answers to a shell ask. One decision per call: the plugin and
/// this both come from [`ShellGate::decide`] over the same text, and a rewrite is checked
/// against what the backend asks about, so the two cannot disagree without a refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Asked {
    /// Run it: a read-only command, a rewrite whose rest only reads, or a command a saved rule covers.
    Once,
    /// Refuse it, with the reason the agent reads.
    Reject(String),
    /// The user decides. `command` is what to show when it is not the line the agent typed: the card
    /// shows what will run.
    Card { command: Option<String> },
}

/// The reason of a rewrite the backend did not apply.
pub const NOT_REWRITTEN: &str =
    "Writer could not rewrite this shell command (its check did not apply); run it again";

impl std::fmt::Debug for ShellGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShellGate")
            .field("python", &self.python)
            .finish_non_exhaustive()
    }
}

/// The largest script read to name the packages its header lacks.
const MAX_HEADER_BYTES: u64 = 256 * 1024;

/// `path` with its links followed, as far as it exists.
fn followed(path: &Path) -> PathBuf {
    path.ancestors()
        .find_map(|there| {
            let rest = path.strip_prefix(there).ok()?;
            Some(there.canonicalize().ok()?.join(rest))
        })
        .unwrap_or_else(|| path.to_path_buf())
}

/// Each of `paths` and what it leads to: a protected folder may be a link itself.
fn as_written_and_followed(paths: &[PathBuf]) -> Vec<PathBuf> {
    paths
        .iter()
        .flat_map(|p| [followed(p), p.clone()])
        .collect()
}

/// Host mode: does `path` go through a link of `/proc` to a folder or an open file of a process
/// (`/proc/self/root/data/writer`)? It is another name for every path there is, so none is compared:
/// it is refused. The names may be globs.
fn through_proc(path: &str) -> bool {
    let mut parts = path.split('/').skip(1);
    parts
        .next()
        .is_some_and(|p| glob_segment_matches(p, "proc"))
        && parts.any(|part| {
            let links = ["root", "cwd", "fd", "map_files"];
            links.iter().any(|link| glob_segment_matches(part, link))
        })
}

impl ShellGate {
    /// The folders and files the server keeps from its agents, for a backend's own permission rules
    /// ([`GateCtx::protected`]: one list for the shell, the file tools and the confinement). Empty on
    /// the desktop.
    pub fn protected(&self) -> Vec<PathBuf> {
        self.source.data(&self.root).protected
    }

    /// Why a file tool may not open `paths` (relative to `cwd`; `<folder>/*` is a whole folder), as
    /// written or through a link: one is in a protected folder, or is a folder that holds one.
    /// Reads the disk.
    pub fn refuse_files(&self, cwd: &Path, paths: &[String]) -> Option<&'static str> {
        let protected = as_written_and_followed(&self.protected());
        if protected.is_empty() {
            return None;
        }
        let reached = |path: &String| {
            let (named, whole) = match path.strip_suffix("/*") {
                Some(folder) => (if folder.is_empty() { "/" } else { folder }, true),
                None => (path.as_str(), false),
            };
            let written = skills_run::lexical(&cwd.join(named));
            if through_proc(&written.to_string_lossy()) {
                return true;
            }
            [followed(&cwd.join(named)), written].iter().any(|p| {
                protected
                    .iter()
                    .any(|kept| p.starts_with(kept) || (whole && kept.starts_with(p)))
            })
        };
        paths.iter().any(reached).then(|| {
            log::info!(target: "agent", "shell gate: deny by rule protected (a file tool)");
            PROTECTED_FILES_DENY
        })
    }

    /// The decision on an edit tool's call in an unattended chat, whatever its permission mode: a
    /// file of the vault's configuration (`vault_ops::writes_protected`) is refused. `paths` are the
    /// files the call names; one that names none cannot be checked and is refused as well.
    pub fn decide_edit(&self, paths: &[&str]) -> Decision {
        let protected =
            |path: &&str| crate::vault_ops::writes_protected(&self.root, &self.cwd, path);
        if paths.is_empty() {
            Decision::deny("Writer could not read which file this call changes", None)
        } else if paths.iter().any(protected) {
            log::info!(target: "agent", "shell gate: deny by rule vault-config (an edit tool)");
            Decision::deny(VAULT_CONFIG_DENY, None)
        } else {
            Decision::Allow
        }
    }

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
            saved: None,
            chat: None,
        }
    }

    /// The gate of an agent that is told `guidance`: Python is rewritten only while a Writer tool
    /// replaces it (the features' denied commands name it).
    pub fn for_agent(
        source: std::sync::Arc<dyn GateSource>,
        root: PathBuf,
        cwd: PathBuf,
        guidance: &crate::features::guidance::Guidance,
    ) -> Self {
        let python = guidance.shell_denied.iter().any(|c| is_gated_pattern(c));
        Self::new(source, root, cwd, python, guidance.shell_patterns())
    }

    /// This gate for one call of a chat that is in auto mode now (`auto`) or not: on a server auto
    /// follows the gate alone, and `gateway.command-approvals` decides in the other modes. The same
    /// gate on the desktop.
    pub fn in_auto(mut self, auto: bool) -> Self {
        if auto {
            self.source = std::sync::Arc::new(InAuto(self.source));
        }
        self
    }

    /// The saved "Always allow" rules this gate honours, read at each ask. They come after the
    /// decision: a deny or a rewrite is never overridden by a rule.
    pub fn with_saved(mut self, saved: SavedRules) -> Self {
        self.saved = Some(saved);
        self
    }

    /// The chat's own "For this chat" rules (the chat keeps the list).
    pub fn with_chat_rules(mut self, chat: ChatRules) -> Self {
        self.chat = Some(chat);
        self
    }

    /// Does a rule the user allowed cover the whole command (`bash_rules::covered_by`): the
    /// project's saved rules and the chat's own. Private: a caller asks [`ShellGate::answer_ask`],
    /// which puts the decision first.
    fn saved_rule_covers(&self, command: &str, rewritten: bool) -> bool {
        let mut rules = self.saved.as_ref().map(|r| r()).unwrap_or_default();
        if let Some(own) = &self.chat {
            rules.extend(own());
        }
        // on a line Writer rewrote the segment it generated is not the user's to allow: only the
        // rest is read against the rules. A line the agent typed is judged whole.
        let judged = rewritten
            .then(|| rest_of_rewritten_line(command))
            .flatten()
            .unwrap_or_else(|| command.to_string());
        super::bash_rules::covered_by(&rules, &judged, &self.root)
    }

    /// The answer to a backend's shell ask. `typed` is the command as the agent wrote it,
    /// `resources` what the backend asks about (verbatim pieces of the command that will run:
    /// OpenCode lists the commands of the line that are not read-only, after the plugin's rewrite).
    /// The saved rules and the chat's own ("For this chat") are both read here.
    ///
    /// - deny: refused, whatever a rule says;
    /// - read-only: run;
    /// - ask: run when a saved rule covers it, else the card;
    /// - rewrite: the backend must be asking about the rewritten line (every resource is a piece
    ///   of it), else it was not applied and the call is refused. The rest of the line then
    ///   decides as it would alone: read-only runs (the run is the app's own card), anything else
    ///   is the card, over the rewritten line, unless a saved rule covers that line.
    pub fn answer_ask(&self, typed: &str, resources: &[String]) -> Asked {
        let d = self.decide_policy(typed);
        self.answer_with(d.decision, d.gateway, typed, resources)
    }

    /// [`Self::answer_ask`] where the caller already read the gateway flag from the same policy
    /// snapshot it used to pick the step (OpenCode's permission step), still one decision read.
    pub fn answer_ask_with_gateway(
        &self,
        typed: &str,
        resources: &[String],
        gateway: bool,
    ) -> Asked {
        let decision = self.decide(typed);
        self.answer_with(decision, gateway, typed, resources)
    }

    fn answer_with(
        &self,
        decision: Decision,
        gateway: bool,
        typed: &str,
        resources: &[String],
    ) -> Asked {
        match decision {
            Decision::Deny { reason, .. } => Asked::Reject(reason),
            // the gateway policy puts every shell call on a card when approvals are on, unless the
            // user said not to ask again: a mode never answers it
            Decision::Allow | Decision::Ask if gateway => self.gateway_card(typed, resources),
            Decision::Allow => Asked::Once,
            Decision::Ask => {
                if self.saved_rule_covers(typed, false) {
                    Asked::Once
                } else {
                    Asked::Card { command: None }
                }
            }
            Decision::Rewrite { command, rest, .. } => {
                let applied = rewritten_resources_ok(&command, resources);
                if !applied {
                    Asked::Reject(NOT_REWRITTEN.to_string())
                } else if (rest == Rest::Allow && !gateway)
                    || self.saved_rule_covers(&command, true)
                {
                    Asked::Once
                } else {
                    Asked::Card {
                        command: Some(command),
                    }
                }
            }
        }
    }

    /// The card of a gateway chat for a line the gate leaves as it is. The backend asks about what
    /// will run: where that is not in `typed` (its plugin answered otherwise than this gate, or the
    /// command was never seen), the card shows what will run, and what the gate denies is refused.
    fn gateway_card(&self, typed: &str, resources: &[String]) -> Asked {
        if resources.iter().all(|r| typed.contains(r.trim())) {
            return if self.saved_rule_covers(typed, false) {
                Asked::Once
            } else {
                Asked::Card { command: None }
            };
        }
        for running in resources {
            if let Decision::Deny { reason, .. } = self.decide(running) {
                return Asked::Reject(reason);
            }
        }
        Asked::Card {
            command: Some(resources.join("\n")),
        }
    }

    /// Applies deterministic literal rewrites to a codemode script (`execute` input) before
    /// it runs: each literal `tools.shell({command: ...})` whose command the one shell
    /// decision rewrites (`writer run_python ...`, a skill's `writer skill_run ...`) has
    /// that literal substituted. Allow, ask and deny literals are left as written, and a shell
    /// call built dynamically (a variable, a concatenation, a template interpolation) is
    /// never refused here: every inner shell call reaches the runtime shell gate and the
    /// permission flow, which decide the actual command. A `shell` reached other than as
    /// `tools.shell` (a destructured alias) is not seen here; the runtime hook sees it.
    pub fn codemode_decide(&self, code: &str) -> CodemodeDecision {
        let mut edits: Vec<(usize, usize, String)> = Vec::new();
        for site in codemode_shell_sites(code) {
            if let Decision::Rewrite { command, .. } = self.decide(&site.text) {
                edits.push((
                    site.start,
                    site.end,
                    serde_json::to_string(&command).expect("a shell command serializes"),
                ));
            }
        }
        // nested shell calls can attribute one literal to two calls: identical spans are
        // one edit; partly overlapping spans are skipped and left to the runtime gate
        edits.sort_by_key(|(start, end, _)| (*start, *end));
        edits.dedup();
        let mut kept: Vec<(usize, usize, String)> = Vec::new();
        for edit in edits {
            if kept.last().is_some_and(|last| edit.0 < last.1) {
                continue;
            }
            kept.push(edit);
        }
        if kept.is_empty() {
            return CodemodeDecision::Allow;
        }
        let mut out = code.to_string();
        for (start, end, replacement) in kept.into_iter().rev() {
            out.replace_range(start..end, &replacement);
        }
        CodemodeDecision::Rewrite { code: out }
    }

    /// Whether this gate rewrites shell Python.
    pub fn python(&self) -> bool {
        self.python
    }

    /// Does this gate's origin ask for an explicit card for every shell call (`Gateway` policy
    /// with approvals on)? The Claude hook turns `Ask` into `permissionDecision: "ask"` then.
    pub fn forces_ask(&self) -> bool {
        matches!(
            self.source.data(&self.root).policy,
            ShellPolicy::Gateway {
                command_approvals: true
            }
        )
    }

    /// Is this gate a host chat's gateway policy (either approval setting)? Outside auto
    /// ([`Self::in_auto`]) it asks for the card on every shell call no rule of the user covers when
    /// approvals are on, and refuses them all when off; a mode never answers a shell call on its
    /// behalf.
    pub fn is_gateway(&self) -> bool {
        matches!(
            self.source.data(&self.root).policy,
            ShellPolicy::Gateway { .. } | ShellPolicy::GatewayAuto
        )
    }

    /// The decision and the policy flags from ONE GateData read (issue #121 S9): the Claude hook
    /// needs both together so a live approvals toggle can never split them.
    pub fn decide_policy(&self, command: &str) -> ShellDecision {
        let data = self.source.data(&self.root);
        let force_ask = matches!(
            data.policy,
            ShellPolicy::Gateway {
                command_approvals: true
            }
        );
        let gateway = matches!(data.policy, ShellPolicy::Gateway { .. });
        let decision = self.decide_with_data(data, command);
        ShellDecision {
            decision,
            force_ask,
            gateway,
        }
    }

    fn decide_with_data(&self, data: GateData, command: &str) -> Decision {
        let read = |p: &Path| {
            let meta = std::fs::metadata(p).ok()?;
            // a regular file only: opening a FIFO would wait for a writer
            (meta.is_file() && meta.len() <= MAX_HEADER_BYTES)
                .then(|| std::fs::read_to_string(p).ok())
                .flatten()
        };
        let ctx = GateCtx {
            root: self.root.clone(),
            cwd: self.cwd.clone(),
            home: data.home,
            data_dir: data.data_dir,
            protected: data.protected,
            launcher_dir: data.launcher_dir,
            skills: data.skills,
            python: self.python,
            network_on: data.network_on,
            denied: self.denied.clone(),
            script_text: Some(&read),
            policy: data.policy,
        };
        decide(command, &ctx)
    }

    pub fn decide(&self, command: &str) -> Decision {
        self.decide_policy(command).decision
    }
}

/// A shell decision together with the origin policy flags it was taken under (S9).
#[derive(Debug, Clone)]
pub struct ShellDecision {
    pub decision: Decision,
    pub force_ask: bool,
    pub gateway: bool,
}

/// The verbatim text of each command of `line` as a backend lists it in a permission ask: from
/// its first word (or redirection) to its last, redirections included, a here-document's body
/// not, with the command's own segment.
fn command_slices(line: &str) -> Option<Vec<(&str, Segment)>> {
    let segments = scan_gate(line)?;
    Some(
        segments
            .into_iter()
            .filter_map(|seg| {
                let starts = seg
                    .spans
                    .iter()
                    .map(|s| s.0)
                    .chain(seg.redirects.iter().map(|r| r.start));
                let ends = seg
                    .spans
                    .iter()
                    .map(|s| s.1)
                    .chain(seg.redirects.iter().map(|r| r.end));
                let (start, end) = (starts.min()?, ends.max()?);
                Some((&line[start..end], seg))
            })
            .collect(),
    )
}

/// Is a backend's ask about the rewritten `command`? Each resource must be exactly the text of
/// one command of the rewritten line (not a piece of a here-document's body, not a piece of a
/// word), and there must be one: so an ask about the typed line, which the plugin did not
/// rewrite, is never taken for the rewrite.
fn rewritten_resources_ok(command: &str, resources: &[String]) -> bool {
    let Some(slices) = command_slices(command) else {
        return false;
    };
    !resources.is_empty()
        && resources
            .iter()
            .all(|r| slices.iter().any(|(text, _)| *text == r.as_str()))
}

/// The commands of a line the gate rewrote that Writer did not generate, joined: `None` when the
/// line has no segment Writer generated (`writer run_python ...`, `writer skill_run ...`). A card
/// offers "Always allow" rules for this rest only, never a rule that would match the generated
/// segment (a `writer *` rule would allow every later rewrite).
pub fn rest_of_rewritten_line(command: &str) -> Option<String> {
    let slices = command_slices(command)?;
    let generated = |seg: &Segment| {
        seg.words.first().is_some_and(|w| basename(w) == "writer")
            && seg
                .words
                .get(1)
                .is_some_and(|w| matches!(w.as_str(), "run_python" | "skill_run"))
    };
    if !slices.iter().any(|(_, seg)| generated(seg)) {
        return None;
    }
    Some(
        slices
            .iter()
            .filter(|(_, seg)| !generated(seg))
            .map(|(text, _)| *text)
            .collect::<Vec<_>>()
            .join("; "),
    )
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

/// `python`, `python3`, `python3.12`, `python3.13t`, `pythonw3`, `pypy3`, `ipython`, `py`: the
/// programs that run Python code.
fn is_python(name: &str) -> bool {
    let base = basename(name);
    if base == "py" {
        return true;
    }
    ["python", "pypy", "ipython"].iter().any(|stem| {
        base.strip_prefix(stem).is_some_and(|rest| {
            rest.chars()
                .all(|c| c.is_ascii_digit() || matches!(c, '.' | 't' | 'w' | 'd'))
                && !rest.starts_with('.')
                && !rest.ends_with('.')
        })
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

/// Where the word `word` points when the shell is in `cwd`, `None` when that is not known.
fn resolve(word: &str, cwd: Option<&Path>, ctx: &Cx) -> Option<PathBuf> {
    if word.is_empty() || word.contains('\0') {
        return None;
    }
    if let Some(rest) = word.strip_prefix("~/").or((word == "~").then_some("")) {
        return Some(skills_run::lexical(&ctx.home.as_ref()?.join(rest)));
    }
    if word.starts_with('~') {
        return None;
    }
    let p = Path::new(word);
    if p.is_absolute() {
        return Some(skills_run::lexical(p));
    }
    Some(skills_run::lexical(&cwd?.join(p)))
}

/// A skill and the path under its folder that `path` is.
struct InSkill<'a> {
    skill: &'a SkillFolder,
    rel: String,
}

fn in_skill<'a>(ctx: &'a Cx, path: &Path) -> Option<InSkill<'a>> {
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
fn names_gated(text: &str, ctx: &Cx) -> bool {
    (ctx.python && names_python(text)) || names_skill(text, ctx)
}

fn names_python(text: &str) -> bool {
    in_either_reading(text, |text| {
        text.split(|c: char| {
            c.is_whitespace() || "'\"`$(){}<>|&;=,:".contains(c) || c == '\\' || c == '!'
        })
        .filter(|t| !t.is_empty())
        .any(|t| is_python(t) || is_pip(t) || basename(t) == "uvx" || basename(t) == "uv")
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum JsCtx {
    Code,
    Single,
    Double,
    Template,
    LineComment,
    BlockComment,
}

/// One literal `tools.shell(...)` call found in a script, in code position (never inside a
/// string the script itself carries): its `command` string with the span including its
/// quotes. Dynamic commands are not sites.
struct ShellSite {
    start: usize,
    end: usize,
    text: String,
}

/// The literal `tools.shell(...)` calls of a codemode script, by a small scan that knows JS
/// strings and template interpolations well enough to tell code from data and to find each
/// call's closing paren. A call whose parens do not balance, whose command is built, or whose
/// argument is not `command: <literal>` (or a positional literal) is skipped.
fn codemode_shell_sites(code: &str) -> Vec<ShellSite> {
    let chars: Vec<(usize, char)> = code.char_indices().collect();
    let mut sites = Vec::new();
    let mut ctx = JsCtx::Code;
    let mut interp: Vec<usize> = Vec::new();
    let mut brace = 0usize;
    let mut i = 0usize;
    while i < chars.len() {
        let (pos, c) = chars[i];
        match ctx {
            JsCtx::Code => {
                if c == '/' && chars.get(i + 1).is_some_and(|(_, n)| *n == '/') {
                    ctx = JsCtx::LineComment;
                    i += 1;
                    i += 1;
                    continue;
                }
                if c == '/' && chars.get(i + 1).is_some_and(|(_, n)| *n == '*') {
                    ctx = JsCtx::BlockComment;
                    i += 1;
                    i += 1;
                    continue;
                }
                if c == '.' && code[pos..].starts_with(".shell") {
                    let mut j = i + ".shell".len();
                    while j < chars.len() && chars[j].1.is_whitespace() {
                        j += 1;
                    }
                    if j < chars.len() && chars[j].1 == '(' {
                        if let Some(close) = matching_paren(&chars, j) {
                            if let Some(site) = shell_site(code, &chars, j, close) {
                                sites.push(site);
                            }
                        }
                    }
                }
                match c {
                    '\'' => ctx = JsCtx::Single,
                    '"' => ctx = JsCtx::Double,
                    '`' => ctx = JsCtx::Template,
                    '{' => brace += 1,
                    '}' => {
                        if brace == 0 {
                            if let Some(saved) = interp.pop() {
                                brace = saved;
                                ctx = JsCtx::Template;
                            }
                        } else {
                            brace -= 1;
                        }
                    }
                    _ => {}
                }
            }
            JsCtx::LineComment => {
                if c == '\n' {
                    ctx = JsCtx::Code;
                }
            }
            JsCtx::BlockComment => {
                if c == '*' && chars.get(i + 1).is_some_and(|(_, n)| *n == '/') {
                    ctx = JsCtx::Code;
                    i += 1;
                }
            }
            JsCtx::Single | JsCtx::Double => {
                let quote = if ctx == JsCtx::Single { '\'' } else { '"' };
                if c == '\\' {
                    i += 1;
                } else if c == quote {
                    ctx = JsCtx::Code;
                }
            }
            JsCtx::Template => {
                if c == '\\' {
                    i += 1;
                } else if c == '`' {
                    ctx = JsCtx::Code;
                } else if c == '$' && chars.get(i + 1).is_some_and(|(_, n)| *n == '{') {
                    interp.push(brace);
                    brace = 0;
                    i += 1;
                    ctx = JsCtx::Code;
                }
            }
        }
        i += 1;
    }
    sites
}

/// The index (in `chars`) of the paren closing the one at `open`, strings and template
/// interpolations skipped as in [`codemode_shell_sites`].
fn matching_paren(chars: &[(usize, char)], open: usize) -> Option<usize> {
    let mut ctx = JsCtx::Code;
    let mut interp: Vec<usize> = Vec::new();
    let mut brace = 0usize;
    let mut depth = 0usize;
    let mut i = open;
    while i < chars.len() {
        let c = chars[i].1;
        if ctx == JsCtx::Code && c == '/' && chars.get(i + 1).is_some_and(|(_, n)| *n == '/') {
            ctx = JsCtx::LineComment;
            i += 2;
            continue;
        }
        if ctx == JsCtx::Code && c == '/' && chars.get(i + 1).is_some_and(|(_, n)| *n == '*') {
            ctx = JsCtx::BlockComment;
            i += 2;
            continue;
        }
        match ctx {
            JsCtx::LineComment => {
                if c == '\n' {
                    ctx = JsCtx::Code;
                }
            }
            JsCtx::BlockComment => {
                if c == '*' && chars.get(i + 1).is_some_and(|(_, n)| *n == '/') {
                    ctx = JsCtx::Code;
                    i += 1;
                }
            }
            JsCtx::Code => match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i);
                    }
                }
                '\'' => ctx = JsCtx::Single,
                '"' => ctx = JsCtx::Double,
                '`' => ctx = JsCtx::Template,
                '{' => brace += 1,
                '}' => {
                    if brace == 0 {
                        if let Some(saved) = interp.pop() {
                            brace = saved;
                            ctx = JsCtx::Template;
                        }
                    } else {
                        brace -= 1;
                    }
                }
                _ => {}
            },
            JsCtx::Single | JsCtx::Double => {
                let quote = if ctx == JsCtx::Single { '\'' } else { '"' };
                if c == '\\' {
                    i += 1;
                } else if c == quote {
                    ctx = JsCtx::Code;
                }
            }
            JsCtx::Template => {
                if c == '\\' {
                    i += 1;
                } else if c == '`' {
                    ctx = JsCtx::Code;
                } else if c == '$' && chars.get(i + 1).is_some_and(|(_, n)| *n == '{') {
                    interp.push(brace);
                    brace = 0;
                    i += 1;
                    ctx = JsCtx::Code;
                }
            }
        }
        i += 1;
    }
    None
}

/// The one shell call whose argument spans `chars[open..=close]`: its literal `command`
/// (a positional string counts), or `None` when the command is built at run time.
fn shell_site(code: &str, chars: &[(usize, char)], open: usize, close: usize) -> Option<ShellSite> {
    let literal = |at: usize| {
        match parse_js_literal(code, chars, at) {
            // the literal must end the command value: what follows it inside the argument
            // may only separate properties (`command: "ls" + suffix` is built, not read)
            Some((start, end, next, text)) => {
                let mut j = next;
                while j < close && chars[j].1.is_whitespace() {
                    j += 1;
                }
                if j < close && !matches!(chars[j].1, ',' | '}' | ')') {
                    None
                } else {
                    Some(ShellSite { start, end, text })
                }
            }
            None => None,
        }
    };
    let mut i = open + 1;
    while i < close && chars[i].1.is_whitespace() {
        i += 1;
    }
    if i < close && matches!(chars[i].1, '\'' | '"' | '`') {
        return literal(i);
    }
    let mut ctx = JsCtx::Code;
    let mut interp: Vec<usize> = Vec::new();
    let mut brace = 0usize;
    let mut ident = String::new();
    while i < close {
        let c = chars[i].1;
        match ctx {
            JsCtx::LineComment => {
                if c == '\n' {
                    ctx = JsCtx::Code;
                }
            }
            JsCtx::BlockComment => {
                if c == '*' && chars.get(i + 1).is_some_and(|(_, n)| *n == '/') {
                    ctx = JsCtx::Code;
                    i += 1;
                }
            }
            JsCtx::Code => {
                if c == '/' && chars.get(i + 1).is_some_and(|(_, n)| *n == '/') {
                    ctx = JsCtx::LineComment;
                    ident.clear();
                    i += 2;
                    continue;
                }
                if c == '/' && chars.get(i + 1).is_some_and(|(_, n)| *n == '*') {
                    ctx = JsCtx::BlockComment;
                    ident.clear();
                    i += 2;
                    continue;
                }
                if c.is_ascii_alphanumeric() || c == '_' || c == '$' {
                    ident.push(c);
                } else {
                    let hit = ident == "command";
                    ident.clear();
                    if hit {
                        let mut j = i;
                        while j < close && chars[j].1.is_whitespace() {
                            j += 1;
                        }
                        if j < close && chars[j].1 == ':' {
                            j += 1;
                            while j < close && chars[j].1.is_whitespace() {
                                j += 1;
                            }
                            if j < close && matches!(chars[j].1, '\'' | '"' | '`') {
                                return literal(j);
                            }
                            return None;
                        }
                    }
                    match c {
                        '\'' => ctx = JsCtx::Single,
                        '"' => ctx = JsCtx::Double,
                        '`' => ctx = JsCtx::Template,
                        '{' => brace += 1,
                        '}' => {
                            if brace == 0 {
                                if let Some(saved) = interp.pop() {
                                    brace = saved;
                                    ctx = JsCtx::Template;
                                }
                            } else {
                                brace -= 1;
                            }
                        }
                        _ => {}
                    }
                }
            }
            JsCtx::Single | JsCtx::Double => {
                let quote = if ctx == JsCtx::Single { '\'' } else { '"' };
                if c == '\\' {
                    i += 1;
                } else if c == quote {
                    ctx = JsCtx::Code;
                }
            }
            JsCtx::Template => {
                if c == '\\' {
                    i += 1;
                } else if c == '`' {
                    ctx = JsCtx::Code;
                } else if c == '$' && chars.get(i + 1).is_some_and(|(_, n)| *n == '{') {
                    interp.push(brace);
                    brace = 0;
                    i += 1;
                    ctx = JsCtx::Code;
                }
            }
        }
        i += 1;
    }
    None
}

/// The JS string literal starting at `chars[start]` (a quote): its span including the
/// quotes and its decoded text, or `None` when it never ends or interpolates (`${` in a
/// template). Escapes decode the common forms; an unrecognized one is the escaped char.
fn parse_js_literal(
    _code: &str,
    chars: &[(usize, char)],
    start: usize,
) -> Option<(usize, usize, usize, String)> {
    let (start_byte, quote) = chars[start];
    let mut out = String::new();
    let mut i = start + 1;
    let hex = |at: usize, n: usize| -> Option<u32> {
        let mut v = 0u32;
        for k in 0..n {
            v = v * 16 + chars.get(at + k)?.1.to_digit(16)?;
        }
        Some(v)
    };
    while i < chars.len() {
        let c = chars[i].1;
        if c == '\\' {
            let n = chars.get(i + 1)?.1;
            match n {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'b' => out.push('\u{8}'),
                'f' => out.push('\u{c}'),
                'v' => out.push('\u{b}'),
                '0' => out.push('\0'),
                '\n' => {}
                '\r' => {
                    if chars.get(i + 2).is_some_and(|(_, n)| *n == '\n') {
                        i += 1;
                    }
                }
                'x' => {
                    let v = hex(i + 2, 2)?;
                    out.push(char::from_u32(v).unwrap_or('\u{fffd}'));
                    i += 2;
                }
                'u' => {
                    if chars.get(i + 2).is_some_and(|(_, c)| *c == '{') {
                        let mut j = i + 3;
                        let mut digits = String::new();
                        while j < chars.len() && chars[j].1 != '}' {
                            digits.push(chars[j].1);
                            j += 1;
                        }
                        let v = u32::from_str_radix(&digits, 16).ok()?;
                        out.push(char::from_u32(v).unwrap_or('\u{fffd}'));
                        i = j;
                    } else {
                        let v = hex(i + 2, 4)?;
                        out.push(char::from_u32(v).unwrap_or('\u{fffd}'));
                        i += 4;
                    }
                }
                other => out.push(other),
            }
            i += 2;
            continue;
        }
        if quote == '`' && c == '$' && chars.get(i + 1).is_some_and(|(_, n)| *n == '{') {
            return None;
        }
        if c == quote {
            return Some((start_byte, chars[i].0 + c.len_utf8(), i + 1, out));
        }
        out.push(c);
        i += 1;
    }
    None
}

fn names_skill(text: &str, ctx: &Cx) -> bool {
    let text = &join_continued_lines(text);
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
    join_continued_lines(text)
        .chars()
        .filter(|c| !matches!(c, '\\' | '\'' | '"'))
        .collect()
}

// ---- the secret rules -------------------------------------------------------------------------

/// How the data folder's names compare: without case, as macOS's default file system opens
/// `Computer.Writer.App/IPC` as the real folder (the one fold of `touches_secrets`,
/// `live_word_in_data_dir` and `word_in_ipc`; strict on Linux too, where it only over-refuses).
fn fold(text: &str) -> String {
    text.to_lowercase()
}

/// Does `text` name `path` as a path (not as a prefix of a longer name: `/data/writer` is not
/// mentioned by `/data/writer-old`)?
fn mentions_path(text: &str, path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    let mut from = 0;
    while let Some(i) = text[from..].find(path) {
        let at = from + i;
        let end = at + path.len();
        let next = text[end..].chars().next();
        // Inverted boundary (issue #120 D1): the path matched unless the next character can
        // continue a file name (letter/digit, `-` or `_`; `.` still separates a sibling file
        // name). So `path.join("<ipc>","ipc.token")`, `'<ipc>'+…`, a heredoc body and
        // `/data/writer-old` all behave: the first three name the folder, the last does not.
        if !next.is_some_and(|c| c.is_alphanumeric() || matches!(c, '-' | '_')) {
            return true;
        }
        from = at + 1;
    }
    false
}

/// Writer's IPC folder or a keychain tool, named anywhere in the text.
fn touches_secrets(text: &str, ctx: &GateCtx) -> bool {
    let flat = unquote(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if KEYCHAIN_CLI_DENIED.iter().any(|p| glob(p, &flat)) {
        return true;
    }
    let mut forms: Vec<String> = if ctx.on_host() {
        protected_spellings(ctx)
    } else {
        data_dir_spellings(ctx)
            .into_iter()
            .map(|s| format!("{}/ipc", s.text))
            .collect()
    };
    // a relative form, once the shell has moved somewhere the gate cannot follow. Desktop only:
    // on the host the data dir's leaf is the plain word `writer` (the CLI on PATH), so relative
    // paths into the data dir are caught by `word_in_protected` instead.
    if !ctx.on_host() {
        if let Some(leaf) = data_dir_leaf(ctx) {
            forms.push(format!("{leaf}/ipc"));
        }
    }
    let flat = fold(&flat);
    forms.iter().any(|f| mentions_path(&flat, &fold(f)))
}

/// The data folder's own name (`computer.writer.app`).
fn data_dir_leaf<'a>(ctx: &'a GateCtx) -> Option<&'a str> {
    ctx.data_dir
        .as_ref()
        .and_then(|d| d.file_name())
        .and_then(|n| n.to_str())
}

/// Does an unreadable line name the app data folder: its canonical path (or a home spelling),
/// matched as a path, and on the desktop its leaf name too. On the host the leaf is the plain
/// word `writer`, so only the full data-dir path counts.
fn names_data_dir(text: &str, ctx: &GateCtx) -> bool {
    let flat = fold(text);
    let names = |form: &str| mentions_path(&flat, &fold(form));
    data_dir_spellings(ctx).iter().any(|s| names(&s.text))
        || protected_spellings(ctx).iter().any(|s| names(s))
        || (!ctx.on_host()
            && data_dir_leaf(ctx).is_some_and(|leaf| mentions_path(&flat, &fold(leaf))))
}

/// Where the data-dir leaf ends in a folded shell word, matched at a path-component boundary
/// (before: start or `/`; after: end, `/` or a glob wildcard). On the host the leaf `writer` is
/// a plain word too, so it counts only on a path (a `/` before or after it): a bare word or a
/// file named `writer.md` is not the data dir.
fn data_leaf_end(word: &str, leaf: &str, host: bool) -> Option<usize> {
    if leaf.is_empty() {
        return None;
    }
    let mut from = 0;
    while let Some(rel) = word[from..].find(leaf) {
        let at = from + rel;
        let end = at + leaf.len();
        let before = word[..at].chars().next_back();
        let after = word[end..].chars().next();
        // expansion and glob characters around the leaf still name the folder (issue #121 S5):
        // `*computer.writer.app`, `computer.writer.app{,}`, `computer.writer.app$E`,
        // `/data/writer{,}/...`, `/data/*writer/...` (leading glob) and similar shell spellings
        let before_ok =
            before.is_none_or(|c| matches!(c, '/' | '*' | '?' | '[' | ']' | '}' | '{' | '$' | '`'));
        let after_ok = after.is_none_or(|c| {
            matches!(
                c,
                '/' | '*'
                    | '?'
                    | '['
                    | ']'
                    | '{'
                    | '}'
                    | '$'
                    | '`'
                    | ':'
                    | ','
                    | ')'
                    | ';'
                    | '|'
                    | '&'
                    | '>'
            )
        });
        let host_path = !host
            || before == Some('/')
            || matches!(after, Some('/' | '{' | '}'))
            || after == Some('/');
        if before_ok && after_ok && host_path {
            return Some(end);
        }
        from = end;
    }
    None
}

/// One way a shell word spells the app data folder.
struct Spelling {
    text: String,
    /// What the word's own text, quotes included, must start with for the shell to expand it
    /// through `HOME` (`None`: a literal path). A quoted or escaped `$` or `~` is no expansion:
    /// the shell reads a file of the current folder.
    raw_starts: Option<&'static [&'static str]>,
}

/// The one list of how a shell word spells the app data folder: its literal path, then the
/// forms through the home folder (`~/rel`, `$HOME/rel`, `${HOME}/rel`). The secret rules refuse
/// its `ipc/`, the Writer launcher is `<spelling>/bin/writer`.
fn data_dir_spellings(ctx: &GateCtx) -> Vec<Spelling> {
    ctx.data_dir
        .as_deref()
        .map(|d| spellings(d, ctx))
        .unwrap_or_default()
}

/// Host mode: every protected folder in each way the line may write it.
fn protected_spellings(ctx: &GateCtx) -> Vec<String> {
    let all = ctx.protected.iter().flat_map(|p| spellings(p, ctx));
    all.map(|s| s.text).collect()
}

/// A folder as it is and, below the home, in the home's spellings.
fn spellings(folder: &Path, ctx: &GateCtx) -> Vec<Spelling> {
    let Some(data) = folder.to_str() else {
        return Vec::new();
    };
    let mut forms = vec![Spelling {
        text: data.to_string(),
        raw_starts: None,
    }];
    if let Some(rel) = ctx
        .home
        .as_ref()
        .and_then(|h| Path::new(data).strip_prefix(h).ok())
        .and_then(|r| r.to_str())
    {
        let homes: [(&str, &'static [&'static str]); 3] = [
            ("~", &["~/"]),
            ("$HOME", &["$HOME/", "\"$HOME/"]),
            ("${HOME}", &["${HOME}/", "\"${HOME}/"]),
        ];
        for (home, raw) in homes {
            forms.push(Spelling {
                text: format!("{home}/{rel}"),
                raw_starts: Some(raw),
            });
        }
    }
    forms
}

/// Is the word exactly the Writer launcher (`<app data>/bin/writer`), in one of the spellings of
/// the data folder? `raw` is the word as written (quotes included). Nothing else under the folder
/// is: not `bin/writer-x`, not `bin/writer/../ipc`. A home form counts only when `pinned` (the
/// line cannot have changed `HOME`) and the word is written as an expansion.
/// Do `a` and `b` name the same path the way `Path` equality does: repeated separators and
/// interior `.` components ignored, `..` never resolved, a leading `/` or `./` kept apart.
fn same_path(a: &str, b: &str) -> bool {
    let parts = |t: &str| -> Vec<String> {
        t.split('/')
            .filter(|c| !c.is_empty() && *c != ".")
            .map(str::to_string)
            .collect()
    };
    let lead = |t: &str| (t.starts_with('/'), t.starts_with("./"));
    lead(a) == lead(b) && parts(a) == parts(b)
}

fn is_writer_launcher(word: &str, raw: &str, ctx: &GateCtx, pinned: bool) -> bool {
    data_dir_spellings(ctx).iter().any(|s| {
        same_path(word, &format!("{}/bin/writer", s.text))
            && s.raw_starts
                .is_none_or(|starts| pinned && starts.iter().any(|p| raw.starts_with(p)))
    }) || ctx
        .launcher_dir
        .as_ref()
        .and_then(|bin| bin.to_str())
        .is_some_and(|bin| same_path(word, &format!("{}/writer", bin.trim_end_matches('/'))))
}

/// A word that starts with `~` but is written quoted or escaped (`'~/x'`, `\\~/x`) is no tilde
/// expansion: the shell reads a file of the current folder, which is what `./~/x` says.
fn unexpand_tildes(segments: &mut [Segment], whole: &str) {
    for seg in segments {
        for i in 0..seg.words.len() {
            if seg.words[i].starts_with('~') && !raw_word(seg, i, whole).starts_with('~') {
                seg.words[i] = format!("./{}", seg.words[i]);
            }
        }
    }
}

/// The word `i` of `seg` as it is written in `whole`, its line continuations removed (one inside
/// single quotes too: no reader asks about the inside of a quoted word).
pub(super) fn raw_word(seg: &Segment, i: usize, whole: &str) -> String {
    let written = seg.spans.get(i).and_then(|&(s, e)| whole.get(s..e));
    join_continued_lines(written.unwrap_or(""))
}

/// Can a word spelled through `HOME` be read as the real home on this line? The line never
/// writes `HOME` (its text, without quotes and escapes and with the plain reads `$HOME` and
/// `${HOME}` taken out, has no `HOME`), and every segment is either a call of the launcher, a
/// `cd` to a literal folder or a read-only command (`shell_readonly`): nothing in the line can
/// assign a variable another way (`declare "${V}ME=..."`, `eval`, `printf -v`, `read`).
fn home_pinned(command: &str, ctx: &GateCtx) -> bool {
    if unquote(command)
        .replace("${HOME}", "")
        .replace("$HOME", "")
        .contains("HOME")
    {
        return false;
    }
    let Some(segments) = super::bash_rules::scan_gate(command) else {
        return false;
    };
    segments.iter().all(|seg| {
        let p = program_index(seg);
        let launcher = seg
            .words
            .get(p)
            .is_some_and(|w| is_writer_launcher(w, &raw_word(seg, p, command), ctx, true));
        let literal_cd = seg.words.first().is_some_and(|w| w == "cd")
            && seg.words.len() == 2
            && !seg.word_live[1];
        launcher
            || literal_cd
            || super::shell_readonly::segment_reads(seg, Some(ctx.root.as_path()))
    })
}

/// The keychain tool's subcommands that read or hand out a secret.
const KEYCHAIN_WORDS: &[&str] = &[
    "find-generic-password",
    "find-internet-password",
    "dump-keychain",
    "unlock-keychain",
];

/// The `security` tool, by its name after any path, with an option cluster that makes it read
/// commands from standard input (`-i`, `-qvi`).
fn is_interactive_keychain(seg: &Segment) -> bool {
    let p = program_index(seg);
    seg.words.get(p).is_some_and(|w| basename(w) == "security")
        && seg.words[p + 1..].iter().any(|w| {
            w.strip_prefix('-')
                .is_some_and(|l| !l.starts_with('-') && l.contains('i'))
        })
}

/// Host mode: the programs that talk to the server's secret store or open what it keeps: the bus,
/// `pass` and GnuPG (`secret-tool` is refused everywhere, `KEYCHAIN_CLI_DENIED`).
const HOST_SECRET_PROGRAMS: &[&str] = &[
    "busctl",
    "dbus-monitor",
    "dbus-send",
    "gdbus",
    "gpg",
    "gpg2",
    "gpg-connect-agent",
    "gpg-preset-passphrase",
    "gpgconf",
    "pass",
    "ssh-add",
    "ssh-agent",
];

/// Host mode: does the segment run one of [`HOST_SECRET_PROGRAMS`], itself or through a wrapper, a
/// shell's `-c` or `find -exec`? A word that is only an argument (`grep pass notes/`) does not.
fn runs_secret_program(seg: &Segment, ctx: &Cx) -> bool {
    const HANDS_ON: &[&str] = &["xargs", "find", "parallel", "eval", "exec", "command"];
    let p = program_index(seg);
    let Some(program) = seg.words.get(p).filter(|_| ctx.on_host()) else {
        return false;
    };
    let base = basename(program);
    let secret = |w: &String| HOST_SECRET_PROGRAMS.contains(&basename(w));
    let hands_on =
        is_interpreter(base) || OPAQUE_WRAPPERS.contains(&base) || HANDS_ON.contains(&base);
    // what `find` looks for is no program (`-name pass`): those come after one of these
    let runs = |w: &String| ["-exec", "-execdir", "-ok", "-okdir"].contains(&w.as_str());
    let first = match base {
        "find" => seg.words.iter().position(runs).unwrap_or(seg.words.len()),
        _ => p + 1,
    };
    secret(program)
        || (hands_on
            && seg.words[first..]
                .iter()
                .any(|w| secret(w) || starts_secret_program(w, true)))
}

/// Is one of [`HOST_SECRET_PROGRAMS`] where a command starts in `text`: after `$(`, a backtick, a
/// pipe, a separator, or at its beginning? `script`: the text is a command itself (`sh -c '…'`);
/// else it counts only with a substitution in it, for its other commands are segments of their own
/// and a `|` may be a pattern's (`grep 'user|pass'`).
fn starts_secret_program(text: &str, script: bool) -> bool {
    if !script && !text.contains("$(") && !text.contains(['`', '(']) {
        return false;
    }
    let opens = |c: char| "(`|;&{\n".contains(c);
    text.match_indices(opens)
        .map(|(at, c)| at + c.len())
        .chain(script.then_some(0))
        .any(|at| {
            let word = text[at..].trim_start_matches([' ', '\t', '\'', '"', '\\']);
            let end = word.find(|c: char| c.is_whitespace() || "'\"`$(){}<>|&;\\".contains(c));
            HOST_SECRET_PROGRAMS.contains(&basename(&word[..end.unwrap_or(word.len())]))
        })
}

/// The refusal of a word or line the gate cannot read that names the data folder.
const DATA_FOLDER_LIVE: &str = "Writer's data folder cannot be reached through a variable or glob; call the Writer CLI as plain `writer ...`";

/// What a live word of the data folder would reach.
enum DataWord {
    /// Its `ipc/` (`ip?/ipc.token`): the secrets rule.
    Ipc,
    Other,
}

/// A word or redirection target the shell expands that names the app data folder
/// (`.../computer.writer.app/ip?/...`): it cannot be told from the token's folder. The Writer
/// launcher by its exact path, as the program, is the one such word that is no secret.
fn live_word_in_data_dir(
    seg: &Segment,
    whole: &str,
    cwd: Option<&Path>,
    ctx: &Cx,
) -> Option<DataWord> {
    // on a server every protected folder's name, on the desktop the data folder's
    let leaves: Vec<String> = if ctx.on_host() {
        let names = ctx.protected.iter().filter_map(|p| p.file_name()?.to_str());
        names.map(fold).collect()
    } else {
        vec![fold(data_dir_leaf(ctx)?)]
    };
    let launcher = program_index(seg);
    let words = seg
        .words
        .iter()
        .zip(&seg.word_live)
        .enumerate()
        .filter(|&(i, (w, _))| {
            !(i == launcher && is_writer_launcher(w, &raw_word(seg, i, whole), ctx, ctx.pinned))
        })
        .map(|(_, (w, live))| (w, *live));
    let targets = seg.redirects.iter().map(|r| (&r.target, r.live));
    words
        .chain(targets)
        .filter(|(_, live)| *live)
        .find_map(|(w, _)| {
            if ctx.on_host() {
                if glob_reaches_protected(w, cwd, ctx) {
                    return Some(DataWord::Other);
                }
                if starts_inside_vault(w, cwd, ctx) {
                    return None;
                }
            }
            let w = fold(w);
            let end = leaves
                .iter()
                .find_map(|leaf| data_leaf_end(&w, leaf, ctx.on_host()))?;
            let rest = &w[end..];
            Some(if rest.starts_with("/ip") {
                DataWord::Ipc
            } else {
                DataWord::Other
            })
        })
}

/// Host mode: can a glob or brace of the word match a protected folder or something in it
/// (`/data/wri*/x`, `/da*/writer`, `/data/{writer,x}/y`)? A part with a `$` or a backtick is not
/// known and matches nothing here: that word asks.
fn glob_reaches_protected(word: &str, cwd: Option<&Path>, ctx: &Cx) -> bool {
    let folders: Vec<String> = ctx
        .protected
        .iter()
        .map(|p| fold(&p.to_string_lossy()))
        .collect();
    let value = word.split_once('=').map_or(word, |(_, v)| v);
    [word, value].iter().any(|w| {
        let mut budget = 64;
        // more alternatives than are worth reading: refused where one could lead out of the vault
        let Some(alternatives) = brace_expansions(w, &mut budget) else {
            return w.starts_with('/') || may_build_parent(w);
        };
        let parents = |alt: &str| -> String {
            let parts = alt.split('/');
            let read = parts.map(|part| if may_be_parent(part) { ".." } else { part });
            read.collect::<Vec<_>>().join("/")
        };
        alternatives
            .iter()
            .flat_map(|alt| [alt.clone(), parents(alt)])
            .filter_map(|alt| resolve(&alt, cwd, ctx))
            .any(|path| {
                let path = fold(&path.to_string_lossy());
                folders.iter().any(|folder| {
                    let mut parts = path.split('/');
                    folder.split('/').all(|name| {
                        parts.next().is_some_and(|p| {
                            p == name || (!p.contains(['$', '`']) && glob_segment_matches(p, name))
                        })
                    })
                })
            })
    })
}

/// Host mode: is the word relative, with a part before its first expansion that lies inside the
/// vault and no literal `..`? Then a folder of the vault that happens to be called like the data
/// dir (`notes/writer/$x.md`) is not the data dir, and the normal rules judge the word: the
/// variable itself could still hold `..`, so they ask, never allow.
fn starts_inside_vault(word: &str, cwd: Option<&Path>, ctx: &Cx) -> bool {
    let fixed = word.find(['$', '`', '*', '?', '[', '{']).unwrap_or(0);
    let fixed = &word[..fixed];
    !fixed.is_empty()
        && !fixed.starts_with(['/', '~'])
        && !word.split('/').any(may_be_parent)
        && resolve(fixed, cwd, ctx).is_some_and(|p| p.starts_with(&ctx.root))
}

/// Does a word, resolved from `cwd`, lead into Writer's IPC folder (`../ipc`, a relative form)?
fn word_in_ipc(word: &str, cwd: Option<&Path>, ctx: &Cx) -> bool {
    let Some(data) = &ctx.data_dir else {
        return false;
    };
    let ipc = data.join("ipc");
    let value = word.split_once('=').map_or(word, |(_, v)| v);
    [word, value].iter().any(|w| {
        resolve(w, cwd, ctx).is_some_and(|p| {
            Path::new(&fold(&p.to_string_lossy())).starts_with(fold(&ipc.to_string_lossy()))
        })
    })
}

/// Host mode: is this a relative word the gate cannot resolve because the shell moved to an
/// unknown directory (`cd "$D"`)? Any relative spelling (not absolute, not `~`, not a `-` flag)
/// is refused: it could name the protected data dir (SPECs/server-mode-spec.md §5.4: any
/// unresolved relative spelling is denied). A plain `notes.md` in a known cwd still resolves
/// normally and is not touched by this rule.
fn unresolved_relative(word: &str) -> bool {
    if word.is_empty() || word.contains('\0') || word.starts_with('/') || word.starts_with('~') {
        return false;
    }
    !word.starts_with('-')
}

/// Host mode: does a word, resolved from `cwd`, lead into a protected folder (`/data/writer`,
/// read-only commands included), as written or through a link? Reads the disk.
fn word_in_protected(word: &str, cwd: Option<&Path>, ctx: &Cx) -> bool {
    if !ctx.on_host() {
        return false;
    }
    let folded = |p: &Path| PathBuf::from(fold(&p.to_string_lossy()));
    let kept = as_written_and_followed(&ctx.protected);
    let value = word.split_once('=').map_or(word, |(_, v)| v);
    [word, value].iter().any(|w| match resolve(w, cwd, ctx) {
        Some(p) => {
            through_proc(&p.to_string_lossy())
                || [followed(&p), p].iter().any(|p| {
                    let p = folded(p);
                    kept.iter().any(|f| p.starts_with(folded(f)))
                })
        }
        None => cwd.is_none() && unresolved_relative(w),
    })
}

// ---- reading a segment ------------------------------------------------------------------------

/// Words that open a part of a compound command; what follows is a command inside a loop, an
/// `if` or a function body.
pub(super) const KEYWORDS: &[&str] = &[
    "do", "then", "else", "elif", "if", "while", "until", "!", "{", "}", "time", "for", "case",
    "select", "function",
    // fish's, skipped in every shell: a word that is no keyword there only makes the gate stricter
    // fish's: `begin ... end`, `and`/`or`/`not` start a command, `switch` a body
    "begin", "end", "and", "or", "not", "switch",
];
/// Interpreters other than the shells that would run a file of a skill folder.
const OTHER_INTERPRETERS: &[&str] = &[
    "node", "perl", "ruby", "php", "deno", "bun", "source", ".", "uv", "tsx", "npx",
];

fn is_interpreter(base: &str) -> bool {
    SHELLS.contains(&base) || OTHER_INTERPRETERS.contains(&base)
}

/// What one word-range edit does to the text: replace `(start, end)` with `text`.
type Edit = (usize, usize, String);

/// What a segment contributes.
enum Part {
    Plain,
    /// Replace this command: the edits, the note, and whether it is a skill's script.
    Python {
        edits: Vec<Edit>,
        note: String,
        /// What the segment itself still needs: a redirection that writes a file.
        rest: Rest,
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
pub(super) fn first_command(seg: &Segment) -> usize {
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

fn run_python_command(ctx: &Cx, params: &[String]) -> String {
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

/// Said after every rewritten Python call (ADR 2026-12-11): a `cd` before it does not move the script.
const FROM_VAULT_ROOT: &str =
    "The script runs from the vault root, not from the folder you were in: use vault-relative paths.";

fn note_python(ctx: &Cx) -> String {
    let how = if ctx.network_on {
        "online, asked in the app"
    } else {
        "offline: network is off in Settings > Agent > Python"
    };
    format!("Ran in Writer's Python sandbox ({how}). {FROM_VAULT_ROOT}")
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

fn unreadable(cause: Unreadable) -> PyParse {
    PyParse::Refuse(cause.python())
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
        return unreadable(Unreadable::Expansion);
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
                _ => return unreadable(Unreadable::Option),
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
                            return unreadable(Unreadable::Option);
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
                    _ => return unreadable(Unreadable::Option),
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
    let refuse = || Unreadable::Option.python();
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

/// `code` run with `sys.argv = [arg0, args...]`: through `exec(compile(...))`, so its line numbers
/// stay its own and a `from __future__` import stays first in it. Python's own `-c code args` and
/// `- args` (standard input) set `arg0` to `-c` and `-`.
fn with_argv(arg0: &str, args: &[String], code: &str) -> String {
    let json = |s: &str| serde_json::to_string(s).expect("a string is JSON");
    let argv: Vec<String> = std::iter::once(arg0)
        .chain(args.iter().map(String::as_str))
        .map(json)
        .collect();
    format!(
        "import sys\nsys.argv = [{}]\nexec(compile({}, \"<string>\", \"exec\"))\n",
        argv.join(", "),
        json(code)
    )
}

/// The `code=` parameter that carries Python's text. A text the CLI would read as stdin (`-`) or
/// a vault file (`@x.py`) gets a first line break: it is Python's own text again, and Python
/// ignores it.
fn code_param(mut code: String) -> String {
    if crate::cli::verbatim_reference(&code).is_some() {
        code.insert(0, '\n');
    }
    format!("code={}", quote(&code))
}

/// The `code=` parameter (and the others) of a rewritten `run_python`, or the refusal. `inline`
/// is the here-document that feeds `python3 - args` ([`inline_stdin`]).
fn python_params(
    call: &PyCall,
    inline: Option<&str>,
    cwd: Option<&Path>,
    ctx: &Cx,
) -> Result<Vec<String>, Decision> {
    let refuse = |reason: &str| Decision::deny(reason, Some(Redirect::RunPython));
    let unreadable = || Unreadable::Script.python();
    let mut params = Vec::new();
    // the text that is run with the call's arguments as `sys.argv`
    let with_args = |arg0: &str, text: &str| {
        if text.trim().is_empty() {
            return Err(unreadable());
        }
        Ok(code_param(if call.args.is_empty() {
            text.to_string()
        } else {
            with_argv(arg0, &call.args, text)
        }))
    };
    match &call.code {
        Code::Stdin if call.args.is_empty() => params.push("code=-".to_string()),
        Code::Stdin => match inline {
            Some(text) => params.push(with_args("-", text)?),
            None => {
                return Err(refuse(
                    "run_python takes no arguments: put them in the code",
                ))
            }
        },
        Code::Text(text) => params.push(with_args("-c", text)?),
        Code::File(file) => {
            if !call.args.is_empty() {
                return Err(refuse(
                    "run_python takes no arguments: put them in the code",
                ));
            }
            let Some(path) = resolve(file, cwd, ctx) else {
                return Err(unreadable());
            };
            let Ok(rel) = path.strip_prefix(&ctx.root) else {
                return Err(refuse(
                    "Run Python with run_python; the sandbox reads scripts from the vault only, pass the code with code=",
                ));
            };
            let rel = rel.to_str().ok_or_else(unreadable)?;
            if rel.is_empty() || rel.contains('\n') {
                return Err(unreadable());
            }
            params.push(format!("code={}", quote(&format!("@{rel}"))));
        }
    }
    if !call.packages.is_empty() {
        params.push(format!("dependencies={}", quote(&call.packages.join("\n"))));
    }
    Ok(params)
}

/// The `skill_run` refusal of a line that runs this skill's file; the skill is always named.
fn skill_redirect_reason(s: &InSkill) -> String {
    let name = skill_name(s.skill);
    let script = if skills_run::plain(&s.rel) && skills_run::python_only(&s.rel).is_ok() {
        s.rel.as_str()
    } else {
        "scripts/<file>.py"
    };
    format!("Run skill scripts with skill_run (skill: {name}, script: {script}); the shell refuses them")
}

fn skill_denied(skill: &InSkill) -> Decision {
    Decision::deny(skill_redirect_reason(skill), Some(Redirect::SkillRun))
}

/// The refusal of a line about `text`: a line that names Python (while the gate rewrites it)
/// points at `run_python`, any other says only what blocked it.
fn unreadable_part(cause: Unreadable, text: &str, ctx: &Cx) -> Decision {
    cause.deny(ctx.python && names_python(text))
}

/// The `writer skill_run` call for a script run, with the note.
fn skill_rewrite(hit: &InSkill, call: &PyCall, ctx: &Cx) -> Result<(String, String), Decision> {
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
        "Ran {name}'s {} with skill_run (Writer's Python sandbox; {net}).",
        hit.rel
    );
    if !hit.skill.folders.is_empty() {
        // the skill's own folders go with the script, asked in the app: a rewritten `python3`
        // (`run_python`) carries none
        note.push_str(&format!(
            " It has the skill's folders {} (asked in the app).",
            hit.skill.folders.join(", ")
        ));
    }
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
    ctx: &Cx,
    cwd: Option<&Path>,
    depth: usize,
    feeds: Option<&InSkill>,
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

    if seg.word_live[p] && !is_writer(seg, whole, ctx) {
        // a variable as the program (the launcher's home spelling is no variable): only a problem when the line names Python or a skill
        return if names_gated(whole, ctx) {
            Part::Deny(unreadable_part(Unreadable::Expansion, whole, ctx))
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
            rewritten: seg.rewritten,
            next: seg.next,
        };
        return match segment_part(&rest, whole, ctx, cwd, depth, feeds) {
            Part::Python { .. } | Part::Skill { .. } => Part::Deny(Unreadable::Compound.python()),
            Part::Plain => Part::Plain,
            other => other,
        };
    }
    if OPAQUE_WRAPPERS.contains(&base) {
        // `find` is only opaque when its arguments can run or write something (`-exec`,
        // `-delete`, ...): a plain listing is judged by the read-only rule instead, so listing a
        // skill's folder is not refused as an unreadable wrapper just for naming the folder.
        if !(base == "find" && shell_readonly::args_allowed(base, &words[p + 1..])) {
            return opaque_part(seg, p, whole, ctx);
        }
    }
    if ctx.python && is_pip(program) {
        return Part::Deny(Decision::deny(DECLARE_PACKAGES, Some(Redirect::RunPython)));
    }
    if ctx.python && base == "uvx" {
        return Part::Deny(Decision::deny(DECLARE_PACKAGES, Some(Redirect::RunPython)));
    }
    if SHELLS.contains(&base) {
        return shell_part(seg, p, whole, ctx, cwd, depth, feeds);
    }
    if is_writer(seg, whole, ctx) {
        return writer_part(seg, p, whole, cwd, ctx, feeds);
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
            PyParse::Call(call) => python_part(seg, call, whole, ctx, cwd, feeds),
        };
    }

    // a program that is a file of a skill (executed), or an interpreter on one
    if program.contains('/') {
        if let Some(hit) = resolve_hit(program, cwd, ctx) {
            return skill_script_part(seg, &hit, words[p + 1..].to_vec(), Vec::new(), ctx);
        }
    }
    if is_interpreter(base) {
        return interpreter_on_skill(seg, p, cwd, ctx, feeds);
    }
    Part::Plain
}

/// Is the segment a call of Writer's own tools: its program (past wrappers) is `writer`, or the
/// launcher by its exact path (`<app data>/bin/writer`, in any spelling of the folder)? A word `writer` anywhere else is not.
fn is_writer(seg: &Segment, whole: &str, ctx: &Cx) -> bool {
    let p = program_index(seg);
    seg.words.get(p).is_some_and(|w| {
        w == "writer" || is_writer_launcher(w, &raw_word(seg, p, whole), ctx, ctx.pinned)
    })
}

/// Is this `writer` CLI call a read-only registered command (its second word names a shell
/// command with `writes == false`)? A bare `writer` / `--help` asks. Used only by the host's
/// plain-writer allow rule (D2/Decision 6).
fn writer_cli_read_only(seg: &Segment) -> bool {
    let Some(sub) = seg.words.get(1) else {
        return false;
    };
    if sub.contains('=') || sub.starts_with('-') || seg.word_live.get(1).copied().unwrap_or(false) {
        return false;
    }
    crate::cli::registry::shell_commands().any(|c| c.name == sub && !c.writes)
}

/// A `writer ...` call is Writer's tool, not a skill script: its arguments (`files=` a skill's
/// folder, `code=@x.py`) are data for that tool, which checks them itself (`run_python` runs a
/// skill's script as the skill, `skill_run`, the grants). The one thing the shell adds is
/// standard input: `code=-` read from a skill's file (a redirection or the pipe in front) is that
/// script run as plain code, so it is refused with the `skill_run` redirect.
fn writer_part(
    seg: &Segment,
    p: usize,
    whole: &str,
    cwd: Option<&Path>,
    ctx: &Cx,
    feeds: Option<&InSkill>,
) -> Part {
    if !seg.words[p + 1..].iter().any(|w| {
        matches!(
            w.as_str(),
            "code=-" | "code=/dev/stdin" | "code=@/dev/stdin"
        )
    }) {
        return Part::Plain;
    }
    let inputs = || {
        seg.redirects
            .iter()
            .filter(|r| r.heredoc.is_none() && whole[r.start..r.end].contains('<'))
    };
    if let Some(hit) = inputs().find_map(|r| resolve_hit(&r.target, cwd, ctx)) {
        return Part::Deny(skill_denied(&hit));
    }
    if let Some(hit) = feeds {
        return Part::Deny(skill_denied(hit));
    }
    // a file the shell expands cannot be told from a skill's
    if inputs().any(|r| r.live) {
        return Part::Deny(Unreadable::Expansion.deny(false));
    }
    Part::Plain
}

/// Does a command of the line other than a `writer` call name a skill folder?
fn names_skill_outside_writer(segments: &[Segment], whole: &str, ctx: &Cx) -> bool {
    segments
        .iter()
        .filter(|s| !is_writer(s, whole, ctx))
        .filter_map(|s| segment_text(s, whole))
        .any(|t| names_skill(t, ctx))
}

fn resolve_hit<'a>(word: &str, cwd: Option<&Path>, ctx: &'a Cx) -> Option<InSkill<'a>> {
    in_skill(ctx, &resolve(word, cwd, ctx)?)
}

/// A wrapper the gate cannot read through: Python behind it is refused, anything else is judged
/// by the other rules.
fn opaque_part(seg: &Segment, from: usize, whole: &str, ctx: &Cx) -> Part {
    let tail = seg.words[from..].join(" ");
    if names_gated(&tail, ctx)
        || (names_gated(whole, ctx) && seg.word_live[from..].iter().any(|l| *l))
    {
        Part::Deny(unreadable_part(Unreadable::Wrapper, &tail, ctx))
    } else {
        Part::Plain
    }
}

/// `bash -c '<text>'`: the text is judged by the same rules and a rewrite is put back inside the
/// quotes.
fn shell_part(
    seg: &Segment,
    p: usize,
    whole: &str,
    ctx: &Cx,
    cwd: Option<&Path>,
    depth: usize,
    feeds: Option<&InSkill>,
) -> Part {
    let words = &seg.words;
    // the shell's options, up to the first word that is none: `-c` marks the command text that
    // follows them; `-o name` and `-O name` take a word, `--rcfile file` too
    let mut i = p + 1;
    let mut has_c = false;
    while let Some(w) = words.get(i) {
        if w == "--" {
            i += 1;
            break;
        }
        if let Some(long) = w.strip_prefix("--") {
            i += if matches!(long, "rcfile" | "init-file") {
                2
            } else {
                1
            };
            continue;
        }
        let minus = w.starts_with('-');
        let Some(letters) = w
            .strip_prefix(['-', '+'])
            .filter(|l| !l.is_empty() && l.chars().all(|c| "cleixupoOsrv".contains(c)))
        else {
            break;
        };
        has_c |= minus && letters.contains('c');
        i += 1 + letters.chars().filter(|c| matches!(c, 'o' | 'O')).count();
    }
    if has_c {
        if let Some(text) = words.get(i) {
            // fish is not parsed: what the POSIX scanner cannot vouch for (a `( ... )`
            // substitution, a backtick, a backslash) is unreadable
            let fish = basename(&words[p]) == "fish" && text.contains(['(', '`', '\\']);
            if seg.word_live[i] || depth >= 4 || fish {
                return if names_gated(text, ctx) {
                    let cause = if fish {
                        Unreadable::FishSyntax
                    } else if depth >= 4 {
                        Unreadable::Nesting
                    } else {
                        Unreadable::Expansion
                    };
                    Part::Deny(unreadable_part(cause, text, ctx))
                } else {
                    Part::Plain
                };
            }
            let inner = judge(text, ctx, cwd.unwrap_or(&ctx.cwd), depth + 1);
            return match inner.decision {
                Decision::Deny { .. } => Part::Deny(inner.decision),
                Decision::Rewrite {
                    command,
                    note,
                    rest,
                } => Part::Python {
                    edits: {
                        let (s, e) = seg.spans[i];
                        vec![(s, e, quote(&command))]
                    },
                    note,
                    rest: rest.or(writes_files(seg, whole)),
                },
                _ => Part::Plain,
            };
        }
        return Part::Plain;
    }
    // `bash file`: a skill's script by an interpreter that is not Python
    match interpreter_on_skill(seg, p, cwd, ctx, feeds) {
        // options the gate does not know: Python behind them is refused
        Part::Plain => opaque_part(seg, p + 1, whole, ctx),
        other => other,
    }
}

/// An interpreter that runs a skill's file: named as an argument, read from a redirection or fed
/// by the pipe in front of it.
fn interpreter_on_skill(
    seg: &Segment,
    p: usize,
    cwd: Option<&Path>,
    ctx: &Cx,
    feeds: Option<&InSkill>,
) -> Part {
    let hit = seg.words[p + 1..]
        .iter()
        .chain(
            seg.redirects
                .iter()
                .filter(|r| r.heredoc.is_none())
                .map(|r| &r.target),
        )
        .find_map(|w| resolve_hit(w, cwd, ctx));
    match hit {
        Some(hit) => Part::Deny(skill_denied(&hit)),
        None => feeds.map_or(Part::Plain, |hit| Part::Deny(skill_denied(hit))),
    }
}

/// The here-document that is the only standard input of `seg` (`python3 - a b <<'EOF'`): its text
/// as Python reads it, and the edits that take the operator and the body with its delimiter line
/// out of the line (the rest of the opening line stays as the agent wrote it). `None` when the
/// segment has no here-document, two, or another input beside it.
fn inline_stdin(seg: &Segment, whole: &str) -> Option<(String, Vec<Edit>)> {
    let mut docs = seg.redirects.iter().filter(|r| r.heredoc.is_some());
    let op = docs.next()?;
    if docs.next().is_some()
        || seg.redirects.iter().any(|r| {
            r.heredoc.is_none() && whole.get(r.start..r.end).is_none_or(|t| t.contains('<'))
        })
    {
        return None;
    }
    let doc = op.heredoc.as_ref()?;
    let body = whole.get(doc.body.0..doc.body.1)?;
    let text = if doc.strip_tabs {
        body.split_inclusive('\n')
            .map(|l| l.trim_start_matches('\t'))
            .collect()
    } else {
        body.to_string()
    };
    // the operator, with the blanks before it
    let from = whole[..op.start].trim_end_matches([' ', '\t']).len();
    // the body and the delimiter line after it; a delimiter that ends the text takes the line
    // break before the body instead, so the line does not end in a new one
    let delimiter_end = whole[doc.body.1..].find('\n').map(|i| doc.body.1 + i + 1);
    let taken = match delimiter_end {
        Some(end) => (doc.body.0, end),
        None => (doc.body.0 - 1, whole.len()),
    };
    Some((
        text,
        vec![
            (from, op.end, String::new()),
            (taken.0, taken.1, String::new()),
        ],
    ))
}

fn python_part(
    seg: &Segment,
    call: PyCall,
    whole: &str,
    ctx: &Cx,
    cwd: Option<&Path>,
    feeds: Option<&InSkill>,
) -> Part {
    // a script of a skill, named as the file: the skill's rule is first
    if let Code::File(file) = &call.code {
        if let Some(hit) = resolve_hit(file, cwd, ctx) {
            return skill_script_part(seg, &hit, call.args.clone(), call.packages.clone(), ctx);
        }
    }
    // a skill's script fed to Python on standard input (`cat run.py | python3`, `python3 < run.py`)
    if matches!(call.code, Code::Stdin) {
        let from_file = seg
            .redirects
            .iter()
            .filter(|r| r.heredoc.is_none())
            .find_map(|r| resolve_hit(&r.target, cwd, ctx).filter(|h| skills_run::plain(&h.rel)));
        if let Some(hit) = from_file.as_ref().or(feeds) {
            return Part::Deny(skill_denied(hit));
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
        return Part::Deny(Unreadable::Expansion.python());
    }
    if seg.redirects.iter().any(|r| r.live) {
        return Part::Deny(Unreadable::Expansion.python());
    }
    // `python3 - a b <<'EOF'`: the here-document becomes the code, which `code=-` could not run
    // with arguments
    let inline = match call.code {
        Code::Stdin if !call.args.is_empty() => inline_stdin(seg, whole),
        _ => None,
    };
    let params = match python_params(&call, inline.as_ref().map(|i| i.0.as_str()), cwd, ctx) {
        Ok(p) => p,
        Err(d) => return Part::Deny(d),
    };
    let mut edits = replace_words(seg, 0, seg.words.len(), run_python_command(ctx, &params));
    if let Some((_, taken)) = inline {
        edits.extend(taken);
    }
    Part::Python {
        edits,
        note: note_python(ctx),
        rest: writes_files(seg, whole),
    }
}

/// Does a redirection of this segment write a file (`> out`, `>> log`)? Descriptors and
/// `/dev/null` do not.
fn writes_files(seg: &Segment, whole: &str) -> Rest {
    let writes = seg.redirects.iter().any(|r| {
        let op = &whole[r.start..r.end];
        r.heredoc.is_none()
            && op.contains('>')
            && !(r.target == "/dev/null" || (op.contains(">&") && matches!(&*r.target, "1" | "2")))
    });
    if writes {
        Rest::Ask
    } else {
        Rest::Allow
    }
}

/// A skill's script found in this segment: a plain run of `scripts/<file>.py` is a candidate for
/// `skill_run`; the whole line decides whether it is rewritten.
fn skill_script_part(
    seg: &Segment,
    hit: &InSkill,
    args: Vec<String>,
    packages: Vec<String>,
    ctx: &Cx,
) -> Part {
    let denied = skill_denied(hit);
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

/// `cd`, `pushd` and `popd`: the commands that move the shell.
fn is_cd(seg: &Segment) -> bool {
    seg.words
        .first()
        .is_some_and(|w| matches!(w.as_str(), "cd" | "pushd" | "popd"))
}

/// Where the shell is after `cd ...` (`None` when the target is not a plain word: `cd -`, `popd`,
/// `cd $D`, two targets). Options (`-P`, `-L`, `--`) are skipped.
fn after_cd(seg: &Segment, cwd: Option<&Path>, ctx: &Cx) -> Option<PathBuf> {
    if seg.words[0] == "popd" {
        return None;
    }
    match cd_targets(seg).as_slice() {
        [] if seg.words[0] == "cd" => ctx.home.clone(),
        [i] if !seg.word_live[*i] && seg.words[*i] != "-" => resolve(&seg.words[*i], cwd, ctx),
        _ => None,
    }
}

/// The words of a `cd` that name where it goes (options skipped; `-` is a target).
fn cd_targets(seg: &Segment) -> Vec<usize> {
    (1..seg.words.len())
        .filter(|&i| !(seg.words[i].starts_with('-') && seg.words[i].len() > 1))
        .collect()
}

/// Whether this `cd` leaves the shell in the vault, so the commands after it may run unasked.
/// `to` is [`after_cd`]'s answer. The one target is a plain word held to the read-only check's
/// path rule ([`shell_readonly::path_inside`]: no `..` anywhere, no `~`, an absolute path only
/// below the root). It is the last word, after no option but `-L` and `--`: `-P` follows a link
/// before what comes after it, and zsh reads two words (`cd -old new`, `cd notes -L`) as a
/// replacement in the current folder's path.
/// A bare `cd`, `-`, `popd`, a directory-stack `+N` and an expanded word do not count.
fn cd_stays_inside(seg: &Segment, to: Option<&Path>, root: &Path) -> bool {
    if seg.word_live.iter().any(|l| *l) {
        return false;
    }
    let [i] = cd_targets(seg)[..] else {
        return false;
    };
    let options_known = i + 1 == seg.words.len()
        && seg.words[1..i]
            .iter()
            .all(|w| matches!(w.as_str(), "-L" | "--"));
    let target = seg.words[i].as_str();
    options_known
        && !target.starts_with('+')
        && shell_readonly::path_inside(target, Some(root))
        && to.is_some_and(|p| p.starts_with(root))
}

/// The word that is the program of a segment: past assignments, the plain wrappers, `env` (and its
/// assignments) and the keywords of a compound command.
pub(super) fn program_index(seg: &Segment) -> usize {
    let words = &seg.words;
    let mut p = first_command(seg);
    while let Some(w) = words.get(p) {
        let base = basename(w);
        if PLAIN_WRAPPERS.contains(&base) || KEYWORDS.contains(&w.as_str()) {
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
        } else {
            break;
        }
    }
    p.min(words.len())
}

/// The byte range of the segment's own text in the line (words and redirections).
fn segment_range(seg: &Segment) -> Option<(usize, usize)> {
    let starts = seg
        .spans
        .iter()
        .map(|s| s.0)
        .chain(seg.redirects.iter().map(|r| r.start));
    let ends = seg
        .spans
        .iter()
        .map(|s| s.1)
        .chain(seg.redirects.iter().map(|r| r.end));
    Some((starts.min()?, ends.max()?))
}

/// The segment's own text in the line (words and redirections), for the read-only check.
fn segment_text<'a>(seg: &Segment, whole: &'a str) -> Option<&'a str> {
    let (from, to) = segment_range(seg)?;
    whole.get(from..to)
}

/// Does the text name `program` as a word (a command the line may run inside an expansion)?
fn names_program(text: &str, program: &str) -> bool {
    in_either_reading(text, |text| {
        text.split(|c: char| c.is_whitespace() || "'\"`$(){}<>|&;=,:\\!".contains(c))
            .any(|t| !t.is_empty() && basename(t) == program)
    })
}

/// What a here-document body that runs commands (`$(...)`, backticks) is refused for: it names
/// a secret, Python, a skill folder or a program a feature replaces. `None`: it only asks.
fn body_refusal(body: &str, ctx: &Cx, secrets: &dyn Fn() -> Decision) -> Option<Decision> {
    if touches_secrets(body, ctx) || (ctx.on_host() && starts_secret_program(body, false)) {
        return Some(secrets());
    }
    if names_gated(body, ctx) {
        return Some(unreadable_part(Unreadable::Substitution, body, ctx));
    }
    ctx.denied
        .iter()
        .filter(|p| !is_gated_pattern(p))
        .filter_map(|p| p.split_whitespace().next())
        .map(|f| f.trim_matches('*'))
        .find(|f| !f.is_empty() && names_program(body, f))
        .map(|f| Decision::deny(replaced_reason(f), None))
}

fn replaced_reason(program: &str) -> String {
    format!("`{program}` is replaced by a Writer tool here; see your instructions")
}

/// Is the program in the text the segment starts with (after wrappers) one the features replaced?
fn denied_by_feature<'a>(seg: &Segment, ctx: &'a Cx) -> Option<&'a String> {
    let p = program_index(seg);
    let program = seg.words.get(p)?;
    let mut text = basename(program).to_string();
    for w in &seg.words[p + 1..] {
        text.push(' ');
        text.push_str(w);
    }
    ctx.denied
        .iter()
        .filter(|d| !is_gated_pattern(d))
        .find(|d| glob(d, &text))
}

fn judge(command: &str, ctx: &Cx, cwd: &Path, depth: usize) -> Verdict {
    let secrets = || {
        Decision::deny(
            "Writer's secrets and its IPC token are not read from the shell; use the Writer tools (list_secrets, run_python secrets=)",
            None,
        )
    };
    if touches_secrets(command, ctx) || (ctx.on_host() && starts_secret_program(command, false)) {
        return Verdict::new(secrets(), "secrets", None);
    }
    // for the questions asked of the text itself, not of the scanner's words
    let joined = join_continued_lines(command);
    let Some(segments) = scan_gate(command) else {
        return if names_data_dir(&joined, ctx) {
            // a line the gate cannot read that names the data folder: not told from its token
            Verdict::new(Decision::deny(DATA_FOLDER_LIVE, None), "secrets", None)
        } else if names_gated(command, ctx) {
            let cause = if command.contains(['(', '`']) {
                Unreadable::Substitution
            } else {
                Unreadable::Syntax
            };

            Verdict::new(unreadable_part(cause, command, ctx), "unreadable", None)
        } else {
            Verdict::new(Decision::Ask, "ask", None)
        };
    };
    let mut segments = segments;
    unexpand_tildes(&mut segments, command);
    // a variable the line assigned a literal reads as that literal (`shell_vars`)
    let segments = super::shell_vars::resolve_literals(segments, command);
    let mut at: Option<PathBuf> = Some(cwd.to_path_buf());
    let mut edits: Vec<Edit> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    let mut skills: Vec<(usize, SkillRun)> = Vec::new();
    let mut asks = false;
    // what the commands that are not replaced need (the line's `rest`)
    let mut rest = Rest::Allow;
    let mut program: Option<String> = None;
    let mut rule = "ask";
    let mut prev: Option<&Segment> = None;
    // On the host a `writer` CLI call or a `cd` is a plain PATH step only when the shell adds
    // nothing around it: no redirection and no live expansion (`writer $(cmd)`, `writer help >
    // out`, `cd /tmp > out` are not the documented read-only route).
    let plain_writer = |s: &Segment| {
        // D2 (Decision 6): on the host a `writer` segment is the plain documented PATH route
        // only when the program is the very first word (no `VAR=…`, `env`, `LD_PRELOAD` or
        // wrapper), nothing is redirected, no word is live, and the CLI command itself is a
        // read-only one (writing commands such as `delete`/`move`/`title set=` go through the
        // normal gateway policy)
        is_writer(s, command, ctx)
            && program_index(s) == 0
            && !s.word_live.first().copied().unwrap_or(false)
            && s.redirects.is_empty()
            && !s.word_live.iter().any(|live| *live)
            && writes_files(s, command) == Rest::Allow
            && writer_cli_read_only(s)
    };
    let plain_cd =
        |s: &Segment| is_cd(s) && s.redirects.is_empty() && !s.word_live.iter().any(|live| *live);
    for (index, seg) in segments.iter().enumerate() {
        let start = first_command(seg);
        let name = seg.words.get(start).map(|w| basename(w).to_string());
        if program.is_none() {
            program = name.clone();
        }
        let prog_index = program_index(seg);
        let words_in_ipc = seg
            .words
            .iter()
            .enumerate()
            .map(|(i, w)| (w, i == prog_index))
            .chain(seg.redirects.iter().map(|r| (&r.target, false)))
            .any(|(w, is_program)| {
                // a bare program name (no path separator) is the CLI on PATH, not a literal
                // path for the protected-data check; argument words like `writer/secrets.json`
                // are still checked
                word_in_ipc(w, at.as_deref(), ctx)
                    || (!(is_program && !w.contains('/'))
                        && word_in_protected(w, at.as_deref(), ctx))
            });
        let program_live = seg
            .word_live
            .get(program_index(seg))
            .copied()
            .unwrap_or(false);
        if words_in_ipc
            || is_interactive_keychain(seg)
            || runs_secret_program(seg, ctx)
            || (program_live && KEYCHAIN_WORDS.iter().any(|k| joined.contains(k)))
        {
            return Verdict::new(secrets(), "secrets", name);
        }
        match live_word_in_data_dir(seg, command, at.as_deref(), ctx) {
            Some(DataWord::Ipc) => return Verdict::new(secrets(), "secrets", name),
            Some(DataWord::Other) => {
                return Verdict::new(Decision::deny(DATA_FOLDER_LIVE, None), "secrets", name)
            }
            None => {}
        }
        if at.is_none()
            && !is_writer(seg, command, ctx)
            && names_skill_outside_writer(&segments, command, ctx)
        {
            // the shell moved somewhere the gate cannot follow, and the line names a skill folder
            // (a `writer` call's arguments are that tool's data, it checks them itself)
            // a word that is a skill's script (read from where the shell started) is that rule's
            let hit = segments
                .iter()
                .filter(|s| !is_writer(s, command, ctx))
                .flat_map(|s| s.words.iter())
                .find_map(|w| resolve_hit(w, Some(cwd), ctx));
            return match hit {
                Some(hit) => Verdict::new(skill_denied(&hit), "skill", name),
                None => Verdict::new(
                    unreadable_part(Unreadable::Cwd, command, ctx),
                    "unreadable",
                    name,
                ),
            };
        }
        if denied_by_feature(seg, ctx).is_some() {
            return Verdict::new(
                Decision::deny(
                    replaced_reason(
                        seg.words
                            .get(program_index(seg))
                            .map(|w| basename(w))
                            .unwrap_or_default(),
                    ),
                    None,
                ),
                "denied",
                name,
            );
        }
        // a here-document the shell runs commands in while it reads it
        let mut runs = false;
        for h in seg.redirects.iter().filter_map(|r| r.heredoc.as_ref()) {
            if h.runs {
                runs = true;
                if let Some(d) = body_refusal(&command[h.body.0..h.body.1], ctx, &secrets) {
                    return Verdict::new(d, "unreadable", name);
                }
            }
        }
        // standard input fed from a skill's file by the previous command of a pipe
        let feeds = prev.filter(|p| p.next == Joint::Pipe).and_then(|p| {
            p.words
                .iter()
                .chain(p.redirects.iter().map(|r| &r.target))
                .find_map(|w| resolve_hit(w, at.as_deref(), ctx))
        });
        let part = segment_part(seg, command, ctx, at.as_deref(), depth, feeds.as_ref());
        let replaced = matches!(part, Part::Python { .. } | Part::Skill { .. });
        match part {
            Part::Plain => {}
            Part::Asks => asks = true,
            Part::Deny(d) => {
                let rule = match d {
                    Decision::Deny {
                        redirect: Some(Redirect::SkillRun),
                        ..
                    } => "skill",
                    Decision::Deny { redirect: None, .. } => "unreadable",
                    _ => "python",
                };
                return Verdict::new(d, rule, name);
            }
            Part::Python {
                edits: e,
                note,
                rest: r,
            } => {
                edits.extend(e);
                if !notes.contains(&note) {
                    notes.push(note);
                }
                rest = rest.or(r);
                rule = "python";
            }
            Part::Skill { run } => skills.push((index, run)),
        }
        // where the shell is after this command
        let moved = is_cd(seg).then(|| after_cd(seg, at.as_deref(), ctx));
        if !replaced {
            // a command the gate did not replace has to be read-only, or the line asks
            let readonly = if ctx.on_host() && is_writer(seg, command, ctx) {
                // on the host a plain `writer ...` call is the CLI on PATH, the documented shell
                // route, not an access to the data dir (the CLI checks its own arguments); a
                // redirect or live expansion around it is not a plain call
                plain_writer(seg)
            } else if let Some(to) = &moved {
                // a `cd` reads nothing itself, but what follows runs where it went
                cd_stays_inside(seg, to.as_deref(), &ctx.root)
            } else {
                segment_text(seg, command).is_none_or(|t| {
                    shell_readonly::is_read_only_with_home(
                        t,
                        Some(&ctx.root),
                        if ctx.on_host() {
                            ctx.home.as_deref()
                        } else {
                            None
                        },
                    )
                })
            } && writes_files(seg, command) == Rest::Allow;
            if runs || asks || !readonly {
                rest = Rest::Ask;
            }
            asks |= runs;
        }
        if let Some(to) = moved {
            at = to;
        }
        prev = Some(seg);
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
                rest,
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
                rest,
            },
            rule,
            program,
        );
    }
    // on the host the plain `writer` CLI on PATH is the documented shell route, allowed as a
    // command of its own (the CLI checks its arguments; data-dir accesses were already denied)
    // even after a `cd` outside the vault (the PATH-vs-data-dir split does not depend on cwd)
    let host_writer_cli = ctx.on_host()
        && segments.iter().any(&plain_writer)
        && segments.iter().all(|s| {
            plain_writer(s)
                || plain_cd(s)
                || segment_text(s, command).is_some_and(|t| {
                    shell_readonly::is_read_only_with_home(t, Some(&ctx.root), ctx.home.as_deref())
                })
        });
    if !asks
        && (host_writer_cli
            || shell_readonly::is_read_only_with_home(
                command,
                Some(&ctx.root),
                if ctx.on_host() {
                    ctx.home.as_deref()
                } else {
                    None
                },
            ))
    {
        return Verdict::new(Decision::Allow, "readonly", program);
    }
    Verdict::new(Decision::Ask, "ask", program)
}

#[cfg(test)]
mod tests {

    fn gate_with(saved: &[&str], chat: &[&str]) -> ShellGate {
        let saved: Vec<String> = saved.iter().map(|s| s.to_string()).collect();
        ShellGate::new(
            std::sync::Arc::new(NoGateData),
            PathBuf::from("/v"),
            PathBuf::from("/v"),
            true,
            Vec::new(),
        )
        .with_saved(std::sync::Arc::new(move || saved.clone()))
        .with_chat_rules({
            let chat: Vec<String> = chat.iter().map(|s| s.to_string()).collect();
            std::sync::Arc::new(move || chat.clone())
        })
    }

    #[test]
    fn a_name_split_by_a_continuation_is_still_named() {
        assert!(super::names_python("x $(pyt\\\nhon3 -c 1)"));
        assert!(super::names_program("$(cu\\\nrl x)", "curl"));
    }

    /// The ask must be about the rewritten line's commands themselves: a resource that only
    /// appears inside a here-document body, or inside a word, is not the rewrite.
    #[test]
    fn a_resource_must_be_one_commands_whole_text_not_a_piece_of_the_line() {
        let g = gate_with(&[], &[]);
        let typed = "python3 - <<'EOF'\npython3 - <<'EOF'\nEOF";
        let Decision::Rewrite { command, .. } = g.decide(typed) else {
            panic!("a rewrite")
        };
        assert!(command.contains("python3 - <<'EOF'"), "the body is kept");
        // the unrewritten header appears in the body, and is still not the rewrite
        assert_eq!(
            g.answer_ask(typed, &["python3 - <<'EOF'".to_string()]),
            Asked::Reject(NOT_REWRITTEN.to_string())
        );
        // a piece of a word, and a here-document header alone, are not whole commands either
        assert_eq!(
            g.answer_ask(typed, &["run_python".to_string()]),
            Asked::Reject(NOT_REWRITTEN.to_string())
        );
        // the command as the backend lists it: its header, redirections included, no body
        let header = command.lines().next().unwrap().to_string();
        assert_ne!(
            g.answer_ask(typed, &[header]),
            Asked::Reject(NOT_REWRITTEN.to_string())
        );
    }

    #[test]
    fn a_typed_writer_segment_is_not_stripped_before_the_rules_read_the_line() {
        // the agent's own `writer run_python ...; git status` is judged whole, not as `git status`
        let g = gate_with(&["git status:*"], &[]);
        let typed = "writer run_python code=1; git status";
        assert_ne!(g.answer_ask(typed, &[]), Asked::Once);
    }

    /// A codemode script's pre-gate is rewrite-only (2026-12-16): a literal python shell
    /// call inside it is rewritten to Writer's line; denied literals (pip), dynamic python
    /// or curl commands, dynamic ordinary commands and writing literals are left untouched
    /// for the runtime shell gate and permission flow to judge on the actual inner call.
    #[test]
    fn a_codemode_script_pre_gate_rewrites_literals_and_never_refuses() {
        let g = gate_with(&[], &[]);
        match g.codemode_decide(
            "const r = await tools.shell({command: \"python3 -c 'print(1)'\"}); return r;",
        ) {
            CodemodeDecision::Rewrite { code } => {
                assert!(
                    code.contains("writer run_python"),
                    "python call is rewritten"
                );
                assert!(!code.contains("python3 -c"), "the literal is gone");
            }
            _ => panic!("a literal python call is rewritten"),
        }
        // a denied literal is not refused whole-script: it reaches the runtime gate as written
        assert_eq!(
            g.codemode_decide("await tools.shell({command: 'pip install requests'})"),
            CodemodeDecision::Allow
        );
        // dynamically built python and curl commands are left to the runtime shell gate
        assert_eq!(
            g.codemode_decide("const c = 'python3 -c x'; await tools.shell({command: c});"),
            CodemodeDecision::Allow
        );
        assert_eq!(
            g.codemode_decide("const ip = '1.2.3.4'; await tools.shell({command: `curl -s --resolve komga.dogehub.cloud:443:${ip} https://x`});"),
            CodemodeDecision::Allow
        );
        assert_eq!(
            g.codemode_decide("await tools.shell({command: `ls ${dir}`});"),
            CodemodeDecision::Allow
        );
        assert_eq!(
            g.codemode_decide("await tools.shell({command: 'rm x'});"),
            CodemodeDecision::Allow
        );
        // a shell call inside a string the script carries is data, not a call
        assert_eq!(
            g.codemode_decide("const s = \"tools.shell({command: 'python3 -c x'})\";"),
            CodemodeDecision::Allow
        );
    }

    /// The script scanner's edges (2026-12-07 review): comments are not code, a
    /// concatenated command is dynamic, a line continuation vanishes, nested shell calls
    /// dedupe to one edit, and the dynamic guard is gone (nothing is refused whole-script).
    #[test]
    fn a_codemode_script_scan_handles_comments_concatenation_continuations_and_nesting() {
        let g = gate_with(&[], &[]);
        // an apostrophe in a comment does not start a string over the real call
        assert_eq!(
            g.codemode_decide("// don't\nawait tools.shell({command: \"pip install requests\"});"),
            CodemodeDecision::Allow
        );
        assert!(matches!(
            g.codemode_decide(
                "/* don't */ await tools.shell({command: \"python3 -c 'print(1)'\"});"
            ),
            CodemodeDecision::Rewrite { .. }
        ));
        // a concatenated command is built, not read: left to the runtime shell gate
        assert_eq!(
            g.codemode_decide(
                "await tools.shell({command: \"python3 -c 'print(1)'\" + \" example\"});"
            ),
            CodemodeDecision::Allow
        );
        // a JS line continuation inside the literal joins the digits, adds no newline
        match g.codemode_decide("await tools.shell({command: \"python3 -c 'print(1\\\n2)'\"});") {
            CodemodeDecision::Rewrite { code } => {
                assert!(code.contains("print(12)"), "the continuation is joined");
            }
            _ => panic!("a literal python call is rewritten"),
        }
        // a nested shell call attributes its literal once, not twice
        match g.codemode_decide(
            "await tools.shell(withCommand(await tools.shell({command: \"python3 -c 'print(1)'\"})));",
        ) {
            CodemodeDecision::Rewrite { code } => {
                assert_eq!(
                    code.matches("writer run_python").count(),
                    1,
                    "the nested call is attributed once"
                );
            }
            _ => panic!("a literal python call is rewritten"),
        }
        // with Python routing off (`agent.python.shell=allowed`) a dynamic python command
        // is the ordinary permission flow's, not the gate's
        let off = ShellGate::new(
            std::sync::Arc::new(NoGateData),
            std::path::PathBuf::from("/v"),
            std::path::PathBuf::from("/v"),
            false,
            Vec::new(),
        );
        assert_eq!(
            off.codemode_decide("const c = 'python3 -c x'; await tools.shell({command: c});"),
            CodemodeDecision::Allow
        );
    }

    #[test]
    fn answer_ask_follows_the_decision_then_the_rules() {
        let g = gate_with(&["git push:*"], &["make:*"]);
        let none: Vec<String> = Vec::new();
        // read-only runs; a covered command runs; the chat's rules count for the chat only
        assert_eq!(g.answer_ask("ls", &none), Asked::Once);
        assert_eq!(g.answer_ask("git push origin", &none), Asked::Once);
        assert_eq!(g.answer_ask("make build", &none), Asked::Once);
        assert_eq!(g.answer_ask("rm x", &none), Asked::Card { command: None });
        // a deny holds whatever the rules say
        let keychain = "security find-generic-password -s Writer -w";
        let g = gate_with(&["security:*", keychain], &[]);
        assert!(matches!(
            g.answer_ask(keychain, &[keychain.to_string()]),
            Asked::Reject(_)
        ));
        // a rewrite is checked against what is asked, and its rest decides
        let typed = "python3 -c 1 && rm x";
        let Decision::Rewrite { command, .. } = g.decide(typed) else {
            panic!("a rewrite")
        };
        assert_eq!(
            g.answer_ask(typed, &[typed.to_string()]),
            Asked::Reject(NOT_REWRITTEN.to_string())
        );
        // what the backend lists: each command of the rewritten line
        let listed: Vec<String> = command.split(" && ").map(String::from).collect();
        assert_eq!(
            g.answer_ask(typed, &listed),
            Asked::Card {
                command: Some(command)
            }
        );
    }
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
        #[serde(default)]
        folders: Vec<String>,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct CtxJson {
        root: String,
        cwd: String,
        home: String,
        data_dir: String,
        #[serde(default)]
        protected: Vec<String>,
        skills: Vec<SkillJson>,
        network_on: bool,
        python: bool,
        denied: Vec<String>,
        scripts: HashMap<String, String>,
        #[serde(default)]
        launcher_dir: Option<String>,
    }

    #[derive(Deserialize, Debug, Default)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Expect {
        kind: String,
        command: Option<String>,
        reason: Option<String>,
        redirect: Option<String>,
        note: Option<String>,
        /// What the rest of a rewritten line needs (`allow` or `ask`).
        rest: Option<String>,
    }

    #[derive(Deserialize)]
    #[serde(
        tag = "kind",
        rename_all = "camelCase",
        rename_all_fields = "camelCase"
    )]
    enum CasePolicy {
        Normal,
        Gateway {
            #[serde(default)]
            command_approvals: bool,
        },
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
        policy: Option<CasePolicy>,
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
                ("rest", d.rest),
            ] {
                if let Some(val) = val {
                    e.insert(k.into(), val.into());
                }
            }
            slot["expect"] = e.into();
        }
        std::fs::write(FILE, serde_json::to_string_pretty(&doc).unwrap() + "\n").unwrap();
    }

    /// A home spelling of the launcher counts only when the line is pinned (`decide` decides).
    #[test]
    fn an_unpinned_home_launcher_is_refused() {
        let v = vectors();
        let ctx = GateCtx {
            root: v.ctx.root.clone().into(),
            cwd: v.ctx.cwd.clone().into(),
            home: Some(v.ctx.home.clone().into()),
            data_dir: Some(v.ctx.data_dir.clone().into()),
            ..GateCtx::default()
        };
        let line = r#""$HOME/Library/Application Support/computer.writer.app/bin/writer" version"#;
        let pinned = |pinned| {
            let cx = Cx { ctx: &ctx, pinned };
            judge(line, &cx, &ctx.cwd, 0).decision
        };
        assert!(matches!(pinned(false), Decision::Deny { .. }));
        assert_eq!(pinned(true), Decision::Ask);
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
            protected: Vec::new(),
            launcher_dir: v.ctx.launcher_dir.clone().map(PathBuf::from),
            skills: v
                .ctx
                .skills
                .iter()
                .map(|s| SkillFolder {
                    dir: s.dir.clone().into(),
                    links: s.links.iter().map(PathBuf::from).collect(),
                    place: s.place.clone(),
                    online: s.online,
                    folders: s.folders.clone(),
                })
                .collect(),
            network_on: case.network_on.unwrap_or(v.ctx.network_on),
            python: case.python.unwrap_or(v.ctx.python),
            denied: v.ctx.denied.clone(),
            script_text: Some(&read),
            policy: match case.policy {
                None | Some(CasePolicy::Normal) => ShellPolicy::Normal,
                Some(CasePolicy::Gateway { command_approvals }) => {
                    ShellPolicy::Gateway { command_approvals }
                }
            },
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
            Decision::Rewrite {
                command,
                note,
                rest,
            } => Expect {
                kind: "rewrite".into(),
                command: Some(command.clone()),
                note: Some(note.clone()),
                rest: Some(rest.kind().to_string()),
                ..Expect::default()
            },
        }
    }

    /// The skill's folders ride on the skill's `skill_run` rewrite (the note says so and the run
    /// takes them from the skill, never from the command); a rewritten `python3` names none.
    #[test]
    fn a_skill_rewrite_carries_the_skills_folders_and_a_python_rewrite_none() {
        let v = vectors();
        let case = |input: &str| Case {
            name: String::new(),
            input: input.into(),
            cwd: None,
            network_on: None,
            python: None,
            policy: None,
            expect: None,
        };
        let skill = run(&v, &case("python3 .agents/skills/aws/scripts/run.py"));
        let Decision::Rewrite { command, note, .. } = skill else {
            panic!("a rewrite");
        };
        assert!(
            command.starts_with("writer skill_run skill=aws "),
            "the skill rewrite names its skill"
        );
        assert!(
            !command.contains("files="),
            "the skill's folders are not an argument"
        );
        assert!(
            note.contains("~/.aws") && note.contains("~/.aws/sso/cache rw"),
            "the note names the skill folders"
        );
        // a skill with none says nothing of folders
        let Decision::Rewrite { note, .. } =
            run(&v, &case("python3 .agents/skills/x/scripts/run.py"))
        else {
            panic!("a rewrite");
        };
        assert!(
            !note.contains("folders"),
            "a skill with no folders says none"
        );
        // Python typed in the shell is run_python with no folder at all
        for line in [
            "python3 -c 'print(1)'",
            "python3 -c 'open(\"/etc/hosts\")' ~/.aws",
        ] {
            if let Decision::Rewrite { command, .. } = run(&v, &case(line)) {
                assert!(
                    command.starts_with("writer run_python "),
                    "shell python is rewritten to run_python"
                );
                assert!(
                    !command.contains("files=") && !command.contains("~/.aws rw"),
                    "the rewrite carries no vault folders"
                );
            }
        }
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct HostVectors {
        host_ctx: CtxJson,
        host_cases: Vec<Case>,
    }

    /// The host shell-gate vectors (SPECs/server-mode-spec.md §5.4/§8): the protected data dir
    /// and the agent child's HOME. A read-only command inside `/data/writer` is denied; `~` is
    /// `/data/agents/home`.
    #[test]
    fn the_host_vectors_pin_the_protected_folders_and_child_home() {
        let raw = std::fs::read_to_string(FILE).unwrap();
        let v: HostVectors = serde_json::from_str(&raw).expect("host vectors parse");
        assert!(v.host_cases.len() >= 5);
        for case in &v.host_cases {
            let read = |p: &Path| v.host_ctx.scripts.get(p.to_str()?).cloned();
            let ctx = GateCtx {
                root: v.host_ctx.root.clone().into(),
                cwd: case
                    .cwd
                    .clone()
                    .unwrap_or_else(|| v.host_ctx.cwd.clone())
                    .into(),
                home: Some(v.host_ctx.home.clone().into()),
                data_dir: Some(v.host_ctx.data_dir.clone().into()),
                protected: v.host_ctx.protected.iter().map(PathBuf::from).collect(),
                launcher_dir: v.host_ctx.launcher_dir.clone().map(PathBuf::from),
                skills: Vec::new(),
                network_on: v.host_ctx.network_on,
                python: case.python.unwrap_or(v.host_ctx.python),
                denied: Vec::new(),
                script_text: Some(&read),
                policy: ShellPolicy::Normal,
            };
            let got = describe(&decide(&case.input, &ctx));
            let want = case.expect.as_ref().expect("expect");
            assert_eq!(got.kind, want.kind, "{}: {got:?}", case.name);
            assert_eq!(got.reason, want.reason, "{}", case.name);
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
            assert_eq!(got.rest, want.rest, "{}", case.name);
        }
        assert!(dump.is_empty(), "no expectation:\n{}", dump.join("\n"));
    }
    // ---- gateway shell policy (SPECs/server-mode-spec.md §6.7) ----

    struct PolicySource {
        approvals: bool,
        host: bool,
    }

    impl GateSource for PolicySource {
        fn data(&self, _root: &Path) -> GateData {
            if self.host {
                GateData {
                    data_dir: Some(PathBuf::from("/data/writer")),
                    home: Some(PathBuf::from("/data/agents/home")),
                    protected: vec![PathBuf::from("/data/writer")],
                    gateway_command_approvals: self.approvals,
                    ..GateData::default()
                }
            } else {
                GateData {
                    gateway_command_approvals: self.approvals,
                    ..GateData::default()
                }
            }
        }
    }

    /// The card of a gateway shows what will run: a line the backend asks about that is not in the
    /// one the agent typed (or that was never seen) is on it, and one the gate denies is refused.
    #[test]
    fn a_gateway_card_never_shows_another_line_than_the_one_that_runs() {
        let gate = ShellGate::new(
            std::sync::Arc::new(OriginGateSource {
                inner: std::sync::Arc::new(PolicySource {
                    approvals: true,
                    host: true,
                }),
                origin: crate::agent::session::SessionOrigin::HostGateway,
            }),
            PathBuf::from("/data/vault"),
            PathBuf::from("/data/vault"),
            false,
            Vec::new(),
        );
        let asks = |of: &[&str]| of.iter().map(|r| r.to_string()).collect::<Vec<_>>();
        let plain = Asked::Card { command: None };
        assert_eq!(gate.answer_ask("make a && ls", &asks(&["make a"])), plain);
        assert_eq!(gate.answer_ask("make a", &[]), plain);
        for typed in ["make a", ""] {
            assert_eq!(
                gate.answer_ask(typed, &asks(&["make b", "make c"])),
                Asked::Card {
                    command: Some("make b\nmake c".into())
                }
            );
            let secret = asks(&["cat /data/writer/secrets.json"]);
            assert!(matches!(gate.answer_ask(typed, &secret), Asked::Reject(_)));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_file_tool_is_refused_in_a_protected_folder_as_written_and_through_a_link() {
        struct Kept(PathBuf);
        impl GateSource for Kept {
            fn data(&self, _root: &Path) -> GateData {
                GateData {
                    protected: vec![self.0.clone()],
                    ..GateData::default()
                }
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().canonicalize().unwrap();
        let (vault, kept) = (data.join("vault"), data.join("writer"));
        std::fs::create_dir_all(&vault).unwrap();
        std::fs::create_dir_all(&kept).unwrap();
        std::os::unix::fs::symlink(&kept, vault.join("linked")).unwrap();
        let gate = |source: std::sync::Arc<dyn GateSource>| {
            ShellGate::new(source, vault.clone(), vault.clone(), false, Vec::new())
        };
        let host = gate(std::sync::Arc::new(Kept(kept.clone())));
        let refused = |g: &ShellGate, path: &str| {
            let path = path.replace("{data}", data.to_str().unwrap());
            g.refuse_files(&vault, &[path]).is_some()
        };
        let desktop = gate(std::sync::Arc::new(NoGateData));
        for path in [
            "{data}/writer",
            "{data}/writer/secrets.json",
            "{data}/writer/*",
            "../writer/not-there-yet.json",
            "{data}/vault/../writer/x",
            "linked/secrets.json",
            "linked/*",
            "/proc/self/root/anything",
            // a search from above would read it
            "{data}/*",
            "/*",
        ] {
            assert!(refused(&host, path), "{path}");
            assert!(
                !refused(&desktop, path),
                "the desktop keeps nothing: {path}"
            );
        }
        // the shell the same: also the first step of a `cd` there
        let shell = |command: &str| {
            let ctx = GateCtx {
                root: vault.clone(),
                cwd: vault.clone(),
                home: None,
                data_dir: Some(kept.clone()),
                protected: vec![kept.clone()],
                launcher_dir: None,
                skills: Vec::new(),
                network_on: false,
                python: false,
                denied: Vec::new(),
                script_text: None,
                policy: ShellPolicy::Normal,
            };
            describe(&decide(command, &ctx)).kind
        };
        for command in ["cat linked/secrets.json", "cd linked && cat secrets.json"] {
            assert_eq!(shell(command), "deny", "{command}");
        }
        assert_eq!(shell("cat notes/linked.md"), "allow");
        for path in [
            "a.md",
            "{data}/vault/*",
            "{data}/writer-notes/a.md",
            "{data}/a.md",
            "*",
        ] {
            assert!(!refused(&host, path), "{path}");
        }
    }

    #[test]
    fn an_unattended_edit_is_refused_in_every_spelling_of_the_configuration_folders() {
        let dir = tempfile::tempdir().unwrap();
        // the vault itself lies below a folder of that name: only what is in the vault counts
        let root = dir.path().canonicalize().unwrap().join(".git/vault");
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(root.join("notes")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink("../.git", root.join("notes/linked")).unwrap();
            // the settings are not there yet: a write through the link would make them
            symlink("../.claude/settings.local.json", root.join("notes/s.md")).unwrap();
            symlink("../.claude", root.join("notes/agent")).unwrap();
            std::fs::create_dir_all(root.join(".claude/skills")).unwrap();
        }
        let gate = ShellGate::new(
            std::sync::Arc::new(NoGateData),
            root.clone(),
            root.join("notes"),
            false,
            Vec::new(),
        );
        let denied = |path: &str| matches!(gate.decide_edit(&[path]), Decision::Deny { .. });
        let absolute = root.join(".obsidian/app.json");
        for path in [
            "../.git/config",
            "../.GIT/config",
            "sub/.git",
            "../.obsidian/app.json",
            "../.obsidian./app.json",
            "../.obsidian\u{200c}/app.json",
            "../git~1/config",
            "missing/../linked/config",
            #[cfg(unix)]
            "linked/config",
            "../.claude/settings.json",
            "../.claude/settings.local.json",
            "../.CLAUDE/settings.local.json",
            "sub/.claude/settings.json",
            #[cfg(unix)]
            "s.md",
            #[cfg(unix)]
            "agent/settings.json",
            absolute.to_str().unwrap(),
        ] {
            assert!(denied(path), "{path}");
        }
        for path in [
            "a.md",
            "How .git works.md",
            "../.gitignore",
            "../new/a.md",
            "../.claude/skills/tidy/SKILL.md",
            "settings.json",
        ] {
            assert!(!denied(path), "{path}");
        }
        assert!(matches!(gate.decide_edit(&[]), Decision::Deny { .. }));
        assert!(matches!(
            gate.decide_edit(&["a.md", "../.git/x"]),
            Decision::Deny { .. }
        ));
    }

    fn policy_gate(origin: crate::agent::session::SessionOrigin, approvals: bool) -> ShellGate {
        let source = std::sync::Arc::new(OriginGateSource {
            inner: std::sync::Arc::new(PolicySource {
                approvals,
                host: false,
            }),
            origin,
        });
        ShellGate::new(
            source,
            PathBuf::from("/vault"),
            PathBuf::from("/vault"),
            false,
            Vec::new(),
        )
    }

    /// A host-chat gate over the host data dir facts (`/data/writer` protected, child HOME
    /// `/data/agents/home`).
    fn host_policy_gate(approvals: bool) -> ShellGate {
        let source = std::sync::Arc::new(OriginGateSource {
            inner: std::sync::Arc::new(PolicySource {
                approvals,
                host: true,
            }),
            origin: crate::agent::session::SessionOrigin::HostGateway,
        });
        ShellGate::new(
            source,
            PathBuf::from("/data/vault"),
            PathBuf::from("/data/vault"),
            true,
            Vec::new(),
        )
    }

    #[test]
    fn gateway_origins_deny_every_shell_call_when_command_approvals_are_off() {
        use crate::agent::session::SessionOrigin;
        for origin in [SessionOrigin::HostGateway, SessionOrigin::HostControl] {
            let gate = policy_gate(origin, false);
            assert!(!gate.forces_ask());
            for command in ["ls", "cat a.md", "rm a.md"] {
                assert!(
                    matches!(gate.decide(command), Decision::Deny { .. }),
                    "must be denied with command approvals off"
                );
            }
        }
    }

    #[test]
    fn gateway_origins_ask_for_every_shell_call_when_command_approvals_are_on() {
        use crate::agent::session::SessionOrigin;
        for origin in [SessionOrigin::HostGateway, SessionOrigin::HostControl] {
            let gate = policy_gate(origin, true);
            assert!(gate.forces_ask());
            for command in ["ls", "cat a.md", "rm a.md"] {
                assert_eq!(
                    gate.decide(command),
                    Decision::Ask,
                    "must ask with command approvals on"
                );
            }
            let encoded = crate::agent::claude_stream::encode_hook_answer_with(
                "req-1",
                &Decision::Ask,
                &serde_json::json!({"command": "ls"}),
                true,
            );
            assert!(
                encoded.contains("\"permissionDecision\":\"ask\""),
                "{encoded}"
            );
            let plain = crate::agent::claude_stream::encode_hook_answer(
                "req-1",
                &Decision::Ask,
                &serde_json::json!({"command": "ls"}),
            );
            assert!(!plain.contains("permissionDecision"), "{plain}");
        }
    }

    #[test]
    fn a_rule_the_user_saved_answers_a_gateway_chat_after_every_hard_refusal() {
        use crate::agent::session::SessionOrigin;
        let card = Asked::Card { command: None };
        for origin in [SessionOrigin::HostGateway, SessionOrigin::HostControl] {
            let with = |approvals| {
                policy_gate(origin, approvals)
                    .with_saved(std::sync::Arc::new(|| vec!["git push *".into()]))
                    .with_chat_rules(std::sync::Arc::new(|| {
                        vec!["make *".into(), "printf *".into()]
                    }))
            };
            let on = with(true);
            assert_eq!(on.answer_ask("git push origin", &[]), Asked::Once);
            assert_eq!(
                on.answer_ask("make build", &["make build".into()]),
                Asked::Once
            );
            // no rule: a card, also for what only reads and for a part of a line
            assert_eq!(on.answer_ask("ls", &[]), card);
            assert_eq!(on.answer_ask("make a && rm b", &["rm b".into()]), card);
            // what will run is not what was typed: its rule is not read for it
            assert_eq!(
                on.answer_ask("make a", &["rm b".into()]),
                Asked::Card {
                    command: Some("rm b".into())
                }
            );
            assert!(matches!(
                on.answer_ask("printf x > .obsidian/app.json", &[]),
                Asked::Reject(_)
            ));
            assert!(matches!(
                with(false).answer_ask("make build", &[]),
                Asked::Reject(_)
            ));
        }
    }

    #[test]
    fn the_desktop_origin_keeps_the_normal_gate_rules_even_with_gateway_approvals_on() {
        use crate::agent::session::SessionOrigin;
        let gate = policy_gate(SessionOrigin::Desktop, true);
        assert!(!gate.forces_ask());
        assert!(!gate.is_gateway());
        assert_eq!(gate.decide("ls"), Decision::Allow);
        assert_eq!(gate.decide("rm a.md"), Decision::Ask);
    }

    #[test]
    fn gateway_approvals_never_turn_a_hard_deny_into_an_approvable_card() {
        let gate = host_policy_gate(true);
        assert!(gate.is_gateway());
        assert!(gate.forces_ask());
        for command in [
            "cat /data/writer/secrets.json",
            "cd /data && cat writer/secrets.json",
            "pip install x",
            "printf x > .obsidian/app.json",
        ] {
            assert!(
                matches!(gate.decide(command), Decision::Deny { .. }),
                "must stay denied under gateway approvals on"
            );
        }
        assert_eq!(gate.decide("ls"), Decision::Ask);
        // quoted / concatenated / escaped spellings cannot slip past the vault-config deny
        for command in [
            "printf x > .ob\"\"sidian/app.json",
            "printf x > '.obsidian/app.json'",
            "printf x > .\\obsidian/app.json",
            "printf x > .git/config",
            "a=.obs; b=idian; printf x > ${a}${b}/app.json",
            "a=.obs; b=idian; mkdir -p ${a}${b}",
            "printf x > $'\\x2eobsidian/app.json'",
            // the same folders on a case-insensitive volume
            "printf x > .Obsidian/app.json",
            "printf x > .GIT/config",
            "printf x > .OBSIDI?N/app.json",
        ] {
            assert!(
                matches!(gate.decide(command), Decision::Deny { .. }),
                "must be denied under gateway approvals on"
            );
        }
        // a rewrite whose resulting line writes vault config is denied, not offered as a card
        let prompt = "python3 -c 'print(1)' > .ob\"\"sidian/app.json";
        assert!(matches!(gate.decide(prompt), Decision::Deny { .. }));
    }

    #[test]
    fn gateway_expansion_guard_checks_write_targets_only() {
        let v = vectors();
        let case = |input: &str| Case {
            name: String::new(),
            input: input.into(),
            cwd: None,
            network_on: None,
            python: None,
            policy: Some(CasePolicy::Gateway {
                command_approvals: true,
            }),
            expect: None,
        };
        for line in [
            "python3 .agents/skills/x/scripts/run.py go",
            "python3 -c 'print([1,2])'",
        ] {
            let decision = run(&v, &case(line));
            assert!(
                matches!(decision, Decision::Rewrite { .. }),
                "must stay a rewrite card"
            );
        }
        for line in [
            "printf '2 * 3\\n' > notes/a.md",
            "printf '%s\\n' \"price?\" > notes/a.md",
            "echo \"see [docs](x)\" > notes/a.md",
            "rm notes/temp[1].txt",
            "git commit -m \"fix [1]\"",
            "echo $(date) > notes/a.md",
            // a leading `*` matches no dot name
            "git add *",
            "rm drafts/*",
            "for f in *.md; do sed -i 's/a/b/' \"$f\"; done",
            "sed -i \"s/foo$/bar/\" notes/a.md",
            // text that is only printed, or a message
            "echo \"see .obsidian for config\" > notes/a.md",
            "git commit -m \"ignore the .git folder in docs\"",
            // what the gate cannot tell is the user's to answer
            "echo hi > \"notes/$(date +%F).md\"",
            "node build.js --out \"$OUT\"",
            "git commit -m \"fix $BUG\"",
        ] {
            assert_eq!(
                run(&v, &case(line)),
                Decision::Ask,
                "must ask under gateway approvals"
            );
        }
        for line in [
            "printf x > .obsidi?n/app.json",
            "printf x > .{obsidian}/app.json",
            "printf x > $(printf .obsidian)/app.json",
            // the start of the name is there to see, the rest is added when it runs
            "D=$(printf .ob)$(printf sidian); printf x > $D/app.json",
            "D=$(printf .OB)$(printf SIDIAN); printf x > $D/app.json",
            "rm .OBS*/app.json",
            "rm .obsidi?n/app.json",
            "shopt -s dotglob; rm -rf *",
            "GLOBIGNORE=x; rm -rf *",
            "rm .*",
            "rm -rf .[a-z]*",
            "rm .obs*/app.json",
            "rm \"$D\"/.obs*/app.json",
            "rm -rf {notes,.git}",
            "for f in .ob*; do rm -rf \"$f\"; done",
            // printed text another command reads is no longer only text
            "echo .obsidian | xargs rm -rf",
            "{ echo .obsidian; } | xargs rm -rf",
            "echo x > .obsidian/app.json",
            "git commit -m x .git/hooks",
        ] {
            assert!(
                matches!(run(&v, &case(line)), Decision::Deny { .. }),
                "must stay denied"
            );
        }
    }

    #[test]
    fn a_decision_reads_its_policy_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Counting {
            source: PolicySource,
            reads: std::sync::Arc<AtomicUsize>,
        }
        impl GateSource for Counting {
            fn data(&self, root: &Path) -> GateData {
                self.reads.fetch_add(1, Ordering::SeqCst);
                self.source.data(root)
            }
        }
        let reads = std::sync::Arc::new(AtomicUsize::new(0));
        let gate = ShellGate::new(
            std::sync::Arc::new(Counting {
                source: PolicySource {
                    approvals: false,
                    host: false,
                },
                reads: std::sync::Arc::clone(&reads),
            }),
            PathBuf::from("/v"),
            PathBuf::from("/v"),
            false,
            Vec::new(),
        );
        let decided = gate.decide_policy("ls");
        assert!(!decided.force_ask);
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        reads.store(0, Ordering::SeqCst);
        let _ = gate.answer_ask("ls", &[]);
        assert_eq!(reads.load(Ordering::SeqCst), 1);
    }
}
