//! Whether a shell command only reads (ADR 2026-11-30 "Answer read-only shell commands
//! ourselves"). Pure and Tauri-free; the data is `shared/shell-readonly.json`, the one list of
//! programs and, for each, the only flags it may be given. A backend that wants to
//! skip the card for such a command asks [`is_read_only`] and answers itself; nothing here is a
//! permission rule, so no argument can widen it.
//!
//! The command is split by `bash_rules::split` (`;`, `&&`, `||`, `|`, `&`, newlines, outside
//! quotes; it refuses `$(...)`, backticks, groups, heredocs and any redirection to a file but
//! `/dev/null` and a descriptor). It counts as read-only only when **every** segment passes, and
//! the answer fails closed, so what is not understood asks:
//!
//! - the program is a bare name of the list (never `./ls` or `/tmp/cat`), with no leading
//!   `VAR=value` (a changed `PATH` or `LD_PRELOAD` would change which program runs);
//! - every word starting with `-` is a flag listed for that program (`find -delete`, `sort -o`
//!   and `sort --files0-from` are not): a long one exactly (an abbreviation asks), a one-dash
//!   word exactly or as a cluster of listed letters, where a `valued` letter takes the rest of
//!   the cluster as its value;
//! - a word starting with `@` asks for a program that reads response files (`responseFiles`:
//!   `strings @list` reads every file named in it);
//! - a word the program takes as the value of the flag before it (`takesNext`) is not judged as a
//!   flag, only when that reading is certain; after `--`, or after the first operand, words are
//!   judged as the data says (`endOfOptions`, `optionsFirst`, `maxOperands`);
//! - a format operand (`formatConversions`: `printf`, whose other conversions evaluate an
//!   argument or assign a variable) holds only the listed conversions and escapes;
//! - a word holding a text of `askIfContains` asks (git: a signature placeholder starts `gpg`, a
//!   pathspec starts above the folder);
//! - nothing live in any segment: the scanner of `bash_rules` records what it saw unquoted, and a
//!   `$` (also inside double quotes, `$VAR`, `${X:=-delete}`, `$'..'`), `<`, `#`, `{`, `}` (brace
//!   expansion: `sort a {-o,b}`), `*`, `?` and `[` (a glob can name a path no word does: `cat
//!   .*/.*/x`) all ask; the same characters in single quotes are text (`'{a,b}'`, `'*.md'`);
//! - no word reaches out of the vault: an absolute path (but the vault's own, and `/dev/null`),
//!   `~` and a `..` component ask, also after `=` of an option and after a short option's letter;
//! - `git` takes only the listed subcommands, no global option but the listed ones, and
//!   `branch`/`tag`/`remote` only in their listing forms.
//!
//! `cd` is not listed (a bare `cd` leaves the vault for the rest of the line). A link inside the
//! vault that leads out is not seen here (text only); the card of the read tool
//! has the same limit.

use super::bash_rules::{in_either_reading, is_assignment, scan, Segment};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Rule {
    /// The sets whose flags are added to this rule's.
    #[serde(default, rename = "use")]
    sets: Vec<String>,
    #[serde(default)]
    flags: String,
    #[serde(default)]
    short: String,
    #[serde(default)]
    valued: String,
    #[serde(default)]
    count_suffix: String,
    #[serde(default)]
    any_flag: bool,
    max_operands: Option<usize>,
    operand_prefix: Option<String>,
    #[serde(default)]
    operands_only_with: Vec<String>,
    /// Whole flags after which the next word is that option's value.
    #[serde(default)]
    takes_next: String,
    /// After `--` a word is an operand, whatever it starts with.
    #[serde(default)]
    end_of_options: bool,
    /// The program stops reading options at its first operand.
    #[serde(default)]
    options_first: bool,
    /// A word starting with `@` names a file of further arguments.
    #[serde(default)]
    response_files: bool,
    /// A word holding one of these asks.
    #[serde(default)]
    ask_if_contains: Vec<String>,
    /// An operand starting with this asks.
    operand_not_prefix: Option<String>,
    /// The first operand, when there is one, is one of these words.
    first_operand: Option<String>,
    /// The first operand is a format: every `%` in it is `%[-0-9.]*` and one of these.
    format_conversions: Option<String>,
    /// And every backslash in it is followed by one of these (a shell reads a numeric escape
    /// as the character before it reads the conversions).
    #[serde(default)]
    format_escapes: String,
    #[serde(default)]
    global_flags: Vec<String>,
    #[serde(default)]
    subcommands: HashMap<String, Rule>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Table {
    #[serde(rename = "$comment")]
    _comment: String,
    sets: HashMap<String, Rule>,
    programs: HashMap<String, Rule>,
}

/// Add the flags of the sets `rule` names (and theirs) to it, and do the same for its
/// subcommands. A set holds what [`add_set`] adds; an unknown name is a broken data file.
fn expand(rule: &mut Rule, sets: &HashMap<String, Rule>) {
    for name in std::mem::take(&mut rule.sets) {
        let mut set = sets
            .get(&name)
            .unwrap_or_else(|| panic!("shell-readonly.json has no set {name}"))
            .clone();
        expand(&mut set, sets);
        add_set(rule, set);
    }
    for sub in rule.subcommands.values_mut() {
        expand(sub, sets);
    }
}

fn add_set(rule: &mut Rule, set: Rule) {
    rule.flags = format!("{} {}", rule.flags, set.flags);
    rule.takes_next = format!("{} {}", rule.takes_next, set.takes_next);
    rule.short.push_str(&set.short);
    rule.valued.push_str(&set.valued);
    rule.end_of_options |= set.end_of_options;
    rule.ask_if_contains.extend(set.ask_if_contains);
}

fn table() -> &'static Table {
    static TABLE: OnceLock<Table> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table: Table =
            serde_json::from_str(include_str!("../../../shared/shell-readonly.json"))
                .expect("shared/shell-readonly.json is valid");
        for rule in table.programs.values_mut() {
            expand(rule, &table.sets);
        }
        table
    })
}

