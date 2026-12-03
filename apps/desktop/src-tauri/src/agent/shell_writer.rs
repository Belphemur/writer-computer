//! A `writer <command> key=value` call in the agent's shell, read as the call of a Writer tool it
//! is (ADR 2026-12-02, decision D3): the route the agent takes when Writer's MCP server is not
//! connected. Rust is the one reader of the command text, with the one shell scanner
//! (`bash_rules::scan`, the scanner behind `split`) and the CLI's own grammar (`cli::args::parse`);
//! the web side only renders what the tool event carries (`ToolCallInput.writer_command`).
//!
//! Only a BARE call is one: a single segment (no `&&`, `;`, `|`, `&`, no expansion or redirection,
//! no `VAR=value` before it) whose program is exactly `writer` or the launcher's exact path, with
//! an optional heredoc for a `key=-` script. Anything else is a plain shell call, whatever it
//! contains, so a row never says "Writer" for a command that does something else too.

use super::bash_rules;
use crate::cli::{args, registry};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// The Writer command a shell call runs, as the tool event carries it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct WriterShellCall {
    /// The command of Writer's registry (`skill_run`).
    pub command: String,
    /// The arguments as the tool takes them: `key=value` pairs, a flag as `"true"`, and a `key=-`
    /// script as the heredoc that follows.
    pub input: BTreeMap<String, String>,
    /// The keys written `key=-`: a script, never shown in a label.
    pub streamed: Vec<String>,
}

/// The heredoc of `text`: the first line without the `<<TAG` operator, and the body up to the
/// line that is `TAG` and nothing after it. `None` when the text opens none (then it must be
/// one line) or the heredoc is not closed as the last line.
fn heredoc(text: &str) -> Option<(String, String)> {
    let (first, rest) = text.split_once('\n')?;
    let at = first.find("<<")?;
    // the operator follows a space, so `"a<<b"` is no heredoc
    if !first[..at].ends_with(char::is_whitespace) {
        return None;
    }
    // only a SINGLE-QUOTED tag: the shell then expands nothing in the body, so the script the row
    // shows is the script that runs (`<<EOF` and `<<"EOF"` expand `$VAR`, `$(...)` and backticks)
    let after = &first[at + 2..];
    let tag_and_rest = after.strip_prefix('\'')?;
    let tag_len = tag_and_rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(tag_and_rest.len());
    let tag = &tag_and_rest[..tag_len];
    if tag.is_empty() {
        return None;
    }
    let tail = tag_and_rest[tag_len..].strip_prefix('\'')?;
    // what follows the operator on the first line must be nothing (a second command is no bare call)
    if !tail.trim().is_empty() {
        return None;
    }
    let mut body = Vec::new();
    let mut lines = rest.split('\n');
    loop {
        let line = lines.next()?;
        if line.trim() == tag {
            break;
        }
        body.push(line);
    }
    // nothing after the terminator but a final newline
    if lines.any(|l| !l.trim().is_empty()) {
        return None;
    }
    Some((first[..at].trim_end().to_string(), body.join("\n")))
}

