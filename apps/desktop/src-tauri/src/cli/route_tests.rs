//! ADR 2026-12-02 in the CLI: who a call on behalf of an agent comes from (`AgentCall`), the
//! agent-only commands (`CommandSpec::agent_only`) refused outside a chat and served inside one,
//! `WRITER_CHAT`, and the `tool` command OpenCode's plugin calls.

use super::args::parse;
use super::*;

fn env(session: Option<AgentCall>) -> (Env, tempfile::TempDir, tempfile::TempDir) {
    let (data, vault) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let env = Env {
        app_data_dir: Some(data.path().to_path_buf()),
        clipboard: Box::new(SystemClipboard),
        utc_offset_minutes: 0,
        launcher: Box::new(crate::writer_cli::SystemLauncher),
        launch_wait: std::time::Duration::ZERO,
        read_stdin: || Ok(String::new()),
        mcp: std::sync::OnceLock::new(),
    };
    if let Some(s) = session {
        env.mcp.set(s).unwrap();
    }
    (env, data, vault)
}

fn run(env: &Env, vault: &std::path::Path, line: &[&str]) -> Outcome {
    let mut argv = vec![format!("vault={}", vault.display())];
    argv.extend(line.iter().map(|s| s.to_string()));
    execute_invocation(&parse(&argv).unwrap(), vault, env)
}

const CHAT: &str = "0b6f3c1e-2a4d-4f7a-9c1e-3d5b7a9c1e2f";

const KEY: &str = "k-0123456789abcdef";

fn vars<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
    move |k| {
        pairs
            .iter()
            .find(|(n, _)| *n == k)
            .map(|(_, v)| v.to_string())
    }
}

#[test]
fn the_call_of_a_process_is_its_chat_with_its_key_and_only_a_chat_id() {
    let c = AgentCall::from_vars(
        vars(&[("WRITER_CHAT", CHAT), ("WRITER_CHAT_KEY", KEY)]),
        None,
    );
    assert_eq!(
        (c.chat.as_deref(), c.key.as_deref()),
        (Some(CHAT), Some(KEY))
    );
    assert!(!c.native_chat_bound);
    // a chat id with no key is no chat; a key alone names none
    let no_key = AgentCall::from_vars(vars(&[("WRITER_CHAT", CHAT)]), None);
    assert_eq!(no_key.chat, None);
    let empty_key = AgentCall::from_vars(
        vars(&[("WRITER_CHAT", CHAT), ("WRITER_CHAT_KEY", "")]),
        None,
    );
    assert_eq!((empty_key.chat, empty_key.key), (None, None));
    for bad in ["", "a b", "x;y", "../c", "chat\n1"] {
        let c = AgentCall::from_vars(
            vars(&[("WRITER_CHAT", bad), ("WRITER_CHAT_KEY", KEY)]),
            None,
        );
        assert_eq!(c.chat, None, "{bad:?}");
    }
    // a plugin's call names its session, never a chat too
    let p = AgentCall::from_vars(
        vars(&[("WRITER_CHAT", CHAT), ("WRITER_CHAT_KEY", KEY)]),
        Some("ses_1".into()),
    );
    assert_eq!(
        (p.chat, p.session.as_deref(), p.key.as_deref()),
        (None, Some("ses_1"), Some(KEY))
    );
    // the native switch is a variable, not an argument of the server
    let n = AgentCall::from_vars(vars(&[("WRITER_MCP_NATIVE", "chat-bound")]), None);
    assert!(n.native_chat_bound);
    assert!(!AgentCall::from_vars(vars(&[("WRITER_MCP_NATIVE", "x")]), None).native_chat_bound);
}

#[test]
fn the_key_is_never_printed() {
    let c = AgentCall {
        key: Some(KEY.into()),
        ..AgentCall::default()
    };
    assert!(!format!("{c:?}").contains(KEY));
}

#[test]
fn an_agent_only_command_is_refused_from_a_plain_shell_and_served_from_a_chats() {
    let agent_only: Vec<&str> = registry::commands()
        .filter(|c| c.agent_only)
        .map(|c| c.name)
        .collect();
    assert!(agent_only.len() >= 5, "{agent_only:?}");
    for name in agent_only {
        let (plain, _d, v) = env(None);
        let out = run(&plain, v.path(), &[name]);
        assert_ne!(out.code, EXIT_OK, "{name}");
        assert!(out.stderr.contains("WRITER_CHAT"), "{name}: {}", out.stderr);
        // with the chat of a Writer shell it is past that check (whatever else the command says: its
        // feature, its gate, a missing argument or the app not running)
        let (shell, _d, v) = env(Some(AgentCall {
            chat: Some(CHAT.into()),
            key: Some(KEY.into()),
            ..AgentCall::default()
        }));
        let out = run(&shell, v.path(), &[name]);
        assert!(
            !out.stderr.contains("WRITER_CHAT"),
            "{name}: {}",
            out.stderr
        );
    }
}