/// Whether `command` reads and changes nothing (see the module). `root` is the vault: an absolute
/// path below it (no `..`) counts as inside.
pub fn is_read_only(command: &str, root: Option<&Path>) -> bool {
    is_read_only_with_home(command, root, None)
}

/// [`is_read_only`] with the agent child's HOME for `~/...` paths (the headless host: `~` is
/// `/data/agents/home`, SPECs/server-mode-spec.md §5.4). The desktop passes `None`, so `~` asks
/// there as before.
pub fn is_read_only_with_home(command: &str, root: Option<&Path>, home: Option<&Path>) -> bool {
    let Some(segments) = scan(command) else {
        return false;
    };
    !segments.is_empty()
        && segments
            .iter()
            .all(|g| segment_reads_with_home(g, root, home))
}

/// Whether `command` reads a process's environment (`ps` with its environment flags or
/// columns, a `/proc/<pid>/environ` path): the OpenCode server's password is in the server
/// process's environment, readable that way by any same-user shell (spec 10.9). Writer's
/// `auto` mode cards such a command instead of answering it (review 2026-12-07); other modes
/// already ask, and the gate is unchanged. Fail-closed for a card: a false positive costs one
/// approval in `auto`, a miss hands over the credential. A plain `ps` listing and `ps -ef`
/// (all processes, not the environment) do not match.
pub fn reads_process_environment(command: &str) -> bool {
    // `/envi\<newline>ron` is `/environ`, and `# a\<newline>ps -E` still runs `ps`
    in_either_reading(command, text_reads_environment)
}