/// The Writer command `command_text` runs, `None` when it runs none or anything besides. `launcher`
/// is the exact path of Writer's launcher (`<app data>/bin/writer`), taken as `writer` too.
pub fn classify(command_text: &str, launcher: Option<&Path>) -> Option<WriterShellCall> {
    let text = command_text.trim_end_matches('\n');
    let (head, body) = match heredoc(text) {
        Some((head, body)) => (head, Some(body)),
        None if !text.contains('\n') => (text.to_string(), None),
        None => return None,
    };
    let head = head.trim();
    // a terminator the scanner reads as ending a segment: the call is not alone on its line
    if head.ends_with(['&', ';', '|']) {
        return None;
    }
    let mut segments = bash_rules::scan(head)?;
    if segments.len() != 1 || !segments[0].live.is_empty() {
        return None;
    }
    let words = std::mem::take(&mut segments[0].words);
    let program = words.first()?;
    if program != "writer" && launcher.is_none_or(|l| Path::new(program) != l) {
        return None;
    }
    let inv = args::parse(&words[1..]).ok()?;
    if inv.help || inv.copy || !inv.positional.is_empty() || registry::find(&inv.command).is_none()
    {
        return None;
    }
    let mut input = BTreeMap::new();
    let mut streamed = Vec::new();
    for (key, value) in inv.params {
        if value == "-" {
            streamed.push(key.clone());
            input.insert(key, body.clone().unwrap_or(value));
        } else {
            input.insert(key, value);
        }
    }
    for flag in inv.flags {
        input.insert(flag, "true".into());
    }
    Some(WriterShellCall {
        command: inv.command,
        input,
        streamed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(text: &str) -> Option<WriterShellCall> {
        classify(text, Some(Path::new("/data/bin/writer")))
    }

    #[test]
    fn a_bare_writer_call_is_the_command_with_its_arguments() {
        let c = one("writer ask_user_for_secret name=JIRA_TOKEN reason=\"to sync the board\"")
            .expect("a call");
        assert_eq!(c.command, "ask_user_for_secret");
        assert_eq!(c.input["name"], "JIRA_TOKEN");
        assert_eq!(c.input["reason"], "to sync the board");
        assert!(c.streamed.is_empty());
        // with a vault first, and by the launcher's exact path
        assert_eq!(
            one("writer vault=/v list_secrets").unwrap().command,
            "list_secrets"
        );
        assert_eq!(
            one("/data/bin/writer list_secrets").unwrap().command,
            "list_secrets"
        );
        assert_eq!(
            one("writer list_secrets\n").unwrap().command,
            "list_secrets"
        );
    }

    #[test]
    fn a_script_on_standard_input_is_the_heredoc_and_is_marked_streamed() {
        let c = one("writer run_python code=- <<'EOF'\nprint(1)\nprint(\"a && b\")\nEOF").unwrap();
        assert_eq!(c.command, "run_python");
        assert_eq!(c.input["code"], "print(1)\nprint(\"a && b\")");
        assert_eq!(c.streamed, ["code"]);
        // a trailing newline after the terminator is fine
        assert!(one("writer run_python code=- <<'EOF'\nx\nEOF\n").is_some());
        // an unquoted or double-quoted tag lets the shell expand the body: no bare call
        assert!(one("writer run_python code=- <<EOF\nx\nEOF\n").is_none());
        assert!(one("writer run_python code=- <<\"EOF\"\nx\nEOF").is_none());
        assert!(one("writer run_python code=- <<EOF\n$(whoami)\nEOF").is_none());
        assert!(one("writer run_python code=- <<-'EOF'\nx\nEOF").is_none());
        // an unclosed heredoc, or one with a command after its terminator, is no bare call
        assert!(one("writer run_python code=- <<'EOF'\nx\n").is_none());
        assert!(one("writer run_python code=- <<'EOF'\nx\nEOF\nrm -rf x").is_none());
        // a second command on the opening line
        assert!(one("writer run_python code=- <<'EOF' && rm x\nx\nEOF").is_none());
    }

    /// The cause of the missing skill cards: a `skill_update` whose quoted value spans lines is no
    /// bare call (only a single-quoted heredoc may), so its row is a plain shell row and carries no
    /// `writerCommand`. Its card then comes from the result's outcome marker, not from this
    /// classification (`agent-tool-cards.ts`, `resolveToolCard`).
    #[test]
    fn a_multi_line_quoted_value_is_a_plain_shell_call() {
        // an escaped `\n` stays on one line: a bare call
        assert!(one(r##"writer skill_update name=jira body="# Jira\nuse it""##).is_some());
        // a real line break inside the quotes: a plain shell call
        assert!(one("writer skill_update name=jira body=\"# Jira\nuse it\"").is_none());
    }

    #[test]
    fn anything_beside_the_call_makes_it_a_plain_shell_call() {
        for text in [
            "writer list_secrets && rm -rf ~",
            "writer list_secrets; rm x",
            "writer list_secrets | cat",
            "writer list_secrets &",
            "cd /tmp && writer list_secrets",
            "echo hi\nwriter list_secrets",
            "X=1 writer list_secrets",
            "env writer list_secrets",
            "echo writer list_secrets",
            "/other/writer list_secrets",
            "./writer list_secrets",
            "writer list_secrets > out.txt",
            "writer list_secrets $(whoami)",
            "writer search query=*",
            "writer search query=$HOME",
            "(writer list_secrets)",
            "writer list_secrets `id`",
        ] {
            assert!(one(text).is_none(), "{text}");
        }
    }

    #[test]
    fn only_a_command_of_the_registry_is_one() {
        for text in [
            "writer nosuch",
            "writer",
            "writer --help",
            "writer search --help",
            "writer vault=/v",
            "writer =x",
        ] {
            assert!(one(text).is_none(), "{text}");
        }
        assert!(
            classify("/data/bin/writer list_secrets", None).is_none(),
            "no launcher known"
        );
    }
}
