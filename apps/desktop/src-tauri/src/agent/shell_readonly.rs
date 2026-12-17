//! Whether a shell command only reads (ADR 2026-11-30 "Answer read-only shell commands
//! ourselves"). Pure and Tauri-free; the data is `shared/shell-readonly.json`, the one list of
//! programs and of the arguments of each that write or run something. A backend that wants to
//! skip the card for such a command asks [`is_read_only`] and answers itself; nothing here is a
//! permission rule, so no argument can widen it.
//!
//! The command is split by `bash_rules::split` (`;`, `&&`, `||`, `|`, `&`, newlines, outside
//! quotes; it refuses `$(...)`, backticks, groups, heredocs and any redirection to a file but
//! `/dev/null` and a descriptor). It counts as read-only only when **every** segment passes, and
//! the answer fails closed, so what is not understood asks:
//!
//! - the program is a bare name of the list (never `./ls` or `/tmp/cat`), with no leading
//!   `VAR=value` (a changed `PATH` or `LD_PRELOAD` would change which program runs) and none of
//!   the arguments the list denies (`find -delete`, `sort -o`, `git diff --output`);
//! - nothing live in any segment: the scanner of `bash_rules` records what it saw unquoted, and a
//!   `$` (also inside double quotes, `$VAR`, `${X:=-delete}`, `$'..'`), `<`, `#`, `{`, `}` (brace
//!   expansion: `sort a {-o,b}`), `*`, `?` and `[` (a glob can name a path no word does: `cat
//!   .*/.*/x`) all ask; the same characters in single quotes are text (`'{a,b}'`, `'*.md'`);
//! - no word reaches out of the vault: an absolute path (but the vault's own, the chat's temp
//!   folder's with no link on the way (ADR 2026-12-17), and `/dev/null`), `~` and a `..` component
//!   ask, also after `=` of an option and after a short option's letter;
//! - `git` takes only the listed subcommands, no global option but the listed ones, and
//!   `branch`/`tag`/`remote` only in their listing forms.
//!
//! `cd` is not listed (a bare `cd` leaves the vault for the rest of the line). A link inside the
//! vault that leads out is not seen here (text only); the card of the read tool
//! has the same limit.

use super::bash_rules::{is_assignment, scan, Segment};
use crate::pysandbox::chat_tmp::{Judgement, TempRoot};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Rule {
    #[serde(default)]
    deny_exact: Vec<String>,
    #[serde(default)]
    deny_long: Vec<String>,
    #[serde(default)]
    deny_short: String,
    max_operands: Option<usize>,
    operand_prefix: Option<String>,
    allow_flags: Option<Vec<String>>,
    #[serde(default)]
    allow_short: String,
    #[serde(default)]
    operands_only_with: Vec<String>,
    #[serde(default)]
    global_flags: Vec<String>,
    #[serde(default)]
    subcommands: HashMap<String, Rule>,
}

#[derive(Deserialize)]
struct Table {
    programs: HashMap<String, Rule>,
}

fn table() -> &'static Table {
    static TABLE: OnceLock<Table> = OnceLock::new();
    TABLE.get_or_init(|| {
        serde_json::from_str(include_str!("../../../shared/shell-readonly.json"))
            .expect("shared/shell-readonly.json is valid")
    })
}

/// Whether `command` reads and changes nothing (see the module). `root` is the vault: an absolute
/// path below it (no `..`) counts as inside.
pub fn is_read_only(command: &str, root: Option<&Path>) -> bool {
    is_read_only_within(command, root, None)
}

/// [`is_read_only`] where a path in the chat's temp folder `temp` counts as inside too (ADR
/// 2026-12-17, 3), by the folder's one rule (`TempRoot::holds_deep`: the folder is still the one
/// made, no link on the way, and none below a folder named, which `ls -L`, `grep -R`, `rg -L`,
/// `du -L` and `tree -l` would follow out): the folder the chat's session holds, never a path
/// pattern.
pub fn is_read_only_within(command: &str, root: Option<&Path>, temp: Option<&TempRoot>) -> bool {
    let Some(segments) = scan(command) else {
        return false;
    };
    // one judgement: a folder of the chat's temp folder named by more than one word is walked once
    let judge = temp.map(TempRoot::judge);
    !segments.is_empty()
        && segments
            .iter()
            .all(|g| segment_reads_judged(g, root, judge.as_ref()))
}

/// Whether `command` reads a process's environment (`ps` with its environment flags or
/// columns, a `/proc/<pid>/environ` path): the OpenCode server's password is in the server
/// process's environment, readable that way by any same-user shell (spec 10.9). Writer's
/// `auto` mode cards such a command instead of answering it (review 2026-12-07); other modes
/// already ask, and the gate is unchanged. Fail-closed for a card: a false positive costs one
/// approval in `auto`, a miss hands over the credential. A plain `ps` listing and `ps -ef`
/// (all processes, not the environment) do not match.
pub fn reads_process_environment(command: &str) -> bool {
    if command.contains("/environ") {
        return true;
    }
    match scan(command) {
        Some(segments) => segments.iter().any(|seg| segment_reads_env(&seg.words)),
        // unparseable by the readonly scanner (a substitution, a group): the risk is unknown
        // only when nothing names it — look for a `ps` invocation in the tokens instead of
        // answering unseen (2026-12-07 review)
        None => tokens_read_env(command),
    }
}