/// [`reads_process_environment`] over one reading of the text.
fn text_reads_environment(command: &str) -> bool {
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

/// Whether `program` is one of the listed readers and its separate `args` are all ones the list
/// allows. Shared with the shell gate so an opaque wrapper is read through when it is only a
/// plain read-only form of the program (`find` in a skill's folder, without `-exec`). False when
/// the program is not listed or has subcommands (only top-level flags are judged here).
pub(super) fn args_allowed(program: &str, args: &[String]) -> bool {
    table()
        .programs
        .get(program)
        .is_some_and(|rule| rule.subcommands.is_empty() && flags_allowed(rule, args, None, None))
}

/// Is `program` one of the listed read-only programs (its flags are judged separately)?
pub(super) fn is_read_only_program(program: &str) -> bool {
    table().programs.contains_key(program)
}

pub(super) fn segment_reads(segment: &Segment, root: Option<&Path>) -> bool {
    segment_reads_with_home(segment, root, None)
}

fn segment_reads_with_home(segment: &Segment, root: Option<&Path>, home: Option<&Path>) -> bool {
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
    args.iter().all(|w| stays_inside(w, root, home)) && rule_allows(rule, args, root, home)
}

fn rule_allows(rule: &Rule, args: &[String], root: Option<&Path>, home: Option<&Path>) -> bool {
    if rule.subcommands.is_empty() {
        return flags_allowed(rule, args, root, home);
    }
    if holds_any(args, &rule.ask_if_contains) {
        return false;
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
        .is_some_and(|r| flags_allowed(r, &args[first + 1..], root, home))
}

fn is_long(a: &str) -> bool {
    a.starts_with("--") && a.len() > 2
}

fn long_name(a: &str) -> &str {
    a.split_once('=').map_or(a, |(n, _)| n)
}

/// Whether `word` is one of the space-separated words of `list`.
fn listed(list: &str, word: &str) -> bool {
    list.split_whitespace().any(|w| w == word)
}

fn holds_any(args: &[String], parts: &[String]) -> bool {
    args.iter().any(|a| parts.iter().any(|p| a.contains(p)))
}

/// A one-dash word as `getopt` reads it: switch letters, then at most one `valued` letter, which
/// takes the rest of the word. The one reading of a cluster.
struct Cluster<'a> {
    switches: &'a str,
    value: Option<(char, &'a str)>,
}

impl<'a> Cluster<'a> {
    fn read(rule: &Rule, letters: &'a str) -> Self {
        match letters
            .char_indices()
            .find(|(_, c)| rule.valued.contains(*c))
        {
            Some((i, c)) => Cluster {
                switches: &letters[..i],
                value: Some((c, &letters[i + c.len_utf8()..])),
            },
            None => Cluster {
                switches: letters,
                value: None,
            },
        }
    }

    fn has(&self, letter: &str) -> bool {
        self.switches.contains(letter) || self.value.is_some_and(|(c, _)| letter.starts_with(c))
    }
}

/// The letters of a `-x` word: not a bare `-`, a long option or a number (`-5`).
fn short_letters(a: &str) -> Option<&str> {
    let rest = a.strip_prefix('-')?;
    (!rest.is_empty() && !rest.starts_with('-') && !rest.starts_with(|c: char| c.is_ascii_digit()))
        .then_some(rest)
}

/// Whether the word `a` gives the flag `flag`.
fn gives_flag(rule: &Rule, a: &str, flag: &str) -> bool {
    if is_long(flag) {
        long_name(a) == flag
    } else {
        short_letters(a).is_some_and(|l| Cluster::read(rule, l).has(flag.trim_start_matches('-')))
    }
}

/// Whether the program may take the word after `a` as `a`'s value: a long option without `=`, a
/// listed one-dash word (`find -name`), a cluster ending in a `valued` letter. Errs towards yes.
fn may_take_next(rule: &Rule, a: &str) -> bool {
    if a.starts_with("--") {
        return !a.contains('=');
    }
    listed(&rule.flags, a)
        || short_letters(a).is_some_and(|l| {
            Cluster::read(rule, l)
                .value
                .is_some_and(|(_, v)| v.is_empty())
        })
}

/// `-5`, `-20`, and with a unit of `suffixes` (`find -size -1M`).
fn is_count(rest: &str, suffixes: &str) -> bool {
    let digits = rest
        .strip_suffix(|c: char| suffixes.contains(c))
        .unwrap_or(rest);
    !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())
}

/// Whether one word starting with `-` is a flag the rule lists.
fn flag_allowed(rule: &Rule, a: &str, root: Option<&Path>, home: Option<&Path>) -> bool {
    if a == "--" || rule.any_flag {
        return true;
    }
    if a.starts_with("--") {
        return listed(&rule.flags, long_name(a));
    }
    let rest = &a[1..];
    if listed(&rule.flags, a) || is_count(rest, &rule.count_suffix) {
        return true;
    }
    let cluster = Cluster::read(rule, rest);
    cluster.switches.chars().all(|c| rule.short.contains(c))
        // the value attached to a letter is a path as any other: `-f/etc/hosts`
        && cluster.value.is_none_or(|(_, v)| path_inside_with_home(v, root, home))
}

/// Whether `format` holds only the conversions and escapes of the rule (no rule: any text).
fn format_allowed(rule: &Rule, format: &str) -> bool {
    let Some(conversions) = &rule.format_conversions else {
        return true;
    };
    let mut chars = format.chars();
    while let Some(c) = chars.next() {
        let ok = match c {
            '\\' => chars
                .next()
                .is_some_and(|e| rule.format_escapes.contains(e)),
            '%' => chars
                .find(|c| !(c.is_ascii_digit() || matches!(c, '-' | '.')))
                .is_some_and(|k| conversions.contains(k)),
            _ => true,
        };
        if !ok {
            return false;
        }
    }
    true
}

/// The arguments of one program (or git subcommand) against its rule.
fn flags_allowed(rule: &Rule, args: &[String], root: Option<&Path>, home: Option<&Path>) -> bool {
    if holds_any(args, &rule.ask_if_contains) {
        return false;
    }
    let takes_next = |w: &str| listed(&rule.takes_next, w);
    let mut operands = 0usize;
    let mut options_ended = false;
    let mut listing = false;
    for (i, a) in args.iter().enumerate() {
        let previous = i.checked_sub(1).map(|j| args[j].as_str());
        let may_be_value = !options_ended && previous.is_some_and(takes_next);
        // certainly a value only when the word before the flag could not have taken the flag
        // itself; a value is neither a flag nor an operand
        if may_be_value && !(i >= 2 && may_take_next(rule, &args[i - 2])) {
            continue;
        }
        if rule.response_files && a.starts_with('@') {
            return false;
        }
        let dashed = a.len() > 1 && a.starts_with('-');
        // a word after `--` that looks like a flag is judged as one unless the rule says not
        if dashed && !(options_ended && rule.end_of_options) && !flag_allowed(rule, a, root, home) {
            return false;
        }
        if options_ended || !dashed {
            if rule
                .operand_prefix
                .as_ref()
                .is_some_and(|p| !a.starts_with(p.as_str()))
                || rule
                    .operand_not_prefix
                    .as_ref()
                    .is_some_and(|p| a.starts_with(p.as_str()))
                || (operands == 0
                    && (rule.first_operand.as_ref().is_some_and(|f| !listed(f, a))
                        || !format_allowed(rule, a)))
            {
                return false;
            }
            operands += 1;
            // BSD `uniq` and `xxd` read the word after their input as the file to write
            options_ended |= rule.options_first || rule.max_operands.is_some();
        } else if !may_be_value {
            listing |= rule
                .operands_only_with
                .iter()
                .any(|f| gives_flag(rule, a, f));
        }
        // a `--` the program may read as a value ends nothing
        options_ended |= a == "--" && !previous.is_some_and(|p| may_take_next(rule, p));
    }
    if rule.max_operands.is_some_and(|m| operands > m) {
        return false;
    }
    // a listing form takes no operand unless a flag says what the operand is (a pattern, a commit)
    operands == 0 || rule.operands_only_with.is_empty() || listing
}

/// Whether a word stays where the agent works: it names no path outside the vault. Looked at
/// whole and after the `=` of an option; the value attached to a short option is
/// [`flag_allowed`]'s.
fn stays_inside(word: &str, root: Option<&Path>, home: Option<&Path>) -> bool {
    let mut parts = vec![word];
    if let Some((_, value)) = word.split_once('=') {
        parts.push(value);
    }
    parts
        .into_iter()
        .all(|p| path_inside_with_home(p, root, home))
}

/// The one rule on a path's text: no `..` component, no `~`, an absolute path only below the root
/// (or `/dev/null`).
pub(super) fn path_inside(p: &str, root: Option<&Path>) -> bool {
    path_inside_with_home(p, root, None)
}

fn path_inside_with_home(p: &str, root: Option<&Path>, home: Option<&Path>) -> bool {
    if p.split('/').any(|c| c == "..") {
        return false;
    }
    if p.starts_with('~') {
        // `~/...` is the agent child's HOME on the host; any other `~user`/`~` form asks.
        return home.is_some() && (p == "~" || p.starts_with("~/"));
    }
    if p.starts_with('/') {
        return p == "/dev/null" || root.is_some_and(|r| Path::new(p).starts_with(r));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_words_only_count_inside_the_host_home() {
        assert!(is_read_only_with_home(
            "cat ~/notes/x.md",
            Some(Path::new("/data/vault")),
            Some(Path::new("/data/agents/home")),
        ));
        assert!(!is_read_only(
            "cat ~/notes/x.md",
            Some(Path::new("/data/vault"))
        ));
    }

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

    /// Only one bare digit touching the operator is a descriptor in every shell. A quoted or
    /// escaped number is an argument everywhere; on any other bare number the shells disagree, so
    /// the line asks (`uniq a 2026>/dev/null` writes the file `2026` in zsh, dash and ksh).
    #[test]
    fn a_number_before_a_redirection_is_an_argument_unless_it_is_a_descriptor() {
        for c in [
            r#"uniq a "2">/dev/null"#,
            "uniq a '2'>/dev/null",
            r"uniq a \2>/dev/null",
            r#"uniq a ""2>/dev/null"#,
            "uniq a $'2'>/dev/null",
            "uniq a 2026>/dev/null",
            "uniq a 12>/dev/null",
            "xxd a '77'>/dev/null",
            r#"git branch "2">/dev/null"#,
            "git branch 12>/dev/null",
            r#"git tag "2">/dev/null"#,
            // bash reads `12>` as a descriptor, so `--` turns into the pattern of `-e`
            "rg -e 12>/dev/null -- --pre=sh n.md",
            "rg --regexp 12>/dev/null -- --pre=sh n.md",
            "rg -e 1\\\n2>/dev/null -- --pre=sh n.md",
            "rg -e 2\\\n>/dev/null -- --pre=sh x",
            "grep -e 12>/dev/null -- -f/etc/passwd a",
            "ls 10>/dev/null",
            "ls 12>/dev/null",
            // zsh reads a digit before a continuation as an argument
            "uniq a 2\\\n>/dev/null",
            "xxd a 2\\\n>/dev/null",
            "git branch 2\\\n>/dev/null",
            "git tag 2\\\n>/dev/null",
            "ls 2>>f",
            "ls 1>&-",
            "ls {fd}>f",
            "ls {fd}>/dev/null",
            // bash reads `&\<newline>>` as `&>`, one command that gets the words after it
            "rg x &\\\n>/dev/null echo --pre=sh n.md",
            "find . &\\\n>/dev/null echo -delete",
            "uniq in &\\\n>/dev/null cat",
            // every unquoted `<` asks, descriptor or not
            "cat a.md <&0",
        ] {
            no(c);
        }
        for c in [
            "ls 2>/dev/null",
            "ls 2>&1",
            "ls 3>/dev/null",
            "ls >&2",
            "ls 2>>/dev/null",
            "echo x 2>/dev/null",
            "uniq a 2>/dev/null",
            "ls \\\n2>/dev/null",
            "ls 2>\\\n/dev/null",
        ] {
            yes(c);
        }
    }

    /// `printf` is a builtin that evaluates numeric arguments (zsh and ksh run `$(...)` inside an
    /// array index) and assigns a variable (`%n`): only the listed conversions and escapes.
    #[test]
    fn printf_formats_that_evaluate_or_assign_ask() {
        for c in [
            "printf %d 'psvar[$(echo HI >marker)1]'",
            "printf '%*s' 'psvar[$(echo HI >marker)1]' x",
            "printf 'x%n' PATH; ls",
            "printf %i 1",
            "printf %x 1",
            "printf '%.*f' 1 2",
            "printf '%1$d' 1",
            "printf -- %n PATH",
            "printf '%5n' PATH",
            "printf '%' x",
            // zsh reads these escapes before the conversions
            r"printf 'x\u0025n' PATH",
            r"printf 'x\U00000025n' PATH",
            r"printf '\x25d' x",
            r"printf '\045n' PATH",
            r"printf '%\x6e' PATH",
            r"printf 'x\' y",
        ] {
            no(c);
        }
        for c in [
            "printf '%s\\n' a",
            "printf -- '---\\n'",
            "printf '%-10s|%5.2s\\n' a b",
            "printf '100%%\\n'",
            "printf '%b%c%q\\t\\\\n' a b c",
            "printf hello",
            "printf '%s\\n' %n '%d' '\\x25'",
        ] {
            yes(c);
        }
    }

    /// Any long-form pathspec magic can start above the vault.
    #[test]
    fn git_long_form_pathspec_magic_asks() {
        for c in [
            "git grep --untracked --no-exclude-standard KEYWORD -- ':(glob)../*'",
            "git grep --untracked --no-exclude-standard KEYWORD -- ':(icase,top,literal).env'",
            "git ls-files ':(icase)../'",
        ] {
            no(c);
        }
        for c in ["git log --format='%(trailers)'", "git diff -- a"] {
            yes(c);
        }
    }

    /// The check confines the names in a command, not what they resolve to (ADR 2026-11-30), so a
    /// link flag is left out only where a link makes a walk unbounded.
    #[test]
    fn link_flags_ask_only_where_a_link_makes_the_walk_unbounded() {
        for c in [
            "find -L . -name x",
            "find . -follow",
            "du -L .",
            "du -shL .",
            "du --dereference .",
            "rg -L x",
            "rg --follow x",
            "tree -l",
        ] {
            no(c);
        }
        for c in [
            "ls -L",
            "ls -H a",
            "ls --dereference a",
            "ls --dereference-command-line a",
            "ls --dereference-command-line-symlink-to-dir a",
            "stat -L a",
            "stat --dereference a",
            "du -H .",
            "du -shH .",
            "find -H . -name x",
            "find . -xtype f",
            "diff -r a b",
            "diff -ur a b",
            "diff --recursive a b",
            "git cat-file --follow-symlinks --batch",
            "file -L a",
            "grep -R x .",
            "readlink -f a",
            "realpath a",
        ] {
            yes(c);
        }
    }

    #[test]
    fn git_show_ref_and_the_reflog_listing_forms() {
        for c in [
            "git show-ref",
            "git show-ref --heads",
            "git reflog -n 5",
            "git reflog HEAD",
            "git reflog show HEAD",
        ] {
            yes(c);
        }
        for c in [
            "git reflog expire --all",
            "git reflog delete HEAD",
            "git reflog -n 5 expire",
            "git reflog --all -n 5",
            "git show-ref --exclude-existing",
        ] {
            no(c);
        }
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
    fn a_value_attached_or_bundled_is_the_same_flag() {
        for c in [
            "head -n5 a",
            "head -c100 a",
            "tail -n +5 a",
            "cut -d, -f1 a",
            "cut -d',' -f 2 a",
            "sort -k2 -t, -rn a",
            "sort -k 2,2 a",
            "grep -A3 -B2 x a",
            "grep -rn --include='*.md' --exclude-dir=node_modules x .",
            "rg -n -g'*.md' --type md -C3 x",
            "find . -type f -size -1M -mtime -7",
            "find . -maxdepth 2 -not -path './.git/*' -print0",
            "ls -1a",
            "du -h -d1 .",
            "stat -f %z a",
            "tree -L2",
            "git log -n5 --stat --graph --decorate",
            "git log -p -S'needle' -- a.md",
            "git diff --cached --stat -U3",
            "git status -sb",
            "git show --name-only -M HEAD",
            "git blame -L1,5 a.md",
            "git log --pretty=format:%h --since='2 weeks ago'",
            "sort -- a",
            "grep -- x a",
            "echo '---'",
            "printf '%s\n' a",
        ] {
            yes(c);
        }
        for c in [
            "sort -bo out a",
            "tail -5f log",
            "tail -n5f -f log",
            "find . -L -name x",
            "find -- . -delete",
            "uniq -- a out",
            "uniq -- -c out",
            "git branch newname -- --merged",
            "git remote show origin",
            "git log --show-signature",
            "git rev-list --stdin",
            "git blame --contents=a b",
            "git ls-files --exclude-from=x",
            "tree -Lo out",
            "xxd -r a",
            "date -f a",
        ] {
            no(c);
        }
    }

    #[test]
    fn a_continued_line_hides_no_path_or_flag() {
        for c in [
            "cat \"\\\n/etc/passwd\"",
            "cat \".\\\n./secret\"",
            "find . \"\\\n-delete\"",
            "sort a \"\\\n-oout\"",
        ] {
            no(c);
        }
    }

    /// BSD `uniq` and `xxd` stop reading options at their input: the next word is the output.
    #[test]
    fn a_word_after_the_input_of_uniq_or_xxd_asks() {
        for c in [
            "uniq a.md -c",
            "uniq a.md --count",
            "uniq a.md '--count=x y'",
            "uniq a.md -sfoo.md",
            "uniq a.md -5",
            "uniq a.md --",
            "uniq -f 1 f out",
            "uniq -cs -f in out",
            "uniq --skip-fields -f in out",
            "xxd a.md -p",
            "xxd -pl a.md out",
            "xxd -n -l in out",
        ] {
            no(c);
        }
        for c in ["uniq -c a", "uniq -f 1 f", "xxd -l 64 f"] {
            yes(c);
        }
    }

    /// git would start the configured `gpg.program`, or read above the folder.
    #[test]
    fn a_git_signature_or_a_path_above_the_folder_asks() {
        for c in [
            "git log -1 '--format=%G?'",
            "git log -1 '--pretty=format:%h %GS'",
            "git shortlog '--group=format:%GS'",
            "git show '--format=%+G?'",
            "git rev-list '--format=%GK' HEAD",
            "git for-each-ref '--format=%(signature:grade)'",
            "git branch --sort=signature",
            "git tag -l '--format=%(*signature)'",
            "git show HEAD:../secret.md",
            "git show HEAD:other/../secret.md",
            "git grep x ':/'",
            "git grep x ':(top)'",
            "git log -- ':!/a'",
            "git reflog expire --all",
            "git reflog delete HEAD",
            "git reflog --all expire",
            "git branch --format --list newname",
            "git branch --all --sort --list newname",
            "git tag --sort --list v2",
            "git tag -nl v1",
            "git shortlog -nO/nonexistent",
            "git for-each-ref --stdin",
        ] {
            no(c);
        }
        yes("git show HEAD:notes/a.md");
        yes("git log --format=%h");
    }

    #[test]
    fn an_at_sign_is_a_response_file_only_for_the_program_that_reads_one() {
        for c in [
            "grep '@todo' a",
            "rg '@media' src",
            "echo '@x'",
            "git diff @~1",
            "git show @",
            "git log '@{u}..HEAD'",
            "git diff HEAD~1 -- '@types/a.ts'",
        ] {
            yes(c);
        }
    }

    #[test]
    fn after_the_end_of_options_a_pattern_is_not_a_flag() {
        for c in [
            "grep -rn -- '- [ ]' .",
            "grep -- '--flag' f",
            "rg -- '->' src",
            "rg -e '--flag'",
            "grep -rn -e '- [ ]' .",
            "printf -- '---\\n'",
            "printf '%s\\n' '- a'",
            "grep -e'@x' -- -f @y a",
        ] {
            yes(c);
        }
        for c in [
            // a `--` or a `-e` the flag before it takes as its value ends or takes nothing
            "rg -g -- --pre=x pattern",
            "rg -g -e --pre=x",
            "rg --glob -e --pre=x",
            "find . -name -perm -delete",
            "find . -newer -perm -delete",
            "date --date -r 010100002025",
            "date -z -r 010100002025",
            "grep -- -x ../a",
            "printf -v PATH x",
        ] {
            no(c);
        }
    }

    #[test]
    fn a_checksum_list_bundled_after_the_algorithm_asks() {
        for c in [
            "shasum -a1c list",
            "shasum -a256c list",
            "shasum -a 256 -c list",
            "shasum -ac list",
        ] {
            no(c);
        }
        for c in ["shasum -a 256 f", "shasum -a256 f", "shasum -a512256 f"] {
            yes(c);
        }
    }

    #[test]
    fn the_obsolete_form_of_tail_asks() {
        no("tail +5f log");
        no("tail -q +5f log");
        yes("tail -n +5 log");
    }

    #[test]
    fn safe_flags_and_programs_are_listed() {
        for c in [
            "stat -f%z f",
            "find . -newermt 2026-01-01",
            "find . -perm -u+x",
            "date -v -1d +%F",
            "date -d yesterday +%F",
            "date -r 1700000000 +%F",
            "git log --glob=x --exclude=y --reflog --no-abbrev --no-show-signature",
            "git rev-parse --path-format=absolute --git-dir",
            "git diff --ws-error-highlight=all --output-indicator-new=x --default-prefix",
            "rg --no-config --line-buffered --glob-case-insensitive --no-require-git --no-hidden --no-ignore-files x",
            "df -B1",
            "diff --unchanged-line-format= a b",
            "git branch --sort=-committerdate --format='%(refname)'",
            "git branch --sort -committerdate",
            "git tag --sort=version:refname",
            "xxd -l 64 f",
            "uniq -f 1 f",
            "ls -w80",
            "sha512sum f",
            "git merge-base main HEAD",
            "git for-each-ref --format='%(refname:short)' refs/heads",
            "git reflog",
            "git reflog show HEAD",
        ] {
            yes(c);
        }
        for c in ["find -L . -name x", "rg -L x", "du -L ."] {
            no(c);
        }
    }

    #[test]
    fn the_everyday_commands_are_allowed() {
        for c in [
            "ls -la",
            "cat f",
            "head -n 5 f",
            "tail -n 20 f",
            "wc -l f",
            "sort f",
            "grep -rn x .",
            "rg x",
            "rg -n -i x dir",
            "find . -name '*.md' -type f",
            "git status",
            "git diff",
            "git log --oneline -20",
            "git show HEAD --stat",
        ] {
            yes(c);
        }
    }

    /// A list that lost its entries, or gained a flag that writes, runs or reads named files.
    #[test]
    fn no_rule_lists_a_dangerous_flag_and_every_program_still_takes_a_command() {
        let banned = [
            "--files0-from",
            "--files-from",
            "--compress-program",
            "--pre",
            "--ext-diff",
            "--textconv",
            "--open-files-in-pager",
            "--output",
        ];
        for (name, rule) in &table().programs {
            for r in std::iter::once(rule).chain(rule.subcommands.values()) {
                for f in banned {
                    let allowed = f == "--output" && name == "df";
                    assert!(allowed || !listed(&r.flags, f), "{name}: {f}");
                }
            }
        }
        let commands = [
            "ls -l",
            "cat -n f",
            "head -n 1 f",
            "tail -n 1 f",
            "wc -w f",
            "nl -ba f",
            "tac f",
            "rev f",
            "fold -w 80 f",
            "column -t f",
            "paste -s f",
            "join a b",
            "comm a b",
            "cut -f1 f",
            "tr -d x",
            "expand -t 4 f",
            "unexpand -a f",
            "diff -u a b",
            "sort -r f",
            "uniq -c f",
            "grep -n x f",
            "egrep x f",
            "fgrep x f",
            "rg -l x",
            "find . -type d",
            "pwd -P",
            "echo a",
            "printf a",
            "true",
            "false",
            "which -a ls",
            "whoami",
            "id -u",
            "uname -a",
            "sw_vers -productVersion",
            "date -u",
            "file -b f",
            "stat -x f",
            "tree -a",
            "du -s .",
            "df -k",
            "basename a/b",
            "dirname a/b",
            "realpath f",
            "readlink -f f",
            "seq 1 3",
            "md5 -q f",
            "md5sum -b f",
            "shasum -b f",
            "sha1sum f",
            "sha256sum f",
            "sha512sum f",
            "cksum f",
            "od -c f",
            "hexdump -C f",
            "xxd -p f",
            "strings -a f",
        ];
        for c in commands {
            yes(c);
        }
        for (name, rule) in &table().programs {
            if rule.subcommands.is_empty() {
                assert!(
                    commands.iter().any(|c| c.split(' ').next() == Some(name)),
                    "{name} has no command here"
                );
            }
        }
    }

    /// A list a program reads names files no argument shows.
    #[test]
    fn files_named_by_a_list_ask() {
        for c in [
            "sort --files0-from=list",
            "sort --files0-from list",
            "sort --files0=list",
            "wc --files0-from=list",
            "du --files0-from=list",
            "find -files0-from list",
            "md5sum -c list",
            "md5sum --check list",
            "md5sum --che list",
            "sha1sum -c list",
            "sha256sum -bc list",
            "shasum -c list",
            "md5 -c list",
            "cksum --check list",
            "file -f list",
            "file --files-from=list",
            "file -bf list",
            "strings @list",
            "strings -- @list",
            "strings '@list'",
            "grep -rf/etc/hosts a",
            "tail -1f log",
            "printf -v PATH x",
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
    fn a_continuation_hides_no_environment_read() {
        for c in [
            "cat /proc/1/envi\\\nron",
            "p\\\ns -E",
            "echo \"$(p\\\ns -E)\"",
            // no continuation in a comment, nor after an escaped backslash
            "echo hi # a\\\nps -E",
            "echo a\\\\\nps -E",
        ] {
            assert!(reads_process_environment(c), "{c:?}");
        }
    }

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
        // every set is used, and every listed word is a flag
        let used: Vec<String> = {
            let raw: serde_json::Value =
                serde_json::from_str(include_str!("../../../shared/shell-readonly.json")).unwrap();
            fn walk(v: &serde_json::Value, out: &mut Vec<String>) {
                if let Some(o) = v.as_object() {
                    for (k, x) in o {
                        match x.as_array() {
                            Some(a) if k == "use" => {
                                out.extend(a.iter().map(|n| n.as_str().unwrap().to_string()))
                            }
                            _ => walk(x, out),
                        }
                    }
                }
            }
            let mut out = Vec::new();
            walk(&raw, &mut out);
            out
        };
        for name in t.sets.keys() {
            assert!(used.contains(name), "set {name} is not used");
        }
        for (name, rule) in &t.programs {
            for r in std::iter::once(rule).chain(rule.subcommands.values()) {
                for f in r.flags.split_whitespace() {
                    assert!(f.starts_with('-') && f.len() > 1, "{name}: {f}");
                }
                for c in r.valued.chars() {
                    assert!(!r.short.contains(c), "{name}: -{c} is both");
                }
            }
        }
    }

    /// Every listed flag of every program is read-only on its own, and a flag that is not
    /// listed asks: the lists are the only way in.
    #[test]
    fn each_program_takes_its_listed_flags_and_no_other() {
        let check = |prefix: &str, r: &Rule| {
            for f in r.flags.split_whitespace() {
                yes(&format!("{prefix} {f}"));
            }
            for c in r.short.chars().chain(r.valued.chars()) {
                yes(&format!("{prefix} '-{c}'"));
            }
            if !r.any_flag {
                for other in ["--no-such-flag", "--files0-from=x", "--output=x"] {
                    if r.flags.split_whitespace().all(|f| f != long_name(other)) {
                        no(&format!("{prefix} {other}"));
                    }
                }
                no(&format!("{prefix} '-!'"));
                if r.response_files {
                    no(&format!("{prefix} @list"));
                }
            }
        };
        for (name, rule) in &table().programs {
            if rule.subcommands.is_empty() {
                check(name, rule);
            }
            for (sub, r) in &rule.subcommands {
                check(&format!("{name} {sub}"), r);
            }
        }
    }
}
