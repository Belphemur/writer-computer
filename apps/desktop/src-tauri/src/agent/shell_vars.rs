//! The literal shell variables of one command line, for the shell gate (ADR 2026-12-02, addendum
//! of 2026-12-11): `f="notes/a.md" && python3 - "$f" <<'EOF'` runs the same as the line with the
//! path written in place, so the gate reads it that way.
//!
//! [`resolve_literals`] runs once over the scanned segments, before any rule: a word that is
//! exactly a read of a known variable (`$f`, `${f}`, `"$f"`, `"${f}"`) after the program becomes
//! the literal, and every rule (secret folders, skill folders, the data dir, `cd`, `quote`) then
//! judges it as a word the agent wrote. A variable is known only when it was assigned a literal
//! (`NAME=text`, `NAME="text"`, `NAME='text'`; no expansion, no `~`) by a command that is only
//! assignments and that certainly ran before, in the line's own order: the one before it is the
//! start of the line, `&&`, `;` or a line break (never `||`, a pipe or `&`), and the one after it
//! is not a pipe or `&` either. The latest literal wins. Anything else stays a live word, refused
//! exactly as before: an unknown variable, a value from `$(...)` or another variable, `export`,
//! arrays, `$@`, an assignment in a pipe, a subshell, a function, a loop or an `if`.
//!
//! What the text cannot show forgets the variables instead: a command that can assign one
//! (`read`, `export`, `eval`, `unset`, `printf -v`, `NAME+=`, `${NAME:=x}`, a program that is
//! itself a variable) clears them all, a keyword that opens a compound command stops the reading
//! for the rest of the line (a function body can change them), and an assignment that depends on
//! an `&&` before it is forgotten at the next `;`, line break or `||` (the command before it may
//! have failed and left it unset).

use super::bash_rules::{is_assignment, Joint, Segment};
use super::shell_gate::{first_command, program_index, raw_word, KEYWORDS};

/// A variable the line assigned a literal.
struct Known {
    name: String,
    value: String,
    /// Assigned after an `&&`: it exists only while the chain that holds it goes on.
    conditional: bool,
}

/// Builtins and keywords that assign a variable somewhere the line does not show.
const MUTATORS: &[&str] = &[
    "read",
    "export",
    "declare",
    "typeset",
    "local",
    "readonly",
    "unset",
    "eval",
    "source",
    ".",
    "getopts",
    "mapfile",
    "readarray",
    "let",
    "set",
    "vared",
    "integer",
    "float",
];

/// Can this command assign a variable in a way the reading cannot follow?
fn may_assign(seg: &Segment) -> bool {
    let p = program_index(seg);
    let Some(program) = seg.words.get(p) else {
        return false;
    };
    // a program that is a variable could be any builtin
    if seg.word_live.get(p).copied().unwrap_or(false) {
        return true;
    }
    let base = program.rsplit('/').next().unwrap_or(program);
    if MUTATORS.contains(&base)
        || (base == "printf" && seg.words.iter().any(|w| w.starts_with("-v")))
    {
        return true;
    }
    seg.words.iter().any(|w| {
        // `${f:=x}` assigns while it expands
        (w.contains("${") && w.contains('='))
            // `f+=x`, `f[0]=x`
            || w.split_once('=').is_some_and(|(name, _)| {
                let name = name.strip_suffix('+').unwrap_or(name);
                let name = name.split_once('[').map_or(name, |(n, _)| n);
                is_assignment(&format!("{name}=")) && !is_assignment(w)
            })
    })
}

/// `(name, value)` of an assignment word.
fn split(word: &str) -> (&str, &str) {
    word.split_once('=').unwrap_or((word, ""))
}

/// The name read by a word that is exactly `$name`, `${name}` or either one in double quotes, and
/// whether it was quoted.
fn read_of(raw: &str) -> Option<(&str, bool)> {
    let (inner, quoted) = match raw.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
        Some(inner) => (inner, true),
        None => (raw, false),
    };
    let name = inner
        .strip_prefix("${")
        .and_then(|r| r.strip_suffix('}'))
        .or_else(|| inner.strip_prefix('$'))?;
    let mut chars = name.chars();
    let ident = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    ident.then_some((name, quoted))
}

