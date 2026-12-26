//! Prefix rules Writer proposes for a shell call the CLI offered no "Always allow" rule for
//! (ADR 2026-11-17 addendum "Writer proposes prefix rules when the CLI sends none", spec 6.2).
//! Pure and Tauri-free: [`propose`] reads the command text only, [`with_proposals`] is the one
//! seam the stream mapper calls. The shell tool is the one the backend's table gives the
//! `shell` role (`tool_table.rs`); its rules are named by that tool.
//!
//! The command is split on `;`, `&&`, `||`, `|`, `&` and newlines, outside quotes. Each segment
//! becomes `<program> <subcommand>:*` (the program as written, absolute path included, because
//! the CLI matches rule text literally; the subcommand is the first word that is not a flag and reads like a
//! subcommand (`status`, `get-caller-identity`; two words for `aws`, `gcloud`, `az`, `gh`, `oci`),
//! else the program alone (`ls /tmp` is `ls:*`, `curl https://x` is `curl:*`);
//! leading `VAR=value` assignments are dropped). Decisions:
//!
//! - A segment that is only assignments (`P=x`) or `cd` needs no rule; neither refuses the rest.
//! - Arguments after the subcommand never matter (`:*`), so `$P` as an argument is fine; `$P` as
//!   the program or where the subcommand would be is unknown text and refuses.
//! - Read-only filters (`head`, `tail`, `grep`, `wc`, `sort`, `uniq`, `cut`, `jq`) get no rule.
//! - A prefix set is offered only when [`covered_by`] accepts it for this same line, so what the
//!   user approves is never asked again; otherwise (a filter that does not only read, a `cd`, a
//!   leading `VAR=value`, a flag before the subcommand) the card offers the exact command alone.
//! - One refused segment refuses every prefix rule (a rule set that does not cover the whole
//!   command would only half-work); the card then offers "This exact command" alone. Refused:
//!   `$(...)`, backticks, `(...)` groups, `<<`, process substitution, a redirection to a file
//!   (`2>&1`, `>&2`, `>/dev/null` are fine), and programs that run other code from their
//!   arguments (shells, `eval`, `sudo`, `rm`, `exec`, `xargs`, `env`, `find`, interpreters, shell
//!   keywords): a prefix on those would allow far more than the user saw.

use super::tool_table::ToolTable;
use serde_json::{json, Value};
use std::path::Path;

/// Read-only pipe filters: no rule, never a refusal.
const FILTERS: &[&str] = &["head", "tail", "grep", "wc", "sort", "uniq", "cut", "jq"];
/// Segments that are navigation, not a capability worth a rule.
const NO_RULE: &[&str] = &["cd"];
/// Programs whose first word is not a subcommand but code or another program to run.
const REFUSED_PROGRAMS: &[&str] = &[
    "rm",
    "source",
    ".",
    "env",
    "python",
    "node",
    "perl",
    "ruby",
    "php",
    "deno",
    "bun",
    "osascript",
    "for",
    "while",
    "until",
    "if",
    "then",
    "else",
    "elif",
    "fi",
    "do",
    "done",
    "case",
    "esac",
    "select",
    "function",
    "{",
    "}",
    "[[",
    "!",
];

/// The shells: a program that runs the text of its `-c` argument. The first [`POSIX_SHELLS`]
/// read a line the way [`scan`] does.
pub(crate) const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "fish", "csh", "tcsh"];
const POSIX_SHELLS: usize = 5;

/// The shells whose quoting the scanner models: the only ones that may run what it judged.
pub(crate) fn posix_shells() -> &'static [&'static str] {
    &SHELLS[..POSIX_SHELLS]
}

/// `text` without its line continuations (a backslash before a newline), which a POSIX shell
/// deletes before it reads a word.
pub(super) fn join_continued_lines(text: &str) -> String {
    text.replace("\\\n", "")
}

/// Is a name found in `text` as written or with its continuations joined? The one way to search
/// raw shell text for a name, where finding it is the stricter answer: a backslash-newline is no
/// continuation in a comment or after an escaped backslash, so joining alone glues the next line's
/// first word to the text before it and hides it.
pub(super) fn in_either_reading(text: &str, found: impl Fn(&str) -> bool) -> bool {
    found(text) || found(&join_continued_lines(text))
}

/// A space or a tab: what separates words. A shell keeps every other blank (`\r`, a no-break
/// space) as part of the word.
fn is_blank(c: char) -> bool {
    matches!(c, ' ' | '\t')
}
/// Wrappers that only start the command that follows them.
pub(crate) const PLAIN_WRAPPERS: &[&str] = &["exec", "command", "builtin", "nohup", "time"];
/// Programs that run another command from their arguments, so what they start cannot be read.
/// The one list the prefix rules refuse and the shell gate will not read through.
pub(crate) const OPAQUE_WRAPPERS: &[&str] = &[
    "eval", "sudo", "su", "doas", "xargs", "timeout", "nice", "watch", "script", "stdbuf",
    "setsid", "ionice", "chroot", "parallel", "ssh", "find", "awk", "gawk", "coproc", "arch",
];

/// Is `base` a program a prefix rule would allow far more than the user saw?
fn is_refused(base: &str) -> bool {
    REFUSED_PROGRAMS.contains(&base)
        || SHELLS.contains(&base)
        || PLAIN_WRAPPERS.contains(&base)
        || OPAQUE_WRAPPERS.contains(&base)
}

/// `*` is any run of characters: the one wildcard the backends' rule syntaxes share (Claude's
/// `Bash(a*b)`, OpenCode's bash resource glob). The one matcher of the gate, the keychain rules'
/// tests and OpenCode's rule conversion.
pub fn glob(pattern: &str, text: &str) -> bool {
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

/// CLIs whose operation is two words (`aws sts get-caller-identity`).
const TWO_LEVEL: &[&str] = &["aws", "gcloud", "az", "gh", "oci"];

/// What the card can offer for one command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BashProposal {
    /// `ruleContent` strings (`aws sts get-caller-identity:*`), empty when refused or when the
    /// command needs no rule.
    pub prefixes: Vec<String>,
    /// The whole command, always offered.
    pub exact: String,
}

pub fn propose(command: &str) -> BashProposal {
    let exact = command.trim().to_string();
    let mut prefixes: Vec<String> = prefix_rules(command)
        .unwrap_or_default()
        .into_iter()
        .filter(|r| !is_writer_rule(r))
        .collect();
    // judged without a vault (no absolute path counts as inside): what covers here covers there
    if !covers(&prefixes, command, None) {
        prefixes.clear();
    }
    BashProposal {
        prefixes,
        // Writer's own command is never a shell rule (its writes have their own cards)
        exact: if is_writer_rule(&exact) {
            String::new()
        } else {
            exact
        },
    }
}

/// Is this saved-rule text about Writer's own command (`writer *`, `writer skill_run:*`, a path to
/// it)? Such a rule is never offered or kept: what `writer` does has its own cards, and a rule on
/// it would allow every later one.
pub fn is_writer_rule(rule: &str) -> bool {
    let rule = rule.trim();
    let rule = rule.strip_suffix(":*").unwrap_or(rule);
    rule.split_whitespace()
        .next()
        .is_some_and(|w| w.rsplit('/').next() == Some("writer"))
}

