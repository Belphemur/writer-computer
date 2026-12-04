//! Which route Writer's tools take in a Claude chat (ADR 2026-12-02 "Deliver Writer's tools as each
//! backend's own plugin, with MCP as one route"). Tauri-free and pure.
//!
//! MCP is the route while Writer's server is connected. When Claude's `system/init` says it is
//! not (an allowlist or denylist that leaves `writer` out, a crash, a missing launcher, a
//! timeout: any status but connected), the route is the `writer` command in the agent's shell,
//! which carries the chat in `WRITER_CHAT`. Two texts follow: the quiet line the person reads, and
//! the note the agent reads, generated from the command registry (no tool is named here).
//!
//! The stderr line "MCP server blocked by enterprise policy" only picks the wording
//! ([`Reason`]); it never turns the route on alone (its text changes between Claude versions).

use super::events::{McpServerStatus, McpState};
use crate::cli::mcp::{self, SERVER_NAME};
use crate::cli::registry::CommandSpec;
use crate::cli::Env;

/// Why Writer's server is not connected, as far as Claude's stderr said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// A managed policy keeps it out (the stderr line, naming Writer's server).
    Policy,
    /// Anything else: it failed to start, crashed, timed out.
    Failed,
}

impl Reason {
    /// The words of both texts.
    pub fn words(self) -> &'static str {
        match self {
            Reason::Policy => "blocked by your organization's policy",
            Reason::Failed => "failed to start",
        }
    }
}

/// What a list of server statuses says about Writer's server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Settled {
    /// Connected: MCP is the route.
    Mcp,
    /// Not connected (failed, needs auth, disconnected, disabled, or dropped from a COMPLETE list):
    /// the shell command is the route.
    Shell,
    /// Not known yet: `pending` (a server that is still connecting, which `init` often reports
    /// for a slow start), or no entry in a list that is not the whole of what the process has.
    /// Nothing changes and nobody is told: a later status settles it.
    Undecided,
}

/// What `servers` say about Writer's server. `complete` is true for `init` (the list is every
/// server of the process, so an absent entry is one Claude dropped) and false for a re-check that
/// lists what the harness's own config holds, where Writer's argv server is never listed.
pub fn settle(servers: &[McpServerStatus], complete: bool) -> Settled {
    match servers.iter().find(|s| s.name == SERVER_NAME) {
        Some(s) if s.status == McpState::Connected => Settled::Mcp,
        Some(s) if s.status == McpState::Pending => Settled::Undecided,
        Some(_) => Settled::Shell,
        None if complete => Settled::Shell,
        None => Settled::Undecided,
    }
}

/// How long a Writer server that is still connecting is given: Claude's own startup limit
/// (`MCP_TIMEOUT`, milliseconds) or its default of 30 seconds. Past it with no tool call or
/// status from MCP, Writer's own evidence says the server is not coming.
pub fn startup_grace(mcp_timeout_ms: Option<&str>) -> std::time::Duration {
    let ms = mcp_timeout_ms
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|ms| *ms > 0)
        .unwrap_or(30_000);
    std::time::Duration::from_millis(ms)
}

/// Is `tool` one of Writer's own MCP tools in this backend's naming? A call of one is proof the
/// server is connected, whatever `init` said.
pub fn is_writer_server_tool(tools: &super::tool_table::ToolTable, tool: &str) -> bool {
    tools.mcp.as_ref().is_some_and(|m| {
        tool.starts_with(&m.prefix_for(&super::mcp_wiring::server_key(SERVER_NAME)))
    })
}

/// The one quiet line in the chat when the shell is the route.
pub fn notice(reason: Reason) -> String {
    format!(
        "Writer's tools run through the `writer` command in this chat ({}).",
        reason.words()
    )
}

/// One tool as the shell takes it: `writer name key=…`, a verbatim parameter (a script) as `key=-`
/// with a heredoc. From the registry's own parameters, never written by hand.
fn shell_form(spec: &CommandSpec) -> Vec<String> {
    let required: Vec<&str> = spec
        .params
        .iter()
        .filter(|p| p.required)
        .map(|p| p.name)
        .collect();
    if spec.shell_forms.is_empty() {
        return vec![render_form(spec, &required)];
    }
    spec.shell_forms
        .iter()
        .map(|group| render_form(spec, group))
        .collect()
}