/// Whether one segment's words run `ps` with an environment flag, through the wrappers a
/// shell command commonly puts in front of it (`env`, `command`, `sudo`, `timeout`) and
/// through a shell's `-c` string, recursively.
fn segment_reads_env(words: &[String]) -> bool {
    let Some(mut i) = words.iter().position(|w| !is_assignment(w)) else {
        return false;
    };
    for _ in 0..6 {
        let Some(prog) = words.get(i).and_then(|w| w.rsplit('/').next()) else {
            return false;
        };
        match prog {
            "ps" => {
                return words[i + 1..].iter().enumerate().any(|(j, a)| {
                    let prev = if j == 0 { &words[i] } else { &words[i + j] };
                    ps_env_arg(a, prev)
                });
            }
            "env" => {
                let Some(next) = skip_env_options(words, i + 1) else {
                    return false;
                };
                i = next;
            }
            "command" | "builtin" => {
                // `command -v/-V ps` only looks a name up; it runs nothing
                if words.get(i + 1).is_some_and(|a| {
                    short_letters(a).is_some_and(|l| l.contains('v') || l.contains('V'))
                }) {
                    return false;
                }
                let mut j = i + 1;
                while j < words.len() && words[j].starts_with('-') && words[j].len() > 1 {
                    j += 1;
                }
                if j >= words.len() {
                    return false;
                }
                i = j;
            }
            "sudo" => {
                let Some(next) = skip_sudo_options(words, i + 1) else {
                    return false;
                };
                i = next;
            }
            "timeout" => {
                let Some(next) = skip_timeout_options(words, i + 1) else {
                    return false;
                };
                i = next;
            }
            "nice" => {
                let Some(next) = skip_options(words, i + 1, &["-n", "--adjustment"]) else {
                    return false;
                };
                i = next;
            }
            "stdbuf" => {
                let Some(next) = skip_options(
                    words,
                    i + 1,
                    &["-i", "-o", "-e", "--input", "--output", "--error"],
                ) else {
                    return false;
                };
                i = next;
            }
            "ionice" => {
                let Some(next) = skip_options(
                    words,
                    i + 1,
                    &[
                        "-c",
                        "-n",
                        "-p",
                        "-u",
                        "-P",
                        "--class",
                        "--classdata",
                        "--data",
                        "--pid",
                        "--uid",
                    ],
                ) else {
                    return false;
                };
                i = next;
            }
            "nohup" | "setsid" => {
                let Some(next) = skip_options(words, i + 1, &[]) else {
                    return false;
                };
                i = next;
            }
            "xargs" => {
                let Some(next) = skip_options(
                    words,
                    i + 1,
                    &[
                        "-a",
                        "-I",
                        "-i",
                        "-n",
                        "-P",
                        "-s",
                        "-L",
                        "-l",
                        "-d",
                        "-E",
                        "-e",
                        "--arg-file",
                        "--replace",
                        "--max-args",
                        "--max-procs",
                        "--max-chars",
                        "--max-lines",
                        "--delimiter",
                        "--eof",
                    ],
                ) else {
                    return false;
                };
                i = next;
            }
            "chrt" => {
                let Some(next) = skip_options(
                    words,
                    i + 1,
                    &[
                        "-p",
                        "-T",
                        "-D",
                        "-P",
                        "--pid",
                        "--sched-runtime",
                        "--deadline",
                        "--period",
                    ],
                ) else {
                    return false;
                };
                // chrt's priority word comes before the program
                if next + 1 >= words.len() {
                    return false;
                }
                i = next + 1;
            }
            "sh" | "bash" | "zsh" | "fish" => {
                // `-c` (alone or in a cluster like `-lc`) takes the script as its argument
                return words[i + 1..]
                    .iter()
                    .position(|a| short_letters(a).is_some_and(|l| l.contains('c')))
                    .and_then(|k| words.get(i + 1 + k + 1))
                    .is_some_and(|script| reads_process_environment(script));
            }
            _ => return false,
        }
    }
    false
}

/// Past a wrapper's options (`nice -n 5 ps ...`): the index of its program, where an option
/// named in `value_opts` also consumes the next word.
fn skip_options(words: &[String], mut i: usize, value_opts: &[&str]) -> Option<usize> {
    while i < words.len() {
        let w = &words[i];
        if w == "--" {
            i += 1;
            break;
        }
        if !w.starts_with('-') || w == "-" {
            break;
        }
        i += if value_opts.contains(&w.as_str()) {
            2
        } else {
            1
        };
    }
    (i < words.len()).then_some(i)
}