/// Remove Writer's own command from the `addRules` suggestions of a shell request, whoever made
/// them (the backend's, or [`with_proposals`]); a suggestion left with no rule goes too.
pub fn drop_writer_rules(suggestions: &mut Vec<Value>) {
    for s in suggestions.iter_mut() {
        if let Some(rules) = s.get_mut("rules").and_then(Value::as_array_mut) {
            rules.retain(|r| {
                !r.get("ruleContent")
                    .and_then(Value::as_str)
                    .is_some_and(is_writer_rule)
            });
        }
    }
    suggestions.retain(|s| {
        s.get("type").and_then(Value::as_str) != Some("addRules")
            || s.get("rules")
                .and_then(Value::as_array)
                .is_none_or(|r| !r.is_empty())
    });
}

/// Is the whole `command` allowed by the saved `rules`? The one matcher of Writer's own "Always
/// allow" for shell commands, on both backends (ADR 2026-12-02 point 3). A rule is a `ruleContent`
/// as a card offers it: Claude's `prefix:*` (the command starts with the prefix's words), OpenCode's
/// glob (`echo *`, [`glob`] over the command's words, its program word literal) or the exact
/// command text.
///
/// The exact text covers the whole command. Otherwise every command of the line (split like the
/// prefix proposals split it) must be covered by a rule, or be read-only by the one classifier
/// (`shell_readonly::is_read_only`, over `root`): nothing else is skipped, so `git status; tail
/// ~/.ssh/key` or `git status | jq -n env` is not covered by `git status:*`. A command with a
/// leading `VAR=value`, a program word the shell expands (`$P`), or a path where the rule names
/// none is never covered by a prefix or glob rule. A line the scanner refuses (`$(...)`,
/// backticks, a redirection to a file, a here-document) is covered by an exact rule only.
pub fn covered_by(rules: &[String], command: &str, root: &Path) -> bool {
    covers(rules, command, Some(root))
}

fn covers(rules: &[String], command: &str, root: Option<&Path>) -> bool {
    let command = command.trim();
    if command.is_empty() || rules.is_empty() {
        return false;
    }
    if rules.iter().any(|r| r == command) {
        return true;
    }
    let Some(segments) = scan(command) else {
        return false;
    };
    let mut covered = false;
    for seg in &segments {
        let words = &seg.words;
        if words.is_empty() {
            // a redirection with no command (`< file`) is a read of that file
            if seg.live.contains('<') {
                return false;
            }
            continue;
        }
        // an input redirection reads a file the rule never named, wherever it sits
        let named = !seg.live.contains('<')
            && !is_assignment(&words[0])
            && !seg.word_live[0]
            && rules.iter().any(|r| rule_covers(r, words));
        if named {
            covered = true;
        } else if !super::shell_readonly::segment_reads(seg, root) {
            return false;
        }
    }
    covered
}

/// Does one rule cover one command of a line, given as its words? The program word is matched
/// literally: a prefix rule names it, a glob rule names it before its first `*`.
fn rule_covers(rule: &str, words: &[String]) -> bool {
    if let Some(prefix) = rule.strip_suffix(":*") {
        let wanted: Vec<&str> = prefix.split_whitespace().collect();
        return !wanted.is_empty()
            && words.len() >= wanted.len()
            && wanted.iter().zip(words).all(|(w, x)| w == x);
    }
    rule.contains('*')
        && rule.split(' ').next() == words.first().map(String::as_str)
        && glob(rule, &words.join(" "))
}

fn prefix_rules(command: &str) -> Option<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for words in split(command)? {
        if let Some(rule) = rule_for(&words)? {
            if !out.contains(&rule) {
                out.push(rule);
            }
        }
    }
    Some(out)
}

/// `Some(None)` no rule needed, `Some(Some(rule))`, `None` refused.
fn rule_for(words: &[String]) -> Option<Option<String>> {
    let start = words.iter().take_while(|w| is_assignment(w)).count();
    let Some(program) = words.get(start) else {
        return Some(None);
    };
    if program.contains('$') {
        return None;
    }
    let base = program.rsplit('/').next().unwrap_or(program);
    if FILTERS.contains(&base) || NO_RULE.contains(&base) {
        return Some(None);
    }
    // python3.11 -> python
    let family = base.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    if is_refused(base) || is_refused(family) {
        return None;
    }
    let mut rule = program.clone();
    let operands = words[start + 1..].iter().filter(|w| !w.starts_with('-'));
    // every pass either takes the word or leaves the loop, so `taken` is the index
    for (taken, w) in operands.enumerate() {
        if taken == subcommand_depth(base) {
            break; // the rest are arguments and do not matter
        }
        if w.contains(['$', '*', '?', '[']) {
            return None; // unknown text where a subcommand would be
        }
        if !is_subcommand(w) {
            break; // a path, URL or KEY=value: an argument, not a subcommand
        }
        rule.push(' ');
        rule.push_str(w);
    }
    rule.push_str(":*");
    Some(Some(rule))
}

/// How many words name the operation: `aws sts get-caller-identity`, `gh pr view`, but
/// `git status`.
fn subcommand_depth(program: &str) -> usize {
    if TWO_LEVEL.contains(&program) {
        2
    } else {
        1
    }
}

/// `status`, `get-caller-identity`, `s3:ls`: not a path, a URL, `KEY=value` or other text.
fn is_subcommand(word: &str) -> bool {
    word.chars().next().is_some_and(char::is_alphanumeric)
        && word
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | ':' | '@' | '+'))
}

pub(super) fn is_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// How the word after a redirection operator is judged.
#[derive(Clone, Copy)]
enum Redirect {
    /// `>` / `>>` (`amp`: `>&`, the target may be a descriptor).
    Out { amp: bool },
    /// `<` (reading is harmless).
    In,
}

/// A here-document the scanner read in [`Mode::Gate`]: its delimiter and what its body holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Heredoc {
    pub tag: String,
    /// The delimiter was quoted (`<<'EOF'`, `<<"EOF"`, `<<\EOF`): the body is literal text.
    pub quoted: bool,
    /// `<<-`: leading tabs of the body lines and of the delimiter line are not part of them.
    pub strip_tabs: bool,
    /// An unquoted delimiter whose body holds `$`, a backtick or a backslash: the shell expands it
    /// before the program reads it (and `$(...)` runs a command).
    pub expands: bool,
    /// An unquoted delimiter whose body holds `$(` or a backtick: the shell RUNS a command while it
    /// reads the body, so the body is code, not text.
    pub runs: bool,
    /// Byte range of the body lines (empty for an empty body).
    pub body: (usize, usize),
}

/// A redirection of a command, with where it sits in the text ([`Mode::Gate`] only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Redirection {
    /// Byte range of the operator and its target (`2>&1`, `> out.txt`, `<<-'EOF'`).
    pub start: usize,
    pub end: usize,
    /// The target's text (the delimiter for a here-document).
    pub target: String,
    /// The target is expanded by the shell (`> $F`, `> *.txt`).
    pub live: bool,
    pub heredoc: Option<Heredoc>,
}

