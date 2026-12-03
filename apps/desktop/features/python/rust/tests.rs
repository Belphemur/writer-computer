use super::*;
use crate::features::Manifest;
use std::collections::BTreeSet;

fn manifest() -> Manifest {
    serde_json::from_str(include_str!("../feature.json")).unwrap()
}

#[test]
fn the_manifest_names_exactly_what_the_feature_contributes() {
    let raw: serde_json::Value = serde_json::from_str(include_str!("../feature.json")).unwrap();
    let names = |key: &str| -> BTreeSet<String> {
        raw["rust"][key]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap().to_string())
            .collect()
    };
    let cli: BTreeSet<String> = cli::COMMANDS.iter().map(|c| c.name.to_string()).collect();
    assert_eq!(names("cliCommands"), cli);
    assert_eq!(
        names("ipcCommands"),
        ipc::COMMANDS.iter().map(|c| c.name.to_string()).collect()
    );
    assert_eq!(
        names("skills"),
        SKILLS.iter().map(|s| s.name.to_string()).collect()
    );
    assert!(cli::COMMANDS
        .iter()
        .all(|c| c.feature == Some("python") && c.group == "Python"));
    assert_eq!(manifest().id, "python");
}

/// One tool, a read: an offline run asks nothing (`ToolsAdapter::read_rules` lists every tool that
/// does not write), and the arguments that ask for the network are the registry's `asks_when`.
#[test]
fn the_one_tool_is_a_read_that_asks_by_its_network_arguments() {
    assert_eq!(
        cli::COMMANDS.iter().filter(|c| c.group == "Python").count(),
        3
    );
    assert!(cli::COMMANDS.iter().all(|c| !c.name.ends_with("_online")));
    let spec = cli::COMMANDS
        .iter()
        .find(|c| c.name == "run_python")
        .unwrap();
    assert!(!spec.writes && !spec.open_world && !spec.destructive);
    // the app approves a call that asks for the network, whatever the backend's mode
    assert!(spec.approves_in_app);
    assert_eq!(spec.asks_when, ["online", "secrets"]);
    assert_eq!(spec.secret_param, Some("secrets"));
    // every asking argument is one the tool takes, a flag or a parameter
    for a in spec.asks_when {
        assert!(
            spec.flags.iter().any(|(f, _)| f == a) || spec.params.iter().any(|p| p.name == *a),
            "{a}"
        );
    }
    assert_eq!(
        spec.flags.iter().map(|(f, _)| *f).collect::<Vec<_>>(),
        ["online"]
    );
    let required: Vec<_> = spec
        .params
        .iter()
        .filter(|p| p.required)
        .map(|p| p.name)
        .collect();
    assert_eq!(required, ["code"]);
    let all: Vec<_> = spec.params.iter().map(|p| p.name).collect();
    assert_eq!(all, ["code", "dependencies", "files", "timeout", "secrets"]);
    // plain strings (the MCP schema has no arrays); only the script is taken as written
    let verbatim: Vec<_> = spec
        .params
        .iter()
        .filter(|p| p.verbatim)
        .map(|p| p.name)
        .collect();
    assert_eq!(verbatim, ["code"]);
    // no gate: the tool is always listed, its description says what the network is
    assert!(spec.gate.is_none() && spec.note.is_some());
}

#[test]
fn the_settings_default_to_no_online_runs_and_an_automatic_tool() {
    let dir = tempfile::tempdir().unwrap();
    let s = cli::settings(dir.path());
    assert!(!s.network && s.binary.is_none());
    std::fs::write(
        dir.path().join("config"),
        "agent.python.network = true\nagent.python.binary = /opt/uv\n",
    )
    .unwrap();
    let s = cli::settings(dir.path());
    assert!(s.network);
    assert_eq!(s.binary.as_deref(), Some(std::path::Path::new("/opt/uv")));
}

#[test]
fn the_timeout_is_a_whole_number_of_seconds_in_range() {
    use std::time::Duration;
    let t = crate::pysandbox::parse_timeout;
    assert_eq!(t(None).unwrap(), Duration::from_secs(30));
    assert_eq!(t(Some(" 5 ")).unwrap(), Duration::from_secs(5));
    assert_eq!(t(Some("300")).unwrap(), Duration::from_secs(300));
    for bad in ["0", "301", "-1", "1.5", "soon", ""] {
        assert!(t(Some(bad)).is_err(), "{bad:?}");
    }
}

#[test]
fn the_skill_teaches_the_tool_without_naming_a_backend() {
    let text = SKILLS[0].files[0].content;
    assert!(text.starts_with("---\nname: writer-python\n"));
    for backend in ["claude", "opencode", "mcp__"] {
        assert!(!text.to_lowercase().contains(backend), "{backend}");
    }
}

/// ADR 2026-11-30 addendum 2026-12-03: the tool is listed with the network setting off and on, and
/// its description says which; the refusal of a call that asks for it is the one line.
#[test]
fn the_tool_is_always_listed_and_its_description_says_whether_the_network_is_available() {
    use crate::cli::{feature_off, mcp, Env};
    let spec = cli::COMMANDS
        .iter()
        .find(|c| c.name == "run_python")
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let env = Env {
        app_data_dir: Some(dir.path().to_path_buf()),
        ..Env::system()
    };
    let listed = |env: &Env| mcp::tool_specs(env).iter().any(|c| c.name == "run_python");
    // off by default: still listed and served
    assert!(feature_off(spec, &env).is_none() && listed(&env));
    let off = mcp::description(spec, &env);
    assert!(off.starts_with(spec.summary), "{off}");
    assert!(
        off.ends_with(NETWORK_OFF) || cfg!(target_os = "linux"),
        "{off}"
    );
    assert!(!off.contains("run_python_online"));
    std::fs::write(dir.path().join("config"), "agent.python.network = true\n").unwrap();
    assert!(feature_off(spec, &env).is_none() && listed(&env));
    let on = mcp::description(spec, &env);
    if crate::platform::Os::current() == crate::platform::Os::MacOs {
        assert!(on.contains("The network is available"), "{on}");
        assert!(!on.contains(NETWORK_OFF));
    } else {
        // Linux never has it, whatever the setting says
        assert!(on.contains("Linux"), "{on}");
    }
}

/// The exact line of a call that asks for the network while the setting is off.
const NETWORK_OFF: &str =
    "Network is off for Python: turn it on in Settings > Agent > Python, or run without online=true.";

mod guidance_tests {
    use super::super::guidance::{
        facts as settings_facts, guidance, Facts, ONLINE, RUN, SHELL_ONLINE, SHELL_PYTHON,
    };

    fn facts(available: bool, online: bool, shell_allowed: bool) -> Facts {
        Facts {
            available,
            online,
            shell_allowed,
        }
    }

    #[test]
    fn nothing_is_promised_while_the_tool_cannot_run() {
        for online in [false, true] {
            for allowed in [false, true] {
                assert_eq!(guidance(&facts(false, online, allowed)), None);
            }
        }
    }

    #[test]
    fn the_tool_is_named_and_the_python_commands_denied_by_default() {
        let g = guidance(&facts(true, false, false)).unwrap();
        assert_eq!(g.instructions, [RUN]);
        assert_eq!(g.shell_denied, SHELL_PYTHON);
        // curl and wget are not denied, nor named, while the network is not available
        assert!(!g.shell_denied.iter().any(|c| c == "curl" || c == "wget"));
        assert!(!g.text().unwrap().contains("online"));
    }

    #[test]
    fn curl_and_wget_join_only_while_the_network_is_available() {
        let g = guidance(&facts(true, true, false)).unwrap();
        assert_eq!(g.instructions, [RUN, ONLINE]);
        assert!(ONLINE.contains("`run_python`") && ONLINE.contains("online=true"));
        assert!(!g.text().unwrap().contains("run_python_online"));
        let all: Vec<&str> = SHELL_PYTHON.iter().chain(SHELL_ONLINE).copied().collect();
        assert_eq!(g.shell_denied, all);
    }