#[test]
fn a_call_says_who_it_is_for_and_proves_it_without_naming_a_route() {
    let call = |session: Option<AgentCall>| {
        let (env, _d, v) = env(session);
        let ctx = Ctx::new(&env, v.path(), None);
        cmd_app::with_agent_call(&ctx, serde_json::Map::new())
    };
    assert!(call(None).is_empty(), "a plain shell names nothing");
    // a chat's process (the MCP server or the agent's shell): its chat and its key, nothing else
    let m = call(Some(AgentCall {
        chat: Some(CHAT.into()),
        key: Some(KEY.into()),
        ..AgentCall::default()
    }));
    assert_eq!((&m["chat"], &m["chat_key"]), (&CHAT.into(), &KEY.into()));
    assert_eq!(m.len(), 2, "no route flag a client could claim: {m:?}");
    // OpenCode's plugin: the backend's session and the server's key, no chat
    let p = call(Some(AgentCall {
        session: Some("ses_abc".into()),
        key: Some(KEY.into()),
        ..AgentCall::default()
    }));
    assert_eq!(
        (&p["session"], &p["chat_key"]),
        (&"ses_abc".into(), &KEY.into())
    );
    assert!(!p.contains_key("chat"));
}

#[test]
fn a_failed_agent_call_logs_the_command_and_the_exit_code_and_no_text() {
    let out = Outcome {
        code: EXIT_FAIL,
        stdout: String::new(),
        stderr: "writer: SECRET-NAME is not allowed: the reason the agent gave\n".into(),
    };
    for command in [
        "tool",
        "mcp",
        "skill_run",
        "ask_user_for_secret",
        "run_python_online",
        "run_python",
    ] {
        let line = failure_line(Some(command), &out);
        assert!(
            line.contains(command) && line.contains(&EXIT_FAIL.to_string()),
            "{line}"
        );
        assert!(
            !line.contains("SECRET-NAME") && !line.contains("reason"),
            "{command}: {line}"
        );
    }
    // a person's command still says what failed
    let line = failure_line(Some("search"), &out);
    assert!(line.contains("SECRET-NAME"), "{line}");
}

#[test]
fn the_tool_command_runs_only_the_plugins_tools_and_is_no_tool_itself() {
    let tool = registry::find("tool").expect("tool");
    assert!(!mcp::is_tool(tool), "never served by the MCP server");
    let (e, _d, v) = env(None);
    // not one of the plugin's tools: a read tool, an unknown name
    for name in ["search", "no_such_tool", "mcp"] {
        let out = run(
            &e,
            v.path(),
            &[
                "tool",
                &format!("name={name}"),
                "session=ses_1",
                "call=call-1",
                "arguments={}",
            ],
        );
        assert_ne!(out.code, EXIT_OK, "{name}");
        assert!(
            out.stderr.contains("not a tool of the agent's plugin"),
            "{name}: {}",
            out.stderr
        );
    }
    // arguments are one JSON object
    let (e, _d, v) = env(None);
    let out = run(
        &e,
        v.path(),
        &[
            "tool",
            "name=skill_run",
            "session=ses_1",
            "call=call-1",
            "arguments=[1]",
        ],
    );
    assert_eq!(out.code, EXIT_USAGE, "{}", out.stderr);
}

/// A call with no session cannot be tied to a chat: refused here, and the app has no "the chat
/// whose turn is running" to fall back to either.
#[test]
fn the_tool_command_needs_a_session() {
    let (e, _d, v) = env(None);
    let missing = run(&e, v.path(), &["tool", "name=skill_run", "arguments={}"]);
    assert_eq!(missing.code, EXIT_USAGE, "{}", missing.stderr);
    assert!(missing.stderr.contains("session"), "{}", missing.stderr);
    // and a call with no call id (a shell has none to give): refused the same way
    let (e, _d, v) = env(None);
    let no_call = run(
        &e,
        v.path(),
        &["tool", "name=skill_run", "session=ses_1", "arguments={}"],
    );
    assert_eq!(no_call.code, EXIT_USAGE, "{}", no_call.stderr);
    assert!(no_call.stderr.contains("call"), "{}", no_call.stderr);
    let (e, _d, v) = env(None);
    let empty = run(
        &e,
        v.path(),
        &[
            "tool",
            "name=skill_run",
            "session=",
            "call=call-1",
            "arguments={}",
        ],
    );
    assert_ne!(empty.code, EXIT_OK);
    assert!(empty.stderr.contains("session"), "{}", empty.stderr);
}

#[test]
fn a_server_for_a_backend_with_plugin_tools_leaves_the_chat_bound_ones_out() {
    let (plain, d, _v) = env(None);
    let native = Env {
        app_data_dir: Some(d.path().to_path_buf()),
        clipboard: Box::new(SystemClipboard),
        utc_offset_minutes: 0,
        launcher: Box::new(crate::writer_cli::SystemLauncher),
        launch_wait: std::time::Duration::ZERO,
        read_stdin: || Ok(String::new()),
        mcp: std::sync::OnceLock::new(),
    };
    native
        .mcp
        .set(AgentCall {
            native_chat_bound: true,
            ..AgentCall::default()
        })
        .unwrap();
    let names =
        |e: &Env| -> Vec<&'static str> { mcp::tool_specs(e).iter().map(|c| c.name).collect() };
    let (all, served) = (names(&plain), names(&native));
    for c in registry::commands().filter(|c| c.chat_bound()) {
        assert!(!served.contains(&c.name), "{} is the plugin's", c.name);
    }
    assert!(all.contains(&"skill_run") && !served.contains(&"skill_run"));
    assert!(served.contains(&"search"), "the rest stay");
}