/// The raw text of a redirection's target (quotes included, operator excluded) as written in
/// `whole`.
pub(super) fn redirect_target_raw<'a>(whole: &'a str, redirect: &Redirection) -> &'a str {
    let slice = whole.get(redirect.start..redirect.end).unwrap_or("");
    let Some(at) = slice.find(['<', '>']) else {
        return slice;
    };
    let rest = &slice[at..];
    let rest = rest.trim_start_matches(['>', '<', '&', '|']);
    rest.trim_start_matches([' ', '\t'])
}

/// The operator after a command, up to the next one: the one reading of how two commands of a
/// line are joined, taken by the scanner (so continuations, comments and here-documents between
/// them are read as the shell reads them; no other code reads the text between commands).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Joint {
    /// The start or the end of the line.
    Edge,
    /// `&&`: the next runs only when this one succeeded.
    And,
    /// `||`.
    Or,
    /// `;` or a line break (a comment's end included).
    Seq,
    /// `|` or `|&`: the next reads this one's output.
    Pipe,
    /// `&`.
    Background,
}

/// One command of a split line: its words, and the characters the scanner saw **unquoted** in it
/// (`$` also inside double quotes), of `LIVE`: the ones a shell expands, reads a file for or
/// treats as a comment. Prefix rules ignore them; the read-only classifier refuses on them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Segment {
    pub words: Vec<String>,
    pub live: String,
    /// Byte range of each word in the scanned text, quotes included.
    pub spans: Vec<(usize, usize)>,
    /// Whether each word holds an unquoted character the shell expands (`$`, a glob, a brace).
    pub word_live: Vec<bool>,
    /// The command's redirections, in order ([`Mode::Gate`] only; empty otherwise).
    pub redirects: Vec<Redirection>,
    /// A word the shell rewrites before the program sees it, beyond [`Segment::word_live`]: an
    /// unquoted backslash escape, an unquoted `~` (bash's home folder at a word's start, after its
    /// first `=` or after a `:`; anywhere else zsh may still read it), zsh's `^` glob and `==` (a
    /// word-initial `=` after a key). Only the Writer call recogniser asks it
    /// (`shell_writer::classify`): the words it shows must be the words that run. The other
    /// readers keep their own handling of these (the gate resolves `~/` through the home folder).
    pub rewritten: bool,
    /// The operator that ends the command.
    pub next: Joint,
}

/// The characters recorded in [`Segment::live`]: expansion (`$`), input redirection and comment
/// (`<`, `#`), brace expansion (`{`, `}`) and globs (`*`, `?`, `[`); a word-initial `=` is
/// recorded too (zsh's `=cmd` expansion).
const LIVE: &str = "$<#{}*?[";
/// What makes a WORD live (the others of [`LIVE`] are operators or comment markers).
const WORD_LIVE: &str = "${}*?[";

/// What the scanner accepts. `Strict` refuses a redirection to a file and here-documents (the
/// prefix rules and the read-only classifier); `Gate` reads them, with positions, for the shell
/// gate, which rewrites one command in place.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Strict,
    Gate,
}

struct Cursor<'a> {
    text: &'a str,
    at: usize,
}

impl Cursor<'_> {
    /// Passes the line continuations here; `true` when there was one.
    fn skip_continuations(&mut self) -> bool {
        let from = self.at;
        while self.text[self.at..].starts_with("\\\n") {
            self.at += 2;
        }
        self.at > from
    }

    fn peek(&self) -> Option<char> {
        self.text[self.at..].chars().next()
    }

    fn next(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.at += c.len_utf8();
        Some(c)
    }
}

struct Scanner {
    mode: Mode,
    segments: Vec<Segment>,
    /// Live characters seen since the last segment ended (carried over an empty segment).
    live: String,
    words: Vec<String>,
    spans: Vec<(usize, usize)>,
    word_live: Vec<bool>,
    redirects: Vec<Redirection>,
    /// [`Segment::rewritten`] of the segment being read.
    rewritten: bool,
    cur: String,
    cur_live: bool,
    /// The word being read holds a quote or an escape: every shell reads it as an argument.
    cur_quoted: bool,
    /// A line continuation came after the word being read started.
    cur_continued: bool,
    in_word: bool,
    word_start: usize,
    /// Byte offset of the character being read: where a word that ends here ends.
    at: usize,
    pending: Option<Redirect>,
    redirect_start: usize,
    /// The command being read has a `&>`: a redirection to bash and zsh, but `&` and then `>`
    /// to dash and ksh, where the words after its target are a command of their own.
    amp_redirect: bool,
    /// Here-documents whose body starts at the next newline: (segment, redirection) indexes.
    awaiting: Vec<(usize, usize)>,
    refused: bool,
}

impl Scanner {
    fn begin(&mut self, start: usize) {
        if !self.in_word {
            self.word_start = start;
            self.in_word = true;
        }
    }

    fn push_char(&mut self, c: char, start: usize) {
        self.begin(start);
        self.cur.push(c);
    }

    fn end_word(&mut self) {
        if !self.in_word {
            return;
        }
        let text = std::mem::take(&mut self.cur);
        let live = std::mem::take(&mut self.cur_live);
        self.cur_quoted = false;
        self.cur_continued = false;
        self.in_word = false;
        match self.pending.take() {
            None => {
                self.refused |= self.amp_redirect;
                self.words.push(text);
                self.spans.push((self.word_start, self.at));
                self.word_live.push(live);
            }
            Some(kind) => {
                if self.mode == Mode::Gate {
                    self.redirects.push(Redirection {
                        start: self.redirect_start,
                        end: self.at,
                        target: text,
                        live,
                        heredoc: None,
                    });
                } else if let Redirect::Out { amp } = kind {
                    let fd = amp && (text == "1" || text == "2");
                    if text != "/dev/null" && !fd {
                        self.refused = true;
                    }
                }
            }
        }
    }

    /// `next` is the operator that ends the command. A segment is pushed once, so of `|` and the
    /// line break after it the first one counts.
    fn end_segment(&mut self, next: Joint) {
        self.end_word();
        self.amp_redirect = false;
        if self.pending.take().is_some() {
            self.refused = true; // `echo >` with no target
        }
        if !self.words.is_empty() || (self.mode == Mode::Gate && !self.redirects.is_empty()) {
            let index = self.segments.len();
            for (i, r) in self.redirects.iter().enumerate() {
                if r.heredoc.is_some() {
                    self.awaiting.push((index, i));
                }
            }
            self.segments.push(Segment {
                words: std::mem::take(&mut self.words),
                live: std::mem::take(&mut self.live),
                spans: std::mem::take(&mut self.spans),
                word_live: std::mem::take(&mut self.word_live),
                redirects: std::mem::take(&mut self.redirects),
                rewritten: std::mem::take(&mut self.rewritten),
                next,
            });
        }
    }