/// What the read `raw` of a known variable holds, as the shell hands it over: quoted, the value;
/// unquoted, only a value the shell leaves whole (it splits at blanks and globs, and `IFS` can
/// change where).
fn value_of<'a>(raw: &str, known: &'a [Known]) -> Option<&'a str> {
    let (name, quoted) = read_of(raw)?;
    let value = known.iter().rev().find(|k| k.name == name)?.value.as_str();
    let whole = quoted
        || (!value.is_empty()
            && !value.contains(|c: char| c.is_whitespace() || "*?[".contains(c))
            && !known.iter().any(|k| k.name == "IFS"));
    whole.then_some(value)
}

/// The inspection view of one segment: each word and redirect target with known literal reads
/// substituted in place and ANSI-C quoting decoded (the gateway vault-config guard's view, so a
/// spelling the shell rewrites cannot hide `.obsidian`/`.git`), in the segment's word and
/// redirect order.
#[derive(Debug)]
pub(super) struct Inspected {
    pub words: Vec<String>,
    pub redirects: Vec<String>,
}

/// One word's guard view: the ANSI-C blocks decoded and quotes removed when the written word has
/// any, known literal reads substituted in place (live words only).
fn inspect_text(word: &str, raw: &str, live: bool, known: &[Known]) -> String {
    let ansi = raw.contains("$'");
    let base = if ansi {
        super::shell_gate::unquote_shell_words(&decode_ansi_c_words(raw))
    } else {
        word.to_string()
    };
    if live || ansi {
        expand_known(&base, known)
    } else {
        base
    }
}

fn inspect_segment(seg: &Segment, whole: &str, known: &[Known]) -> Inspected {
    let words = seg
        .words
        .iter()
        .enumerate()
        .map(|(w, word)| {
            let raw = raw_word(seg, w, whole);
            inspect_text(word, &raw, seg.word_live[w], known)
        })
        .collect();
    let redirects = seg
        .redirects
        .iter()
        .map(|redirect| {
            let raw = super::bash_rules::redirect_target_raw(whole, redirect);
            inspect_text(&redirect.target, raw, redirect.live, known)
        })
        .collect();
    Inspected { words, redirects }
}

/// The segments with every read of a known literal variable (after the program) replaced by its
/// value, in line order, plus the inspection view of each segment. The byte ranges of the words
/// stay those of the text, so a rewrite still replaces the Python command alone.
pub(super) fn resolve_literals_and_inspect(
    mut segments: Vec<Segment>,
    whole: &str,
) -> (Vec<Segment>, Vec<Inspected>) {
    let mut known: Vec<Known> = Vec::new();
    // an `&&` since the last `;` or line break
    let mut chained = false;
    // a keyword opened a compound command: nothing is read from there on
    let mut stopped = false;
    let mut inspected: Vec<Inspected> = Vec::with_capacity(segments.len());
    for i in 0..segments.len() {
        if stopped {
            inspected.push(inspect_segment(&segments[i], whole, &[]));
            continue;
        }
        let before = if i == 0 {
            Joint::Edge
        } else {
            segments[i - 1].next
        };
        match before {
            Joint::And => chained = true,
            Joint::Seq => {
                chained = false;
                known.retain(|k| !k.conditional);
            }
            Joint::Or => known.retain(|k| !k.conditional),
            // `&` backgrounds the whole and-or list before it, so none of its assignments is
            // this shell's
            Joint::Background => {
                chained = false;
                known.clear();
            }
            Joint::Edge | Joint::Pipe => {}
        }
        let after = if i + 1 < segments.len() {
            segments[i].next
        } else {
            Joint::Edge
        };
        let seg = &mut segments[i];
        // the reads first: an assignment of this very command applies after them
        for w in program_index(seg) + 1..seg.words.len() {
            if seg.word_live[w] {
                if let Some(value) = value_of(&raw_word(seg, w, whole), &known) {
                    seg.words[w] = value.to_string();
                    seg.word_live[w] = false;
                }
            }
        }
        inspected.push(inspect_segment(seg, whole, &known));
        let lead = first_command(seg);
        if seg
            .words
            .get(lead)
            .is_some_and(|w| KEYWORDS.contains(&w.as_str()))
        {
            known.clear();
            stopped = true;
            continue;
        }
        if may_assign(seg) {
            known.clear();
            continue;
        }
        // `NAME=x cmd`: the shell assigns it for `cmd` only, but a builtin may keep it
        for w in &seg.words[..lead] {
            let name = split(w).0;
            known.retain(|k| k.name != name);
        }
        let only_assignments = lead == seg.words.len() && seg.redirects.is_empty();
        let counts = only_assignments
            && matches!(before, Joint::Edge | Joint::And | Joint::Seq)
            && matches!(after, Joint::Edge | Joint::And | Joint::Seq | Joint::Or);
        if counts {
            for (k, w) in seg.words.iter().enumerate() {
                let (name, value) = split(w);
                // a `~` is expanded by the shell after the `=`
                if !seg.word_live[k] && !value.contains('~') {
                    known.push(Known {
                        name: name.to_string(),
                        value: value.to_string(),
                        conditional: chained,
                    });
                }
            }
        }
    }
    (segments, inspected)
}

