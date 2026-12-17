//! A `writer <command> key=value` call in the agent's shell, read as the call of a Writer tool it
//! is (ADR 2026-12-02, decision D3): the route the agent takes when Writer's MCP server is not
//! connected. Rust is the one reader of the command text, with the one shell scanner
//! (`bash_rules::scan`, the scanner behind `split`) and the CLI's own grammar (`cli::args::parse`);
//! the web side only renders what the tool event carries (`ToolCallInput.writer_command`).
//!
//! Only a BARE call is one: a single segment (no `&&`, `;`, `|`, `&`, no expansion or redirection,
//! no `VAR=value` before it, no word the shell rewrites: an escape, a `~`, zsh's `^` or `==`, as
//! the one scanner reports it) whose program is exactly `writer`
//! or the launcher's exact path, whose words the CLI's own parser and checks accept for that
//! command (`args::parse`, `args::validate`: no unknown parameter or flag), with one heredoc for
//! the command's standard-input parameter (`key=-`, the form `agent::tool_route` tells the agent to
//! type). Anything else is a plain shell call, whatever it contains, so a row never says "Writer"
//! for a command that does something else too.
//!
//! [`tag`] is the one place a tool call is asked this, for every backend: the session calls it
//! where a call's input is complete (`runner.rs`, `ToolCallInput`).

use super::bash_rules;
use super::tool_table::ToolTable;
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
    /// The `vault=` the call names (it chooses the vault the command runs in), when it names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault: Option<String>,
}

/// The blanks the shell splits words on (`IFS`'s space and tab; a newline ends the command). Any
/// other whitespace (a no-break space, a carriage return) is part of a word to the shell, though a
/// Unicode-aware reader would split there: a line holding one is no bare call.
const BLANK: [char; 2] = [' ', '\t'];