/// Past `env`'s options and assignments (`env -i FOO=1 ps ...`): the index of its program.
fn skip_env_options(words: &[String], mut i: usize) -> Option<usize> {
    while i < words.len() {
        let w = &words[i];
        if w == "--" {
            i += 1;
            break;
        }
        if w == "-u" || w == "--unset" {
            i += 2;
            continue;
        }
        if w.starts_with('-') {
            i += 1;
            continue;
        }
        if is_assignment(w) {
            i += 1;
            continue;
        }
        break;
    }
    (i < words.len()).then_some(i)
}

/// Past `sudo`'s options (the ones taking a value consume the next word too).
fn skip_sudo_options(words: &[String], mut i: usize) -> Option<usize> {
    while i < words.len() {
        let w = &words[i];
        if w == "--" {
            i += 1;
            break;
        }
        if !w.starts_with('-') {
            break;
        }
        i += if ["-u", "-g", "-h", "-p", "-t", "-C", "-T"].contains(&w.as_str()) {
            2
        } else {
            1
        };
    }
    (i < words.len()).then_some(i)
}

/// Past `timeout`'s options and its duration argument.
fn skip_timeout_options(words: &[String], mut i: usize) -> Option<usize> {
    while i < words.len() {
        let w = &words[i];
        if w == "--" {
            i += 1;
            break;
        }
        if !w.starts_with('-') {
            break;
        }
        i += if ["-k", "-s", "--kill-after", "--signal"].contains(&w.as_str()) {
            2
        } else {
            1
        };
    }
    // the duration (`5`, `5s`): one word, whatever it is, when a program follows it
    if i < words.len() && i + 1 < words.len() {
        i += 1;
    }
    (i < words.len()).then_some(i)
}

/// The token fallback of [`reads_process_environment`] for a command the scanner cannot
/// read: a `ps` word whose next few words name the environment, wrappers and substitutions
/// (`"$(ps -E)"`) included as tokens.
fn tokens_read_env(command: &str) -> bool {
    let tokens: Vec<&str> = command
        .split(|c: char| c.is_whitespace() || "'\"`$(){}<>|&;=,:".contains(c) || c == '\\')
        .filter(|t| !t.is_empty())
        .collect();
    tokens.iter().enumerate().any(|(i, t)| {
        t.rsplit('/').next() == Some("ps")
            && tokens[i + 1..]
                .iter()
                .take(6)
                .enumerate()
                .any(|(j, a)| ps_env_arg(a, if j == 0 { t } else { tokens[i + j] }))
    })
}

/// One `ps` argument naming the environment: `-o`/`--format` columns with `e`, an `E` in a
/// single-dash cluster, or BSD-style bare letters with an `e` (`ps auxe`, `ps e`).
fn ps_env_arg(a: &str, prev: &str) -> bool {
    let columns = short_letters(prev).is_some_and(|l| l.contains('o'))
        || prev == "--format"
        || prev.starts_with("--format=");
    if columns && a.split(',').any(|c| c == "e") {
        return true;
    }
    if let Some(v) = a.strip_prefix("--format=") {
        if v.split(',').any(|c| c == "e") {
            return true;
        }
    }
    if !a.starts_with('-')
        && !a.is_empty()
        && a.chars().all(|c| c.is_ascii_alphabetic())
        && a.contains('e')
    {
        return true;
    }
    short_letters(a).is_some_and(|l| l.contains('E'))
}

/// Whether `program` is one of the listed readers and its separate `args` contain none of the
/// arguments the list denies (`find -delete`, `find -exec`, ...). Shared with the shell gate so
/// an opaque wrapper is read through when it is only a plain read-only form of the program
/// (`find` in a skill's folder, without `-exec`). False when the program is not listed or has
/// subcommands (only top-level flags are judged here).
pub(super) fn args_allowed(program: &str, args: &[String]) -> bool {
    table()
        .programs
        .get(program)
        .is_some_and(|rule| rule.subcommands.is_empty() && rule_allows(rule, args))
}

pub(super) fn segment_reads(segment: &Segment, root: Option<&Path>) -> bool {
    segment_reads_within(segment, root, None)
}

/// [`segment_reads`] with the chat's temp folder inside too ([`is_read_only_within`]).
pub(super) fn segment_reads_within(
    segment: &Segment,
    root: Option<&Path>,
    temp: Option<&TempRoot>,
) -> bool {
    segment_reads_judged(segment, root, temp.map(TempRoot::judge).as_ref())
}