    #[test]
    fn allowed_keeps_the_instruction_and_drops_the_deny() {
        for online in [false, true] {
            let g = guidance(&facts(true, online, true)).unwrap();
            assert!(g.shell_denied.is_empty() && g.shell_patterns().is_empty());
            assert!(g.text().unwrap().contains("`run_python`"));
        }
    }

    /// The CLI route (`writer run_python ...`) is what the agent falls back to when Writer's MCP
    /// server is blocked (ADR 2026-12-01, addendum). Every denied command is one of the feature's
    /// own shell commands and none starts with the launcher's name, so no rule can match it.
    #[test]
    fn no_denied_command_is_the_writer_cli_route() {
        let launcher = crate::agent::cli_launcher::LAUNCHER_NAME;
        for online in [false, true] {
            let g = guidance(&facts(true, online, false)).unwrap();
            for c in &g.shell_denied {
                assert!(
                    SHELL_PYTHON.contains(&c.as_str()) || SHELL_ONLINE.contains(&c.as_str()),
                    "{c}"
                );
                assert_ne!(c.split_whitespace().next(), Some(launcher), "{c}");
            }
        }
    }

    /// The text names the commands it forbids: each denied program is in it (a command with a
    /// subcommand by its program), so the two lists cannot drift.
    #[test]
    fn the_text_names_every_denied_program() {
        let g = guidance(&facts(true, true, false)).unwrap();
        let text = g.text().unwrap();
        for c in &g.shell_denied {
            let program = c.split_whitespace().next().unwrap().trim_end_matches('3');
            assert!(text.contains(program), "{c}");
        }
    }

    /// The block reserves [`GUIDANCE_MAX_CHARS`] for every feature's guidance together: this is the
    /// feature's worst case (the tool with the network available), the only longer text.
    #[test]
    fn the_text_fits_the_blocks_guidance_reserve() {
        let n = guidance(&facts(true, true, false))
            .unwrap()
            .text()
            .unwrap()
            .chars()
            .count();
        assert!(
            n <= crate::agent::writer_prompt::PYTHON_GUIDANCE_CHARS,
            "{n}"
        );
    }

    #[test]
    fn the_shell_form_is_the_route_hints_not_the_instruction() {
        let g = guidance(&facts(true, true, false)).unwrap();
        assert!(
            !RUN.contains("writer run_python") && !g.text().unwrap().contains("writer run_python")
        );
        assert!(g.shell_route_text().contains("`writer run_python`"));
    }

    #[test]
    fn the_shell_setting_is_blocked_unless_it_says_allowed() {
        let schema = crate::config::settings_schema();
        let d = schema
            .iter()
            .find(|d| d.key == "agent.python.shell")
            .unwrap();
        assert_eq!(
            d.default,
            crate::config::ConfigValue::String("blocked".into())
        );
    }

    /// The settings decide the rest of the facts: online follows `agent.python.network` (and the
    /// OS), the shell follows `agent.python.shell`; the same file read twice gives the same facts.
    #[test]
    fn the_facts_follow_the_settings() {
        use crate::platform::Os;
        let dir = tempfile::tempdir().unwrap();
        let blocked = settings_facts(dir.path(), Os::MacOs, true);
        assert!(blocked.available && !blocked.online && !blocked.shell_allowed);
        std::fs::write(
            dir.path().join("config"),
            "agent.python.shell = allowed\nagent.python.network = true\n",
        )
        .unwrap();
        let on = settings_facts(dir.path(), Os::MacOs, true);
        assert!(on.online && on.shell_allowed);
        // online is never served on Linux, whatever the setting says
        assert!(!settings_facts(dir.path(), Os::Linux, true).online);
        assert!(!settings_facts(dir.path(), Os::MacOs, false).available);
        // allowed drops the deny and keeps the text
        let g = guidance(&on).unwrap();
        assert!(g.shell_denied.is_empty() && g.text().is_some());
    }
}

// ---------------------------------------------------------------------------------------------
// Secrets (ADR 2026-12-02)

mod secrets {
    use super::*;
    use crate::cli::{execute_invocation, AgentCall, Env};
    use crate::ipc::{BoxFuture, Call, ChatHandle, ErrorCode, Host, IpcError, RunApproval};
    use crate::plugin_secrets::PluginSecrets;
    use crate::pysandbox::testkit::{fake_engine, Keychain};
    use crate::pysandbox::Engine;
    use serde_json::{json, Map, Value};
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    const SENTINEL: &str = "sentinel-Zq93-VALUE";
    /// The key the fake chat gives its processes (the socket compares it in constant time).
    const TEST_KEY: &str = "test-chat-key-0123456789";

    /// `(name, reason, hint, exists)` of each card a chat was asked to open.
    type Asked = (String, String, Option<String>, bool);
    /// `(names, digest, input)` of each online call that asked for approval.
    type Run = (Vec<String>, String, Value);

    struct FakeChat {
        root: PathBuf,
        asked: Mutex<Vec<Asked>>,
        runs: Mutex<Vec<Run>>,
        /// What Writer's own approval answers (a ticket, or "Always allow" for the project).
        approved: Mutex<bool>,
    }

    impl ChatHandle for FakeChat {
        fn id(&self) -> String {
            "chat-1".into()
        }
        fn project(&self) -> PathBuf {
            self.root.join("P")
        }
        fn root(&self) -> PathBuf {
            self.root.clone()
        }
        fn route_of_key(&self, key: &str) -> Option<crate::ipc::ToolRoute> {
            (key == TEST_KEY).then_some(crate::ipc::ToolRoute::Agent)
        }
        fn backend_pid(&self) -> Option<u32> {
            Some(crate::ipc::peer::testkit::BACKEND_PID)
        }
        fn approve_run(&self, run: &RunApproval) -> Result<bool, String> {
            self.runs.lock().unwrap().push((
                run.names.to_vec(),
                run.digest.to_string(),
                run.input.clone(),
            ));
            Ok(*self.approved.lock().unwrap())
        }
        fn ask_secret(
            &self,
            name: &str,
            reason: &str,
            hint: Option<&str>,
            exists: bool,
        ) -> Result<String, String> {
            self.asked.lock().unwrap().push((
                name.into(),
                reason.into(),
                hint.map(String::from),
                exists,
            ));
            Ok("req".into())
        }
        fn count_secret_prompt(&self) -> Result<(), String> {
            Ok(())
        }
    }

    struct FakeHost {
        _dir: tempfile::TempDir,
        vault: PathBuf,
        store: PluginSecrets,
        chat: Arc<FakeChat>,
        known_chat: &'static str,
        engine: Arc<Engine>,
        /// The Python feature's owning scope: it owns an in-app run's processes.
        scope: crate::features::scope::FeatureScope,
        /// What features contribute to the agent's points: empty unless a test provides.
        points: crate::features::points::Points,
    }