    /// An unquoted `>` or `<`. The word touching it is the descriptor in every shell when it is
    /// one bare ASCII digit with no line continuation in or after it (`2>&1`). Any other bare
    /// number refuses the line, as the shells disagree on it (bash reads `12>f` as a descriptor,
    /// zsh, dash and ksh as an argument; zsh reads `2\<newline>>f` as an argument, the others as
    /// a descriptor). Every other word, a quoted or escaped number too, is an argument.
    fn redirect(&mut self, op: char, cur: &mut Cursor) {
        let start;
        let number = self.in_word
            && !self.cur_quoted
            && !self.cur.is_empty()
            && self.cur.bytes().all(|b| b.is_ascii_digit());
        let descriptor = number && self.cur.len() == 1 && !self.cur_continued;
        self.refused |= number && !descriptor;
        if descriptor {
            start = self.word_start;
            self.cur.clear();
            self.in_word = false;
        } else {
            self.end_word();
            start = self.at;
        }
        if self.pending.take().is_some() {
            self.refused = true; // `> >`
        }
        self.redirect_start = start;
        if op == '<' {
            match cur.peek() {
                Some('<') => {
                    if self.mode == Mode::Gate {
                        self.heredoc(start, cur);
                    } else {
                        self.refused = true; // heredoc, here-string
                    }
                    return;
                }
                Some('(') => self.refused = true, // <(...)
                Some('&') => {
                    cur.next();
                }
                _ => {}
            }
            self.pending = Some(Redirect::In);
            return;
        }
        let mut amp = false;
        match cur.peek() {
            Some('(') => self.refused = true, // >(...)
            Some('>') | Some('|') => {
                cur.next();
            }
            Some('&') => {
                cur.next();
                amp = true;
            }
            _ => {}
        }
        self.pending = Some(Redirect::Out { amp });
    }

    /// `<<[-]TAG` after the first `<` (the cursor is on the second): reads the delimiter and
    /// records the here-document, whose body is read at the next newline.
    fn heredoc(&mut self, start: usize, cur: &mut Cursor) {
        cur.next(); // the second `<`
        if cur.peek() == Some('<') {
            self.refused = true; // `<<<` here-string
            return;
        }
        let strip_tabs = cur.peek() == Some('-');
        if strip_tabs {
            cur.next();
        }
        while matches!(cur.peek(), Some(' ' | '\t')) {
            cur.next();
        }
        let mut tag = String::new();
        let mut quoted = false;
        while let Some(c) = cur.peek() {
            if is_blank(c) || c == '\n' || ";&|<>()".contains(c) {
                break;
            }
            cur.next();
            match c {
                '\'' | '"' => {
                    quoted = true;
                    loop {
                        match cur.next() {
                            Some(n) if n == c => break,
                            Some(n) => tag.push(n),
                            None => {
                                self.refused = true;
                                return;
                            }
                        }
                    }
                }
                '\\' => {
                    quoted = true;
                    match cur.next() {
                        Some(n) => tag.push(n),
                        None => {
                            self.refused = true;
                            return;
                        }
                    }
                }
                '$' | '`' => {
                    self.refused = true; // a delimiter that expands
                    return;
                }
                c => tag.push(c),
            }
        }
        if tag.is_empty() {
            self.refused = true;
            return;
        }
        self.redirects.push(Redirection {
            start,
            end: cur.at,
            target: tag.clone(),
            live: false,
            heredoc: Some(Heredoc {
                tag,
                quoted,
                strip_tabs,
                expands: false,
                runs: false,
                body: (0, 0),
            }),
        });
    }

    /// The segment ended at a newline: the bodies of the here-documents it opened follow, one
    /// after the other, each up to its delimiter line. An unterminated body refuses the line.
    fn read_bodies(&mut self, cur: &mut Cursor) {
        for (seg, red) in std::mem::take(&mut self.awaiting) {
            let Some(h) = self.segments[seg].redirects[red].heredoc.clone() else {
                continue;
            };
            let mut joined = String::new();
            let body_start = cur.at;
            let mut body_end = cur.at;
            // bash and zsh join a continued line before they look for the delimiter (unquoted
            // body), dash and ksh do not: a delimiter made that way ends the body for only some
            let mut continued = String::new();
            loop {
                if cur.at >= cur.text.len() {
                    self.refused = true; // no delimiter line
                    return;
                }
                let rest = &cur.text[cur.at..];
                let (line, step) = match rest.find('\n') {
                    Some(i) => (&rest[..i], i + 1),
                    None => (rest, rest.len()),
                };
                cur.at += step;
                let compared = if h.strip_tabs {
                    line.trim_start_matches('\t')
                } else {
                    line
                };
                if compared == h.tag {
                    break;
                }
                let odd =
                    !h.quoted && line.bytes().rev().take_while(|b| *b == b'\\').count() % 2 == 1;
                if odd {
                    continued.push_str(&compared[..compared.len() - 1]);
                } else if !continued.is_empty() {
                    continued.push_str(line);
                    if continued == h.tag {
                        self.refused = true;
                        return;
                    }
                    continued.clear();
                }
                joined.push_str(line);
                joined.push('\n');
                body_end = cur.at;
            }
            // an unquoted body is read by the shell with every backslash-newline pair removed
            // (`$\<newline>(cmd)` is `$(cmd)`)
            let joined = join_continued_lines(&joined);
            let expands = !h.quoted && joined.contains(['$', '`', '\\']);
            let runs = !h.quoted && (joined.contains("$(") || joined.contains('`'));
            if let Some(h) = self.segments[seg].redirects[red].heredoc.as_mut() {
                h.expands = expands;
                h.runs = runs;
                h.body = (body_start, body_end);
            }
        }
    }
}

/// Quote-aware split into segments of unquoted words. `None` when the command cannot be read
/// safely (expansion, grouping, a file redirection, an unterminated quote).
fn split(command: &str) -> Option<Vec<Vec<String>>> {
    scan(command).map(|s| s.into_iter().map(|g| g.words).collect())
}

/// [`split`] with what each segment holds unquoted ([`Segment::live`]): the one scanner.
pub(super) fn scan(command: &str) -> Option<Vec<Segment>> {
    scan_in(command, Mode::Strict)
}

/// The scanner for the shell gate: the same reading, but a redirection to a file and a
/// here-document are read (with their positions) instead of refused, and every word carries its
/// byte range, so one command can be replaced in place.
pub(super) fn scan_gate(command: &str) -> Option<Vec<Segment>> {
    scan_in(command, Mode::Gate)
}