/// [`resolve_literals_and_inspect`] without the inspection words.
pub(super) fn resolve_literals(segments: Vec<Segment>, whole: &str) -> Vec<Segment> {
    resolve_literals_and_inspect(segments, whole).0
}

/// Is `name` a shell identifier?
fn is_ident(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn lookup<'a>(known: &'a [Known], name: &str) -> Option<&'a str> {
    known
        .iter()
        .rev()
        .find(|k| k.name == name)
        .map(|k| k.value.as_str())
}

/// `word` with every known literal read substituted in place (`$a`, `${a}`, concatenated
/// `${a}${b}/x`) and ANSI-C `$'...'` quoting decoded. Unknown reads and ordinary text stay as
/// written.
fn expand_known(word: &str, known: &[Known]) -> String {
    let mut out = String::with_capacity(word.len());
    let bytes = word.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                if let Some((decoded, end)) = decode_ansi_c(word, i + 2) {
                    out.push_str(&decoded);
                    i = end;
                    continue;
                }
            }
            if i + 1 < bytes.len() && bytes[i + 1] == b'{' {
                if let Some(rel) = word[i + 2..].find('}') {
                    let name = &word[i + 2..i + 2 + rel];
                    let end = i + 2 + rel + 1;
                    if is_ident(name) {
                        match lookup(known, name) {
                            Some(value) => out.push_str(value),
                            None => out.push_str(&word[i..end]),
                        }
                        i = end;
                        continue;
                    }
                }
            }
            let start = i + 1;
            if start < bytes.len() && (bytes[start] == b'_' || bytes[start].is_ascii_alphabetic()) {
                let mut end = start + 1;
                while end < bytes.len()
                    && (bytes[end] == b'_' || bytes[end].is_ascii_alphanumeric())
                {
                    end += 1;
                }
                let name = &word[start..end];
                match lookup(known, name) {
                    Some(value) => out.push_str(value),
                    None => out.push_str(&word[i..end]),
                }
                i = end;
                continue;
            }
        }
        let c = word[i..].chars().next().expect("char boundary");
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// Decode every ANSI-C `$'...'` block in `raw` (the written text, quotes kept) and leave the
/// other bytes as written.
fn decode_ansi_c_words(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i..].starts_with("$'") {
            if let Some((decoded, end)) = decode_ansi_c(raw, i + 2) {
                out.push_str(&decoded);
                i = end;
                continue;
            }
        }
        let c = raw[i..].chars().next().expect("char boundary");
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// Decode the body of an ANSI-C `$'...'` word starting after the opening quote; returns the
/// decoded text and the byte index after the closing quote.
fn decode_ansi_c(word: &str, from: usize) -> Option<(String, usize)> {
    let mut out = String::new();
    let mut chars = word[from..].char_indices().peekable();
    while let Some((off, c)) = chars.next() {
        if c == '\'' {
            return Some((out, from + off + 1));
        }
        if c != '\\' {
            out.push(c);
            continue;
        }
        let Some((_, esc)) = chars.next() else {
            out.push('\\');
            return Some((out, word.len()));
        };
        match esc {
            'a' => out.push('\u{07}'),
            'b' => out.push('\u{08}'),
            'e' | 'E' => out.push('\u{1b}'),
            'f' => out.push('\u{0c}'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'v' => out.push('\u{0b}'),
            '\\' => out.push('\\'),
            '\'' => out.push('\''),
            '"' => out.push('"'),
            '?' => out.push('?'),
            'x' => {
                let mut value = 0u32;
                for _ in 0..2 {
                    match chars.peek().and_then(|&(_, h)| h.to_digit(16)) {
                        Some(d) => {
                            chars.next();
                            value = value * 16 + d;
                        }
                        None => break,
                    }
                }
                out.push(char::from_u32(value).unwrap_or('\u{fffd}'));
            }
            'u' | 'U' => {
                let max = if esc == 'u' { 4 } else { 8 };
                let mut value = 0u32;
                for _ in 0..max {
                    match chars.peek().and_then(|&(_, h)| h.to_digit(16)) {
                        Some(d) => {
                            chars.next();
                            value = value * 16 + d;
                        }
                        None => break,
                    }
                }
                out.push(char::from_u32(value).unwrap_or('\u{fffd}'));
            }
            octal @ '0'..='7' => {
                let mut value = octal.to_digit(8).unwrap_or(0);
                for _ in 0..2 {
                    match chars.peek().and_then(|&(_, h)| h.to_digit(8)) {
                        Some(d) => {
                            chars.next();
                            value = value * 8 + d;
                        }
                        None => break,
                    }
                }
                out.push(char::from_u32(value).unwrap_or('\u{fffd}'));
            }
            other => {
                out.push('\\');
                out.push(other);
            }
        }
    }
    Some((out, word.len()))
}

#[cfg(test)]
mod tests {
    use super::super::bash_rules::scan_gate;
    use super::*;

    /// The words of every segment after resolving, `$`-reads left as written.
    fn resolved(line: &str) -> Vec<Vec<String>> {
        let segments = scan_gate(line).expect("a readable line");
        resolve_literals(segments, line)
            .into_iter()
            .map(|s| s.words)
            .collect()
    }

    fn last(line: &str) -> Vec<String> {
        resolved(line).pop().expect("a segment")
    }

    fn words(w: &[&str]) -> Vec<String> {
        w.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn inspect_expands_concatenated_literals_and_ansi_c_quoting() {
        for line in [
            "a=.obs; b=idian; mkdir -p ${a}${b}",
            "printf x > $'\\x2eobsidian/app.json'",
            "a=.obs; b=idian; printf x > ${a}${b}/app.json",
        ] {
            let segments = scan_gate(line).expect("scan");
            let (_, inspected) = resolve_literals_and_inspect(segments, line);
            assert!(
                inspected.iter().any(|seg| {
                    seg.words
                        .iter()
                        .chain(&seg.redirects)
                        .any(|w| w.contains(".obsidian"))
                }),
                "{line}: {inspected:?}"
            );
        }
    }

    #[test]
    fn a_literal_assignment_resolves_every_spelling_of_the_read() {
        for read in ["$f", "${f}", "\"$f\"", "\"${f}\""] {
            assert_eq!(
                last(&format!("f=notes/a.md && cat {read}")),
                words(&["cat", "notes/a.md"]),
                "{read}"
            );
        }
        assert_eq!(
            last("f=\"a b\"; g='c d'; ls \"$f\" \"$g\""),
            words(&["ls", "a b", "c d"])
        );
    }

    #[test]
    fn the_latest_literal_wins() {
        assert_eq!(last("f=a; f=b; ls $f"), words(&["ls", "b"]));
        assert_eq!(last("f=a && f=b && ls $f"), words(&["ls", "b"]));
    }

    #[test]
    fn what_is_not_a_literal_assigned_before_stays_live() {
        for line in [
            "ls $f",
            "f=$g; ls $f",
            "g=a; f=$g; ls $f",
            "f=${g}x; ls $f",
            "f=~/a; ls $f",
            "f=*.md; ls $f",
            "ls $f; f=a",
            "true || f=a; ls $f",
            "true || f=a && ls $f",
            "echo | f=a; ls $f",
            "f=a | cat; ls $f",
            "f=a & ls $f",
            "true && f=a; ls $f",
            "true && f=a || ls $f",
            "f=a; read f; ls $f",
            "f=a; export f=b; ls $f",
            "f=a; f+=b; ls $f",
            "f=a; echo ${f:=b}; ls $f",
            "f=a; unset f; ls $f",
            "f=a; eval 'f=b'; ls $f",
            "f=a; if true; then ls $f; fi",
            "f=a\nif true\nthen\ng=1\nfi\nls $g",
            "if true; then f=a; fi; ls $f",
            "for i in 1; do f=a; done; ls $f",
            "f=a; ls ${f}x",
            "f=a; ls \"$f/x\"",
            "f=a; ls $1",
            "f=a; ls \"$@\"",
        ] {
            let got = resolved(line);
            assert!(
                got.iter().flatten().any(|w| w.contains('$')),
                "{line}: {got:?}"
            );
        }
    }

    #[test]
    fn a_dependent_assignment_survives_its_own_chain_only() {
        assert_eq!(last("cd x && f=a && ls $f"), words(&["ls", "a"]));
        assert_eq!(last("cd x; f=a; ls $f"), words(&["ls", "a"]));
        assert_eq!(last("f=a && cd x; ls $f"), words(&["ls", "a"]));
        assert_eq!(last("f=a\nls $f"), words(&["ls", "a"]));
    }

    #[test]
    fn an_unquoted_read_needs_a_value_the_shell_leaves_whole() {
        assert_eq!(last("f='a b'; ls $f"), words(&["ls", "$f"]));
        assert_eq!(last("f='a b'; ls \"$f\""), words(&["ls", "a b"]));
        assert_eq!(last("f=; ls $f"), words(&["ls", "$f"]));
        assert_eq!(last("IFS=,; f=a,b; ls $f"), words(&["ls", "$f"]));
    }

    #[test]
    fn the_program_and_redirect_targets_are_not_resolved() {
        assert_eq!(last("p=ls; $p x"), words(&["$p", "x"]));
        let line = "f=a; cat x > \"$f\"";
        let segments = resolve_literals(scan_gate(line).unwrap(), line);
        assert!(segments[1].redirects[0].live);
    }

    #[test]
    fn a_prefix_assignment_forgets_the_name() {
        assert_eq!(last("f=a; f=b true; ls $f"), words(&["ls", "$f"]));
        // the read in the same command sees the old value
        assert_eq!(last("f=a; f=b echo $f"), words(&["f=b", "echo", "a"]));
    }

    /// The joins are the scanner's, so a continuation inside an operator or a read changes
    /// nothing.
    #[test]
    fn a_continued_operator_or_read_is_read_as_the_shell_reads_it() {
        assert_eq!(last("f=a &\\\n& ls $f"), words(&["ls", "a"]));
        assert_eq!(last("true &\\\n& f=a && ls $f"), words(&["ls", "a"]));
        assert_eq!(last("f=a; ls \"$f\"\\\n; pwd >x"), words(&["pwd"]));
        assert_eq!(resolved("f=a; ls \"$f\"\\\n; pwd")[1], words(&["ls", "a"]));
        assert_eq!(resolved("f=a; ls $\\\nf")[1], words(&["ls", "a"]));
        // `||`: an assignment that depended on an earlier `&&` is forgotten, as on one line
        for line in [
            "true && f=a || ls $f",
            "true && f=a |\\\n| ls $f",
            "true && f=a \\\n|| ls $f",
        ] {
            assert_eq!(last(line), words(&["ls", "$f"]), "{line:?}");
        }
        // an operator inside quotes joins nothing
        assert_eq!(
            last("f='|\\\n|'; g=\"&\\\n&\"; h=a; ls $h"),
            words(&["ls", "a"])
        );
    }

    #[test]
    fn a_backgrounded_list_leaves_nothing_known() {
        for line in ["f=x; f=a && true & ls $f", "f=x; f=a || true & ls $f"] {
            assert_eq!(last(line), words(&["ls", "$f"]), "{line:?}");
        }
        assert_eq!(last("f=a && true | cat; ls $f"), words(&["ls", "a"]));
    }

    #[test]
    fn a_here_document_line_break_is_a_sequence() {
        let line = "f=a\ncat <<'EOF'\nx\nEOF\nls $f";
        assert_eq!(last(line), words(&["ls", "a"]));
    }
}