    impl Host for FakeHost {
        fn app_version(&self) -> String {
            "test".into()
        }
        fn open_vaults(&self) -> Vec<PathBuf> {
            vec![self.vault.clone()]
        }
        fn feature_live(&self, _: &str) -> bool {
            true
        }
        fn command_panicked(&self, _: Option<&'static str>) {}
        fn open_vault_window<'a>(
            &'a self,
            _: &'a Path,
            _: bool,
        ) -> BoxFuture<'a, Result<(), IpcError>> {
            Box::pin(async { Ok(()) })
        }
        fn ask_window<'a>(
            &'a self,
            _: &'a Path,
            _: &'a str,
            _: Value,
        ) -> BoxFuture<'a, Result<Value, IpcError>> {
            Box::pin(async { Err(IpcError::new(ErrorCode::Internal, "no window")) })
        }
        fn secrets(&self) -> Option<&PluginSecrets> {
            Some(&self.store)
        }
        fn data_dir(&self) -> Option<PathBuf> {
            Some(self.engine.data_dir.clone())
        }
        fn python_engine(&self) -> Option<Arc<Engine>> {
            Some(Arc::clone(&self.engine))
        }
        fn python_spawner(&self) -> Option<crate::features::scope::Spawner> {
            Some(self.scope.spawner())
        }
        fn points(&self) -> Option<crate::features::points::Points> {
            Some(self.points.clone())
        }
        fn chat(&self, id: &str) -> Option<Arc<dyn ChatHandle>> {
            (id == self.known_chat).then(|| Arc::clone(&self.chat) as Arc<dyn ChatHandle>)
        }
    }

    fn host_over(kc: &Keychain, network: bool) -> Arc<FakeHost> {
        let dir = tempfile::tempdir().unwrap();
        let vault = dir.path().join("vault");
        std::fs::create_dir_all(&vault).unwrap();
        let vault = vault.canonicalize().unwrap();
        let store = PluginSecrets::new(Box::new(kc.clone()));
        store.user_set("JIRA_TOKEN", SENTINEL).unwrap();
        store
            .set_access("JIRA_TOKEN", &crate::pysandbox::secrets::CONSUMER, true)
            .unwrap();
        store.user_set("UNGRANTED_KEY", "another-87654321").unwrap();
        store.set("plugin-key", "plugin-value-1").unwrap();
        let engine = fake_engine(dir.path(), network);
        Arc::new(FakeHost {
            vault: vault.clone(),
            store,
            chat: Arc::new(FakeChat {
                root: vault,
                asked: Mutex::default(),
                runs: Mutex::default(),
                approved: Mutex::new(false),
            }),
            known_chat: "chat-1",
            engine,
            scope: crate::features::scope::FeatureScope::new("python", None),
            points: Default::default(),
            _dir: dir,
        })
    }

    fn host() -> (Arc<FakeHost>, Keychain) {
        let kc = Keychain::default();
        (host_over(&kc, true), kc)
    }

    fn call_in(
        h: &Arc<FakeHost>,
        cmd: &'static crate::ipc::IpcCommand,
        vault: &Path,
        args: Value,
    ) -> Result<Value, IpcError> {
        let mut args: Map<String, Value> = args.as_object().unwrap().clone();
        // the key of the chat's own process, unless the test sends another
        args.entry(crate::ipc::CHAT_KEY_ARG)
            .or_insert(json!(TEST_KEY));
        let host: Arc<dyn Host> = h.clone();
        let c = Call {
            host,
            vault: Some(crate::ipc::registry::Vault {
                root: vault.to_path_buf(),
                open: true,
            }),
            args,
            command: cmd,
            peer: crate::ipc::peer::testkit::agent_peer(),
        };
        tauri::async_runtime::block_on((cmd.run)(c))
    }

    fn call(h: &Arc<FakeHost>, name: &str, args: Value) -> Result<Value, IpcError> {
        let cmd = ipc::COMMANDS.iter().find(|c| c.name == name).unwrap();
        call_in(h, cmd, &h.vault.clone(), args)
    }

    /// A call that names the secret, as the CLI sends it.
    fn run_args(code: &str) -> Value {
        json!({"code": code, "secrets": "JIRA_TOKEN", "chat": "chat-1"})
    }

    /// ADR 2026-11-30 addendum 2026-12-03: an online run that names no secret is the app's to approve
    /// too: it asks the chat's card with no name, waits, and runs once approved.
    #[test]
    fn an_online_run_without_secrets_is_asked_in_the_app_and_runs_once_approved() {
        let (h, _) = host();
        let args = json!({"code": "echo hi", "chat": "chat-1"});
        let e = call(&h, ipc::RUN_ONLINE, args.clone()).unwrap_err();
        assert_eq!(e.message, crate::pysandbox::secrets::WAITING);
        {
            let runs = h.chat.runs.lock().unwrap();
            assert_eq!(runs.len(), 1);
            assert!(runs[0].0.is_empty(), "no secret named");
        }
        *h.chat.approved.lock().unwrap() = true;
        let out = call(&h, ipc::RUN_ONLINE, args).unwrap();
        assert_eq!(out["ok"], true, "{out}");
        assert!(out["text"].as_str().unwrap().contains("hi"));
    }

    #[test]
    fn a_run_in_the_app_returns_the_scrubbed_report_and_nothing_else() {
        let (h, _) = host();
        *h.chat.approved.lock().unwrap() = true;
        let out = call(
            &h,
            ipc::RUN_ONLINE,
            run_args("echo \"token=$JIRA_TOKEN\"; echo \"err $JIRA_TOKEN\" >&2"),
        )
        .unwrap();
        // the response fields are pinned: a report, no value, no other field
        let keys: Vec<&str> = out
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, ["ok", "text"]);
        assert_eq!(out["ok"], true);
        let text = out["text"].as_str().unwrap();
        assert!(
            text.contains("token=[JIRA_TOKEN]") && text.contains("err [JIRA_TOKEN]"),
            "{text}"
        );
        assert!(!out.to_string().contains(SENTINEL));
    }

    /// The fail-closed rule: without Writer's own approval of this exact call nothing runs and no
    /// value is read, whatever the backend's permission mode was (the host never sees a mode).
    #[test]
    fn without_the_apps_approval_nothing_runs_and_the_card_shows_what_the_app_observed() {
        let (h, _) = host();
        std::fs::write(h.vault.join("a.csv"), "1,2\n").unwrap();
        let marker = h.vault.join("ran");
        let code = format!("touch {}", marker.display());
        let mut args = run_args(&code);
        args["files"] = json!("a.csv");
        args["dependencies"] = json!("");
        let e = call(&h, ipc::RUN_ONLINE, args.clone()).unwrap_err();
        assert_eq!(e.message, crate::pysandbox::secrets::WAITING);
        assert!(e.message.contains("call again with the same arguments"));
        assert!(!marker.exists(), "the script did not run");
        // what the card shows is what the app staged, in the tool's own shape
        let runs = h.chat.runs.lock().unwrap();
        assert_eq!(runs.len(), 1);
        let (names, digest, input) = &runs[0];
        assert_eq!(names.as_slice(), ["JIRA_TOKEN"]);
        assert_eq!(input["code"], code.as_str());
        assert_eq!(input["files"], "a.csv");
        assert_eq!(input["secrets"], "JIRA_TOKEN");
        assert!(!digest.is_empty());
        drop(runs);
        // the digest is the app's: a client cannot send one, and a changed file changes it
        let mut forged = args.clone();
        forged["digest"] = json!("d1");
        assert_eq!(
            call(&h, ipc::RUN_ONLINE, forged).unwrap_err().code,
            ErrorCode::InvalidArgs
        );
        std::fs::write(h.vault.join("a.csv"), "1,3\n").unwrap();
        call(&h, ipc::RUN_ONLINE, args).unwrap_err();
        let runs = h.chat.runs.lock().unwrap();
        assert_ne!(runs[0].1, runs[1].1);
    }

    #[test]
    fn names_the_agent_may_not_use_are_refused_before_any_approval_and_without_a_value() {
        let (h, _) = host();
        *h.chat.approved.lock().unwrap() = true;
        for names in [
            "UNGRANTED_KEY",
            "MISSING_KEY",
            "JIRA_TOKEN\nUNGRANTED_KEY",
            "plugin-key",
        ] {
            let e = call(
                &h,
                ipc::RUN_ONLINE,
                json!({"code": "echo hi", "secrets": names, "chat": "chat-1"}),
            )
            .unwrap_err();
            assert_eq!(e.code, ErrorCode::InvalidArgs, "{names}");
            assert!(!e.to_string().contains(SENTINEL) && !e.to_string().contains("another-8765"));
        }
        assert!(
            h.chat.runs.lock().unwrap().is_empty(),
            "no approval was asked for"
        );
        let e = call(
            &h,
            ipc::RUN_ONLINE,
            json!({"code": "x", "secrets": "JIRA_TOKEN\nMISSING_KEY", "chat": "chat-1"}),
        )
        .unwrap_err();
        assert!(e.message.contains("MISSING_KEY"), "{e}");
    }

    /// The rules are checked again when the value is read: a value changed to a short one since it
    /// was granted is refused.
    #[test]
    fn a_value_that_no_longer_meets_the_rules_is_refused_at_read_time() {
        let (h, _) = host();
        *h.chat.approved.lock().unwrap() = true;
        h.store.user_set("JIRA_TOKEN", "short").unwrap();
        let e = call(&h, ipc::RUN_ONLINE, run_args("echo hi")).unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidArgs);
        assert!(
            e.message.contains("JIRA_TOKEN") && !e.message.contains("short"),
            "{e}"
        );
        assert!(h.chat.runs.lock().unwrap().is_empty());
    }

    /// There is no routing by the running turn: a call that names no chat, or whose key is not the
    /// chat's, is refused with no value and no card, whatever else it says.
    #[test]
    fn a_call_without_its_chats_key_or_naming_no_chat_is_refused() {
        let (h, _) = host();
        *h.chat.approved.lock().unwrap() = true;
        let no_chat = json!({"code": "echo hi", "secrets": "JIRA_TOKEN"});
        let e = call(&h, ipc::RUN_ONLINE, no_chat).unwrap_err();
        assert_eq!(e.code, ErrorCode::NotFound);
        let ask = json!({"name": "NEW_KEY", "reason": "r"});
        assert!(call(&h, ipc::ASK, ask).is_err());
        // the right chat with a key that is not its own
        for args in [
            json!({"chat": "chat-1", "name": "NEW_KEY", "reason": "r", "chat_key": "guess"}),
            json!({"chat": "chat-1", "name": "NEW_KEY", "reason": "r", "chat_key": ""}),
        ] {
            assert_eq!(
                call(&h, ipc::ASK, args).unwrap_err().code,
                ErrorCode::NotFound
            );
        }
        assert!(h.chat.asked.lock().unwrap().is_empty(), "nothing opened");
        assert!(h.chat.runs.lock().unwrap().is_empty());
        let ok = json!({"chat": "chat-1", "name": "NEW_KEY", "reason": "r"});
        call(&h, ipc::ASK, ok).unwrap();
        assert_eq!(h.chat.asked.lock().unwrap().len(), 1);
    }

    /// A chat of another vault is refused before any approval is looked at, whether it was named
    /// or routed.
    #[test]
    fn a_chat_of_another_vault_is_refused_before_any_approval() {
        let (h, _) = host();
        *h.chat.approved.lock().unwrap() = true;
        let other = tempfile::tempdir().unwrap();
        let other = other.path().canonicalize().unwrap();
        let cmd = ipc::COMMANDS
            .iter()
            .find(|c| c.name == ipc::RUN_ONLINE)
            .unwrap();
        let e = call_in(&h, cmd, &other, run_args("echo hi")).unwrap_err();
        assert_eq!(e.code, ErrorCode::NotFound);
        assert!(h.chat.runs.lock().unwrap().is_empty());
        let ask = ipc::COMMANDS.iter().find(|c| c.name == ipc::ASK).unwrap();
        let e = call_in(
            &h,
            ask,
            &other,
            json!({"chat": "chat-1", "name": "NEW_KEY", "reason": "r"}),
        )
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::NotFound);
        assert!(h.chat.asked.lock().unwrap().is_empty());
    }

    #[test]
    fn an_unreadable_keychain_refuses_and_nothing_else_is_tried() {
        let kc = Keychain::default();
        let h = host_over(&kc, true);
        *h.chat.approved.lock().unwrap() = true;
        // a new process: the store has not read the document yet, and now cannot
        let fresh = Arc::new(FakeHost {
            store: PluginSecrets::new(Box::new(kc.clone())),
            chat: Arc::clone(&h.chat),
            known_chat: "chat-1",
            engine: Arc::clone(&h.engine),
            scope: crate::features::scope::FeatureScope::new("python", None),
            vault: h.vault.clone(),
            points: Default::default(),
            _dir: tempfile::tempdir().unwrap(),
        });
        *kc.fail.lock() = Some("keychain locked".into());
        let marker = fresh.vault.join("ran");
        let e = call(
            &fresh,
            ipc::RUN_ONLINE,
            run_args(&format!("touch {}", marker.display())),
        )
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::Unavailable);
        assert!(
            e.message.contains("keychain") && !e.message.contains("locked"),
            "{e}"
        );
        assert!(!marker.exists());
        assert!(call(&fresh, ipc::LIST, json!({"chat": "chat-1"})).is_err());
    }

    #[test]
    fn online_runs_are_refused_while_the_setting_is_off() {
        let kc = Keychain::default();
        let h = host_over(&kc, false);
        *h.chat.approved.lock().unwrap() = true;
        let e = call(&h, ipc::RUN_ONLINE, run_args("echo hi")).unwrap_err();
        assert_eq!(e.message, NETWORK_OFF);
        assert!(h.chat.runs.lock().unwrap().is_empty());
    }

    #[test]
    fn list_secrets_gives_names_never_a_value() {
        let (h, _) = host();
        let out = call(&h, ipc::LIST, json!({"chat": "chat-1"})).unwrap();
        assert_eq!(out, json!({"secrets": [{"name": "JIRA_TOKEN"}]}));
        assert!(!out.to_string().contains(SENTINEL));
        // a chat that is gone, a session that is unknown (a named session is a named chat) and a
        // call that names nothing are all refused: the names are never listed to a guess
        for args in [
            json!({"chat": "gone"}),
            json!({"session": "ses_unknown"}),
            json!({}),
        ] {
            assert_eq!(
                call(&h, ipc::LIST, args.clone()).unwrap_err().code,
                ErrorCode::NotFound,
                "{args}"
            );
        }
    }

    /// ADR 2026-12-02, addendum 3, point 7: a secret a card granted for one project is refused in
    /// another, in the list and in a run, until Settings widens it. Also ADR 2026-12-02, addendum
    /// D7: the grant and the value are checked before the chat's approval is asked (here it answers
    /// yes to everything, as a standing "Allow for this chat" does), so an allowance never covers
    /// a secret that is no longer granted to the agent for the project.
    #[test]
    fn a_secret_granted_for_another_project_is_not_listed_and_a_run_refuses_it() {
        let (h, _) = host();
        *h.chat.approved.lock().unwrap() = true;
        let agent = &crate::pysandbox::secrets::CONSUMER;
        // saved from a card in a project that is not this chat's
        h.store
            .user_save_granted("JIRA_TOKEN", SENTINEL, agent, Some("/elsewhere/Q"))
            .unwrap();
        let out = call(&h, ipc::LIST, json!({"chat": "chat-1"})).unwrap();
        assert_eq!(out, json!({"secrets": []}));
        let e = call(&h, ipc::RUN_ONLINE, run_args("echo hi")).unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidArgs);
        assert!(
            e.message.contains("JIRA_TOKEN") && e.message.contains("for this project"),
            "{e}"
        );
        assert!(!e.to_string().contains(SENTINEL));
        assert!(
            h.chat.runs.lock().unwrap().is_empty(),
            "refused before any approval"
        );
        // this chat's project is added by its own card: the run goes
        h.store
            .grant_existing(
                "JIRA_TOKEN",
                agent,
                Some(&h.chat.project().to_string_lossy()),
            )
            .unwrap();
        let out = call(&h, ipc::RUN_ONLINE, run_args("echo hi")).unwrap();
        assert_eq!(out["ok"], true);
        // and Settings' "all projects" covers every other one
        h.store
            .user_save_granted("JIRA_TOKEN", SENTINEL, agent, Some("/elsewhere/Q"))
            .unwrap();
        h.store.widen_agent("JIRA_TOKEN").unwrap();
        assert_eq!(
            call(&h, ipc::LIST, json!({"chat": "chat-1"})).unwrap(),
            json!({"secrets": [{"name": "JIRA_TOKEN"}]})
        );
    }

    /// ADR 2026-12-02, addendum 3, point 3: the agent's reason and hint reach the card as plain
    /// text: control, zero-width and bidirectional-override characters are dropped, and the length
    /// is capped.
    #[test]
    fn a_requests_reason_and_hint_lose_invisible_characters_and_are_capped() {
        let (h, _) = host();
        let reason = format!(
            "open https://a\u{202E}moc.evil\u{200B}.test\u{0007} now{}",
            "x".repeat(600)
        );
        call(
            &h,
            ipc::ASK,
            json!({"chat": "chat-1", "name": "JIRA_TOKEN", "reason": reason, "hint": "go\u{2066}here\u{FEFF}"}),
        )
        .unwrap();
        let asked = h.chat.asked.lock().unwrap();
        let (_, reason, hint, _) = &asked[0];
        assert!(
            reason.starts_with("open https://amoc.evil.test now"),
            "{reason}"
        );
        assert_eq!(reason.chars().count(), 400);
        assert_eq!(hint.as_deref(), Some("gohere"));
        for c in ['\u{202E}', '\u{200B}', '\u{0007}', '\u{2066}', '\u{FEFF}'] {
            assert!(!reason.contains(c) && !hint.as_deref().unwrap().contains(c));
        }
    }

    #[test]
    fn a_request_opens_a_card_in_that_chat_only_and_carries_no_value() {
        let (h, _) = host();
        let args = json!({"chat": "chat-1", "name": "JIRA_TOKEN", "reason": "to update the sprint", "hint": "Account settings"});
        call(&h, ipc::ASK, args).unwrap();
        assert_eq!(
            h.chat.asked.lock().unwrap().as_slice(),
            [(
                "JIRA_TOKEN".to_string(),
                "to update the sprint".to_string(),
                Some("Account settings".to_string()),
                true
            )],
            "the name exists: the card offers to grant or replace"
        );
        // a gone chat is refused and opens nothing; with no chat the routing decides (refused here)
        let e = call(
            &h,
            ipc::ASK,
            json!({"chat": "chat-2", "name": "NEW_KEY", "reason": "r"}),
        )
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::NotFound);
        assert!(call(&h, ipc::ASK, json!({"name": "NEW_KEY", "reason": "r"})).is_err());
        // a badly shaped name or an empty reason is refused
        for bad in [
            json!({"chat": "chat-1", "name": "jira", "reason": "r"}),
            json!({"chat": "chat-1", "name": "NEW_KEY", "reason": "  "}),
        ] {
            assert_eq!(
                call(&h, ipc::ASK, bad).unwrap_err().code,
                ErrorCode::InvalidArgs
            );
        }
        assert_eq!(h.chat.asked.lock().unwrap().len(), 1);
        // the stored value is nowhere in the request's trail
        assert!(!format!("{:?}", h.chat.asked.lock().unwrap()).contains(SENTINEL));
    }

    /// A run with a lot of output answers under the socket's line limit, with both ends kept and a
    /// marker, and no value in it (the answer is built after scrubbing).
    #[test]
    fn a_run_with_a_lot_of_output_answers_under_the_line_limit() {
        let (h, _) = host();
        *h.chat.approved.lock().unwrap() = true;
        // 70 KiB on each stream, the value straddling the half-way byte of stdout
        let code = "yes x | head -c 32758; printf '%s' \"$JIRA_TOKEN\"; yes x | head -c 40000; \
                    yes y | head -c 70000 >&2";
        let out = call(&h, ipc::RUN_ONLINE, run_args(code)).unwrap();
        assert_eq!(out["ok"], true);
        let line = out.to_string();
        assert!(
            line.len() < crate::ipc::protocol::MAX_MESSAGE_BYTES,
            "{}",
            line.len()
        );
        let text = out["text"].as_str().unwrap();
        assert!(text.contains("bytes cut"), "a visible marker");
        assert!(text.starts_with("exit 0"), "the head is kept");
        assert!(!line.contains(SENTINEL) && !line.contains("sentinel-"));
        // a text full of characters JSON escapes still fits
        let escapes = ipc::answer(true, &"\n".repeat(200_000));
        assert!(escapes.to_string().len() < crate::ipc::protocol::MAX_MESSAGE_BYTES);
    }

    /// Stopping the Python feature kills a run's process group: nothing is left running and the
    /// call returns.
    #[test]
    fn stopping_the_feature_scope_kills_the_runs_process_group() {
        let (h, _) = host();
        *h.chat.approved.lock().unwrap() = true;
        let pid_file = h.vault.join("pid");
        let code = format!("sleep 120 &\necho $! > {}\nwait", pid_file.display());
        let mut args = run_args(&code);
        args["timeout"] = json!("120");
        let runner = {
            let h = Arc::clone(&h);
            std::thread::spawn(move || call(&h, ipc::RUN_ONLINE, args))
        };
        let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !pid_file.exists() && std::time::Instant::now() < end {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
        let pid: i32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let t = std::time::Instant::now();
        h.scope.shutdown(std::time::Duration::from_secs(5));
        let _ = runner.join().unwrap();
        assert!(
            t.elapsed() < std::time::Duration::from_secs(30),
            "the call returned"
        );
        std::thread::sleep(std::time::Duration::from_millis(300));
        // SAFETY: signal 0 only asks whether the process exists
        assert_ne!(
            unsafe { libc::kill(pid, 0) },
            0,
            "the run's child survived the scope"
        );
    }

    /// Commands the sweep below may give up on (none: each answers, with an error at worst).
    const MAY_TIME_OUT: &[&str] = &[];

    /// The rule behind the whole design: NO command of the socket returns a secret value to its
    /// caller. Every command of the registry (core and every feature's) is called with a granted,
    /// approved sentinel in the store and a spread of arguments that name it every way a call
    /// could, and neither an answer nor an error may contain it.
    #[test]
    fn no_ipc_command_ever_returns_a_secret_value() {
        let (h, _) = host();
        *h.chat.approved.lock().unwrap() = true;
        let registry = crate::ipc::Registry::new(crate::features::ipc_commands());
        let names = registry.names();
        assert!(
            names.contains(&ipc::RUN_ONLINE),
            "the python commands are in the registry"
        );
        assert!(
            !names.contains(&"python:secrets"),
            "the command that handed values out is gone"
        );
        let shapes = [
            json!({}),
            json!({"chat": "chat-1"}),
            run_args("echo $JIRA_TOKEN; printenv"),
            json!({"names": "JIRA_TOKEN", "secrets": "JIRA_TOKEN", "digest": "d", "chat": "chat-1"}),
            json!({"name": "JIRA_TOKEN", "id": "JIRA_TOKEN", "key": "JIRA_TOKEN", "secret": "JIRA_TOKEN", "reason": "r"}),
            json!({"path": "JIRA_TOKEN", "query": "JIRA_TOKEN", "text": "JIRA_TOKEN", "topic": "JIRA_TOKEN"}),
        ];
        let timeout = std::time::Duration::from_secs(10);
        for name in names {
            let cmd = registry.find(name).unwrap();
            for shape in &shapes {
                let host: Arc<dyn Host> = h.clone();
                let c = Call {
                    host,
                    vault: Some(crate::ipc::registry::Vault {
                        root: h.vault.clone(),
                        open: true,
                    }),
                    args: shape.as_object().unwrap().clone(),
                    command: cmd,
                    peer: crate::ipc::peer::testkit::agent_peer(),
                };
                let answer = tauri::async_runtime::block_on(async {
                    tokio::time::timeout(timeout, (cmd.run)(c)).await
                });
                let text = match answer {
                    Ok(Ok(v)) => v.to_string(),
                    Ok(Err(e)) => e.to_string(),
                    // a command that never answers proves nothing: only the listed ones may
                    Err(_) if MAY_TIME_OUT.contains(&name) => continue,
                    Err(_) => panic!("{name} did not answer for {shape}"),
                };
                assert!(
                    !text.contains(SENTINEL) && !text.contains("another-87654321"),
                    "{name} returned a value for {shape}"
                );
            }
        }
    }

    // -- a call that is a skill's script (ADR 2026-12-02, addendum 2026-12-03) --------------------

    /// What a probe of the point was asked: the code, the files and the secret names.
    type SkillAsks = Arc<Mutex<Vec<(String, Vec<String>, Vec<String>)>>>;

    /// A probe on the point: answers every call, and records what it was asked.
    fn probe(h: &Arc<FakeHost>, ok: bool) -> SkillAsks {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = asked.clone();
        h.points
            .provide_raw(&crate::agent::api::SKILL_SCRIPT, "probe", move |ask| {
                seen.lock().unwrap().push((
                    ask.code.clone(),
                    ask.files.clone(),
                    ask.secrets.clone(),
                ));
                Some(crate::agent::api::SkillScriptAnswer {
                    ok,
                    text: format!("answered {}", ask.code),
                })
            });
        asked
    }

    /// With nothing on the point (Skills off, or a call that is no skill's), a look answers "not
    /// found" and runs nothing, and a run is the run it always was.
    #[test]
    fn with_no_answer_a_look_finds_nothing_and_a_run_goes_on_as_asked() {
        let (h, _) = host();
        let look = json!({"code": "echo hi", "chat": "chat-1", "skills_only": true});
        assert_eq!(
            call(&h, ipc::RUN_ONLINE, look).unwrap(),
            json!({"found": false})
        );
        assert!(h.chat.runs.lock().unwrap().is_empty(), "no card, no run");
        // the run asks the chat's card as it did: the point changed nothing
        let e = call(
            &h,
            ipc::RUN_ONLINE,
            json!({"code": "echo hi", "chat": "chat-1"}),
        )
        .unwrap_err();
        assert_eq!(e.message, crate::pysandbox::secrets::WAITING);
        assert_eq!(h.chat.runs.lock().unwrap().len(), 1);
    }

    /// An answer of the point is the result of the call, for a look and for a run, whatever it
    /// names; nothing of Python's own runs or asks.
    #[test]
    fn an_answer_of_the_point_is_the_result_and_the_call_runs_nothing_else() {
        let (h, _) = host();
        let asked = probe(&h, true);
        let args =
            json!({"code": "echo hi", "files": "a.txt", "secrets": "JIRA_TOKEN", "chat": "chat-1"});
        let run = call(&h, ipc::RUN_ONLINE, args.clone()).unwrap();
        assert_eq!(
            run,
            json!({"found": true, "ok": true, "text": "answered echo hi"})
        );
        let mut look = args;
        look["skills_only"] = json!(true);
        assert_eq!(call(&h, ipc::RUN_ONLINE, look).unwrap(), run);
        assert!(
            h.chat.runs.lock().unwrap().is_empty(),
            "no card of Python's"
        );
        // it was asked the call's own text, files and secret names
        let asked = asked.lock().unwrap();
        assert_eq!(asked.len(), 2);
        assert_eq!(
            asked[0],
            (
                "echo hi".into(),
                vec!["a.txt".into()],
                vec!["JIRA_TOKEN".into()]
            )
        );
    }

    #[test]
    fn a_refusal_of_the_point_is_a_failed_result() {
        let (h, _) = host();
        probe(&h, false);
        let out = call(
            &h,
            ipc::RUN_ONLINE,
            json!({"code": "x", "chat": "chat-1", "skills_only": true}),
        )
        .unwrap();
        assert_eq!(out["ok"], json!(false));
        assert_eq!(out["found"], json!(true));
    }

    /// The question is asked after the chat is proven (a stale chat is refused first), so a call
    /// that is not the chat's reaches nobody.
    #[test]
    fn a_look_of_a_chat_that_is_not_live_is_refused_before_the_point_is_asked() {
        let (h, _) = host();
        let asked = probe(&h, true);
        let e = call(
            &h,
            ipc::RUN_ONLINE,
            json!({"code": "x", "chat": "chat-9", "skills_only": true}),
        )
        .unwrap_err();
        assert_ne!(e.message, "");
        assert!(asked.lock().unwrap().is_empty());
    }

    /// What the `writer` process takes from the app's answer to a look: only a found script is a
    /// result; anything else runs the call as asked.
    #[test]
    fn the_cli_takes_a_result_only_from_a_found_answer() {
        assert_eq!(
            cli::found_of(&json!({"found": true, "ok": false, "text": "no"})),
            Some((false, "no".to_string()))
        );
        assert_eq!(
            cli::found_of(&json!({"found": true, "ok": true, "text": "yes"})),
            Some((true, "yes".to_string()))
        );
        for other in [
            json!({"found": false}),
            json!({"ok": true, "text": "a run"}),
            json!({"found": "yes", "ok": true}),
        ] {
            assert_eq!(cli::found_of(&other), None, "{other}");
        }
    }

    /// The whole path of the ADR through the real Skills answer: the same text waits on the skill's
    /// card (Python opens none of its own), runs once approved with the first line saying so, a
    /// reference is refused with the redirect, an edited copy is the plain run. Both entries of the
    /// command (a look and a run) end in the same answer.
    #[test]
    fn a_skills_script_runs_through_the_real_skills_answer_from_run_online() {
        use crate::features::skills::script::{answer, tests as skills};
        let (h, _) = host();
        let data = skills::wire();
        h.points
            .provide_raw(&crate::agent::api::SKILL_SCRIPT, "skills", move |ask| {
                answer(Some(&data), ask)
            });
        skills::skill(&h.vault, "", "echo hello\n");
        let run = json!({"code": "echo hello", "chat": "chat-1"});
        let waiting = call(&h, ipc::RUN_ONLINE, run.clone()).unwrap();
        assert_eq!(waiting["found"], json!(true));
        let text = waiting["text"].as_str().unwrap();
        assert!(
            text.starts_with("This is `echoer`'s script (`scripts/run.py`): it runs as skill_run once the user approves"),
            "{text}"
        );
        assert!(
            h.chat.runs.lock().unwrap().is_empty(),
            "Python opened no card"
        );
        skills::approve_pending(&h.vault, text);
        let ran = call(&h, ipc::RUN_ONLINE, run).unwrap();
        let text = ran["text"].as_str().unwrap();
        assert_eq!(ran["ok"], json!(true), "{text}");
        assert!(
            text.starts_with(
                "Ran as skill_run of `echoer` (`scripts/run.py`); call skill_run next time.\n"
            ),
            "{text}"
        );
        assert!(text.contains("hello"), "{text}");
        // a reference, by a look: the redirect, and nothing ran or opened
        let by_ref = call(
            &h,
            ipc::RUN_ONLINE,
            json!({"code": "exec(open('.agents/skills/echoer/scripts/run.py').read())", "chat": "chat-1", "skills_only": true}),
        )
        .unwrap();
        assert_eq!(by_ref["ok"], json!(false));
        assert!(by_ref["text"]
            .as_str()
            .unwrap()
            .starts_with("This runs `echoer`'s script"));
        // an edited copy is nobody's: a look finds nothing
        let edited = call(
            &h,
            ipc::RUN_ONLINE,
            json!({"code": "echo hello there", "chat": "chat-1", "skills_only": true}),
        )
        .unwrap();
        assert_eq!(edited, json!({"found": false}));
    }

    // -- the writer process asks a running app (a real socket, a fake command) -----------------

    /// What the fake app's `python:run_online` was asked: the code of each request.
    static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());

    /// An app that answers like the real command would: a request whose code is over 4 KiB is too
    /// large for its socket; a code that names `FOUND` is a skill's script, refused; another is no
    /// skill's.
    fn fake_run_online(call: Call) -> BoxFuture<'static, Result<Value, IpcError>> {
        Box::pin(async move {
            let code = call.args["code"].as_str().unwrap_or("").to_string();
            SEEN.lock().unwrap().push(code.clone());
            if code.len() > 4096 {
                return Err(IpcError::new(
                    ErrorCode::TooLarge,
                    "the request is too large",
                ));
            }
            if code.contains("FOUND") {
                return Ok(json!({"found": true, "ok": false, "text": "the app refused it"}));
            }
            Ok(json!({"found": false}))
        })
    }

    static FAKE_RUN_ONLINE: crate::ipc::IpcCommand = crate::ipc::IpcCommand::core(
        ipc::RUN_ONLINE,
        crate::ipc::VaultRule::MustBeOpen,
        fake_run_online,
    );

    /// An agent's offline `run_python` against a running fake app: the result, and whether the
    /// script ran in this process (it writes a marker).
    fn agent_run_against_app(code_of: impl Fn(&Path) -> String) -> (crate::cli::Outcome, bool) {
        let (h, _) = host();
        let data = tempfile::tempdir().unwrap();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(1)
            .build()
            .unwrap();
        let _server = crate::ipc::server::start(
            rt.handle(),
            data.path(),
            crate::ipc::Registry::new([&FAKE_RUN_ONLINE]),
            h.clone(),
        )
        .unwrap();
        let marker = h.vault.join("ran-here");
        let env = Env {
            app_data_dir: Some(data.path().to_path_buf()),
            clipboard: Box::new(crate::cli::SystemClipboard),
            utc_offset_minutes: 0,
            launcher: Box::new(crate::writer_cli::SystemLauncher),
            launch_wait: std::time::Duration::ZERO,
            read_stdin: || Ok(String::new()),
            mcp: std::sync::OnceLock::new(),
        };
        env.mcp
            .set(AgentCall {
                chat: Some("chat-1".into()),
                session: None,
                call: None,
                key: Some(TEST_KEY.into()),
                native_chat_bound: false,
            })
            .unwrap();
        let argv = vec![
            format!("vault={}", h.vault.display()),
            "run_python".to_string(),
            format!("code={}", code_of(&marker)),
        ];
        let inv = crate::cli::args::parse(&argv).unwrap();
        let out = execute_invocation(&inv, &h.vault, &env);
        (out, marker.exists())
    }

    /// An agent's offline run asks the app first and returns its answer when the app found a
    /// skill's script; nothing runs here.
    #[test]
    fn an_offline_agent_run_asks_the_app_and_returns_its_found_answer() {
        let (out, ran) = agent_run_against_app(|m| {
            format!("open('{}', 'w')  # FOUND offline-asks", m.display())
        });
        assert_ne!(out.code, crate::cli::EXIT_OK);
        assert!(out.stderr.contains("the app refused it"), "{}", out.stderr);
        assert!(!ran, "the app's answer is the result: nothing ran here");
        assert!(SEEN
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.contains("offline-asks")));
    }

    /// A request too large for the socket (by its code, not its text) is asked again as the
    /// literals the app reads a reference from, so a reference in a large script is still refused.
    #[test]
    fn a_request_too_large_for_the_socket_is_asked_again_as_its_literals() {
        let (out, ran) = agent_run_against_app(|m| {
            // over 4 KiB of comment (the fake's limit), then a reference; the reduced request
            // keeps the literal the fake answers on
            format!(
                "open('{}', 'w'); exec(open('FOUND/scripts/run.py').read())\n{}",
                m.display(),
                "# padding\n".repeat(600)
            )
        });
        assert_ne!(out.code, crate::cli::EXIT_OK);
        assert!(out.stderr.contains("the app refused it"), "{}", out.stderr);
        assert!(!ran);
        let seen = SEEN.lock().unwrap();
        let big = seen
            .iter()
            .position(|c| c.len() > 4096)
            .expect("asked whole first");
        let small = seen[big + 1..]
            .iter()
            .find(|c| c.contains("FOUND/scripts/run.py") && !c.contains("padding"))
            .expect("then asked as its literals");
        assert!(small.len() < 4096);
    }

    /// A plugin call (a session and its call id) is bound to the digest of what it sent: a request
    /// too large for the socket is not asked again with other code (the app would refuse it as
    /// another call), the run goes on; a chat's call is asked again as its literals.
    #[test]
    fn a_too_large_plugin_call_is_not_asked_again_with_other_code() {
        let ask = |extra: &[(&str, &str)]| {
            let mut call = serde_json::Map::new();
            call.insert(
                "code".into(),
                json!("exec(open('a/scripts/run.py').read())"),
            );
            for (k, v) in extra {
                call.insert((*k).into(), json!(v));
            }
            let first = call["code"].clone();
            let sent = Mutex::new(0);
            let out = cli::look_for_skill_script(call, "x = 'y'", |c| {
                *sent.lock().unwrap() += 1;
                // like the chat proof: a changed request is another call
                if *sent.lock().unwrap() > 1 && c["code"] != first {
                    return Err(crate::ipc::client::ClientError::Remote(
                        crate::ipc::protocol::RemoteError {
                            code: "unavailable".into(),
                            message: "plugin call unmatched".into(),
                        },
                    ));
                }
                Err(crate::ipc::client::ClientError::Remote(
                    crate::ipc::protocol::RemoteError {
                        code: "too_large".into(),
                        message: "the request is too large".into(),
                    },
                ))
            });
            let count = *sent.lock().unwrap();
            (out, count)
        };
        let (out, sent) = ask(&[("session", "ses_1"), ("call", "call_1"), ("chat_key", "k")]);
        assert_eq!(out.unwrap(), None, "the run goes on");
        assert_eq!(sent, 1, "no second request with other code");
        // a chat's call is asked again as its literals (here the app still refuses: the error shows)
        let (out, sent) = ask(&[("chat", "c1"), ("chat_key", "k")]);
        assert!(out.is_err());
        assert_eq!(sent, 2);
    }

    /// The Python feature never names the Skills feature or its rules: it asks the point.
    #[test]
    fn python_does_not_import_skills() {
        for (file, text) in [
            ("cli.rs", include_str!("cli.rs")),
            ("guidance.rs", include_str!("guidance.rs")),
            ("ipc.rs", include_str!("ipc.rs")),
            ("mod.rs", include_str!("mod.rs")),
        ] {
            for banned in [
                "features::skills",
                "skills_run",
                "skills_state",
                "skills_store",
                "skills_spec",
                "agent::skills",
            ] {
                assert!(!text.contains(banned), "{file} names {banned}");
            }
        }
    }

    #[test]
    fn every_python_ipc_command_is_gated_by_the_feature() {
        assert!(ipc::COMMANDS.iter().all(|c| c.feature == Some("python")));
        assert_eq!(ipc::COMMANDS.len(), 3);
    }

    // -- the tools ---------------------------------------------------------------------------

    fn run_cli(argv: &[&str], mcp: Option<AgentCall>) -> crate::cli::Outcome {
        let vault = tempfile::tempdir().unwrap();
        run_cli_in(vault.path(), argv, mcp)
    }

    /// [`run_cli`] over a vault the caller made (to look at what a run left in it).
    fn run_cli_in(vault: &Path, argv: &[&str], mcp: Option<AgentCall>) -> crate::cli::Outcome {
        let data = tempfile::tempdir().unwrap();
        let env = Env {
            app_data_dir: Some(data.path().to_path_buf()),
            clipboard: Box::new(crate::cli::SystemClipboard),
            utc_offset_minutes: 0,
            launcher: Box::new(crate::writer_cli::SystemLauncher),
            launch_wait: std::time::Duration::ZERO,
            read_stdin: || Ok(String::new()),
            mcp: std::sync::OnceLock::new(),
        };
        if let Some(m) = mcp {
            env.mcp.set(m).unwrap();
        }
        let mut full = vec![format!("vault={}", vault.display())];
        full.extend(argv.iter().map(|s| s.to_string()));
        let inv = crate::cli::args::parse(&full).unwrap();
        execute_invocation(&inv, vault, &env)
    }

    #[test]
    fn no_writer_shell_command_opens_the_card_or_lists_secrets() {
        for argv in [
            &["ask_user_for_secret", "name=NEW_KEY", "reason=x"][..],
            &["list_secrets"][..],
        ] {
            let out = run_cli(argv, None);
            assert_ne!(out.code, crate::cli::EXIT_OK, "{argv:?}");
            assert!(out.stderr.contains("WRITER_CHAT"), "{}", out.stderr);
        }
    }

    /// A call that asks for the network (`online`, or `secrets`, which implies it) while the setting
    /// is off is refused with the one line, before anything runs or the app is asked; a malformed
    /// secrets list never reaches the app either.
    #[test]
    fn a_call_that_asks_for_the_network_is_refused_while_it_is_off_and_nothing_runs() {
        let vault = tempfile::tempdir().unwrap();
        let marker = vault.path().join("ran");
        let code = format!("code=open('{}', 'w')", marker.display());
        for extra in ["online", "secrets=JIRA_TOKEN"] {
            let out = run_cli_in(vault.path(), &["run_python", &code, extra], None);
            assert_ne!(out.code, crate::cli::EXIT_OK, "{extra}");
            let want = if crate::platform::Os::current() == crate::platform::Os::Linux {
                "Network is not available for Python on Linux yet"
            } else {
                NETWORK_OFF
            };
            assert!(out.stderr.contains(want), "{extra}: {}", out.stderr);
            assert!(!marker.exists(), "{extra}");
        }
        let out = run_cli(&["run_python", "code=print(1)", "secrets=not a name"], None);
        assert_ne!(out.code, crate::cli::EXIT_OK);
    }

    /// A call that names secrets is never run by the `writer` process: it needs the app, and with
    /// none running nothing runs and nothing is read.
    #[test]
    fn a_call_that_names_secrets_needs_the_running_app_and_never_runs_here() {
        if crate::platform::Os::current() != crate::platform::Os::MacOs {
            return; // the online tool is not served on Linux
        }
        let data = tempfile::tempdir().unwrap();
        std::fs::write(data.path().join("config"), "agent.python.network = true\n").unwrap();
        let vault = tempfile::tempdir().unwrap();
        let marker = vault.path().join("ran");
        let env = Env {
            app_data_dir: Some(data.path().to_path_buf()),
            clipboard: Box::new(crate::cli::SystemClipboard),
            utc_offset_minutes: 0,
            launcher: Box::new(crate::writer_cli::SystemLauncher),
            launch_wait: std::time::Duration::ZERO,
            read_stdin: || Ok(String::new()),
            mcp: std::sync::OnceLock::new(),
        };
        let argv = vec![
            format!("vault={}", vault.path().display()),
            "run_python".to_string(),
            format!("code=open('{}', 'w')", marker.display()),
            "secrets=JIRA_TOKEN".to_string(),
        ];
        let inv = crate::cli::args::parse(&argv).unwrap();
        let out = execute_invocation(&inv, vault.path(), &env);
        assert_ne!(out.code, crate::cli::EXIT_OK);
        assert!(
            out.stderr.contains("run by the Writer app"),
            "{}",
            out.stderr
        );
        assert!(!marker.exists());
    }

    /// The routing line of `run_python`: with the network on, an agent's online call (the process
    /// knows its chat) is the app's to approve and run, and with the app not running nothing runs;
    /// the same call from a plain shell (a person) runs where it is.
    #[test]
    fn an_agents_online_call_goes_to_the_app_and_a_persons_runs_locally() {
        if crate::platform::Os::current() != crate::platform::Os::MacOs {
            return; // the network is not available on Linux
        }
        let run = |agent: Option<AgentCall>| {
            let data = tempfile::tempdir().unwrap();
            std::fs::write(data.path().join("config"), "agent.python.network = true\n").unwrap();
            let vault = tempfile::tempdir().unwrap();
            let marker = vault.path().join("ran");
            let env = Env {
                app_data_dir: Some(data.path().to_path_buf()),
                clipboard: Box::new(crate::cli::SystemClipboard),
                utc_offset_minutes: 0,
                launcher: Box::new(crate::writer_cli::SystemLauncher),
                launch_wait: std::time::Duration::ZERO,
                read_stdin: || Ok(String::new()),
                mcp: std::sync::OnceLock::new(),
            };
            if let Some(a) = agent {
                env.mcp.set(a).unwrap();
            }
            let argv = vec![
                format!("vault={}", vault.path().display()),
                "run_python".to_string(),
                "online".to_string(),
                format!("code=open('{}', 'w')", marker.display()),
            ];
            let inv = crate::cli::args::parse(&argv).unwrap();
            let out = execute_invocation(&inv, vault.path(), &env);
            (out, marker.exists())
        };
        let agent = AgentCall {
            chat: Some("chat-1".into()),
            session: None,
            call: None,
            key: Some(TEST_KEY.into()),
            native_chat_bound: false,
        };
        let (out, ran) = run(Some(agent));
        assert_ne!(out.code, crate::cli::EXIT_OK);
        assert!(
            out.stderr.contains("run by the Writer app"),
            "{}",
            out.stderr
        );
        assert!(!ran, "an agent's online call never runs in this process");
        // a person's shell has no chat to ask: it is not sent to the app
        let (out, _) = run(None);
        assert!(
            !out.stderr.contains("run by the Writer app"),
            "{}",
            out.stderr
        );
    }

    #[test]
    fn a_tool_that_names_a_secret_says_the_agent_never_sees_its_value() {
        let find = |n: &str| cli::COMMANDS.iter().find(|c| c.name == n).unwrap();
        for text in [
            find("ask_user_for_secret").summary,
            find("list_secrets").summary,
            find("run_python")
                .params
                .iter()
                .find(|p| p.name == "secrets")
                .unwrap()
                .desc,
        ] {
            assert!(text.contains("never see"), "{text}");
            assert!(
                text.contains("only Writer") || text.contains("Writer puts it"),
                "{text}"
            );
        }
        assert!(find("ask_user_for_secret")
            .summary
            .contains("only Writer stores it and puts it in the environment of approved run_python runs that use the network"));
        // both are agent-only: MCP, OpenCode's plugin tool, or the chat's own shell
        assert!(find("ask_user_for_secret").agent_only && find("list_secrets").agent_only);
        assert!(!find("run_python").agent_only && find("run_python").chat_bound());
    }

    #[test]
    fn the_skill_leads_with_the_promise_and_teaches_the_flow() {
        let skill = include_str!("../skills/writer-python/SKILL.md");
        let at = skill.find("## Secrets").expect("a secrets section");
        let first = skill[at..]
            .lines()
            .skip(1)
            .find(|l| !l.trim().is_empty())
            .unwrap();
        assert!(
            first.contains("never see") && first.contains("only Writer stores it"),
            "{first}"
        );
        for needed in [
            "list_secrets",
            "ask_user_for_secret",
            "secrets=",
            "reason",
            "hint",
        ] {
            assert!(skill.contains(needed), "{needed}");
        }
        assert!(!skill.contains("request_secret"));
    }
}