fn scan_in(command: &str, mode: Mode) -> Option<Vec<Segment>> {
    let mut s = Scanner {
        mode,
        segments: Vec::new(),
        live: String::new(),
        words: Vec::new(),
        spans: Vec::new(),
        word_live: Vec::new(),
        redirects: Vec::new(),
        rewritten: false,
        cur: String::new(),
        cur_live: false,
        cur_quoted: false,
        cur_continued: false,
        in_word: false,
        word_start: 0,
        at: 0,
        pending: None,
        redirect_start: 0,
        amp_redirect: false,
        awaiting: Vec::new(),
        refused: false,
    };
    let mut cur = Cursor {
        text: command,
        at: 0,
    };
    loop {
        let start = cur.at;
        let Some(c) = cur.next() else { break };
        s.at = start;
        // every character here is unquoted (a quote or an escape takes its text inside)
        // zsh expands a word that starts with `=` to a program's full path (`=ls` is `/bin/ls`)
        let initial_eq = c == '=' && !s.in_word;
        if LIVE.contains(c) || initial_eq {
            s.live.push(c);
        }
        // `$\<newline>(` is `$(`: the shell joins the lines before it reads the `$`
        if c == '$' && cur.skip_continuations() {
            s.rewritten = true;
        }
        match c {
            '\n' => {
                s.end_segment(Joint::Seq);
                if !s.awaiting.is_empty() {
                    s.read_bodies(&mut cur);
                }
            }
            ';' => s.end_segment(Joint::Seq),
            c if is_blank(c) => s.end_word(),
            '&' => {
                let continued = cur.skip_continuations();
                match cur.peek() {
                    Some('&') => {
                        cur.next();
                        s.end_segment(Joint::And);
                    }
                    // `&>/dev/null`: the `&` belongs to the redirection
                    Some('>') => {
                        s.end_word();
                        s.amp_redirect = true;
                        // `&\<newline>>` is `&>` to bash, `&` and then `>` to zsh, dash and ksh
                        s.refused |= continued;
                    }
                    _ => s.end_segment(Joint::Background),
                }
            }
            // a continuation inside `||` or `|&` leaves the operator whole
            '|' => {
                cur.skip_continuations();
                let next = match cur.peek() {
                    Some('|') => Joint::Or,
                    _ => Joint::Pipe,
                };
                if matches!(cur.peek(), Some('|') | Some('&')) {
                    cur.next();
                }
                s.end_segment(next);
            }
            '>' | '<' => s.redirect(c, &mut cur),
            '(' | ')' | '`' => return None,
            '#' if !s.in_word => {
                // a comment runs to the end of the line
                while let Some(n) = cur.next() {
                    if n == '\n' {
                        s.at = cur.at - 1;
                        s.end_segment(Joint::Seq);
                        if !s.awaiting.is_empty() {
                            s.read_bodies(&mut cur);
                        }
                        break;
                    }
                }
            }
            '\\' => {
                s.rewritten = true;
                match cur.next() {
                    Some('\n') => s.cur_continued |= s.in_word,
                    None => {}
                    Some(n) => {
                        s.push_char(n, start);
                        s.cur_quoted = true;
                    }
                }
            }
            // ANSI-C quoting: a backslash escapes, so `\'` does not end the word. The text is not
            // what it says (`$'\x41'` is `A`), so the word is live
            '$' if cur.peek() == Some('\'') => {
                cur.next();
                s.begin(start);
                s.cur_live = true;
                s.cur_quoted = true;
                s.cur.push('$');
                loop {
                    match cur.next()? {
                        '\'' => break,
                        '\\' => {
                            s.cur.push('\\');
                            s.cur.push(cur.next()?);
                        }
                        n => s.cur.push(n),
                    }
                }
            }
            '\'' => {
                s.begin(start);
                s.cur_quoted = true;
                loop {
                    match cur.next()? {
                        '\'' => break,
                        n => s.cur.push(n),
                    }
                }
            }
            '"' => {
                s.begin(start);
                s.cur_quoted = true;
                loop {
                    match cur.next()? {
                        '"' => break,
                        '`' => return None,
                        // `$VAR` expands inside double quotes; `$"` closing the quote does not
                        '$' => {
                            s.rewritten |= cur.skip_continuations();
                            if cur.peek() == Some('(') {
                                return None;
                            }
                            if cur.peek() != Some('"') {
                                s.live.push('$');
                                s.cur_live = true;
                            }
                            s.cur.push('$');
                        }
                        '\\' => match cur.next()? {
                            n @ ('"' | '\\' | '$' | '`') => s.cur.push(n),
                            // a line continuation: the shell deletes both characters
                            '\n' => s.rewritten = true,
                            n => {
                                s.cur.push('\\');
                                s.cur.push(n);
                            }
                        },
                        n => s.cur.push(n),
                    }
                }
            }
            c => {
                if WORD_LIVE.contains(c) || initial_eq {
                    s.cur_live = true;
                }
                // a `~`, zsh's `^`, or `==` (`key==cmd`): see `Segment::rewritten`
                if c == '~' || c == '^' || (c == '=' && s.in_word && s.cur.ends_with('=')) {
                    s.rewritten = true;
                }
                s.push_char(c, start);
            }
        }
        if s.refused {
            return None;
        }
    }
    s.at = command.len();
    s.end_segment(Joint::Edge);
    if s.refused || !s.awaiting.is_empty() {
        return None;
    }
    // live characters of a command with no words (`< file` alone) taint the last segment
    if !s.live.is_empty() {
        match s.segments.last_mut() {
            Some(last) => last.live.push_str(&s.live),
            None => s.segments.push(Segment {
                words: Vec::new(),
                live: s.live,
                spans: Vec::new(),
                word_live: Vec::new(),
                redirects: Vec::new(),
                rewritten: s.rewritten,
                next: Joint::Edge,
            }),
        }
    }
    Some(s.segments)
}

fn is_allow_add_rules(s: &Value) -> bool {
    s.get("type").and_then(Value::as_str) == Some("addRules")
        && s.get("behavior").and_then(Value::as_str) != Some("deny")
}

fn add_rules(tool: &str, contents: &[String], proposal: &str) -> Value {
    json!({
        "type": "addRules",
        "behavior": "allow",
        "rules": contents.iter()
            .map(|c| json!({"toolName": tool, "ruleContent": c}))
            .collect::<Vec<_>>(),
        // Writer's own, not the CLI's: the card labels it, `updated_permissions` strips it
        "proposal": proposal,
    })
}