/// The heredoc of `text`: the first line without the `<<TAG` operator, and the body up to the
/// line that is `TAG` and nothing after it. `None` when the text opens none (then it must be
/// one line) or the heredoc is not closed as the last line.
fn heredoc(text: &str) -> Option<(String, String)> {
    let (first, rest) = text.split_once('\n')?;
    let at = first.find("<<")?;
    // the operator follows a space, so `"a<<b"` is no heredoc
    if !first[..at].ends_with(BLANK) {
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
    if !tail.trim_matches(BLANK).is_empty() {
        return None;
    }
    let mut body = Vec::new();
    let mut lines = rest.split('\n');
    loop {
        let line = lines.next()?;
        // the delimiter line is the tag exactly, as the shell reads it (`<<'EOF'`, no `-`)
        if line == tag {
            break;
        }
        body.push(line);
    }
    // nothing after the terminator but a final newline
    if lines.any(|l| !l.is_empty()) {
        return None;
    }
    Some((
        first[..at].trim_end_matches(BLANK).to_string(),
        body.join("\n"),
    ))
}

/// The Writer command a call of `tool` with `input` runs, when `tool` is the backend's shell (its
/// table's `shell` role) and its command line is a bare `writer <command>` call ([`classify`]).
/// The one tagging point of every backend.
pub fn tag(
    tools: &ToolTable,
    tool: &str,
    input: &serde_json::Value,
    launcher: Option<&Path>,
) -> Option<WriterShellCall> {
    if !tools.is_shell(tool) {
        return None;
    }
    // the command line is the first of the table's primary keys that holds one, as everywhere
    let (key, command) = tools.primary_keys(tool).iter().find_map(|k| {
        input
            .get(k.as_str())
            .and_then(serde_json::Value::as_str)
            .map(|v| (k.as_str(), v))
    })?;
    // an input the table does not call inert changes how the line runs (in the background, outside
    // the sandbox, in another folder, which picks another vault): the call is not the command alone
    let known = |k: &str| k == key || tools.inert_keys(tool).iter().any(|i| i == k);
    if !input.as_object()?.keys().all(|k| known(k)) {
        return None;
    }
    classify(command, launcher)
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
    // whitespace the shell does not split on: the words would not be the ones it runs
    if head
        .chars()
        .any(|c| c.is_whitespace() && !BLANK.contains(&c))
    {
        return None;
    }
    let head = head.trim_matches(BLANK);
    // a terminator the scanner reads as ending a segment: the call is not alone on its line
    if head.ends_with(['&', ';', '|']) {
        return None;
    }
    let mut segments = bash_rules::scan(head)?;
    // one command, nothing the shell expands, and no word it rewrites (an escape, a `~`, zsh's
    // `^` or `==`): the words the row shows are the words that run (`Segment::rewritten`)
    if segments.len() != 1 || !segments[0].live.is_empty() || segments[0].rewritten {
        return None;
    }
    let words = std::mem::take(&mut segments[0].words);
    let program = words.first()?;
    if program != "writer" && launcher.is_none_or(|l| Path::new(program) != l) {
        return None;
    }
    let inv = args::parse(&words[1..]).ok()?;
    if inv.help || inv.copy || !inv.positional.is_empty() {
        return None;
    }
    let spec = registry::find(&inv.command)?;
    // what the command takes: no parameter or flag it does not declare (`validate` checks names
    // and flag values; a missing required parameter is the command's own error, the call stays
    // a Writer call and its row shows that error)
    args::validate(&inv, spec).ok()?;
    let is_stdin = |key: &str| spec.params.iter().any(|p| p.name == key && p.stdin);
    let mut input = BTreeMap::new();
    let mut streamed = Vec::new();
    let mut body = body;
    for (key, value) in inv.params {
        if value == "-" {
            // only the command's standard-input parameter reads the one heredoc
            if !is_stdin(&key) {
                return None;
            }
            streamed.push(key.clone());
            input.insert(key, body.take()?);
        } else {
            input.insert(key, value);
        }
    }
    // a heredoc no parameter read is input the command never sees
    if body.is_some() {
        return None;
    }
    for flag in inv.flags {
        input.insert(flag, "true".into());
    }
    Some(WriterShellCall {
        command: inv.command,
        input,
        streamed,
        vault: inv.vault,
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

    /// The checks the CLI makes are the recogniser's: a parameter or flag the command does not
    /// take is no Writer call (the row would show arguments the command refuses).
    #[test]
    fn an_unknown_parameter_or_flag_is_a_plain_shell_call() {
        assert!(one("writer search query=x").is_some());
        assert!(one("writer search query=x nosuch=1").is_none());
        assert!(one("writer search query=x nosuchflag").is_none());
        assert!(one("writer search query=x case").is_some());
    }

    /// The one heredoc is the standard-input parameter's (`tool_route::shell_form`): `-` for
    /// another parameter, two of them, or a heredoc no parameter reads is no Writer call.
    #[test]
    fn only_the_standard_input_parameter_reads_the_heredoc() {
        assert!(one("writer run_python code=- <<'EOF'\nx\nEOF").is_some());
        // `dependencies` is not the standard-input parameter
        assert!(one("writer run_python code=- dependencies=- <<'EOF'\nx\nEOF").is_none());
        assert!(one("writer run_python dependencies=- <<'EOF'\nx\nEOF").is_none());
        // a heredoc nothing reads
        assert!(one("writer run_python code=print <<'EOF'\nx\nEOF").is_none());
        // `-` with no heredoc reads the shell's own standard input: not what the row can show
        assert!(one("writer run_python code=-").is_none());
    }

    /// zsh rewrites more than bash: a `~` inside a word, an unquoted `^` (its glob) and `==` after
    /// a key (`=cmd`, a program's path). Such a word is no bare call; quoted, it is text.
    #[test]
    fn a_word_zsh_rewrites_is_a_plain_shell_call() {
        for text in [
            "writer read path=a~b",
            "writer search query=a^b",
            "writer search query==ls",
        ] {
            assert!(one(text).is_none(), "{text}");
        }
        for text in [
            "writer read path='a~b'",
            "writer search query='a^b'",
            "writer search query='=ls'",
            "writer search query=a=b",
        ] {
            assert!(one(text).is_some(), "{text}");
        }
    }

    /// A backslash outside quotes is an escape the shell undoes: no Writer call; inside quotes it
    /// is the value's own text (the grammar's `\n`).
    #[test]
    fn a_backslash_escape_outside_quotes_is_a_plain_shell_call() {
        assert!(one(r"writer search query=a\ b").is_none());
        assert!(one(r"writer search query=\$HOME").is_none());
        assert!(one(r#"writer search query="a\nb""#).is_some());
    }

    /// Bash expands a `~` that starts a word, or follows a word's first `=` or a `:`, to the home
    /// folder (`path=~/x` too): the row would show `~/x` while the command got another path, so
    /// such a call is a plain shell call. A quoted `~`, or one inside a word, stays a `~`.
    #[test]
    fn an_unquoted_tilde_the_shell_expands_is_a_plain_shell_call() {
        // the one scanner reads the quotes: an escaped quote inside double quotes does not hide
        // the `~` after it
        assert!(one(r#"writer search query="a\"b" path=~/x"#).is_none());
        assert!(one(r#"writer search query="a\"b" path=x"#).is_some());
        for text in [
            "writer read path=~/x",
            "writer read path=~",
            "writer read path=a:~/x",
            "writer search query=x ~",
            "~/bin/writer search query=x",
        ] {
            assert!(one(text).is_none(), "{text}");
        }
        for text in [
            "writer read path='~/x'",
            "writer read path=\"~/x\"",
            "writer read path='a:~/x'",
        ] {
            assert!(one(text).is_some(), "{text}");
        }
    }

    /// The recogniser is the inverse of what Writer tells the agent to type: every command's shell
    /// forms (`tool_route::shell_form`), filled with sample values, read back as that command with
    /// those values (a standard-input parameter as its heredoc).
    #[test]
    fn every_shell_form_reads_back_as_its_command() {
        const VALUE: &str = "a value";
        const BODY: &str = "line one\nline \"two\" && $(not run)";
        let mut checked = 0;
        for spec in registry::commands().filter(|c| crate::cli::mcp::is_tool(c)) {
            for form in super::super::tool_route::shell_form(spec) {
                let stdin = spec
                    .params
                    .iter()
                    .find(|p| p.stdin && form.contains(&format!(" {}=- ", p.name)));
                let mut line = form.replace(" <<'EOF' … EOF", " <<'EOF'");
                line = line.replace("=…", &format!("='{VALUE}'"));
                if stdin.is_some() {
                    line.push_str(&format!("\n{BODY}\nEOF"));
                }
                let call = one(&line).unwrap_or_else(|| panic!("{line}"));
                assert_eq!(call.command, spec.name, "{line}");
                for (key, value) in &call.input {
                    let want = if Some(key.as_str()) == stdin.map(|p| p.name) {
                        BODY
                    } else {
                        VALUE
                    };
                    assert_eq!(value, want, "{line}: {key}");
                }
                assert_eq!(
                    call.streamed,
                    stdin.map(|p| vec![p.name.to_string()]).unwrap_or_default(),
                    "{line}"
                );
                checked += 1;
            }
        }
        assert!(checked > 30, "{checked}");
    }

    /// The shell splits words on space and tab only: a no-break space or a carriage return is part
    /// of a word to it (`writer<NBSP>search` is another program), so such a line is no bare call.
    #[test]
    fn whitespace_the_shell_does_not_split_on_is_a_plain_shell_call() {
        assert!(one("writer search query=x").is_some());
        assert!(one("writer\u{a0}search query=x").is_none());
        assert!(one("writer search\u{a0}query=x").is_none());
        assert!(one("writer search query=x\r").is_none());
        assert!(one("\u{a0}writer search query=x").is_none());
        assert!(one("writer\tsearch query=x").is_some());
        // before the heredoc operator too: the blank the operator follows is a space or a tab
        assert!(one("writer run_python code=- <<'EOF'\nx\nEOF").is_some());
        assert!(one("writer run_python code=-\t<<'EOF'\nx\nEOF").is_some());
        assert!(one("writer run_python code=-\u{a0}<<'EOF'\nx\nEOF").is_none());
        assert!(one("writer run_python code=- \u{a0}<<'EOF'\nx\nEOF").is_none());
    }

    /// The delimiter line is the tag exactly, as the shell reads it: one with a blank around it
    /// does not end the heredoc there.
    #[test]
    fn the_heredoc_ends_only_on_the_exact_tag_line() {
        assert!(one("writer run_python code=- <<'EOF'\nx\nEOF").is_some());
        assert!(one("writer run_python code=- <<'EOF'\nx\n EOF").is_none());
        assert!(one("writer run_python code=- <<'EOF'\nx\nEOF ").is_none());
    }

    /// `vault=` chooses the vault the command runs in: the call carries it, for the row to show.
    #[test]
    fn the_vault_a_call_names_is_carried() {
        assert_eq!(
            one("writer vault=Work search query=x")
                .unwrap()
                .vault
                .as_deref(),
            Some("Work")
        );
        assert_eq!(one("writer search query=x").unwrap().vault, None);
        // an empty `vault=` is the CLI's usage error: no call, so a tagged vault is never empty
        assert!(one("writer vault= search query=x").is_none());
    }

    /// A shell input beside the command that the table does not call inert changes how the line
    /// runs (in the background, outside the sandbox, in another folder): no Writer call then.
    #[test]
    fn a_shell_input_beyond_the_inert_keys_is_a_plain_shell_call() {
        let tools = ToolTable::parse(
            r#"{"tools":[{"name":"sh","kind":"execute","role":"shell",
                          "args":{"primary":["command"],"inert":["description","timeout"]}}]}"#,
        )
        .unwrap();
        let call = |input: serde_json::Value| tag(&tools, "sh", &input, None);
        let line = "writer search query=x";
        assert!(call(serde_json::json!({"command": line})).is_some());
        assert!(
            call(serde_json::json!({"command": line, "description": "d", "timeout": 5})).is_some()
        );
        assert!(call(serde_json::json!({"command": line, "run_in_background": true})).is_none());
        assert!(
            call(serde_json::json!({"command": line, "dangerouslyDisableSandbox": true})).is_none()
        );
        assert!(call(serde_json::json!({"command": line, "workdir": "/other"})).is_none());
        // a key is the command's only when it is the table's primary key, not when its value
        // happens to be the same text
        assert!(call(serde_json::json!({"command": line, "workdir": line})).is_none());
    }

    /// The tagging point asks only the backend's shell tool, by its table's role.
    #[test]
    fn only_the_shell_tool_is_tagged() {
        let tools = ToolTable::parse(
            r#"{"tools":[{"name":"sh","kind":"execute","role":"shell","args":{"primary":["command"]}},
                         {"name":"rd","kind":"read","args":{"primary":["command"]}}]}"#,
        )
        .unwrap();
        let input = serde_json::json!({"command": "writer search query=x"});
        assert_eq!(tag(&tools, "sh", &input, None).unwrap().command, "search");
        assert_eq!(tag(&tools, "rd", &input, None), None);
        assert_eq!(tag(&tools, "nope", &input, None), None);
    }
}