fn segment_reads_judged(
    segment: &Segment,
    root: Option<&Path>,
    temp: Option<&Judgement<'_>>,
) -> bool {
    let words = &segment.words;
    if !segment.live.is_empty() {
        return false;
    }
    let Some(program) = words.first() else {
        return false;
    };
    if is_assignment(program) || program.contains('/') {
        return false;
    }
    let Some(rule) = table().programs.get(program.as_str()) else {
        return false;
    };
    let args = &words[1..];
    args.iter().all(|w| stays_inside(w, root, temp)) && rule_allows(rule, args)
}

fn rule_allows(rule: &Rule, args: &[String]) -> bool {
    if rule.subcommands.is_empty() {
        return flags_allowed(rule, args);
    }
    // `git [--no-pager] <subcommand> ...`: any other global option (-c, -C, --git-dir, ...) runs
    // or points somewhere Writer did not read
    let first = args
        .iter()
        .position(|a| !a.starts_with('-'))
        .unwrap_or(args.len());
    if !args[..first].iter().all(|f| rule.global_flags.contains(f)) {
        return false;
    }
    let Some(sub) = args.get(first) else {
        return false;
    };
    rule.subcommands
        .get(sub.as_str())
        .is_some_and(|r| flags_allowed(r, &args[first + 1..]))
}

fn is_long(a: &str) -> bool {
    a.starts_with("--") && a.len() > 2
}

/// A short-option cluster (`-la`, `-n`), not a bare `-`, a long option or a number (`-5`).
fn short_letters(a: &str) -> Option<&str> {
    let rest = a.strip_prefix('-')?;
    (!rest.is_empty() && !rest.starts_with('-') && !rest.starts_with(|c: char| c.is_ascii_digit()))
        .then_some(rest)
}

fn long_name(a: &str) -> &str {
    a.split_once('=').map_or(a, |(n, _)| n)
}

fn has_flag(args: &[String], flag: &str) -> bool {
    args.iter().any(|a| {
        if is_long(flag) {
            long_name(a) == flag
        } else {
            short_letters(a).is_some_and(|l| l.contains(flag.trim_start_matches('-')))
        }
    })
}

/// The arguments of one program (or git subcommand) against its rule.
fn flags_allowed(rule: &Rule, args: &[String]) -> bool {
    let mut operands = 0usize;
    for a in args {
        if rule.deny_exact.iter().any(|d| {
            a == d
                || a.strip_prefix(d.as_str())
                    .is_some_and(|r| r.starts_with('='))
        }) {
            return false;
        }
        if is_long(a) {
            let name = long_name(a);
            // abbreviations count: `--out` is `--output`
            if rule.deny_long.iter().any(|d| d.starts_with(name)) {
                return false;
            }
            if let Some(allowed) = &rule.allow_flags {
                if !allowed.iter().any(|f| f == name) {
                    return false;
                }
            }
        } else if let Some(letters) = short_letters(a) {
            if letters.chars().any(|c| rule.deny_short.contains(c)) {
                return false;
            }
            if rule.allow_flags.is_some()
                && (rule.allow_short.is_empty()
                    || !letters.chars().all(|c| rule.allow_short.contains(c)))
            {
                return false;
            }
        } else if a.starts_with('-') && a.len() > 1 {
            // `-5`, `-1`: a count, not a letter option
        } else {
            if rule
                .operand_prefix
                .as_ref()
                .is_some_and(|p| !a.starts_with(p.as_str()))
            {
                return false;
            }
            operands += 1;
        }
    }
    if rule.max_operands.is_some_and(|m| operands > m) {
        return false;
    }
    // a listing form takes no operand unless a flag says what the operand is (a pattern, a commit)
    operands == 0
        || rule.allow_flags.is_none()
        || rule.operands_only_with.iter().any(|f| has_flag(args, f))
}

/// Whether a word stays where the agent works: it names no path outside the vault. Looked at
/// whole, after the `=` of an option and after the letter of a short option (`-f/etc/hosts`).
fn stays_inside(word: &str, root: Option<&Path>, temp: Option<&Judgement<'_>>) -> bool {
    let mut parts = vec![word];
    if let Some((_, value)) = word.split_once('=') {
        parts.push(value);
    }
    if word.starts_with('-') && !word.starts_with("--") && word.len() > 2 {
        parts.push(&word[word.char_indices().nth(2).map_or(word.len(), |(i, _)| i)..]);
    }
    parts.into_iter().all(|p| path_inside(p, root, temp))
}

