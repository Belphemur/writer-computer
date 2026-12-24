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

/// The segments with every read of a known literal variable (after the program) replaced by its
/// value, in line order. The byte ranges of the words stay those of the text, so a rewrite still
/// replaces the Python command alone.
pub(super) fn resolve_literals(mut segments: Vec<Segment>, whole: &str) -> Vec<Segment> {
    let mut known: Vec<Known> = Vec::new();
    // an `&&` since the last `;` or line break
    let mut chained = false;
    // a keyword opened a compound command: nothing is read from there on
    let mut stopped = false;
    for i in 0..segments.len() {
        if stopped {
            break;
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
    segments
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