/// The suggestions of a permission request: the backend's own, unchanged, when it sent an
/// `addRules` one (or the tool is not the shell of `tools`); otherwise those plus Writer's
/// proposal (`proposal: "prefix"` for the prefix rules when there are any, `proposal: "exact"` for
/// the whole command). The command is the shell tool's primary argument.
pub fn with_proposals(
    tools: &ToolTable,
    tool: &str,
    input: &Value,
    mut suggestions: Vec<Value>,
) -> Vec<Value> {
    if !tools.is_shell(tool) || suggestions.iter().any(is_allow_add_rules) {
        return suggestions;
    }
    let Some(command) = tools
        .primary_arg(tool, input)
        .filter(|c| !c.trim().is_empty())
    else {
        return suggestions;
    };
    let p = propose(command);
    if !p.prefixes.is_empty() {
        suggestions.push(add_rules(tool, &p.prefixes, "prefix"));
    }
    if !p.exact.is_empty() {
        suggestions.push(add_rules(tool, &[p.exact], "exact"));
    }
    suggestions
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writers_own_command_is_never_offered_as_a_rule() {
        for r in [
            "writer *",
            "writer skill_run:*",
            "./writer *",
            "/x/writer run_python:*",
        ] {
            assert!(is_writer_rule(r), "{r}");
        }
        for r in ["git status:*", "echo writer", "writers *"] {
            assert!(!is_writer_rule(r), "{r}");
        }
        let p = propose("writer run_python code=1");
        assert!(p.prefixes.is_empty() && p.exact.is_empty());
        // a backend's own suggestion loses the rule, and goes when it has none left
        let mut s = vec![
            add_rules("bash", &["writer *".into(), "git status:*".into()], "x"),
            add_rules("bash", &["writer *".into()], "x"),
        ];
        drop_writer_rules(&mut s);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0]["rules"].as_array().unwrap().len(), 1);
    }

    fn saved(rules: &[&str]) -> Vec<String> {
        rules.iter().map(|r| r.to_string()).collect()
    }

    /// The saved-rule matcher: both rule syntaxes and the exact text, every command of a line
    /// covered, nothing for a line it cannot read, and no rule covers a command it does not name.
    #[test]
    fn saved_rules_cover_a_whole_line_or_nothing() {
        let cases: &[(&[&str], &str, bool)] = &[
            // the CLI's prefix syntax
            (&["git status:*"], "git status", true),
            (&["git status:*"], "git status -s", true),
            (&["git status:*"], "git statusx", false),
            (&["git status:*"], "git push", false),
            (&["ls:*"], "ls -la /tmp", true),
            (&["/usr/bin/git log:*"], "/usr/bin/git log -n 3", true),
            (&["/usr/bin/git log:*"], "git log", false),
            // OpenCode's glob syntax, over the command's words
            (&["echo *"], "echo hi there", true),
            (&["echo *"], "echo", false),
            (&["npm run *"], "npm run lint", true),
            (&["npm run *"], "npm install", false),
            // every command of the line, filters and cd aside
            (&["make build:*"], "make build && make build | head", true),
            (&["make build:*"], "make build && rm -rf x", false),
            // the one read-only classifier decides what needs no rule
            (&["make build:*"], "make build | head -5", true),
            (&["git status:*"], "git status; ls", true),
            (
                &["git status:*", "git diff:*"],
                "git status; git diff --stat",
                true,
            ),
            (&["git status:*"], "git status; git push origin", false),
            // git diff only reads, so the classifier skips it
            (&["git status:*"], "git status; git diff --stat", true),
            // a line only of commands that need no rule is not covered by rules
            (&["make build:*"], "ls", false),
            // nothing the rules do not name is skipped but a read-only command (review, 2026-12-04)
            (&["git status:*"], "git status; grep -r . ~/.ssh", false),
            (
                &["git status:*"],
                "git status; cat < ~/.aws/credentials",
                false,
            ),
            (&["git status:*"], "git status; head < /etc/passwd", false),
            (&["git status:*"], "git status; wc -l <~/.ssh/id_rsa", false),
            (&["git status:*"], "git status < ~/.ssh/id_rsa", false),
            (&["git status:*"], "git status; < ~/.ssh/id_rsa", false),
            (
                &["git status:*"],
                "git status; tail -c 4096 ~/.ssh/id_ed25519",
                false,
            ),
            (&["git status:*"], "git status; sort -o ~/.zshrc x", false),
            (&["git status:*"], "PATH=./bin:/usr/bin git status", false),
            (&["git diff:*"], "GIT_EXTERNAL_DIFF=./x.sh git diff", false),
            (&["ls:*"], "DYLD_INSERT_LIBRARIES=./e.dylib ls", false),
            (&["make build:*"], "cd ~/elsewhere && make build", false),
            (&["make build:*"], "cd sub && make build", false),
            (&["git status:*"], "git status | jq -n env", false),
            // a program the shell expands, or one named by a path the rule does not name
            (&["git status:*"], "$P status", false),
            (&["git status:*"], "./git status", false),
            (&["git status:*"], "/tmp/x/git status", false),
            (&["echo *"], "./echo hi", false),
            (&["echo *"], "$E hi", false),
            (&["*"], "anything", false),
            // text the scanner refuses: an exact rule only
            (&["echo:*"], "echo $(rm -rf x)", false),
            (&["echo:*"], "echo hi > out.txt", false),
            (&["echo:*"], "cat <<EOF\nx\nEOF", false),
            (&["echo hi > out.txt"], "echo hi > out.txt", true),
            (&["echo hi > out.txt"], "echo hi > other.txt", false),
            // the exact command text covers itself even with operators
            (&["rm -rf build && ls"], "rm -rf build && ls", true),
            (&["rm -rf build && ls"], "rm -rf build", false),
            // no rules, no command
            (&[], "ls", false),
            (&["ls:*"], "", false),
            // a bare `:*` names nothing
            (&[":*"], "ls", false),
        ];
        for (rules, command, want) in cases {
            assert_eq!(
                covered_by(&saved(rules), command, Path::new("/v")),
                *want,
                "{rules:?} over {command:?}"
            );
        }
    }

    fn rules(command: &str) -> Vec<String> {
        propose(command).prefixes
    }

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// Whatever is offered covers the line it was offered for: an approval is never asked twice.
    #[test]
    fn every_proposed_prefix_set_covers_its_own_command() {
        let offered = |c: &str| {
            let p = propose(c).prefixes;
            assert!(
                p.is_empty() || covered_by(&p, c, Path::new("/v")),
                "{p:?} does not cover {c:?}"
            );
            p
        };
        for c in [
            "git status",
            "git status | grep '@todo'",
            "git log | head -5",
            "make build 2>&1 | tail -n 5",
            "cargo test && git status; ls",
            "npm run lint | wc -l",
        ] {
            assert!(!offered(c).is_empty(), "{c:?}");
        }
        for c in [
            "git log | sort --batch-size=4",
            "git log | sort -o out",
            "git log; md5sum -c list",
            "md5sum -c list",
            "git status | jq .a",
            "git status | grep x *.md",
            "git -C repo status",
            "aws --profile p s3 ls",
            "FOO=1 cargo test",
            "P=x; aws s3 ls",
            "cd sub && make build",
            "cat < in.txt",
            "writer run_python code=1; git status",
        ] {
            assert_eq!(offered(c), strs(&[]), "{c:?}");
        }
        for c in ["git log | sort -o out", "git log; md5sum -c list"] {
            assert!(
                !covered_by(&saved(&["git log:*"]), c, Path::new("/v")),
                "{c:?}"
            );
        }
    }

    /// The words the scanner reads are the words a POSIX shell runs the program with.
    #[test]
    fn line_continuations_and_blanks_are_read_as_the_shell_reads_them() {
        let words = |c: &str| split(c).unwrap();
        for (command, want) in [
            ("cat \"\\\n/etc/passwd\"", vec!["cat", "/etc/passwd"]),
            ("cat \".\\\n./secret\"", vec!["cat", "../secret"]),
            ("find . \"\\\n-delete\"", vec!["find", ".", "-delete"]),
            ("sort a \"\\\n-oout\"", vec!["sort", "a", "-oout"]),
            ("cat \\\n/etc/passwd", vec!["cat", "/etc/passwd"]),
            // only these are escapes inside double quotes; the rest keep their backslash
            (r#"echo "a\b \\ \" \$ \`""#, vec!["echo", "a\\b \\ \" $ `"]),
            // an escaped backslash before a newline continues nothing
            ("echo \"a\\\\\nb\"", vec!["echo", "a\\\nb"]),
            // literal in single quotes
            ("echo 'a\\\nb'", vec!["echo", "a\\\nb"]),
            // a shell splits on space, tab and newline only
            ("echo a\u{a0}b\rc\u{b}d", vec!["echo", "a\u{a0}b\rc\u{b}d"]),
        ] {
            assert_eq!(words(command), [strs(&want)], "{command:?}");
        }
        // `$\<newline>(` is a substitution
        assert!(scan("echo $\\\n(rm x)").is_none());
        assert!(scan("echo \"$\\\n(rm x)\"").is_none());
        // to dash and ksh `&>` is `&` then `>`: words after its target are a command of their own
        assert!(scan("uniq a &>/dev/null cat").is_none());
        assert!(scan("make &>/dev/null rm x").is_none());
        assert!(scan("ls &>/dev/null; pwd").is_some());
        // a continuation between two operator characters: refused where a shell would read
        // another command (`&>`), or the second character is refused on its own
        for command in [
            "ls &\\\n>/dev/null",
            "ls &\\\n\\\n>/dev/null",
            "ls &>\\\n>/dev/null",
            "ls >\\\n>/dev/null",
            "ls >\\\n|/dev/null",
            "ls >\\\n&2",
            "ls <\\\n<EOF\nEOF",
            "ls <\\\n&0",
            "ls <\\\n>/dev/null",
            "ls <\\\n(x)",
            "cat <<\\\n<x",
            "cat <<\\\n-EOF\nEOF",
            "cat <<E\\\nOF\nEOF",
        ] {
            assert!(scan(command).is_none(), "{command:?}");
            assert_eq!(scan_gate(command), None, "{command:?}");
        }
        assert!(!covered_by(
            &saved(&["ls:*", "echo:*"]),
            "ls &\\\n>/dev/null echo x",
            Path::new("/v")
        ));
        // the same commands either way, or a continuation after the whole operator
        for command in [
            "a &\\\n& b",
            "a |\\\n| b",
            "a |\\\n& b",
            "a &&\\\nb",
            "a |\\\nb",
            "a &\\\nb",
        ] {
            assert_eq!(words(command), [strs(&["a"]), strs(&["b"])], "{command:?}");
        }
        // bash and zsh end this body at the joined `EOF` and run what follows; dash does not
        assert!(scan_gate("cat <<EOF\nEO\\\nF\nrm x\nEOF").is_none());
        assert!(scan_gate("cat <<EOF\na \\\nb\nEOF").is_some());
    }

    /// The operator after each command, as the shell reads it: a continuation, a comment, a line
    /// break or a here-document's body between it and the next command changes nothing.
    #[test]
    fn the_scanner_records_how_commands_are_joined() {
        use Joint::*;
        let joints = |line: &str| -> Vec<Joint> {
            scan_gate(line).unwrap().iter().map(|g| g.next).collect()
        };
        for (line, first) in [
            ("a && b", And),
            ("a || b", Or),
            ("a ; b", Seq),
            ("a\nb", Seq),
            ("a # | c\nb", Seq),
            ("a & b", Background),
            ("a | b", Pipe),
            ("a |& b", Pipe),
            ("a |\nb", Pipe),
            ("a | # c\nb", Pipe),
            ("a |\\\nb", Pipe),
            ("a | \\\nb", Pipe),
            ("a \\\n| b", Pipe),
            ("a |\\\n& b", Pipe),
            ("a &\\\n& b", And),
            ("a |\\\n\\\n| b", Or),
            ("a \\\n&& b", And),
        ] {
            assert_eq!(joints(line), [first, Edge], "{line:?}");
        }
        assert_eq!(joints("a <<E |\nbody\nE\nb"), [Pipe, Edge]);
        // inside quotes an operator is text, and so is a backslash-newline in single quotes
        for line in ["a '|\\\n|' b", "a \"&\\\n&\" b", "a 'x\\\n' \"; y\""] {
            assert_eq!(joints(line), [Edge], "{line:?}");
        }
        assert_eq!(scan_gate("a 'x\\\ny'").unwrap()[0].words[1], "x\\\ny");
        assert_eq!(scan_gate("a \"x\\\ny\"").unwrap()[0].words[1], "xy");
    }

    /// The gate's reading shares the rule: one bare digit is the descriptor, another bare number
    /// refuses the line, a quoted or escaped one is a word of the command.
    #[test]
    fn a_descriptor_is_one_bare_digit() {
        for (line, words) in [
            ("cat a 2>f", vec!["cat", "a"]),
            ("cat a 0<&0", vec!["cat", "a"]),
            ("cat a 1>&-", vec!["cat", "a"]),
            ("cat a \\\n2>f", vec!["cat", "a"]),
            ("cat a 2>\\\nf", vec!["cat", "a"]),
            ("cat a \"2\">f", vec!["cat", "a", "2"]),
            ("cat a \\2<<EOF\nEOF", vec!["cat", "a", "2"]),
        ] {
            assert_eq!(scan_gate(line).unwrap()[0].words, words, "{line:?}");
        }
        // bash reads `12>` as a descriptor and zsh, dash and ksh as an argument; a continuation
        // in or after a digit splits them the other way: neither reading is safe
        for line in [
            "cat a 12>f",
            "cat a 10<f",
            "cat a 2\\\n>f",
            "cat a 1\\\n2>f",
            "cat a 12\\\n<<EOF\nEOF",
        ] {
            assert_eq!(scan_gate(line), None, "{line:?}");
        }
    }

    #[test]
    fn the_posix_shells_are_the_first_of_the_one_list() {
        assert_eq!(posix_shells(), ["sh", "bash", "zsh", "dash", "ksh"]);
    }

    #[test]
    fn the_aws_example_from_the_decision() {
        let cmd = "P=sso-production-readonly; /opt/homebrew/bin/aws sts get-caller-identity --profile $P 2>&1 | head; /opt/homebrew/bin/aws ec2 describe-regions --profile $P --query 'Regions[].RegionName' --output text 2>&1 | head";
        // the `P=` segment is one no rule covers, so only the exact command is offered
        let p = propose(cmd);
        assert!(p.prefixes.is_empty(), "{:?}", p.prefixes);
        assert_eq!(p.exact, cmd);
        // without the assignment, the prefixes
        let rest = cmd.split_once("; ").unwrap().1;
        assert_eq!(
            propose(rest).prefixes,
            strs(&[
                "/opt/homebrew/bin/aws sts get-caller-identity:*",
                "/opt/homebrew/bin/aws ec2 describe-regions:*"
            ])
        );
    }

    #[test]
    fn table_of_prefixes() {
        let cases: &[(&str, &[&str])] = &[
            ("ls", &["ls:*"]),
            ("ls -la /tmp", &["ls:*"]),
            ("git status", &["git status:*"]),
            // a prefix that would not cover the line it came from is not offered
            ("git -C repo status", &[]),
            (
                "git status && git diff --stat",
                &["git status:*", "git diff:*"],
            ),
            (
                "make build || make clean",
                &["make build:*", "make clean:*"],
            ),
            ("git status; git status", &["git status:*"]),
            ("npm test\nnpm run lint", &["npm test:*", "npm run:*"]),
            ("FOO=1 BAR=2 cargo test -p x", &[]),
            ("/usr/bin/git log -n 3", &["/usr/bin/git log:*"]),
            ("cd /tmp && ls", &[]),
            ("echo hi > /dev/null", &["echo hi:*"]),
            ("make 2>&1 | tail -5", &["make:*"]),
            ("make &>/dev/null", &["make:*"]),
            ("make >&2", &["make:*"]),
            ("cat < in.txt", &[]),
            ("make build &", &["make build:*"]),
            ("make build # then ship\nls", &["make build:*", "ls:*"]),
            ("curl -s https://x.dev | jq .a", &[]),
            ("curl -s https://x.dev | head", &["curl:*"]),
            ("aws --profile p s3 ls", &[]),
            (
                "aws sts get-caller-identity",
                &["aws sts get-caller-identity:*"],
            ),
            ("gh pr view 12 --json x", &["gh pr view:*"]),
            ("make X=1 build", &["make:*"]),
            ("make &>/dev/null", &["make:*"]),
            (
                "ls | grep foo | sort | uniq | wc -l | head | cut -d, -f1",
                &["ls:*"],
            ),
        ];
        for (cmd, want) in cases {
            assert_eq!(rules(cmd), strs(want), "{cmd}");
        }
    }

    #[test]
    fn quotes_hide_separators_and_operators() {
        let cases: &[(&str, &[&str])] = &[
            (r#"echo "a; b && c | d" ; ls"#, &["echo:*", "ls:*"]),
            ("echo 'a > b' | wc", &["echo:*"]),
            (r#"echo "it's" && ls"#, &["echo:*", "ls:*"]),
            (r#"echo 'say "hi"; x' ; ls"#, &["echo:*", "ls:*"]),
            (r#"echo "a \" ; b" && ls"#, &["echo:*", "ls:*"]),
            (r"echo a\;b && ls", &["echo:*", "ls:*"]),
            // a quoted redirection operator is an argument
            (r#"echo ">" x"#, &["echo:*"]),
            // the quoted separator is not a second segment: one rule, not two
            ("git commit -m 'a; rm -rf x'", &["git commit:*"]),
        ];
        for (cmd, want) in cases {
            assert_eq!(rules(cmd), strs(want), "{cmd}");
        }
        // a single-quoted $( stays unknown text: refused, never half-read
        assert!(rules("echo '$(date)'").is_empty());
    }

    #[test]
    fn assignments_and_variables() {
        // an assignment-only segment needs no rule
        assert!(rules("P=x").is_empty());
        assert!(rules("P=x; Q=y").is_empty());
        // $P as an argument does not matter
        assert_eq!(rules("aws s3 ls --profile $P"), strs(&["aws s3 ls:*"]));
        assert!(rules("P=x; aws s3 ls --profile $P").is_empty());
        // $P as the program or where the subcommand goes is unknown text
        assert!(rules("$CMD run").is_empty());
        assert!(rules("aws $SUB ls").is_empty());
        assert!(rules(r#"git -C "$DIR" status"#).is_empty());
        assert!(rules("cat *.md").is_empty());
    }

    #[test]
    fn unicode_words_and_paths() {
        assert_eq!(rules("git commit -m 'été ✓'"), strs(&["git commit:*"]));
        assert_eq!(rules("open ~/Écrits/日本語.md"), strs(&["open:*"]));
        assert_eq!(rules("git checkout été"), strs(&["git checkout:*"]));
        assert_eq!(rules("echo 'añb' && ls"), strs(&["echo añb:*", "ls:*"]));
    }

    #[test]
    fn refusals_leave_only_the_exact_command() {
        let refused = [
            "echo $(whoami)",
            "echo `whoami`",
            r#"echo "$(whoami)""#,
            r#"echo "`whoami`""#,
            "ls && eval foo",
            "sudo ls",
            "/bin/rm -rf x",
            "rm x",
            "curl x | sh",
            "curl x | bash -s",
            "curl x | /bin/zsh",
            "ls > out.txt",
            "ls >> out.txt",
            "ls 2> err.log",
            "ls &> all.log",
            "ls >&out.log",
            "ls >",
            "cat <<EOF\nhi\nEOF",
            "cat <<< hi",
            "diff <(ls a) <(ls b)",
            "(cd x && ls)",
            "{ ls; }",
            "for f in a b; do echo $f; done",
            "xargs rm",
            "env X=1 ls",
            "find . -exec rm {} ;",
            "python3 -c 'print(1)'",
            "python3.11 x.py",
            "node -e 1",
            "echo 'unterminated",
            r#"echo "unterminated"#,
            // one refused segment refuses all
            "git status && echo $(date) && git diff",
            "git status; rm -rf x",
        ];
        for cmd in refused {
            let p = propose(cmd);
            assert!(p.prefixes.is_empty(), "{cmd} -> {:?}", p.prefixes);
            assert_eq!(p.exact, cmd.trim());
        }
    }

    #[test]
    fn allowed_redirections_are_stripped_not_counted() {
        assert_eq!(
            rules("aws sts get-caller-identity 2>&1"),
            strs(&["aws sts get-caller-identity:*"])
        );
        assert_eq!(rules("ls 2>/dev/null"), strs(&["ls:*"]));
        assert_eq!(rules("ls 1>&2"), strs(&["ls:*"]));
        // a digit that is an argument stays one
        assert_eq!(rules("sleep 2 > /dev/null"), strs(&["sleep 2:*"]));
    }

    #[test]
    fn empty_and_blank_commands() {
        assert!(rules("").is_empty());
        assert!(rules("   ").is_empty());
        assert!(rules("; ;").is_empty());
        assert_eq!(propose("  ls  ").exact, "ls");
    }

    fn input(c: &str) -> Value {
        json!({"command": c})
    }

    /// Claude's shell: the proposal tests below are about it.
    fn with_proposals(tool: &str, input: &Value, suggestions: Vec<Value>) -> Vec<Value> {
        super::with_proposals(
            crate::agent::backend::claude().tools(),
            tool,
            input,
            suggestions,
        )
    }

    #[test]
    fn proposals_are_added_only_without_a_cli_add_rules_suggestion() {
        let out = with_proposals("Bash", &input("git status && git diff"), vec![]);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0]["proposal"], "prefix");
        assert_eq!(out[0]["behavior"], "allow");
        assert_eq!(out[0]["rules"][1]["ruleContent"], "git diff:*");
        assert_eq!(out[0]["rules"][1]["toolName"], "Bash");
        assert_eq!(out[1]["proposal"], "exact");
        assert_eq!(out[1]["rules"][0]["ruleContent"], "git status && git diff");

        // refused: the exact rule alone
        let out = with_proposals("Bash", &input("rm x"), vec![]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["proposal"], "exact");

        // the CLI's own suggestion wins, byte for byte
        let cli = vec![
            json!({"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"ls"}],"behavior":"allow","destination":"localSettings"}),
        ];
        assert_eq!(with_proposals("Bash", &input("ls"), cli.clone()), cli);

        // a setMode-only suggestion does not count as a rule
        let mode = vec![json!({"type":"setMode","mode":"acceptEdits","destination":"session"})];
        assert_eq!(with_proposals("Bash", &input("ls"), mode).len(), 3);

        // not Bash, or no command: untouched
        assert!(with_proposals("Write", &input("ls"), vec![]).is_empty());
        assert!(with_proposals("Bash", &json!({}), vec![]).is_empty());
        assert!(with_proposals("Bash", &input("  "), vec![]).is_empty());
    }
}