/// `writer <tool>` and each named parameter of the spec: `key=…`, or `key=- <<'EOF' … EOF` for one
/// that is read from stdin. A name the spec does not declare is skipped here and fails
/// `every_shell_form_names_declared_parameters`.
fn render_form(spec: &CommandSpec, names: &[&str]) -> String {
    let mut line = format!("writer {}", spec.name);
    for p in names
        .iter()
        .filter_map(|n| spec.params.iter().find(|p| p.name == *n))
    {
        if p.stdin {
            line.push_str(&format!(" {}=- <<'EOF' … EOF", p.name));
        } else {
            line.push_str(&format!(" {}=…", p.name));
        }
    }
    line
}

/// The tools that matter without the server, as shell commands: the ones that only an agent can
/// call (they need the chat) and the ones that take a program to run (`code=`); every other tool
/// is `writer <tool> key=value` the same way (`writer help` lists them).
fn needs_the_note(spec: &CommandSpec) -> bool {
    spec.chat_bound() || spec.params.iter().any(|p| p.required && p.stdin)
}

/// The shell forms of the tools in force now: the same list and gates the server answers
/// `tools/list` with. Reads feature switches and settings, so call it off any lock.
pub fn shell_forms(env: &Env) -> Vec<String> {
    mcp::tool_specs(env)
        .into_iter()
        .filter(|s| needs_the_note(s))
        .flat_map(shell_form)
        .collect()
}

