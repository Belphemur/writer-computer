//! `writer shell_gate` / `writer codemode_gate`: the shell gate's decision for one command (or
//! one codemode script), as JSON, for a backend plugin
//! that cannot link Rust (OpenCode's `tool.execute.before`; ADR 2026-12-02, addendum 2026-12-03).
//! The decision is `agent::shell_gate::decide`, the one both backends use; this reads the same
//! facts the app does (`agent::gate_source`) from the disk and the global settings, so the plugin
//! only copies the answer. In a child of a headless host those facts are the host's, as it published
//! them (`settings_snapshot`), under the policy of the host's chats: the same answer the host gives
//! when the backend asks it about the command. Not a tool of the agent (`mcp::EXCLUDED`), and it writes nothing.

use super::args::Args;
use super::registry::CommandSpec;
use super::{CliError, Ctx};
use crate::agent::gate_source::DiskGateSource;
use crate::agent::session::SessionOrigin;
use crate::agent::shell_gate::{is_gated_pattern, GateSource, OriginGateSource, ShellGate};
use crate::settings_snapshot::HostFacts;
use crate::spawn_identity::SpawnIdentity;
use std::sync::Arc;

pub fn run(ctx: &Ctx, args: &Args, _: &CommandSpec) -> Result<String, CliError> {
    let command = args.require("command")?;
    Ok(gate(ctx, args)?.decide(command).to_json())
}

/// `writer codemode_gate`: the same gate's deterministic literal rewrites for a codemode
/// script (`code=-` on stdin), as JSON for the plugin's `execute.before` hook: allow as
/// written, or rewrite with the rewritten script; every inner shell call is judged at runtime.
pub fn codemode_run(ctx: &Ctx, args: &Args, _: &CommandSpec) -> Result<String, CliError> {
    let code = args.require("code")?;
    Ok(gate(ctx, args)?.codemode_decide(code).to_json())
}

fn gate(ctx: &Ctx, args: &Args) -> Result<ShellGate, CliError> {
    let root = ctx.root()?.canonicalize()?;
    // where the command starts: the backend's session directory, so a relative path reads as the
    // shell will read it; never guessed (a relative or odd one is an error, the plugin denies)
    let cwd = match args.get("cwd") {
        None => root.clone(),
        Some(c) => {
            let path = std::path::Path::new(c);
            if !path.is_absolute() || c.contains('\0') {
                return Err(CliError::Usage("cwd must be an absolute directory".into()));
            }
            path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
        }
    };
    let data_dir = ctx.env.data_dir().ok();
    // Python is rewritten only while a Writer tool replaces it: the features' denied commands
    // name it, read the way `writer mcp` reads them
    let guidance = data_dir
        .as_deref()
        .filter(|_| !ctx.env.cut_off())
        .map(|dir| crate::features::agent_guidance(dir, &super::mcp::mcp_finder(ctx.env)))
        .unwrap_or_default();
    let python = guidance.shell_denied.iter().any(|c| is_gated_pattern(c));
    let source: Arc<dyn GateSource> = match crate::settings_snapshot::host() {
        None => Arc::new(DiskGateSource {
            data_dir,
            host_identity: None,
            protect_data_dir: false,
        }),
        Some(host) => {
            let HostFacts { data_dir, own_user } = host.map_err(CliError::Fail)?;
            let identity = own_user.then(|| SpawnIdentity::for_host_data_dir(&data_dir));
            Arc::new(OriginGateSource {
                inner: Arc::new(DiskGateSource::of_the_host(identity, data_dir)),
                // every chat of a host has the one policy, whoever writes in it
                origin: SessionOrigin::HostGateway,
            })
        }
    };
    Ok(
        ShellGate::new(source, root, cwd, python, guidance.shell_patterns())
            .without_skill_run(ctx.env.cut_off()),
    )
}

#[cfg(test)]
mod tests {
    use super::super::{execute, Env};
    use serde_json::Value;

    /// A vault with one skill, and an app data folder: the decision comes from the same rules the
    /// Claude hook uses, as the JSON OpenCode's plugin copies.
    fn decide(command: &str) -> Value {
        decide_in(command, None)
    }