fn path_inside(p: &str, root: Option<&Path>, temp: Option<&Judgement<'_>>) -> bool {
    if p.split('/').any(|c| c == "..") || p.starts_with('~') {
        return false;
    }
    if p.starts_with('/') {
        return p == "/dev/null"
            || root.is_some_and(|r| Path::new(p).starts_with(r))
            || temp.is_some_and(|t| t.holds_deep(Path::new(p)));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn yes(c: &str) {
        assert!(
            is_read_only(c, Some(Path::new("/vault"))),
            "{c:?} should be read-only"
        );
    }

    fn no(c: &str) {
        assert!(
            !is_read_only(c, Some(Path::new("/vault"))),
            "{c:?} must ask"
        );
    }

    #[test]
    fn the_usual_reads_are_read_only() {
        for c in [
            "ls",
            "ls -la",
            "ls -la notes/",
            "cat a.md",
            "head -n 20 a.md",
            "tail -20 a.md",
            "wc -l a.md",
            "grep -rn TODO .",
            "grep -E 'foo$' a.md",
            "rg --files",
            "rg -n 'a|b' notes",
            "find . -name '*.md'",
            "find . -type f -mtime -1",
            "pwd",
            "which git",
            "file a.md",
            "stat a.md",
            "tree -L 2",
            "du -sh .",
            "df -h",
            "git status",
            "git status --short",
            "git log --oneline -5",
            "git diff HEAD~1",
            "git show HEAD",
            "git branch",
            "git branch -a",
            "git branch -vv",
            "git branch --list 'feat*'",
            "git --no-pager log -3",
            "git tag -l",
            "git remote -v",
            "ls | head -5",
            "cat a.md | sort | uniq -c | sort -rn | head",
            "ls 2>&1",
            "ls > /dev/null",
            "ls; pwd",
            "grep x a.md && echo found",
            "echo hello",
            "ls /vault/notes",
            "printf '%s\\n' a",
            "date +%F",
            "echo \"cost: 5$\"",
        ] {
            yes(c);
        }
    }

    #[test]
    fn a_writer_in_any_segment_asks() {
        for c in [
            "ls; rm x",
            "ls && rm x",
            "ls || rm x",
            "ls | xargs rm",
            "cat a | tee b",
            "ls\nrm x",
            "ls &\nrm x",
            "ls & rm x",
            "cat a | sh",
            "cat a | python",
            "mkdir x",
            "touch x",
            "mv a b",
            "cp a b",
            "rm x",
            "curl https://example.com",
            "sed -i s/a/b/ a.md",
            "sed -n 1p a.md",
            "awk '{print}' a",
            "ps aux",
            "env",
            "printenv",
            "hostname newname",
            "chmod +x a",
            "npm install",
            "git commit -m x",
            "git push",
            "git checkout x",
            "git reset --hard",
            "git stash",
            "git config user.name x",
            "git clean -fd",
            "git rm a",
        ] {
            no(c);
        }
    }

    #[test]
    fn a_redirection_to_a_file_or_a_group_asks() {
        for c in [
            "cat a > b",
            "cat a >> b",
            "cat a >| b",
            "echo x &> b",
            "echo x 2> err",
            "echo x 3> out",
            "ls > ",
            "cat <<EOF\nx\nEOF",
            "cat <(ls)",
            "ls >(tee b)",
            "(ls)",
            "{ ls; }",
            "if ls; then ls; fi",
            "for f in *; do cat $f; done",
            "cat < a.md",
            "cat < /etc/passwd",
        ] {
            no(c);
        }
    }

    #[test]
    fn a_substitution_or_expansion_asks_even_inside_a_quote() {
        for c in [
            "$(rm x)",
            "ls $(rm x)",
            "ls `rm x`",
            "echo \"$(rm x)\"",
            "echo \"`rm x`\"",
            "cat $(ls)",
            "ls $HOME",
            "cat ${F}",
            "find . ${X:=-delete}",
            "echo $'\\x72m'",
            "$P x",
            "ls \"$P\"",
            "cat a$(b)",
            "echo $((1+1))",
        ] {
            no(c);
        }
        // single quotes keep text literal, and so does an escape
        yes("echo '$(rm x)'");
        yes("echo '`rm x`'");
        yes("echo \\$HOME");
        yes("grep '^\\$' a.md");
        // zsh expands a word that starts with `=` to a program's path
        no("cat =ls");
        no("ls =ls");
        yes("grep 'a=b' a.md");
        yes("grep a=b a.md");
        yes("ls '=x'");
    }

    #[test]
    fn env_assignments_and_paths_to_a_program_ask() {
        for c in [
            "PATH=/tmp ls",
            "LD_PRELOAD=/tmp/x.so ls",
            "FOO=1 ls",
            "P=x; ls",
            "./ls",
            "/bin/ls",
            "/tmp/cat a",
            "../bin/ls",
            "r''m x",
            "\\rm x",
        ] {
            no(c);
        }
    }

    #[test]
    fn find_and_friends_with_a_writing_or_running_flag_ask() {
        for c in [
            "find . -delete",
            "find . -name '*.tmp' -delete",
            "find . -exec rm {} ;",
            "find . -exec rm {} +",
            "find . -execdir rm {} ;",
            "find . -ok rm {} ;",
            "find . -fprint out",
            "find . -fls out",
            "sort -o out a",
            "sort a -o out",
            "sort -uo out a",
            "sort --output=out a",
            "sort --out=out a",
            "sort --compress-program=sh a",
            "uniq a out",
            "tree -o out",
            "tail -f log",
            "tail -F log",
            "tail --follow log",
            "rg --pre cat x",
            "rg --pre=cat x",
            "rg -z x",
            "rg -nz x",
            "date -s 2020-01-01",
            "date --set=2020-01-01",
            "file -C",
            "xxd a out",
        ] {
            no(c);
        }
    }

    #[test]
    fn git_reads_and_only_reads() {
        for c in [
            "git branch -D x",
            "git branch -d x",
            "git branch -m a b",
            "git branch -c a b",
            "git branch newbranch",
            "git branch -u origin/x",
            "git branch --delete x",
            "git branch --set-upstream-to=origin/x",
            "git branch -f x",
            "git branch --edit-description",
            "git tag v1",
            "git tag -d v1",
            "git tag -a v1 -m x",
            "git remote add x y",
            "git remote remove x",
            "git remote show origin",
            "git -c core.pager=sh log",
            "git -C other status",
            "git --git-dir=x status",
            "git --exec-path",
            "git",
            "git --no-pager",
            "git log --output=out",
            "git log --out=out",
            "git diff --output out",
            "git diff --ext-diff",
            "git show --textconv HEAD:a",
            "git grep -O x",
            "git grep --open-files-in-pager=sh x",
            "git fetch",
            "git pull",
            "git apply x.patch",
            "git worktree add x",
            "git submodule update",
            "git add .",
        ] {
            no(c);
        }
        yes("git branch --show-current");
        yes("git branch --merged main");
        yes("git branch -r --contains abc123");
        yes("git tag --list 'v*'");
    }

    #[test]
    fn a_path_outside_the_vault_asks() {
        for c in [
            "cat /etc/passwd",
            "cat ~/.ssh/id_rsa",
            "cat ~",
            "cat ../secret",
            "cat a/../../secret",
            "cat notes/..",
            "ls /",
            "ls /Users",
            "ls /vault2",
            "ls /vault/../etc",
            "find / -name x",
            "grep -f /etc/hosts a",
            "grep --file=/etc/hosts a",
            "grep -f/etc/hosts a",
            "grep --file=../x a",
            "git -C /vault status",
            "git diff --no-index /etc/a /etc/b",
        ] {
            no(c);
        }
        yes("cat /vault/a.md");
        yes("ls /dev/null");
        // without a vault root no absolute path but /dev/null is inside
        assert!(!is_read_only("cat /vault/a.md", None));
        assert!(is_read_only("cat a.md", None));
    }

    #[test]
    fn what_cannot_be_read_asks() {
        for c in [
            "",
            "   ",
            "\n",
            ";",
            "# ls",
            "ls 'unterminated",
            "ls \"unterminated",
            "nosuchprogram",
            "!ls",
            "time ls",
            "nohup ls",
            "command ls",
            "exec ls",
            "eval ls",
            "xargs ls",
            "sudo ls",
        ] {
            no(c);
        }
    }

    /// A comment is never trusted: one reader's comment is another's quote (`it's`), and a `$`
    /// or a program after it would go unseen.
    /// Brace expansion builds words no reader sees: `{-o,b.md}` is two arguments.
    #[test]
    fn an_unquoted_brace_asks() {
        for c in [
            "sort a.md {-o,b.md}",
            "find . -name a.md {-exec,touch} pwned \\;",
            "find . {-delete,-true}",
            "rg {--pre,sh} x",
            "git log {--output,out}",
            "tail {-f,a}",
            "ls {a,b}",
            "ls }",
        ] {
            no(c);
        }
        yes("echo '{a,b}'");
        yes("echo \"{a,b}\"");
        yes("echo \\{a,b\\}");
    }

    /// A glob names paths no word does, and `cd` moves the rest of the line out of the vault.
    #[test]
    fn a_glob_or_a_cd_asks() {
        for c in [
            "cd; cat .ssh/id_rsa",
            "cd -",
            "cd",
            "cd notes && ls",
            "cat .*/.*/x",
            "ls .?",
            "sort *",
            "ls *.md",
            "ls [a-z]*",
            "cat a?",
            "ls \"$X\"",
        ] {
            no(c);
        }
        yes("find . -name '*.md'");
        yes("grep -rn 'a?' .");
        yes("ls \\*");
    }

    #[test]
    fn jq_tree_and_date_are_held_back() {
        for c in [
            "jq -n env",
            "jq . a.json",
            "tree -R",
            "tree -oR x",
            "date foo",
            "date 010112002020",
        ] {
            no(c);
        }
        yes("tree -L 2");
        yes("date +%s");
    }

    #[test]
    fn a_comment_asks() {
        no("ls # fine\nrm x");
        no("ls # it's\nfind . ${X:=-delete}");
        no("ls # fine");
        yes("echo 'a # b'");
        yes("echo \\#a");
    }

    #[test]
    fn a_command_reading_a_process_environment_is_named_and_a_plain_listing_is_not() {
        for c in [
            "ps e",
            "env ps -E",
            "env FOO=1 ps auxe",
            "command ps -E",
            "sudo ps -E",
            "timeout 5 ps -E",
            "sh -c 'ps -E'",
            "fish -c 'ps -E'",
            "nice ps auxe",
            "nice -n 5 ps -E",
            "stdbuf -oL ps auxe",
            "nohup ps -E",
            "setsid ps auxe",
            "xargs ps auxe",
            "ionice -c2 -n4 ps auxe",
            "chrt 80 ps auxe",
            "env nice ps auxe",
            "bash -lc 'ps auxe'",
            "echo \"$(ps -E)\"",
            "echo `ps auxe`",
            "ps auxe",
            "ps -E",
            "ps -eo pid,e",
            "ps -o pid,e",
            "ps -o e",
            "cat /proc/123/environ",
            "ls; ps -E",
            "for p in /proc/[0-9]*; do cat $p/environ; done",
        ] {
            assert!(reads_process_environment(c), "{c:?}");
        }
        for c in [
            "ps aux",
            "env ps aux",
            "command -v ps",
            "command -v ps echo",
            "nice ps aux",
            "nohup ls",
            "sh -c 'ps aux'",
            "fish -c 'ps aux'",
            "echo $(date)",
            "ps -ef",
            "ps -o pid,comm",
            "ls -la",
            "grep environ notes.md",
            "echo environ",
        ] {
            assert!(!reads_process_environment(c), "{c:?}");
        }
    }

    #[test]
    fn the_table_is_well_formed_and_names_no_writer() {
        let t = table();
        // programs that write or run a file or another program are never listed
        for p in [
            "rm", "mv", "cp", "tee", "sed", "awk", "sh", "bash", "zsh", "xargs", "env", "python",
            "node", "curl", "wget", "touch", "mkdir", "ln", "chmod", "chown", "dd", "install",
            "ps", "printenv", "jq", "cd", "ssh", "scp", "less", "more", "man", "vi", "vim", "nano",
            "make", "npm", "cargo", "eval", "exec", "sudo", "open",
        ] {
            assert!(!t.programs.contains_key(p), "{p} is listed");
        }
        // every git subcommand with a whitelist of flags says which short letters it takes
        for (name, r) in &t.programs["git"].subcommands {
            if r.allow_flags.is_some() {
                assert!(!r.allow_short.is_empty(), "{name}");
            }
        }
    }

    /// The chat's temp folder (ADR 2026-12-17) reads like the vault, by the folder the session
    /// holds: a quoted path with a space in it too, never through a link planted in it, and no
    /// write is allowed by it.
    #[test]
    fn a_read_in_the_chats_temp_folder_is_read_only_and_a_link_in_it_is_not() {
        let d = tempfile::tempdir().unwrap();
        let base = d.path().canonicalize().unwrap();
        let root = base.join("vault");
        let temp = base.join("Application Support/python/chat-tmp/s/t");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(temp.join("pack")).unwrap();
        std::fs::write(temp.join("pack/a.txt"), "a").unwrap();
        let t = temp.display().to_string();
        let held = TempRoot::adopt(&temp).unwrap();
        let yes = |c: &str| is_read_only_within(c, Some(&root), Some(&held));
        assert!(yes(&format!("cat '{t}/pack/a.txt'")));
        assert!(yes(&format!("ls \"{t}\"")));
        assert!(yes(&format!("head -5 '{t}/not-yet.txt'")));
        // the same without the folder, or with another chat's: asks
        assert!(!is_read_only(&format!("cat '{t}/pack/a.txt'"), Some(&root)));
        let other = base.join("Application Support/python/chat-tmp/s/u");
        std::fs::create_dir_all(&other).unwrap();
        assert!(!is_read_only_within(
            &format!("cat '{t}/pack/a.txt'"),
            Some(&root),
            Some(&TempRoot::adopt(&other).unwrap())
        ));
        // a pipe in the folder would hang a read: not inside, and a folder holding one is not
        // inside for a command that reads all of it
        #[cfg(unix)]
        {
            let fifo = std::ffi::CString::new(temp.join("pipe").to_str().unwrap()).unwrap();
            // SAFETY: a NUL-terminated path we own
            assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
            assert!(!yes(&format!("cat '{t}/pipe'")));
            assert!(!yes(&format!("grep -R a '{t}'")));
            std::fs::remove_file(temp.join("pipe")).unwrap();
            assert!(yes(&format!("grep -R a '{t}'")));
        }
        // a run of the chat in flight: the folder may change under the check, so it asks; and
        // card-free again when none is
        {
            let run = held.begin_run();
            assert!(!yes(&format!("cat '{t}/pack/a.txt'")));
            drop(run);
            assert!(yes(&format!("cat '{t}/pack/a.txt'")));
        }
        // a link planted in it leads anywhere: asks, also below it
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc", temp.join("k")).unwrap();
            assert!(!yes(&format!("cat '{t}/k/hosts'")));
            assert!(!yes(&format!("ls '{t}/k'")));
        }
        // `..` out of it, and a write, ask
        assert!(!yes(&format!("cat '{t}/../u/x'")));
        assert!(!yes(&format!("sort -o '{t}/b' '{t}/pack/a.txt'")));
        assert!(!yes(&format!("cat '{t}/pack/a.txt' > '{t}/b'")));
        // what the "folder is full" refusal tells the agent to do (`chat_tmp::check_room`): a
        // shell removal in the folder is not read-only, so it is not answered here: it goes the
        // way every writing command goes, to the shell gate's own decision and the user's card
        // (nothing here refuses it outright)
        for rm in [format!("rm '{t}/pack/a.txt'"), format!("rm -r '{t}/pack'")] {
            assert!(!yes(&rm), "{rm} must ask");
        }
    }

    /// A link planted in the folder is followed by a command that follows links on the folder
    /// itself (`grep -R`, `rg -L`, `ls -L`, `du -L`, `tree -l`, `find -L`): the folder named is
    /// then "inside" only while nothing below it is a link, whatever the command. A plain file
    /// beside the link stays readable.
    #[cfg(unix)]
    #[test]
    fn a_link_planted_below_the_folder_makes_a_command_that_follows_links_on_it_ask() {
        let d = tempfile::tempdir().unwrap();
        let base = d.path().canonicalize().unwrap();
        let root = base.join("vault");
        let temp = base.join("chat-tmp/s/t");
        let outside = base.join("home/secrets");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(temp.join("pack")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("key"), "SECRET").unwrap();
        std::fs::write(temp.join("pack/a.txt"), "a").unwrap();
        let t = temp.display().to_string();
        let held = TempRoot::adopt(&temp).unwrap();
        let yes = |c: &str| is_read_only_within(c, Some(&root), Some(&held));
        let follows = |dir: &str| {
            [
                format!("grep -R SECRET '{dir}'"),
                format!("rg -L SECRET '{dir}'"),
                format!("rg --follow SECRET '{dir}'"),
                format!("ls -L '{dir}'"),
                format!("du -L '{dir}'"),
                format!("tree -l '{dir}'"),
                format!("find -L '{dir}' -name key"),
            ]
        };
        // no link yet: they read the folder
        for c in follows(&t) {
            assert!(yes(&c), "{c}");
        }
        std::os::unix::fs::symlink(&outside, temp.join("k")).unwrap();
        for c in follows(&t) {
            assert!(!yes(&c), "{c}");
        }
        // a link in a folder below it counts for that folder and the ones above, not for its siblings
        assert!(yes(&format!("grep -R a '{t}/pack'")));
        std::os::unix::fs::symlink(&outside, temp.join("pack/j")).unwrap();
        assert!(!yes(&format!("grep -R a '{t}/pack'")));
        // a glob or a brace word in the folder reaches a planted file link whatever is quoted (the
        // scanner must hold it back; the rule only knows the path as written)
        for c in [
            format!("cat '{t}'/*"),
            format!("cat {t}/*"),
            format!("cat {t}/{{k,pack}}"),
            format!("cat {t}/k*"),
            format!("grep a {t}/?"),
        ] {
            assert!(!yes(&c), "{c} must ask");
        }
        // a file in the folder is still read by name
        assert!(yes(&format!("cat '{t}/pack/a.txt'")));
        assert!(!yes(&format!("cat '{t}/k/key'")));
    }

    /// A script that could remove the folder and put a link of its own at its path (the sandbox's
    /// profile now forbids it; the rule does not rely on that): once the folder is not the one made,
    /// nothing is inside it.
    #[cfg(unix)]
    #[test]
    fn a_folder_replaced_by_a_link_is_not_the_chats_temp_folder_any_more() {
        let d = tempfile::tempdir().unwrap();
        let base = d.path().canonicalize().unwrap();
        let root = base.join("vault");
        let temp = base.join("chat-tmp/s/t");
        let elsewhere = base.join("home/documents");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&temp).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("x"), "private").unwrap();
        let held = TempRoot::adopt(&temp).unwrap();
        let t = temp.display().to_string();
        assert!(is_read_only_within(
            &format!("cat '{t}/x'"),
            Some(&root),
            Some(&held)
        ));
        std::fs::remove_dir(&temp).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &temp).unwrap();
        assert!(!is_read_only_within(
            &format!("cat '{t}/x'"),
            Some(&root),
            Some(&held)
        ));
        // and a real folder made again at the path is another inode
        std::fs::remove_file(&temp).unwrap();
        std::fs::create_dir(&temp).unwrap();
        assert!(!is_read_only_within(
            &format!("cat '{t}/x'"),
            Some(&root),
            Some(&held)
        ));
    }
}