/// The note the agent reads (the next turn's message carries it; the system prompt is fixed at
/// spawn, before `init` says anything).
pub fn note(reason: Reason, forms: &[String], hint: &str) -> String {
    let list: Vec<String> = forms.iter().map(|f| format!("`{f}`")).collect();
    let examples = if list.is_empty() {
        String::new()
    } else {
        format!(": {}", list.join(", "))
    };
    // what the features on add about their own tools (`Guidance::shell_route`)
    let hint = if hint.is_empty() {
        String::new()
    } else {
        format!(" {hint}")
    };
    format!(
        "Writer's tools are not available as tools in this session ({}). Use the same commands in the shell{examples}. Every other tool is `writer <tool> key=value`; `writer help` lists them.{hint}",
        reason.words()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(name: &str, state: McpState) -> McpServerStatus {
        McpServerStatus {
            name: name.into(),
            status: state,
        }
    }

    #[test]
    fn the_startup_grace_is_claudes_own_limit_or_its_default() {
        use std::time::Duration;
        assert_eq!(startup_grace(None), Duration::from_secs(30));
        assert_eq!(startup_grace(Some("5000")), Duration::from_secs(5));
        for bad in ["", "soon", "0", "-4"] {
            assert_eq!(startup_grace(Some(bad)), Duration::from_secs(30), "{bad}");
        }
    }

    #[test]
    fn a_tool_of_writers_server_is_told_by_the_backends_own_prefix() {
        let claude = crate::agent::backend::claude().tools();
        assert!(is_writer_server_tool(claude, "mcp__writer__search"));
        assert!(!is_writer_server_tool(claude, "mcp__notes__search"));
        assert!(!is_writer_server_tool(claude, "Bash"));
    }

    #[test]
    fn only_a_connected_writer_server_keeps_mcp_the_route_and_pending_is_undecided() {
        assert_eq!(
            settle(&[status("writer", McpState::Connected)], true),
            Settled::Mcp
        );
        // still connecting: undecided, whatever else is in the list
        assert_eq!(
            settle(&[status("writer", McpState::Pending)], true),
            Settled::Undecided
        );
        for state in [
            McpState::Failed,
            McpState::NeedsAuth,
            McpState::Disconnected,
            McpState::Disabled,
            McpState::Unknown,
        ] {
            assert_eq!(
                settle(&[status("writer", state)], true),
                Settled::Shell,
                "{state:?}"
            );
        }
        // a missing entry of the whole list is dropped (shell); of a partial list it says nothing
        assert_eq!(settle(&[], true), Settled::Shell);
        assert_eq!(settle(&[], false), Settled::Undecided);
        assert_eq!(
            settle(&[status("notes", McpState::Connected)], true),
            Settled::Shell
        );
        assert_eq!(
            settle(&[status("notes", McpState::Connected)], false),
            Settled::Undecided
        );
    }

    /// The two recorded real `system/init` lines (claude 2.1.333, a fresh HOME, synthetic data, no
    /// login; scrubbed) as the mapper reads them: the status of `writer` is what turns the shell
    /// route on, and `claude-init-writer-*.json` is the same line the turn fixtures start with.
    #[test]
    fn a_recorded_real_init_decides_the_route() {
        use super::super::claude_stream::ClaudeStreamMapper;
        fn servers_of(turn: &str) -> Vec<McpServerStatus> {
            let mut m = ClaudeStreamMapper::new();
            let first = turn.lines().next().unwrap();
            m.map_line(first)
                .events
                .into_iter()
                .find_map(|e| match e {
                    crate::agent::events::AgentEvent::SessionStarted { mcp_servers, .. } => {
                        Some(mcp_servers)
                    }
                    _ => None,
                })
                .expect("an init gives SessionStarted")
        }
        let connected = include_str!("fixtures/writer-connected-turn.jsonl");
        let failed = include_str!("fixtures/writer-failed-turn.jsonl");
        assert_eq!(settle(&servers_of(connected), true), Settled::Mcp);
        assert_eq!(settle(&servers_of(failed), true), Settled::Shell);
        for (pretty, turn) in [
            (
                include_str!("fixtures/claude-init-writer-connected.json"),
                connected,
            ),
            (
                include_str!("fixtures/claude-init-writer-failed.json"),
                failed,
            ),
        ] {
            let a: serde_json::Value = serde_json::from_str(pretty).unwrap();
            let b: serde_json::Value = serde_json::from_str(turn.lines().next().unwrap()).unwrap();
            assert_eq!(a, b);
        }
    }

    #[test]
    fn the_shell_forms_come_from_the_registry_parameters() {
        let run = crate::cli::registry::find("run_python").expect("run_python");
        assert_eq!(shell_form(run), ["writer run_python code=- <<'EOF' … EOF"]);
        // one secret or several: both forms come from the spec's own data
        let ask = crate::cli::registry::find("ask_user_for_secret").expect("ask_user_for_secret");
        assert_eq!(
            shell_form(ask),
            [
                "writer ask_user_for_secret name=… reason=…",
                "writer ask_user_for_secret secrets=- <<'EOF' … EOF"
            ]
        );
        let list = crate::cli::registry::find("list_secrets").expect("list_secrets");
        assert_eq!(shell_form(list), ["writer list_secrets"]);
        // the note the agent reads carries both forms of the ask tool
        let n = note(Reason::Policy, &shell_form(ask), "");
        assert!(
            n.contains("`writer ask_user_for_secret name=… reason=…`"),
            "{n}"
        );
        assert!(
            n.contains("`writer ask_user_for_secret secrets=- <<'EOF' … EOF`"),
            "{n}"
        );
        // a tool whose heredoc parameter is optional is not shown with it
        let update = crate::cli::registry::find("skill_update").expect("skill_update");
        assert!(
            !shell_form(update)[0].contains("=-"),
            "{:?}",
            shell_form(update)
        );
    }

    /// A written group can only name what the command declares, so a renamed parameter cannot leave
    /// a stale form in the note the agent reads.
    #[test]
    fn every_shell_form_names_declared_parameters() {
        let mut groups = 0;
        for spec in crate::cli::registry::commands() {
            for group in spec.shell_forms {
                groups += 1;
                for name in *group {
                    assert!(
                        spec.params.iter().any(|p| p.name == *name),
                        "{}: {name} is not a declared parameter",
                        spec.name
                    );
                }
            }
        }
        assert!(groups >= 2, "ask_user_for_secret declares its two forms");
    }

    #[test]
    fn the_note_says_why_and_names_the_shell_forms_and_the_notice_is_one_line() {
        let forms = vec!["writer list_secrets".to_string()];
        let n = note(Reason::Policy, &forms, "");
        assert!(n.contains("not available as tools"));
        assert!(n.contains("blocked by your organization's policy"));
        assert!(n.contains("`writer list_secrets`"));
        assert!(note(Reason::Failed, &[], "").contains("failed to start"));
        // a feature's hint is appended as given, and nothing is added without one
        assert!(note(Reason::Policy, &forms, "Use the tool.").ends_with(" Use the tool."));
        assert!(!n.ends_with(' ') && !n.contains("skill"));
        let line = notice(Reason::Failed);
        assert!(
            !line.contains('\n')
                && line.contains("`writer` command")
                && line.contains("failed to start")
        );
    }

    /// At most one parameter of a command goes on standard input, so no shell form has two
    /// heredocs; the skills' forms come out as the registry declares them.
    #[test]
    fn no_shell_form_takes_two_parameters_on_standard_input() {
        for spec in crate::cli::registry::commands() {
            assert!(
                spec.params.iter().filter(|p| p.stdin).count() <= 1,
                "{}",
                spec.name
            );
        }
        let forms = shell_forms(&Env::system());
        assert!(
            forms.iter().all(|f| f.matches("=-").count() <= 1),
            "{forms:?}"
        );
        let has = |f: &str| forms.iter().any(|x| x == f);
        assert!(has("writer skill_run skill=… script=…"), "{forms:?}");
        assert!(
            has("writer skill_create name=… description=… body=- <<'EOF' … EOF"),
            "{forms:?}"
        );
    }
}