    /// The decision for a command started in `cwd` (a path under the vault), the vault root when `None`.
    fn decide_in(command: &str, cwd: Option<&str>) -> Value {
        let vault = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let skill = vault.path().join(".agents/skills/x");
        std::fs::create_dir_all(skill.join("scripts")).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            "---\nname: x\ndescription: Does x.\n---\nRun it.\n",
        )
        .unwrap();
        std::fs::write(skill.join("scripts/run.py"), "print(1)\n").unwrap();
        let mut env = Env::system();
        env.app_data_dir = Some(data.path().to_path_buf());
        let root = vault.path().canonicalize().unwrap();
        let argv = vec![
            format!("vault={}", root.display()),
            "shell_gate".to_string(),
            format!("command={command}"),
        ];
        let cwd = cwd.map(|c| format!("cwd={}", root.join(c).display()));
        let argv: Vec<String> = argv.into_iter().chain(cwd).collect();
        let out = execute(&argv, &root, &env);
        assert_eq!(out.code, 0, "{}", out.stderr);
        serde_json::from_str(&out.stdout).unwrap()
    }

    /// An agent with no `skill_run` is not sent to it: a skill's script is a command like any other.
    #[test]
    fn without_the_skill_tool_a_script_is_not_sent_to_it() {
        use super::{DiskGateSource, ShellGate};
        let vault = tempfile::tempdir().unwrap();
        let skill = vault.path().join(".agents/skills/x");
        std::fs::create_dir_all(skill.join("scripts")).unwrap();
        let text = "---\nname: x\ndescription: Does x.\n---\nRun it.\n";
        std::fs::write(skill.join("SKILL.md"), text).unwrap();
        std::fs::write(skill.join("scripts/run.py"), "print(1)\n").unwrap();
        let root = vault.path().canonicalize().unwrap();
        for gone in [false, true] {
            let source = DiskGateSource {
                data_dir: None,
                host_identity: None,
                protect_data_dir: false,
            };
            let gate = ShellGate::new(
                std::sync::Arc::new(source),
                root.clone(),
                root.clone(),
                false,
                Vec::new(),
            );
            let answer = gate
                .without_skill_run(gone)
                .decide("python3 .agents/skills/x/scripts/run.py")
                .to_json();
            assert_eq!(answer.contains("skill_run"), !gone, "{answer}");
        }
    }

    /// OpenCode's plugin passes the session directory: a relative script is the skill's script
    /// from inside the skill, and not from the vault root.
    #[test]
    fn the_decision_follows_the_directory_the_command_starts_in() {
        let command = "python3 scripts/run.py";
        // from the vault root it is some file of the vault: Python's rule
        let d = decide_in(command, None);
        assert!(d["command"]
            .as_str()
            .unwrap()
            .starts_with("writer run_python"));
        // from inside the skill it is the skill's script: the skill's rule
        let d = decide_in(command, Some(".agents/skills/x"));
        assert_eq!(d["kind"], "rewrite");
        assert!(d["command"].as_str().unwrap().contains("skill_run skill=x"));
        // a relative directory is refused, never guessed
        let vault = tempfile::tempdir().unwrap();
        let root = vault.path().canonicalize().unwrap();
        let out = execute(
            &[
                format!("vault={}", root.display()),
                "shell_gate".into(),
                "command=ls".into(),
                "cwd=relative/dir".into(),
            ],
            &root,
            &Env::system(),
        );
        assert_ne!(out.code, 0);
    }

    #[test]
    fn the_plugin_gets_the_one_decision_as_json() {
        // a skill's script: the rewrite (the same text as the vectors)
        let d = decide("python3 .agents/skills/x/scripts/run.py go");
        assert_eq!(d["kind"], "rewrite");
        assert_eq!(
            d["command"],
            "writer skill_run skill=x script=scripts/run.py args='[\"go\"]'"
        );
        assert!(d["note"]
            .as_str()
            .unwrap()
            .starts_with("Ran x's scripts/run.py"));
        // a skill's script that is not Python: the refusal, with the tool to use
        let d = decide("bash .agents/skills/x/scripts/run.sh");
        assert_eq!(d["kind"], "deny");
        assert_eq!(d["redirect"], "skill_run");
        // read-only is allowed, anything else asks
        assert_eq!(decide("ls")["kind"], "allow");
        assert_eq!(decide("rm a.md")["kind"], "ask");
        // the keychain tools are denied whatever the backend
        assert_eq!(
            decide("security find-generic-password -s Writer -w")["kind"],
            "deny"
        );
    }

    /// `writer codemode_gate`: rewrite-only for a codemode script. Literal Python is rewritten
    /// before the script runs; a denied literal, a dynamic Python command and a dynamic curl
    /// command come back as allow with the script enough to reach the runtime shell gate.
    #[test]
    fn codemode_gate_rewrites_literals_and_never_refuses() {
        let vault = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let mut env = Env::system();
        env.app_data_dir = Some(data.path().to_path_buf());
        let root = vault.path().canonicalize().unwrap();
        let codemode = |code: &str| -> Value {
            let out = execute(
                &[
                    format!("vault={}", root.display()),
                    "codemode_gate".into(),
                    format!("code={code}"),
                ],
                &root,
                &env,
            );
            assert_eq!(out.code, 0, "{}", out.stderr);
            serde_json::from_str(&out.stdout).unwrap()
        };
        let d = codemode(
            "const r = await tools.shell({command: \"python3 -c 'print(1)'\"}); return r;",
        );
        assert_eq!(d["kind"], "rewrite");
        assert!(d["code"].as_str().unwrap().contains("writer run_python"));
        assert!(d.get("reason").is_none());
        for code in [
            "await tools.shell({command: 'pip install requests'})",
            "const c = 'python3 -c x'; await tools.shell({command: c})",
            "const ip = '1.2.3.4'; await tools.shell({command: `curl -s --resolve komga.dogehub.cloud:443:${ip} https://x`})",
        ] {
            let d = codemode(code);
            assert_eq!(d["kind"], "allow", "{code}: {d}");
            assert!(d.get("reason").is_none());
        }
    }
}
