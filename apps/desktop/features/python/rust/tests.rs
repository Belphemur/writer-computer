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
        ipc::COMMANDS.iter().map(|c| c.name().to_string()).collect()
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
    // always listed, and its description says what the network is
    assert!(spec.gate.is_none());
    assert!(spec.note.is_some());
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
    fn t(v: Option<&str>) -> Result<std::time::Duration, String> {
        crate::pysandbox::parse_timeout("timeout=", v)
    }
    let max = crate::pysandbox::MAX_TIMEOUT_SECS;
    assert_eq!(
        max,
        30 * 60,
        "the maintainer's most: 30 minutes (2026-12-17)"
    );
    assert_eq!(t(None).unwrap(), Duration::from_secs(30));
    assert_eq!(t(Some(" 5 ")).unwrap(), Duration::from_secs(5));
    // digits only once trimmed: leading zeros read as the number, a sign or a unit is refused
    assert_eq!(t(Some("0600")).unwrap(), Duration::from_secs(600));
    for bad in ["+600", "10m", "99999999999999999999999"] {
        assert!(t(Some(bad)).is_err(), "{bad}");
    }
    assert_eq!(t(Some(&max.to_string())).unwrap(), Duration::from_secs(max));
    let over = (max + 1).to_string();
    for bad in ["0", over.as_str(), "-1", "1.5", "soon", ""] {
        let e = t(Some(bad)).unwrap_err();
        assert!(e.contains(&max.to_string()), "{bad:?}: {e}");
    }
    // the skill text says the same numbers (it is static text: a raised most fails here)
    let skill = SKILLS[0].files[0].content;
    assert!(
        skill.contains(&format!(
            "default {}, at most {max} ({} minutes)",
            crate::pysandbox::DEFAULT_TIMEOUT_SECS,
            max / 60
        )),
        "writer-python's SKILL.md names the most"
    );
    // the shell route's truth, one sentence, the same in the parameter and the skill
    let shell = "From the shell, a run that would outlast the shell command's own time limit goes on in Writer and its output comes in a message; with no Writer app to take it, the run is cut at that limit.";
    assert!(crate::cli::registry::TIMEOUT.desc.contains(shell));
    assert!(skill.contains(shell));
    // the tool's parameter says the constants' numbers, from the one literal of each
    let desc = crate::cli::registry::TIMEOUT.desc;
    assert!(
        desc.contains(&format!(
            "default {}, at most {max}",
            crate::pysandbox::DEFAULT_TIMEOUT_SECS
        )),
        "{desc}"
    );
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
    assert!(off.ends_with(NETWORK_OFF), "{off}");
    assert!(!off.contains("run_python_online"));
    std::fs::write(dir.path().join("config"), "agent.python.network = true\n").unwrap();
    assert!(feature_off(spec, &env).is_none() && listed(&env));
    let on = mcp::description(spec, &env);
    assert!(on.contains("The network is available"), "{on}");
    assert!(!on.contains(NETWORK_OFF));
}

/// The exact line of a call that asks for the network while the setting is off.
const NETWORK_OFF: &str =
    "Python runs offline only here (the network is off for Python; turn it on in Writer's Settings > Agent > Python): run without online=true.";

mod guidance_tests {
    use super::super::guidance::{
        facts as settings_facts, guidance, Facts, ONLINE, PATHS, RUN, SHELL_ONLINE, SHELL_PYTHON,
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

    /// The shell route says the same sentences with the `writer` command, bare tool never, and
    /// both the sentences and the late-route hint fit their shares (`writer_prompt`).
    #[test]
    fn the_shell_route_says_the_command_and_fits_its_shares() {
        let g = guidance(&facts(true, true, false)).unwrap();
        let shell = g.shell_instructions.join(" ");
        assert_eq!(g.shell_instructions.len(), g.instructions.len());
        assert!(
            shell.contains("`writer run_python`")
                && shell.contains("`writer run_python` with `online=true`")
        );
        assert!(
            !shell
                .replace("`writer run_python", "")
                .contains("run_python"),
            "{shell}"
        );
        assert!(shell.chars().count() <= crate::agent::writer_prompt::PYTHON_GUIDANCE_CHARS);
        assert!(
            g.shell_route_text().chars().count()
                <= crate::agent::writer_prompt::PYTHON_SHELL_HINT_CHARS
        );
    }

    #[test]
    fn the_tool_is_named_and_the_python_commands_denied_by_default() {
        let g = guidance(&facts(true, false, false)).unwrap();
        assert_eq!(g.instructions, [RUN, PATHS]);
        assert_eq!(g.shell_denied, SHELL_PYTHON);
        // curl and wget are not denied, nor named, while the network is not available
        assert!(!g.shell_denied.iter().any(|c| c == "curl" || c == "wget"));
        assert!(!g.text().unwrap().contains("online"));
    }

    #[test]
    fn curl_and_wget_join_only_while_the_network_is_available() {
        let g = guidance(&facts(true, true, false)).unwrap();
        assert_eq!(g.instructions, [RUN, PATHS, ONLINE]);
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
        let dir = tempfile::tempdir().unwrap();
        let blocked = settings_facts(dir.path(), true);
        assert!(blocked.available && !blocked.online && !blocked.shell_allowed);
        std::fs::write(
            dir.path().join("config"),
            "agent.python.shell = allowed\nagent.python.network = true\n",
        )
        .unwrap();
        let on = settings_facts(dir.path(), true);
        assert!(on.online && on.shell_allowed);
        assert!(!settings_facts(dir.path(), false).available);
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

    /// `(name, reason, hint, exists, update)` of each row of each card a chat was asked to open.
    type Asked = (String, String, Option<String>, bool, bool);
    /// `(names, digest, input)` of each online call that asked for approval.
    type Run = (Vec<String>, String, Value);

    struct FakeChat {
        root: PathBuf,
        asked: Mutex<Vec<Asked>>,
        /// The rows of each card, in the order the cards were opened.
        cards: Mutex<Vec<usize>>,
        runs: Mutex<Vec<Run>>,
        /// What Writer's own approval answers (a ticket, or "Always allow" for the project).
        approved: Mutex<bool>,
        /// The cards a feature's call waited on (`wait_card`).
        cards_waited: Mutex<Vec<String>>,
        /// The ends of the waits the chat made: what the user's answer signals.
        signals: Mutex<Vec<crate::ipc::card_wait::CardSignal>>,
        /// How long a call waits here: short, so a card nobody answers ends the call at once.
        limit: Mutex<std::time::Duration>,
        /// What `tool_limit` answers (no route limit unless a test sets one).
        route_limit: Mutex<Option<std::time::Duration>>,
        /// How often the chat was told an approved run began after its call ended.
        lost: std::sync::atomic::AtomicUsize,
        /// What the chat's agent heard as the outcome of a call that had answered "still waiting".
        late: Mutex<Vec<String>>,
        /// The approval of the request is held by a call that waited: a non-owner is told so.
        held: Mutex<bool>,
        /// The folders and the network of each run approval asked (ADR 2026-12-04).
        folders: Mutex<Vec<(Vec<String>, bool)>>,
        /// Where the chat's agent saved its tool results (`ChatHandle::agent_results`), home-relative.
        results: Mutex<Option<String>>,
        /// `RunApproval::info.saved_results` of each approval asked (the card's fixed row).
        reads: Mutex<Vec<bool>>,
        /// What `begin_run` gives a run: the chat's token (`None`: the chat has none, as a chat
        /// of no session), and the refusal when the chat has no place left.
        run_token: Mutex<Option<crate::features::scope::CancelToken>>,
        no_place: Mutex<Option<String>>,
        /// The runs begun so far, and from which of them a Stop has already fired the token (the
        /// way a Stop between the call and its late pass does).
        begun: std::sync::atomic::AtomicUsize,
        stopped_from: Mutex<Option<usize>>,
        /// The Stop comes as the run ends (its lease is given back): after the engine's readback,
        /// before the caller has the report.
        stop_as_it_ends: std::sync::atomic::AtomicBool,
    }

    impl FakeChat {
        /// A chat of the vault `root`, nothing asked yet.
        fn of(root: PathBuf) -> FakeChat {
            FakeChat {
                root,
                asked: Mutex::default(),
                cards: Mutex::default(),
                runs: Mutex::default(),
                approved: Mutex::new(false),
                cards_waited: Mutex::default(),
                signals: Mutex::default(),
                limit: Mutex::new(std::time::Duration::from_millis(30)),
                route_limit: Mutex::new(None),
                lost: Default::default(),
                late: Default::default(),
                held: Default::default(),
                folders: Mutex::default(),
                results: Mutex::default(),
                reads: Mutex::default(),
                run_token: Mutex::default(),
                no_place: Mutex::default(),
                begun: Default::default(),
                stopped_from: Mutex::default(),
                stop_as_it_ends: Default::default(),
            }
        }

        fn waiter(&self) -> crate::ipc::CardWaiter {
            let (tx, w) = crate::ipc::CardWaiter::new(Box::new(|| {}));
            self.signals.lock().unwrap().push(tx);
            w
        }

        /// The user answers every card a call waits on; `true` when a call took it.
        fn answer(&self, answer: crate::ipc::CardAnswer) -> bool {
            let mut taken = false;
            for tx in self.signals.lock().unwrap().drain(..) {
                taken |= tx.send(answer.clone()).is_ok();
            }
            taken
        }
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
        fn agent_results(&self, home: &Path) -> Option<PathBuf> {
            self.results.lock().unwrap().as_ref().map(|r| home.join(r))
        }
        fn route_of_key(&self, key: &str) -> Option<crate::ipc::ToolRoute> {
            (key == TEST_KEY).then_some(crate::ipc::ToolRoute::Agent)
        }
        fn backend_pid(&self) -> Option<u32> {
            Some(crate::ipc::peer::testkit::BACKEND_PID)
        }
        fn approve_run(&self, run: &RunApproval) -> Result<crate::ipc::Approval, String> {
            self.runs.lock().unwrap().push((
                run.names.to_vec(),
                run.digest.to_string(),
                run.input.clone(),
            ));
            self.folders
                .lock()
                .unwrap()
                .push((crate::pysandbox::grants::keys(run.folders), run.online));
            self.reads.lock().unwrap().push(run.info.saved_results);
            if *self.held.lock().unwrap() && !run.owner {
                return Ok(crate::ipc::Approval::Held);
            }
            if *self.approved.lock().unwrap() {
                return Ok(crate::ipc::Approval::Granted {
                    read_only: vec![],
                    sockets: vec![],
                });
            }
            Ok(crate::ipc::Approval::Waiting(self.waiter()))
        }
        fn ask_secrets(
            &self,
            rows: &[crate::ipc::SecretRow],
        ) -> Result<crate::ipc::CardWaiter, String> {
            self.cards.lock().unwrap().push(rows.len());
            self.asked.lock().unwrap().extend(rows.iter().map(|r| {
                (
                    r.name.clone(),
                    r.reason.clone(),
                    r.hint.clone(),
                    r.exists,
                    r.update,
                )
            }));
            Ok(self.waiter())
        }
        fn card_wait(&self) -> std::time::Duration {
            *self.limit.lock().unwrap()
        }
        fn tool_limit(&self, _: crate::ipc::ToolRoute) -> Option<std::time::Duration> {
            *self.route_limit.lock().unwrap()
        }
        fn wait_card(&self, card: &str, _: &str, _: Option<String>) -> crate::ipc::CardWaiter {
            self.cards_waited.lock().unwrap().push(card.to_string());
            self.waiter()
        }
        fn count_secret_prompt(&self) -> Result<(), String> {
            Ok(())
        }
        fn note_run_lost(&self) {
            self.lost.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        fn note_late(&self, text: String) {
            self.late.lock().unwrap().push(text);
        }
        fn begin_run(&self) -> Result<Option<crate::ipc::RunLease>, String> {
            if let Some(why) = self.no_place.lock().unwrap().clone() {
                return Err(why);
            }
            let n = self.begun.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let token = self.run_token.lock().unwrap().clone();
            if let (Some(token), Some(from)) = (&token, *self.stopped_from.lock().unwrap()) {
                if n >= from {
                    token.cancel();
                }
            }
            let stop = self
                .stop_as_it_ends
                .load(std::sync::atomic::Ordering::SeqCst);
            Ok(token.map(|t| {
                let fire = t.clone();
                crate::ipc::RunLease::new(t, move || {
                    if stop {
                        fire.cancel();
                    }
                })
            }))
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
        /// A second live chat of the vault, `chat-2`, when a test adds one.
        second: Mutex<Option<Arc<FakeChat>>>,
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
            if id == "chat-2" {
                let second = self.second.lock().unwrap().clone();
                return second.map(|c| c as Arc<dyn ChatHandle>);
            }
            (id == self.known_chat).then(|| Arc::clone(&self.chat) as Arc<dyn ChatHandle>)
        }
    }

    fn host_over(kc: &Keychain, network: bool) -> Arc<FakeHost> {
        host_over_in(kc, network, None)
    }

    /// [`host_over`] for an engine whose home folder is `home` (a run's folder grants are there).
    fn host_over_in(kc: &Keychain, network: bool, home: Option<&Path>) -> Arc<FakeHost> {
        let dir = tempfile::tempdir().unwrap();
        let vault = dir.path().join("vault");
        std::fs::create_dir_all(&vault).unwrap();
        let vault = vault.canonicalize().unwrap();
        crate::vault_ops::keep_off_for_test(&vault);
        let store = PluginSecrets::new(Box::new(kc.clone()));
        store.user_set("JIRA_TOKEN", SENTINEL).unwrap();
        store
            .set_access("JIRA_TOKEN", &crate::pysandbox::secrets::CONSUMER, true)
            .unwrap();
        store.user_set("UNGRANTED_KEY", "another-87654321").unwrap();
        store.set("plugin-key", "plugin-value-1").unwrap();
        let mut engine = fake_engine(dir.path(), network);
        Arc::get_mut(&mut engine).unwrap().home = home.map(Path::to_path_buf);
        Arc::new(FakeHost {
            vault: vault.clone(),
            store,
            chat: Arc::new(FakeChat::of(vault)),
            second: Mutex::default(),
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

    // ---- a run stops with its chat, its call or a Stop (2026-12-17) -----------------------------

    /// An offline in-app run of `code` whose chat's token is `chat` (`None`: a run of no chat), as
    /// `run_online` and `skills:run` make it: the future, not yet awaited.
    fn chat_run(
        h: &Arc<FakeHost>,
        chat: Option<crate::features::scope::CancelToken>,
        code: &str,
    ) -> BoxFuture<'static, Result<crate::pysandbox::Report, IpcError>> {
        chat_run_reading(h, chat, code, None)
    }

    /// `chat_run` with the chat's saved tool results as the run's no-card reach.
    fn chat_run_reading(
        h: &Arc<FakeHost>,
        chat: Option<crate::features::scope::CancelToken>,
        code: &str,
        agent_results: Option<PathBuf>,
    ) -> BoxFuture<'static, Result<crate::pysandbox::Report, IpcError>> {
        let host: Arc<dyn Host> = h.clone();
        let chat = chat.map(|token| {
            let c = FakeChat::of(h.vault.clone());
            *c.run_token.lock().unwrap() = Some(token);
            Arc::new(c) as Arc<dyn ChatHandle>
        });
        let run = crate::pysandbox::app_run::AppRun {
            vault: h.vault.clone(),
            request: crate::pysandbox::Request {
                staged_skill: Vec::new(),
                staged_entry: None,
                skill_view: None,
                code: code.into(),
                dependencies: String::new(),
                files: Vec::new(),
                args: Vec::new(),
                staged_digest: None,
                approved_folders: None,
                approved_sockets: None,
                allowed: Default::default(),
                grants: Vec::new(),
                timeout: std::time::Duration::from_secs(60),
                secrets: Vec::new(),
                ignored_vault_lines: Vec::new(),
                staged_root: None,
                timeout_raise: None,
                agent_results,
                reach_named: false,
                chat_tmp: None,
            },
            network: false,
            approver: None,
            ask: false,
            chat,
        };
        Box::pin(async move { crate::pysandbox::app_run::run_in_app(&host, run).await })
    }

    /// Every file named `name` under `dir`, at any depth.
    fn found(dir: &Path, name: &str) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut todo = vec![dir.to_path_buf()];
        while let Some(d) = todo.pop() {
            for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                let p = e.path();
                if e.file_type().is_ok_and(|t| t.is_dir()) {
                    todo.push(p);
                } else if e.file_name() == name {
                    out.push(p);
                }
            }
        }
        out
    }

    /// Waits until the run's script has written `name` in its run folder: it is in flight.
    fn in_flight(h: &Arc<FakeHost>, name: &str) {
        let t = std::time::Instant::now();
        while found(&h.engine.data_dir, name).is_empty()
            && t.elapsed() < crate::test_script::PATIENCE
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !found(&h.engine.data_dir, name).is_empty(),
            "the run started"
        );
    }
    use std::time::Duration;

    /// The chat's token fires (its end, or a Stop): its run is killed at once (the way its timeout
    /// kills it), answers [`app_run::RUN_STOPPED`], leaves nothing in the vault or the run folders;
    /// another chat's run and a run of no chat go on to their own end.
    #[test]
    fn a_chats_run_stops_when_its_token_fires_and_no_other_run_does() {
        let (h, _) = host();
        let (a_chat, b_chat) = (
            crate::features::scope::CancelToken::default(),
            crate::features::scope::CancelToken::default(),
        );
        let a = tauri::async_runtime::spawn(chat_run(
            &h,
            Some(a_chat.clone()),
            "echo started > made-by-a.txt; sleep 300; echo late",
        ));
        let b =
            tauri::async_runtime::spawn(chat_run(&h, Some(b_chat.clone()), "sleep 1; echo b-done"));
        let none = tauri::async_runtime::spawn(chat_run(&h, None, "sleep 1; echo none-done"));
        in_flight(&h, "made-by-a.txt");
        let stopped = std::time::Instant::now();
        a_chat.cancel();
        let a = tauri::async_runtime::block_on(a).unwrap();
        assert!(
            stopped.elapsed() < crate::close::STEP_LIMIT,
            "{:?}",
            stopped.elapsed()
        );
        assert_eq!(
            a.unwrap_err().message,
            crate::pysandbox::app_run::RUN_STOPPED
        );
        let b = tauri::async_runtime::block_on(b).unwrap().unwrap();
        assert!(
            b.succeeded() && b.stdout.contains("b-done"),
            "{}",
            b.render()
        );
        assert!(!b_chat.is_cancelled());
        let none = tauri::async_runtime::block_on(none).unwrap().unwrap();
        assert!(none.succeeded() && none.stdout.contains("none-done"));
        assert!(found(&h.vault, "made-by-a.txt").is_empty());
        assert!(found(&h.engine.data_dir, "made-by-a.txt").is_empty());
    }

    /// A run that reads the chat's saved tool results (PR #82's reach) and is stopped by the chat's
    /// token leaves nothing behind: no vault write, its results untouched, no run folder left.
    #[test]
    fn a_stopped_run_with_the_saved_results_reach_leaves_nothing_behind() {
        let (h, _) = host();
        let results = tempfile::tempdir().unwrap();
        std::fs::write(results.path().join("result.txt"), "saved").unwrap();
        let chat = crate::features::scope::CancelToken::default();
        let run = tauri::async_runtime::spawn(chat_run_reading(
            &h,
            Some(chat.clone()),
            "echo started > made-by-reach.txt; sleep 300",
            Some(results.path().to_path_buf()),
        ));
        in_flight(&h, "made-by-reach.txt");
        chat.cancel();
        let out = tauri::async_runtime::block_on(run).unwrap();
        assert_eq!(
            out.unwrap_err().message,
            crate::pysandbox::app_run::RUN_STOPPED
        );
        assert!(found(&h.vault, "made-by-reach.txt").is_empty());
        assert!(found(&h.engine.data_dir, "made-by-reach.txt").is_empty());
        let left: Vec<_> = std::fs::read_dir(results.path())
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(left.len(), 1);
        assert_eq!(
            std::fs::read_to_string(results.path().join("result.txt")).unwrap(),
            "saved"
        );
    }

    /// A staged-root run (`skill_update`'s `code`) whose Stop fired during its readback has a good
    /// report, but the caller would apply it: it is stopped, never handed back.
    #[test]
    fn a_staged_root_run_stopped_during_its_readback_is_refused_not_handed_back() {
        let (h, _) = host();
        let run_with = |stop: bool| {
            let c = FakeChat::of(h.vault.clone());
            *c.run_token.lock().unwrap() = Some(Default::default());
            c.stop_as_it_ends
                .store(stop, std::sync::atomic::Ordering::SeqCst);
            let host: Arc<dyn Host> = h.clone();
            tauri::async_runtime::block_on(crate::pysandbox::app_run::run_in_app(
                &host,
                crate::pysandbox::app_run::AppRun {
                    vault: h.vault.clone(),
                    request: crate::pysandbox::Request::on_staged_root(
                        "echo hi".into(),
                        vec![("SKILL.md".into(), b"x".to_vec())],
                        crate::skills_store::SCRIPT_READ_BACK,
                        Duration::from_secs(30),
                    ),
                    network: false,
                    approver: None,
                    ask: false,
                    chat: Some(Arc::new(c) as Arc<dyn ChatHandle>),
                },
            ))
        };
        let report = run_with(false).unwrap();
        assert!(
            report.succeeded() && report.root.is_some(),
            "{}",
            report.render()
        );
        let e = run_with(true).unwrap_err();
        assert_eq!(e.message, crate::pysandbox::app_run::RUN_STOPPED);
    }

    /// A run whose chat already stopped or ended is refused before anything is staged or spawned,
    /// and told so as a stop: a late pass says nothing for it.
    #[test]
    fn a_run_of_a_chat_that_stopped_is_refused_before_it_starts_and_counts_as_stopped() {
        let (h, _) = host();
        let ended = crate::features::scope::CancelToken::default();
        ended.cancel();
        let e = tauri::async_runtime::block_on(chat_run(&h, Some(ended), "echo x > ran.txt"))
            .unwrap_err();
        assert_eq!(e.message, crate::pysandbox::app_run::STOPPED_BEFORE_START);
        assert!(crate::pysandbox::app_run::was_stopped(&e));
        assert!(found(&h.engine.data_dir, "ran.txt").is_empty());
        assert!(found(&h.vault, "ran.txt").is_empty());
    }

    /// The future that awaits a run is dropped (its caller went away: a shell tool's limit, a Stop
    /// that drops the in-band call, a closed connection): the run is killed within the step limit
    /// and leaves nothing. A run awaited by its own task (the late path) outlives its call.
    #[test]
    fn a_dropped_call_kills_its_run_and_a_late_run_outlives_its_call() {
        let (h, _) = host();
        let dropped = tauri::async_runtime::spawn(chat_run(
            &h,
            None,
            "echo started > dropped.txt; sleep 300; echo late",
        ));
        in_flight(&h, "dropped.txt");
        let stopped = std::time::Instant::now();
        dropped.abort();
        let t = std::time::Instant::now();
        while !found(&h.engine.data_dir, "dropped.txt").is_empty()
            && t.elapsed() < crate::test_script::PATIENCE
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            found(&h.engine.data_dir, "dropped.txt").is_empty(),
            "its run folder is gone"
        );
        assert!(
            stopped.elapsed() < crate::close::STEP_LIMIT,
            "{:?}",
            stopped.elapsed()
        );
        assert!(found(&h.vault, "dropped.txt").is_empty());
        // the late path: a task of its own whose handle the call drops at once
        let marker = h.engine.data_dir.join("late-done");
        let late = tauri::async_runtime::spawn(chat_run(
            &h,
            None,
            &format!("sleep 1; echo done > {}", marker.display()),
        ));
        drop(late);
        let t = std::time::Instant::now();
        while !marker.exists() && t.elapsed() < crate::test_script::PATIENCE {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(marker.exists(), "the late run went on after its call");
    }

    /// The feature's own stop (it is switched off, the app quits) still stops a chat's run: the
    /// run's token is a child of the scope's too.
    #[test]
    fn the_features_stop_still_stops_a_chats_run() {
        let (h, _) = host();
        let chat = crate::features::scope::CancelToken::default();
        let a = tauri::async_runtime::spawn(chat_run(
            &h,
            Some(chat.clone()),
            "echo started > off.txt; sleep 300; echo late",
        ));
        in_flight(&h, "off.txt");
        let stopped = std::time::Instant::now();
        h.scope.shutdown(Duration::ZERO);
        let a = tauri::async_runtime::block_on(a).unwrap();
        assert!(stopped.elapsed() < crate::close::STEP_LIMIT);
        assert!(a.is_err() || !a.unwrap().succeeded());
        assert!(!chat.is_cancelled(), "the chat goes on");
    }

    fn call_in(
        h: &Arc<FakeHost>,
        cmd: &'static crate::ipc::IpcCommand,
        vault: &Path,
        args: Value,
    ) -> Result<Value, IpcError> {
        tauri::async_runtime::block_on(call_future(h, cmd, vault, args))
    }

    /// The call as the socket would run it, not yet awaited.
    fn call_future(
        h: &Arc<FakeHost>,
        cmd: &'static crate::ipc::IpcCommand,
        vault: &Path,
        mut args: Value,
    ) -> BoxFuture<'static, Result<Value, IpcError>> {
        // the key of the chat's own process, unless the test sends another
        if let Some(map) = args.as_object_mut() {
            map.entry(crate::ipc::CHAT_KEY_ARG)
                .or_insert(json!(TEST_KEY));
        }
        let host: Arc<dyn Host> = h.clone();
        crate::ipc::registry::call_endpoint_json(
            cmd.endpoint,
            host,
            Some(crate::ipc::registry::Vault {
                root: vault.to_path_buf(),
                open: true,
            }),
            crate::ipc::peer::testkit::agent_peer().into(),
            args,
        )
    }

    fn call(h: &Arc<FakeHost>, name: &str, args: Value) -> Result<Value, IpcError> {
        let cmd = ipc::COMMANDS.iter().find(|c| c.name() == name).unwrap();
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
        assert!(e.message.contains("Do not call again"));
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
        // the digest is the app's: a client cannot send one, and a changed set of files changes it
        let mut forged = args.clone();
        forged["digest"] = json!("d1");
        assert_eq!(
            call(&h, ipc::RUN_ONLINE, forged).unwrap_err().code,
            ErrorCode::InvalidArgs
        );
        std::fs::write(h.vault.join("b.csv"), "1,3\n").unwrap();
        let mut more = args;
        more["files"] = json!("a.csv\nb.csv");
        call(&h, ipc::RUN_ONLINE, more).unwrap_err();
        let runs = h.chat.runs.lock().unwrap();
        assert_ne!(runs[0].1, runs[1].1);
    }

    // ---- folders of the home folder (ADR 2026-12-04) ----

    /// A host whose engine's home folder holds `.aws` (with a config file) and `.kube`.
    fn host_with_home() -> (Arc<FakeHost>, tempfile::TempDir) {
        host_with_home_over(&Keychain::default())
    }

    fn host_with_home_over(kc: &Keychain) -> (Arc<FakeHost>, tempfile::TempDir) {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().canonicalize().unwrap();
        for d in [".aws/sso/cache", ".kube"] {
            std::fs::create_dir_all(path.join(d)).unwrap();
        }
        std::fs::write(path.join(".aws/config"), "[default]\n").unwrap();
        (host_over_in(kc, true, Some(&path)), home)
    }

    #[test]
    fn a_run_with_folders_asks_the_card_with_them_and_shows_the_vault_files_apart() {
        let (h, _home) = host_with_home();
        std::fs::write(h.vault.join("a.csv"), "1,2\n").unwrap();
        let args = json!({
            "code": "echo \"cfg=$AWS_CONFIG_FILE\"; ls",
            "files": "a.csv\n~/.aws/sso/cache rw\n~/.aws",
            "online": false,
            "chat": "chat-1",
        });
        let e = call(&h, ipc::RUN_ONLINE, args.clone()).unwrap_err();
        assert_eq!(e.message, crate::pysandbox::secrets::WAITING);
        // the card is asked with the folders (sorted, with their modes), no network, and the
        // vault's files in `files` alone
        assert_eq!(
            h.chat.folders.lock().unwrap().as_slice(),
            [(
                vec!["~/.aws".to_string(), "~/.aws/sso/cache rw".to_string()],
                false
            )]
        );
        let runs = h.chat.runs.lock().unwrap();
        assert_eq!(runs[0].2["files"], "a.csv");
        drop(runs);
        // approved: it runs in the same app, with the variable and the staged file
        *h.chat.approved.lock().unwrap() = true;
        let out = call(&h, ipc::RUN_ONLINE, args).unwrap();
        assert_eq!(out["ok"], true, "{out}");
        let text = out["text"].as_str().unwrap();
        assert!(
            text.contains("cfg=") && text.contains(".aws/config"),
            "{text}"
        );
        assert!(text.contains("a.csv"), "{text}");
    }

    /// Where the sandbox runs offline only an online run is refused with the reason, by the app and
    /// not only by the command, and opens no card: no answer could run it.
    #[test]
    fn where_scripts_run_offline_only_an_online_run_is_refused_with_no_card() {
        struct Offline;
        impl crate::pysandbox::Sandbox for Offline {
            fn name(&self) -> &'static str {
                "offline"
            }
            fn check(&self) -> Result<(), String> {
                Ok(())
            }
            fn wrap(
                &self,
                policy: &crate::pysandbox::Policy,
                program: &Path,
                args: &[std::ffi::OsString],
            ) -> Result<crate::pysandbox::Wrapped, String> {
                crate::pysandbox::testkit::Passthrough.wrap(policy, program, args)
            }
            fn online(&self) -> bool {
                false
            }
        }
        let (mut h, _home) = host_with_home();
        let engine = Arc::get_mut(&mut h).map(|h| &mut h.engine);
        let engine = engine.and_then(Arc::get_mut).unwrap();
        engine.sandbox = Box::new(Offline);
        for more in [json!({}), json!({"secrets": "JIRA_TOKEN"})] {
            let mut args = json!({"code": "echo hi", "online": true, "chat": "chat-1"});
            let map = args.as_object_mut().unwrap();
            map.extend(more.as_object().unwrap().clone());
            let e = call(&h, ipc::RUN_ONLINE, args).unwrap_err();
            let said = e.message;
            assert!(
                said.contains("Python runs offline only here ("),
                "{more}: {said}"
            );
        }
        assert!(h.chat.runs.lock().unwrap().is_empty(), "no card");
        // what stays offline is still the user's to allow
        let e = call(
            &h,
            ipc::RUN_ONLINE,
            json!({"code": "echo hi", "files": "~/.kube", "online": false, "chat": "chat-1"}),
        )
        .unwrap_err();
        assert_eq!(e.message, crate::pysandbox::secrets::WAITING);
    }

    #[test]
    fn a_run_with_folders_and_no_secret_is_offline_unless_it_says_online() {
        use crate::plugin_secrets::SecretBackend;
        let kc = Keychain::default();
        kc.inner
            .set(
                crate::plugin_secrets::DOC_ACCOUNT,
                &json!({
                    "version": 2,
                    "secrets": {"API_KEY": "long-enough-value-1"},
                    "access": {"API_KEY": [crate::pysandbox::secrets::CONSUMER.id]},
                })
                .to_string(),
            )
            .unwrap();
        let (h, _home) = host_with_home_over(&kc);
        let run = |extra: serde_json::Value| {
            let mut args = json!({"code": "echo hi", "files": "~/.kube", "chat": "chat-1"});
            args.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            call(&h, ipc::RUN_ONLINE, args).unwrap_err();
        };
        run(json!({}));
        run(json!({"online": true}));
        run(json!({"online": false, "secrets": "API_KEY"}));
        // folders and a secret: the secret needs the network, so online unless it says not
        run(json!({"secrets": "API_KEY"}));
        let seen: Vec<bool> = h
            .chat
            .folders
            .lock()
            .unwrap()
            .iter()
            .map(|(_, online)| *online)
            .collect();
        assert_eq!(seen, [false, true, false, true]);
        // a run with no folders is online, as it always was
        let before = h.chat.folders.lock().unwrap().len();
        call(
            &h,
            ipc::RUN_ONLINE,
            json!({"code": "echo hi", "chat": "chat-1"}),
        )
        .unwrap_err();
        assert!(h.chat.folders.lock().unwrap()[before].1);
        // anything but a boolean is refused
        let e = call(
            &h,
            ipc::RUN_ONLINE,
            json!({"code": "echo hi", "online": "yes", "chat": "chat-1"}),
        )
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidArgs);
    }

    /// ADR 2026-12-11: an offline run that uses only the vault is the app's run with no card, even
    /// with an old vault ` rw` line; a `~/` folder still opens one.
    #[test]
    fn an_offline_run_in_the_vault_alone_opens_no_card_and_a_home_folder_still_does() {
        let (h, _home) = host_with_home();
        std::fs::write(h.vault.join("a.md"), "a").unwrap();
        for files in ["", "a.md"] {
            let out = call(
                &h,
                ipc::RUN_ONLINE,
                json!({"code": "echo hi", "files": files, "online": false, "chat": "chat-1"}),
            )
            .unwrap();
            assert_eq!(out["ok"], true, "{out}");
        }
        assert!(
            h.chat.folders.lock().unwrap().is_empty(),
            "no card for the vault"
        );
        let e = call(
            &h,
            ipc::RUN_ONLINE,
            json!({"code": "cat a.md", "files": "~/.kube", "online": false, "chat": "chat-1"}),
        )
        .unwrap_err();
        assert_eq!(e.message, crate::pysandbox::secrets::WAITING);
        assert_eq!(h.chat.folders.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_folder_that_may_not_be_granted_or_is_not_there_gets_no_card_and_nothing_runs() {
        let (h, _home) = host_with_home();
        let marker = h.vault.join("ran");
        let code = format!("touch {}", marker.display());
        for bad in [
            "~/.ssh",
            "~/.aws\n~/.config/gh rw",
            "~",
            "~/a/../.ssh",
            "~/.aws/../../etc",
            "~/missing",
        ] {
            let e = call(
                &h,
                ipc::RUN_ONLINE,
                json!({"code": code, "files": bad, "online": false, "chat": "chat-1"}),
            )
            .unwrap_err();
            assert_ne!(e.message, crate::pysandbox::secrets::WAITING, "{bad}");
            assert!(
                !e.message
                    .contains(&*h.engine.home.as_ref().unwrap().to_string_lossy()),
                "no path in {}",
                e.message
            );
        }
        assert!(h.chat.runs.lock().unwrap().is_empty(), "no card for any");
        assert!(!marker.exists());
    }

    /// The chat's saved tool results are the one folder of Claude Code's a run of that chat may
    /// read, with no card (decided 2026-12-16): read without naming them, or named (its `~/` or its
    /// absolute form, the folder or a file in it) and still no card, an offline run as a folder line
    /// makes it; refused for a chat that has none and for every other folder beside them, and never
    /// for writing.
    #[test]
    fn a_chats_saved_tool_results_are_read_with_no_card_and_nothing_else_of_claude_codes_folder_is()
    {
        let (h, home) = host_with_home();
        let home = home.path().canonicalize().unwrap();
        let results = ".claude/projects/-h-V/S/tool-results";
        std::fs::create_dir_all(home.join(results)).unwrap();
        std::fs::write(home.join(results).join("x.txt"), "saved").unwrap();
        std::fs::write(home.join(".claude/projects/-h-V/S.jsonl"), "t").unwrap();
        let x = home.join(results).join("x.txt");
        let go = |files: String| {
            call(
                &h,
                ipc::RUN_ONLINE,
                json!({"code": format!("cat {}", x.display()), "files": files, "chat": "chat-1"}),
            )
        };
        let folder = format!("~/{results}");
        // a chat whose agent saved none: never granted, no card
        let e = go(folder.clone()).unwrap_err();
        assert!(e.message.contains("is never granted"), "{}", e.message);
        *h.chat.results.lock().unwrap() = Some(results.to_string());
        for files in [
            folder.clone(),
            format!("{folder}/x.txt"),
            home.join(results).display().to_string(),
        ] {
            let out = go(files.clone()).unwrap();
            assert_eq!(out["ok"], true, "{files}: {out}");
            assert!(out["text"].as_str().unwrap().contains("saved"), "{out}");
        }
        assert!(h.chat.runs.lock().unwrap().is_empty(), "no card");
        for bad in [
            "~/.claude/projects/-h-V/S.jsonl".to_string(),
            "~/.claude/projects/-h-V".to_string(),
            "~/.claude/projects/-h-V/T/tool-results".to_string(),
            format!("{folder} rw"),
        ] {
            let e = go(bad.clone()).unwrap_err();
            assert!(e.message.contains("never granted"), "{bad}: {}", e.message);
        }
        assert!(h.chat.runs.lock().unwrap().is_empty(), "no card for any");
        // beside another folder, the card shows that folder alone
        let e = go(format!("{folder}\n~/.kube")).unwrap_err();
        assert_eq!(e.message, crate::pysandbox::secrets::WAITING);
        assert_eq!(
            h.chat.folders.lock().unwrap().as_slice(),
            [(vec!["~/.kube".to_string()], false)]
        );
        // offline: no row; online: the card's one fixed row (decided 2026-12-17)
        let e = call(
            &h,
            ipc::RUN_ONLINE,
            json!({"code": "echo hi", "online": true, "chat": "chat-1"}),
        )
        .unwrap_err();
        assert_eq!(e.message, crate::pysandbox::secrets::WAITING);
        assert_eq!(h.chat.reads.lock().unwrap().as_slice(), [false, true]);
    }

    /// A `files=` line that names a saved result of this chat before its folder exists (or a file
    /// under it that is not there) is no grant and asks nothing, and the run says the saved
    /// results are not readable; a run that names nothing says nothing when nothing is saved.
    #[test]
    fn a_named_saved_result_under_a_missing_folder_runs_and_says_it_is_not_readable() {
        let (h, _home) = host_with_home();
        *h.chat.results.lock().unwrap() = Some(".claude/projects/-h-V/S/tool-results".into());
        let run = |files: &str| {
            call(
                &h,
                ipc::RUN_ONLINE,
                json!({"code": "echo hi", "files": files, "online": false, "chat": "chat-1"}),
            )
            .unwrap()
        };
        let out = run("~/.claude/projects/-h-V/S/tool-results/x.txt");
        assert_eq!(out["ok"], true, "{out}");
        let text = out["text"].as_str().unwrap();
        assert!(
            text.contains(
                "saved tool results are not readable in this run: nothing is saved there yet"
            ),
            "{text}"
        );
        assert!(!text.contains("x.txt"), "{text}");
        let out = run("");
        assert!(
            !out["text"].as_str().unwrap().contains("saved tool results"),
            "{out}"
        );
        assert!(h.chat.runs.lock().unwrap().is_empty(), "no card");
    }

    /// A backend that saves no tool results (OpenCode: `BackendOps::saved_results` is `None`, so
    /// `ChatHandle::agent_results` is): no reach, no note, no card for a run that asks nothing,
    /// and Claude Code's folder stays never granted.
    #[test]
    fn a_backend_with_no_saved_results_gives_no_reach_no_note_and_no_card() {
        let (h, home) = host_with_home();
        let home = home.path().canonicalize().unwrap();
        let results = ".claude/projects/-h-V/S/tool-results";
        std::fs::create_dir_all(home.join(results)).unwrap();
        assert!(h.chat.results.lock().unwrap().is_none());
        let out = call(
            &h,
            ipc::RUN_ONLINE,
            json!({"code": "echo hi", "online": false, "chat": "chat-1"}),
        )
        .unwrap();
        assert_eq!(out["ok"], true, "{out}");
        assert!(
            !out["text"].as_str().unwrap().contains("saved tool results"),
            "{out}"
        );
        let e = call(
            &h,
            ipc::RUN_ONLINE,
            json!({"code": "echo hi", "files": format!("~/{results}"), "online": false, "chat": "chat-1"}),
        )
        .unwrap_err();
        assert!(e.message.contains("is never granted"), "{}", e.message);
        assert!(h.chat.runs.lock().unwrap().is_empty(), "no card");
    }

    /// A line the shell's own check refuses goes to the app all the same when the call is a chat's
    /// (only the app knows the chat's saved tool results), on the shell route and inside the app;
    /// with no chat it is refused here and nothing is sent.
    #[test]
    fn a_chats_call_sends_a_line_the_shell_refuses_to_the_app_and_a_plain_shell_does_not() {
        struct Link(std::sync::Mutex<Vec<String>>);
        impl crate::cli::AppLink for Link {
            fn call(
                &self,
                _: &Env,
                cmd: &str,
                _: Option<&Path>,
                _: crate::ipc::protocol::Routing,
                args: rmpv::Value,
            ) -> Result<rmpv::Value, crate::ipc::client::ClientError> {
                assert_eq!(cmd, ipc::RUN_ONLINE);
                let args = crate::cli::cmd_app::wire_to_json(args);
                self.0
                    .lock()
                    .unwrap()
                    .push(args["files"].as_str().unwrap_or("").to_string());
                Ok(
                    crate::ipc::protocol::to_wire(&json!({"ok": true, "text": "ran in the app"}))
                        .unwrap(),
                )
            }
        }
        let results = "files=~/.claude/projects/-h-V/S/tool-results";
        let vault = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let go = |env: &Env| {
            let argv = vec![
                format!("vault={}", vault.path().display()),
                "run_python".to_string(),
                "code=print(1)".to_string(),
                results.to_string(),
            ];
            execute_invocation(&crate::cli::args::parse(&argv).unwrap(), vault.path(), env)
        };
        let chat_call = || AgentCall {
            chat: Some("chat-1".into()),
            session: None,
            call: None,
            key: Some(TEST_KEY.into()),
            native_chat_bound: false,
        };
        // the shell route of a chat, and the tool served inside the app
        let shell = std::sync::Arc::new(Link(Default::default()));
        let mut env = Env::for_tests(Some(data.path().to_path_buf()));
        env.app = shell.clone();
        env.mcp.set(chat_call()).unwrap();
        let in_app = std::sync::Arc::new(Link(Default::default()));
        let app_env = Env::for_chat(
            data.path().to_path_buf(),
            "5328964b-5fe4-4e06-8843-5cf92bdc9e7c",
            crate::features::scope::Spawner::refusing(),
            in_app.clone(),
        );
        for (env, link) in [(&env, &shell), (&app_env, &in_app)] {
            let out = go(env);
            assert_eq!(out.code, crate::cli::EXIT_OK, "{}", out.stderr);
            assert!(out.stdout.contains("ran in the app"), "{}", out.stdout);
            assert_eq!(
                link.0.lock().unwrap().as_slice(),
                ["~/.claude/projects/-h-V/S/tool-results"]
            );
        }
        // a plain shell: refused by the rules, nothing sent
        let plain = std::sync::Arc::new(Link(Default::default()));
        let mut env = Env::for_tests(Some(data.path().to_path_buf()));
        env.app = plain.clone();
        let out = go(&env);
        assert_eq!(out.code, crate::cli::EXIT_USAGE, "{}", out.stderr);
        assert!(out.stderr.contains("is never granted"), "{}", out.stderr);
        assert!(plain.0.lock().unwrap().is_empty());
    }

    /// With no app to ask, a chat's line the rules refuse is refused by the shell's own check.
    #[test]
    fn the_shell_refuses_a_folder_that_may_not_be_granted_when_no_app_answers() {
        for bad in ["files=~/.ssh", "files=~/.aws rw\n~/.gnupg", "files=~"] {
            let out = run_cli(
                &["run_python", "code=print(1)", bad],
                Some(AgentCall {
                    chat: Some("chat-1".into()),
                    session: None,
                    call: None,
                    key: Some(TEST_KEY.into()),
                    native_chat_bound: false,
                }),
            );
            assert_ne!(out.code, crate::cli::EXIT_OK, "{bad}");
            // refused by the grammar, not by a missing app
            assert!(
                out.stderr.contains("never granted")
                    || out.stderr.contains("home folder itself")
                    || out.stderr.contains("read-only"),
                "{bad}: {}",
                out.stderr
            );
        }
    }

    /// The one-use ticket is the call's digest: it holds the folders and their modes.
    #[test]
    fn the_digest_of_a_run_holds_the_folders_so_another_set_is_another_call() {
        let (h, _home) = host_with_home();
        let go = |files: &str| {
            call(
                &h,
                ipc::RUN_ONLINE,
                json!({"code": "echo hi", "files": files, "online": false, "chat": "chat-1"}),
            )
            .unwrap_err();
        };
        go("~/.aws");
        go("~/.aws");
        go("~/.aws\n~/.aws/sso/cache rw");
        go("~/.aws\n~/.kube");
        let runs = h.chat.runs.lock().unwrap();
        assert_eq!(runs[0].1, runs[1].1);
        assert_ne!(runs[1].1, runs[2].1, "the mode");
        assert_ne!(runs[1].1, runs[3].1, "another folder");
    }

    /// ADR 2026-12-02 D8 follow-up: the Keychain's values are read once the run is approved, never
    /// for a run that is waiting on its card or was denied. The grants are still checked first, so
    /// a name that can never be used gets no card.
    #[test]
    fn a_waiting_or_denied_run_reads_no_value() {
        let (h, _) = host();
        // waiting: the card is open, the bound passes
        let e = call(&h, ipc::RUN_ONLINE, run_args("echo hi")).unwrap_err();
        assert_eq!(e.message, crate::pysandbox::secrets::WAITING);
        assert_eq!(h.chat.runs.lock().unwrap().len(), 1, "the card was asked");
        assert_eq!(h.store.value_reads(), 0, "a waiting run read no value");
        // denied during the wait
        patient(&h);
        let waiting = spawn_call(&h, ipc::RUN_ONLINE, run_args("echo hi"));
        until_waiting(&h, 2);
        assert!(h.chat.answer(CardAnswer::Said {
            text: "The user denied the secrets for the run; don't retry it".into(),
            ok: false,
        }));
        let out = waiting.join().unwrap().unwrap();
        assert_eq!(out["ok"], false, "{out}");
        assert_eq!(h.store.value_reads(), 0, "a denied run read no value");
        // an ungranted name is refused before the card, still without a read
        let before = h.chat.runs.lock().unwrap().len();
        call(
            &h,
            ipc::RUN_ONLINE,
            json!({"code": "x", "secrets": "UNGRANTED_KEY", "chat": "chat-1"}),
        )
        .unwrap_err();
        assert_eq!(h.chat.runs.lock().unwrap().len(), before, "no card");
        assert_eq!(h.store.value_reads(), 0);
        // approved: now the value is read, once, for the run
        *h.chat.approved.lock().unwrap() = true;
        let out = call(&h, ipc::RUN_ONLINE, run_args("echo hi")).unwrap();
        assert_eq!(out["ok"], true, "{out}");
        assert_eq!(h.store.value_reads(), 1);
    }

    /// A name the sandbox sets itself fails the name rule, which needs no value, so it is refused
    /// before any card even when it was granted before the rule existed.
    #[test]
    fn a_granted_reserved_name_gets_no_card_and_no_value_read() {
        use crate::plugin_secrets::SecretBackend;
        let kc = Keychain::default();
        kc.inner
            .set(
                crate::plugin_secrets::DOC_ACCOUNT,
                &json!({
                    "version": 2,
                    "secrets": {"PYTHON_KEY": "long-enough-value-1"},
                    "access": {"PYTHON_KEY": [crate::pysandbox::secrets::CONSUMER.id]},
                })
                .to_string(),
            )
            .unwrap();
        let h = host_over(&kc, true);
        *h.chat.approved.lock().unwrap() = true;
        let e = call(
            &h,
            ipc::RUN_ONLINE,
            json!({"code": "echo hi", "secrets": "PYTHON_KEY", "chat": "chat-1"}),
        )
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidArgs, "{e}");
        assert!(e.message.contains("PYTHON_KEY"), "{e}");
        assert!(h.chat.runs.lock().unwrap().is_empty(), "no card");
        assert_eq!(h.store.value_reads(), 0);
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
        // the rules need the value, so they apply after the approval: the card was asked once and
        // the value never left the run
        assert_eq!(h.chat.runs.lock().unwrap().len(), 1);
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
            .find(|c| c.name() == ipc::RUN_ONLINE)
            .unwrap();
        let e = call_in(&h, cmd, &other, run_args("echo hi")).unwrap_err();
        assert_eq!(e.code, ErrorCode::NotFound);
        assert!(h.chat.runs.lock().unwrap().is_empty());
        let ask = ipc::COMMANDS.iter().find(|c| c.name() == ipc::ASK).unwrap();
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
            second: Mutex::default(),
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
            json!({"chat": "chat-1", "name": "UNGRANTED_KEY", "reason": reason, "hint": "go\u{2066}here\u{FEFF}"}),
        )
        .unwrap();
        let asked = h.chat.asked.lock().unwrap();
        let (_, reason, hint, _, _) = &asked[0];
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
        let args = json!({"chat": "chat-1", "name": "UNGRANTED_KEY", "reason": "to update the sprint", "hint": "Account settings"});
        call(&h, ipc::ASK, args).unwrap();
        assert_eq!(
            h.chat.asked.lock().unwrap().as_slice(),
            [(
                "UNGRANTED_KEY".to_string(),
                "to update the sprint".to_string(),
                Some("Account settings".to_string()),
                true,
                false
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

    /// Addendum of 2026-12-03: one call with several names opens one card with one row each; the
    /// one-name form still does; six names, a repeat, a bad name and a mix of the two forms are
    /// refused before any card opens.
    #[test]
    fn one_call_of_several_names_opens_one_card_and_bad_lists_open_none() {
        let (h, _) = host();
        let list = r#"[{"name":"DD_API_KEY","reason":"queries"},{"name":"UNGRANTED_KEY","reason":"sync","hint":"Account"}]"#;
        call(&h, ipc::ASK, json!({"chat": "chat-1", "secrets": list})).unwrap();
        assert_eq!(h.chat.cards.lock().unwrap().as_slice(), [2]);
        {
            let asked = h.chat.asked.lock().unwrap();
            assert_eq!(asked[0].0, "DD_API_KEY");
            assert!(!asked[0].3, "not stored");
            assert_eq!(asked[1].0, "UNGRANTED_KEY");
            assert!(asked[1].3, "stored: grant or replace");
            assert_eq!(asked[1].2.as_deref(), Some("Account"));
        }
        // the one-name form is a card of one
        call(
            &h,
            ipc::ASK,
            json!({"chat": "chat-1", "name": "NEW_KEY", "reason": "r"}),
        )
        .unwrap();
        assert_eq!(h.chat.cards.lock().unwrap().as_slice(), [2, 1]);
        let six = (0..6)
            .map(|i| format!(r#"{{"name":"K{i}_KEY","reason":"r"}}"#))
            .collect::<Vec<_>>()
            .join(",");
        for bad in [
            json!({"chat": "chat-1", "secrets": format!("[{six}]")}),
            json!({"chat": "chat-1", "secrets": r#"[{"name":"A_KEY","reason":"r"},{"name":"A_KEY","reason":"r"}]"#}),
            json!({"chat": "chat-1", "secrets": r#"[{"name":"bad","reason":"r"}]"#}),
            json!({"chat": "chat-1", "secrets": "[]"}),
            json!({"chat": "chat-1", "secrets": list, "name": "X_KEY", "reason": "r"}),
        ] {
            assert_eq!(
                call(&h, ipc::ASK, bad.clone()).unwrap_err().code,
                ErrorCode::InvalidArgs,
                "{bad}"
            );
        }
        assert_eq!(
            h.chat.cards.lock().unwrap().len(),
            2,
            "no card for a bad list"
        );
        assert!(!format!("{:?}", h.chat.asked.lock().unwrap()).contains(SENTINEL));
    }

    /// The `writer` side checks the same list before it asks the app, and the tool says how to ask
    /// for several.
    #[test]
    fn the_tool_teaches_several_at_once_and_takes_its_list_on_stdin() {
        let spec = cli::COMMANDS
            .iter()
            .find(|c| c.name == "ask_user_for_secret")
            .unwrap();
        assert!(spec.summary.contains("ONE call"));
        assert!(spec
            .params
            .iter()
            .any(|p| p.name == "secrets" && p.stdin && p.verbatim));
        assert!(spec.params.iter().all(|p| !p.required));
    }

    // ---- the call waits for the card (ADR 2026-12-02, addendum D8) --------------------------

    use crate::ipc::CardAnswer;

    /// A call run on a thread of its own (the fake's wait is a real async wait), the card's
    /// answer given by the test.
    fn spawn_call(
        h: &Arc<FakeHost>,
        name: &'static str,
        args: Value,
    ) -> std::thread::JoinHandle<Result<Value, IpcError>> {
        let h = Arc::clone(h);
        std::thread::spawn(move || call(&h, name, args))
    }

    /// Waits until `n` calls wait on a card.
    fn until_waiting(h: &FakeHost, n: usize) {
        let start = std::time::Instant::now();
        while h.chat.signals.lock().unwrap().len() < n {
            assert!(
                start.elapsed() < crate::test_script::PATIENCE,
                "no call is waiting"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    fn patient(h: &FakeHost) {
        *h.chat.limit.lock().unwrap() = std::time::Duration::from_secs(30);
    }

    #[test]
    fn an_approved_run_happens_in_the_same_call_and_its_report_is_the_answer() {
        let (h, _) = host();
        patient(&h);
        let waiting = spawn_call(&h, ipc::RUN_ONLINE, run_args("echo \"token=$JIRA_TOKEN\""));
        until_waiting(&h, 1);
        assert!(h.chat.runs.lock().unwrap().len() == 1, "one card asked");
        // the user approves: the one-shot ticket is in place, the signal reaches the call
        *h.chat.approved.lock().unwrap() = true;
        assert!(
            h.chat.answer(CardAnswer::Approved),
            "a call took the answer"
        );
        let out = waiting.join().unwrap().unwrap();
        assert_eq!(out["ok"], true, "{out}");
        assert!(out["text"].as_str().unwrap().contains("token=[JIRA_TOKEN]"));
        assert!(!out.to_string().contains(SENTINEL));
        assert_eq!(h.chat.runs.lock().unwrap().len(), 2, "asked again, granted");
        assert_eq!(
            h.chat.lost.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "a call that returned its report loses nothing"
        );
    }

    /// ADR 2026-12-15, review fix 2: a run with a secret, called in-process, opens its card in the
    /// carrying chat, waits for the approval and answers with the run's report, in one call.
    #[test]
    fn an_in_process_run_with_a_secret_waits_for_its_card_and_answers_with_the_report() {
        let (h, _) = host();
        patient(&h);
        // the settings the tool reads: the network is on, as the engine's are
        let data = tempfile::tempdir().unwrap();
        std::fs::write(data.path().join("config"), "agent.python.network = true\n").unwrap();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(1)
            .build()
            .unwrap();
        let link = crate::ipc::server::DirectLink {
            dispatcher: Arc::new(crate::ipc::server::Dispatcher::new(
                crate::ipc::Registry::new(ipc::COMMANDS.iter()),
                h.clone(),
            )),
            runtime: rt.handle().clone(),
            caller: crate::ipc::InAppCaller {
                chat: "chat-1".into(),
                tool_call: Some("toolu_1".into()),
            },
            alive: Arc::new(|| true),
        };

        let argv = vec![
            format!("vault={}", h.vault.display()),
            "run_python".to_string(),
            "code=echo \"token=$JIRA_TOKEN\"".to_string(),
            "secrets=JIRA_TOKEN".to_string(),
        ];
        let inv = crate::cli::args::parse(&argv).unwrap();
        let out = std::thread::scope(|s| {
            let waiting = s.spawn(|| {
                let env = Env::for_chat(
                    data.path().to_path_buf(),
                    "chat-1",
                    crate::features::scope::Spawner::refusing(),
                    Arc::new(link),
                );
                execute_invocation(&inv, &h.vault, &env)
            });
            until_waiting(&h, 1);
            *h.chat.approved.lock().unwrap() = true;
            assert!(h.chat.answer(CardAnswer::Approved));
            waiting.join().unwrap()
        });
        assert_eq!(out.code, crate::cli::EXIT_OK, "{}", out.stderr);
        assert!(out.stdout.contains("token=[JIRA_TOKEN]"), "{}", out.stdout);
        assert!(!out.stdout.contains(SENTINEL));
    }

    /// The caller goes away after the user approved, while the run goes on (a blocking run cannot
    /// be stopped): the chat is told once that the output was lost, and not for a call that ended.
    #[test]
    fn a_caller_that_ends_after_the_approval_tells_the_chat_once_its_output_was_lost() {
        let (h, _) = host();
        patient(&h);
        let marker = h.vault.join("started");
        let code = format!("touch {}; sleep 2", marker.display());
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let cmd = ipc::COMMANDS
                .iter()
                .find(|c| c.name() == ipc::RUN_ONLINE)
                .unwrap();
            let mut set = tokio::task::JoinSet::new();
            set.spawn(call_future(&h, cmd, &h.vault.clone(), run_args(&code)));
            while h.chat.signals.lock().unwrap().is_empty() {
                tokio::task::yield_now().await;
            }
            *h.chat.approved.lock().unwrap() = true;
            assert!(h.chat.answer(CardAnswer::Approved));
            // pass 1 is running: the script has started
            let start = std::time::Instant::now();
            while !marker.exists() {
                assert!(
                    start.elapsed() < crate::test_script::PATIENCE,
                    "the run did not start"
                );
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            assert_eq!(h.chat.lost.load(std::sync::atomic::Ordering::SeqCst), 0);
            set.abort_all();
            while set.join_next().await.is_some() {}
            assert_eq!(
                h.chat.lost.load(std::sync::atomic::Ordering::SeqCst),
                1,
                "exactly one note"
            );
        });
    }

    /// A retry of a request whose approval a waiting call holds is told so: no card, no run.
    #[test]
    fn a_retry_while_a_waiting_call_holds_the_approval_is_told_so_and_runs_nothing() {
        let (h, _) = host();
        *h.chat.held.lock().unwrap() = true;
        let marker = h.vault.join("ran");
        let code = format!("touch {}", marker.display());
        let out = call(&h, ipc::RUN_ONLINE, run_args(&code)).unwrap();
        assert_eq!(out["text"], crate::ipc::CARD_HELD_TEXT);
        assert_eq!(out["ok"], true);
        assert!(!marker.exists());
        assert_eq!(h.chat.cards.lock().unwrap().len(), 0, "no card");
    }

    /// Waits until the chat's agent has heard `n` late outcomes.
    fn until_told(h: &FakeHost, n: usize) -> Vec<String> {
        let start = std::time::Instant::now();
        loop {
            let told = h.chat.late.lock().unwrap().clone();
            if told.len() >= n {
                return told;
            }
            assert!(
                start.elapsed() < crate::test_script::PATIENCE,
                "the agent was not told"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// A late approval that the route's remaining time cannot cover does not run inline and does
    /// not ask the agent to call again: the run goes on in Writer (the ticket is minted) and the
    /// agent hears its output as a note.
    #[test]
    fn a_late_approval_the_routes_time_cannot_cover_runs_after_the_call_and_the_agent_is_told() {
        let (h, _) = host();
        patient(&h);
        // a shell-like limit the default 30 s script cannot fit in once the wait has begun
        *h.chat.route_limit.lock().unwrap() = Some(std::time::Duration::from_secs(10));
        let marker = h.vault.join("ran");
        let code = format!("touch {}; echo done-late", marker.display());
        let waiting = spawn_call(&h, ipc::RUN_ONLINE, run_args(&code));
        until_waiting(&h, 1);
        *h.chat.approved.lock().unwrap() = true;
        assert!(h.chat.answer(CardAnswer::Approved));
        let out = waiting.join().unwrap().unwrap();
        let said = out["text"].as_str().unwrap();
        assert!(said.contains("you get its output in a message"), "{out}");
        assert!(!said.contains("call run_python again"), "{out}");
        // the user did approve this one, and the call says so; the later note claims nothing
        assert!(said.starts_with("The user approved this run"), "{out}");
        let told = until_told(&h, 1);
        assert!(
            told[0].contains("succeeded") && told[0].contains("done-late"),
            "{told:?}"
        );
        assert!(!told[0].contains("approved"), "{told:?}");
        assert!(marker.exists(), "it ran, once");
        assert_eq!(h.chat.late.lock().unwrap().len(), 1);
    }

    /// A run approved with no card (an allowance) that the route's time cannot cover is not run
    /// inline, where the route would cut it: it goes on after the call on the grant it took (asked
    /// once, never twice) and the agent hears its output as a note.
    #[test]
    fn a_run_approved_with_no_card_that_the_routes_time_cannot_cover_runs_after_the_call() {
        let (h, _) = host();
        *h.chat.approved.lock().unwrap() = true;
        *h.chat.route_limit.lock().unwrap() = Some(std::time::Duration::from_secs(10));
        let out = call(&h, ipc::RUN_ONLINE, run_args("echo done-after")).unwrap();
        let said = out["text"].as_str().unwrap();
        assert!(said.contains("you get its output in a message"), "{out}");
        // nobody approved this one (a remembered grant covered it): no sentence says someone did
        assert!(!said.contains("approved"), "{out}");
        let told = until_told(&h, 1);
        assert!(
            told[0].contains("succeeded") && told[0].contains("done-after"),
            "{told:?}"
        );
        assert!(!told[0].contains("approved"), "{told:?}");
        assert_eq!(h.chat.runs.lock().unwrap().len(), 1, "asked once");
        // a run that fits the route's time runs in the call
        *h.chat.route_limit.lock().unwrap() = None;
        let out = call(&h, ipc::RUN_ONLINE, run_args("echo inline")).unwrap();
        assert!(out["text"].as_str().unwrap().contains("inline"), "{out}");
    }

    /// A late run whose token fired before it began (a Stop between the call and its pass) is a
    /// stopped run: the agent hears nothing, where it used to be told "the chat ended".
    #[test]
    fn a_late_run_stopped_before_it_starts_tells_the_agent_nothing() {
        let (h, _) = host();
        *h.chat.approved.lock().unwrap() = true;
        *h.chat.route_limit.lock().unwrap() = Some(std::time::Duration::from_secs(10));
        // the call's own pass (it asks nothing and defers) runs; the Stop comes before the late one
        *h.chat.run_token.lock().unwrap() = Some(Default::default());
        *h.chat.stopped_from.lock().unwrap() = Some(1);
        let marker = h.vault.join("ran");
        let code = format!("touch {}", marker.display());
        let out = call(&h, ipc::RUN_ONLINE, run_args(&code)).unwrap();
        assert!(out["text"]
            .as_str()
            .unwrap()
            .contains("you get its output in a message"));
        std::thread::sleep(std::time::Duration::from_millis(600));
        assert!(
            h.chat.late.lock().unwrap().is_empty(),
            "a stop says nothing"
        );
        assert!(!marker.exists(), "nothing ran");
    }

    /// A chat with no place left for a run (4 are going) refuses the call by name, before its
    /// approval is asked and before anything is staged: no card, no question, nothing runs.
    #[test]
    fn a_call_the_chat_has_no_place_for_is_refused_by_name_with_no_card() {
        let (h, _) = host();
        *h.chat.approved.lock().unwrap() = true;
        let sentence = "4 runs are already going in this chat; wait for one to finish";
        *h.chat.no_place.lock().unwrap() = Some(sentence.into());
        let marker = h.vault.join("ran");
        let code = format!("touch {}", marker.display());
        let e = call(&h, ipc::RUN_ONLINE, run_args(&code)).unwrap_err();
        assert_eq!(e.message, sentence);
        assert!(!marker.exists());
        assert_eq!(h.chat.cards.lock().unwrap().len(), 0, "no card");
        assert_eq!(h.chat.runs.lock().unwrap().len(), 0, "nothing asked");
        // a place came back: the same call runs
        *h.chat.no_place.lock().unwrap() = None;
        let out = call(&h, ipc::RUN_ONLINE, run_args("echo went")).unwrap();
        assert!(out["text"].as_str().unwrap().contains("went"), "{out}");
    }

    /// A grant a deferred pass carried is for the call it was taken for: another call (its digest
    /// differs) is asked as any call is.
    #[test]
    fn a_carried_grant_is_spent_only_by_the_call_it_was_taken_for() {
        use crate::pysandbox::secrets::{Approver, RunCall};
        let (h, _) = host();
        let host: Arc<dyn Host> = h.clone();
        let chat: Arc<dyn ChatHandle> = h.chat.clone();
        let approver = |digest: &str| {
            let carried: ipc::Carried = Default::default();
            *carried.lock().unwrap() = Some(ipc::CarriedGrant {
                digest: digest.into(),
                read_only: vec![],
                sockets: vec![],
            });
            ipc::AppApprover {
                host: host.clone(),
                chat: chat.clone(),
                route: crate::ipc::ToolRoute::Agent,
                tool_call: None,
                parked: Default::default(),
                owner: false,
                read_only: Default::default(),
                sockets: Default::default(),
                defer: false,
                carried,
            }
        };
        let call_of = |digest: &'static str| RunCall {
            names: &[],
            folders: &[],
            online: true,
            digest,
            code: "print(1)",
            requirements: &[],
            files: &[],
            timeout_secs: 30,
            info: Default::default(),
        };
        // the call the grant was taken for runs on it, asking nothing
        assert!(approver("d1").approve(&call_of("d1")).is_ok());
        assert_eq!(h.chat.runs.lock().unwrap().len(), 0);
        // another call is asked (the chat here answers with a card to wait on)
        let _ = approver("d1").approve(&call_of("d2"));
        assert_eq!(
            h.chat.runs.lock().unwrap().len(),
            1,
            "asked, as any call is"
        );
    }

    /// The wait ran out with the card open: the call says it is still waiting and not to call
    /// again; the user's later approval runs the script once and the agent hears the output.
    #[test]
    fn an_approval_after_the_wait_runs_the_script_and_the_agent_hears_its_output() {
        let (h, _) = host();
        let marker = h.vault.join("ran");
        let code = format!("touch {}; echo late-output", marker.display());
        let e = call(&h, ipc::RUN_ONLINE, run_args(&code)).unwrap_err();
        assert_eq!(e.message, crate::pysandbox::secrets::WAITING);
        assert!(!marker.exists(), "nothing ran in the call");
        *h.chat.approved.lock().unwrap() = true;
        assert!(
            h.chat.answer(CardAnswer::Approved),
            "the call's wait took it"
        );
        let told = until_told(&h, 1);
        assert!(told[0].contains("late-output"), "{told:?}");
        assert!(!told[0].contains("call run_python again"), "{told:?}");
        assert!(marker.exists());
        assert_eq!(h.chat.late.lock().unwrap().len(), 1, "told once");
        assert_eq!(h.chat.runs.lock().unwrap().len(), 2, "asked, then granted");
    }

    /// A refusal after the wait is told as the refusal, and nothing runs.
    #[test]
    fn a_refusal_after_the_wait_is_told_and_nothing_runs() {
        let (h, _) = host();
        let marker = h.vault.join("ran");
        let code = format!("touch {}", marker.display());
        call(&h, ipc::RUN_ONLINE, run_args(&code)).unwrap_err();
        assert!(h.chat.answer(CardAnswer::Said {
            text: "The user denied the run; don't retry it.".into(),
            ok: false
        }));
        let told = until_told(&h, 1);
        assert!(told[0].contains("don't retry"), "{told:?}");
        assert!(!marker.exists());
    }

    #[test]
    fn a_denied_stopped_or_ended_run_answers_with_the_line_and_runs_nothing() {
        for line in [
            "The user denied the secrets for the run; don't retry it, ask them what they want instead.",
            "Cancelled: the user stopped the turn",
            crate::ipc::CHAT_ENDED_TEXT,
        ] {
            let (h, _) = host();
            patient(&h);
            let marker = h.vault.join("ran");
            let code = format!("touch {}", marker.display());
            let waiting = spawn_call(&h, ipc::RUN_ONLINE, run_args(&code));
            until_waiting(&h, 1);
            assert!(h.chat.answer(CardAnswer::Said {
                text: line.into(),
                ok: false
            }));
            let out = waiting.join().unwrap().unwrap();
            assert_eq!(out["ok"], false);
            assert_eq!(out["text"], line);
            assert!(!marker.exists(), "{line}");
        }
    }

    #[test]
    fn ask_user_for_secret_returns_which_names_were_added() {
        let (h, _) = host();
        patient(&h);
        let list = r#"[{"name":"DD_API_KEY","reason":"a"},{"name":"DD_APP_KEY","reason":"b"}]"#;
        let waiting = spawn_call(&h, ipc::ASK, json!({"chat": "chat-1", "secrets": list}));
        until_waiting(&h, 1);
        let line = "The user added `DD_API_KEY`; `DD_APP_KEY` was not added.";
        assert!(h.chat.answer(CardAnswer::Said {
            text: line.into(),
            ok: true
        }));
        let out = waiting.join().unwrap().unwrap();
        assert_eq!(out["answer"], line);
        assert_eq!(out["asked"], json!(["DD_API_KEY", "DD_APP_KEY"]));
        assert_eq!(out["ok"], true);
        // past the bound: asked, no answer yet
        *h.chat.limit.lock().unwrap() = std::time::Duration::from_millis(20);
        let out = call(
            &h,
            ipc::ASK,
            json!({"chat": "chat-1", "name": "NEW_KEY", "reason": "r"}),
        )
        .unwrap();
        assert!(out.get("answer").is_none(), "{out}");
        assert_eq!(out["asked"], json!(["NEW_KEY"]));
    }

    #[test]
    fn ask_for_an_already_granted_secret_opens_no_card_and_succeeds() {
        let (h, _) = host();
        patient(&h);
        // JIRA_TOKEN is granted to the agent consumer in the fixture host: answered at once
        let out = call(
            &h,
            ipc::ASK,
            json!({"chat": "chat-1", "name": "JIRA_TOKEN", "reason": "r"}),
        )
        .unwrap();
        assert_eq!(out["ok"], true);
        assert!(
            out["answer"].as_str().unwrap().contains("already granted"),
            "{out}"
        );
        assert_eq!(out["asked"], json!(["JIRA_TOKEN"]));
        assert!(
            h.chat.cards.lock().unwrap().is_empty(),
            "no card was opened"
        );
        // mixed: the granted name needs no card, the new one gets one card with one row
        let list = r#"[{"name":"JIRA_TOKEN","reason":"a"},{"name":"NEW_KEY","reason":"b"}]"#;
        let waiting = spawn_call(&h, ipc::ASK, json!({"chat": "chat-1", "secrets": list}));
        until_waiting(&h, 1);
        let asked = h.chat.asked.lock().unwrap().clone();
        assert_eq!(
            asked.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
            ["NEW_KEY"],
            "only the ungranted secret is asked for"
        );
        assert!(h.chat.answer(CardAnswer::Said {
            text: "The user added `NEW_KEY`.".into(),
            ok: true
        }));
        let out = waiting.join().unwrap().unwrap();
        let answer = out["answer"].as_str().unwrap();
        assert!(answer.contains("already granted"), "{answer}");
        assert!(answer.contains("The user added "), "{answer}");
        assert!(answer.contains("NEW_KEY"), "{answer}");
        assert_eq!(out["asked"], json!(["JIRA_TOKEN", "NEW_KEY"]));
    }

    /// Issue #79: an explicit update request for a secret the agent is already granted in this
    /// project is not short-circuited: it opens the card with an update row (Replace… only), and
    /// the answer says whether it was updated, never a value.
    #[test]
    fn an_update_request_for_a_granted_secret_opens_the_card_and_reports_updated() {
        let (h, _) = host();
        patient(&h);
        let waiting = spawn_call(
            &h,
            ipc::ASK,
            json!({
                "chat": "chat-1",
                "name": "JIRA_TOKEN",
                "reason": "the GitHub API returned 401; the token may have expired",
                "update": true
            }),
        );
        until_waiting(&h, 1);
        {
            let asked = h.chat.asked.lock().unwrap().clone();
            assert_eq!(
                asked,
                [(
                    "JIRA_TOKEN".to_string(),
                    "the GitHub API returned 401; the token may have expired".to_string(),
                    None,
                    true,
                    true
                )],
                "the card asks for the granted secret as an update (stored, replace only)"
            );
        }
        let line = "The user updated `JIRA_TOKEN`.";
        assert!(h.chat.answer(CardAnswer::Said {
            text: line.into(),
            ok: true
        }));
        let out = waiting.join().unwrap().unwrap();
        assert_eq!(out["ok"], true);
        assert_eq!(out["answer"], line);
        assert_eq!(out["asked"], json!(["JIRA_TOKEN"]));
        assert!(!out.to_string().contains(SENTINEL));
        // the list form carries the same intent per item (and the flag applies to the call's items)
        let list = r#"[{"name":"JIRA_TOKEN","reason":"rotated","update":true}]"#;
        let out = call(&h, ipc::ASK, json!({"chat": "chat-1", "secrets": list})).unwrap();
        assert!(out.get("answer").is_none(), "timed out waiting, card stays");
        assert!(
            h.chat.asked.lock().unwrap().last().unwrap().4,
            "the item asked for an update"
        );
    }

    /// Issue #79: an update request for a missing secret behaves like a normal ask (Save…), and
    /// for a stored secret the agent is not granted here it is an ordinary ask too (the user
    /// decides whether to grant it), so an update never adds a grant by itself.
    #[test]
    fn an_update_request_for_an_ungranted_secret_is_an_ordinary_ask() {
        let (h, _) = host();
        patient(&h);
        for (name, stored) in [("NEW_KEY", false), ("UNGRANTED_KEY", true)] {
            let waiting = spawn_call(
                &h,
                ipc::ASK,
                json!({"chat": "chat-1", "name": name, "reason": "why", "update": true}),
            );
            until_waiting(&h, 1);
            let asked = h.chat.asked.lock().unwrap().clone();
            let (asked_name, _, _, exists, update) = asked.last().unwrap().clone();
            assert_eq!(asked_name, name);
            assert_eq!(exists, stored, "{name}");
            assert!(!update, "{name}: an ungranted name is not an update row");
            let line = if stored {
                "The user added `UNGRANTED_KEY`."
            } else {
                "The user added `NEW_KEY`."
            };
            assert!(h.chat.answer(CardAnswer::Said {
                text: line.into(),
                ok: true
            }));
            let out = waiting.join().unwrap().unwrap();
            assert_eq!(out["answer"], line, "{name}");
            assert_eq!(out["asked"], json!([name]));
        }
        // the ungranted stored secret is still not granted to the agent (nothing was changed here)
        assert!(!h
            .store
            .names_granted_in(
                &crate::pysandbox::secrets::CONSUMER,
                Some(&h.chat.root.join("P").to_string_lossy())
            )
            .unwrap()
            .contains(&"UNGRANTED_KEY".to_string()));
    }

    /// The update flag is part of the call's identity: every form that asks the same update
    /// digests the same, and an update ask differs from an add of the same name.
    #[test]
    fn the_update_flag_digests_with_the_ask() {
        let cmd = ipc::COMMANDS.iter().find(|c| c.name() == ipc::ASK).unwrap();
        let updated = super::asks::parse(
            Some(r#"[{"name":"K","reason":"r","update":true}]"#),
            None,
            None,
            None,
            false,
        )
        .unwrap();
        let mut compact = serde_json::Map::new();
        compact.insert("secrets".into(), json!(super::asks::to_json(&updated)));
        let req = crate::ipc::call_digest::digest_of_request(
            cmd.descriptor(),
            &crate::ipc::protocol::to_wire(&compact).unwrap(),
        )
        .unwrap();
        for model in [
            json!({"name": "K", "reason": "r", "update": true}),
            json!({"secrets": "[{\"name\":\"K\",\"reason\":\"r\"}]", "update": true}),
            json!({"secrets": "[{\"name\":\"K\",\"reason\":\"r\",\"update\":true}]"}),
        ] {
            let stream =
                crate::ipc::call_digest::digest_of_tool_input("ask_user_for_secret", &model)
                    .unwrap();
            assert_eq!(req.1, stream, "{model}");
        }
        let added = super::asks::parse(None, Some("K"), Some("r"), None, false).unwrap();
        let mut plain = serde_json::Map::new();
        plain.insert("secrets".into(), json!(super::asks::to_json(&added)));
        let plain = crate::ipc::call_digest::digest_of_request(
            cmd.descriptor(),
            &crate::ipc::protocol::to_wire(&plain).unwrap(),
        )
        .unwrap();
        assert_ne!(plain.1, req.1, "an update is not an add");
    }

    #[test]
    fn both_ask_forms_digest_to_the_same_call() {
        // the binding canonicalizes the ask (ipc call_digest): every form the model may use
        // digests as the compact request the CLI forwards, whatever the whitespace, trimming
        // or blank fields around it
        let cmd = ipc::COMMANDS.iter().find(|c| c.name() == ipc::ASK).unwrap();
        let compact = |asks: &[super::asks::Ask]| {
            let mut m = serde_json::Map::new();
            m.insert("secrets".into(), json!(super::asks::to_json(asks)));
            m
        };
        let cases = [
            json!({"name": "K", "reason": " r ", "hint": ""}),
            json!({"name": "K", "reason": "r"}),
            json!({"secrets": "  ", "name": "K", "reason": "r"}),
            json!({"secrets": "[{\"name\":\"K\",\"reason\":\"r\"}]"}),
        ];
        for model in cases {
            let text = |k: &str| model.get(k).and_then(Value::as_str);
            let asks = super::asks::parse(
                text("secrets"),
                text("name"),
                text("reason"),
                text("hint"),
                false,
            )
            .unwrap();
            let stream =
                crate::ipc::call_digest::digest_of_tool_input("ask_user_for_secret", &model)
                    .unwrap();
            let req = crate::ipc::call_digest::digest_of_request(
                cmd.descriptor(),
                &crate::ipc::protocol::to_wire(&compact(&asks)).unwrap(),
            )
            .unwrap();
            assert_eq!(req.0, "ask_user_for_secret");
            assert_eq!(req.1, stream, "{model}");
        }
        // a list padded past the socket limit digests as its compact form too
        let mut padded = " ".repeat(300 * 1024);
        padded.push_str("[{\"name\":\"K\",\"reason\":\"r\"}]");
        let model = json!({"secrets": padded});
        let asks = super::asks::parse(Some(&padded), None, None, None, false).unwrap();
        let stream =
            crate::ipc::call_digest::digest_of_tool_input("ask_user_for_secret", &model).unwrap();
        let req = crate::ipc::call_digest::digest_of_request(
            cmd.descriptor(),
            &crate::ipc::protocol::to_wire(&compact(&asks)).unwrap(),
        )
        .unwrap();
        assert_eq!(req.1, stream);
    }

    /// No thread is held per waiting call: two hundred calls wait on a runtime of ONE thread (a
    /// blocked thread each would never let the others start), and all finish on their answers.
    #[test]
    fn many_waiting_calls_hold_no_thread() {
        let (h, _) = host();
        patient(&h);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let mut set = tokio::task::JoinSet::new();
            for i in 0..200 {
                let cmd = ipc::COMMANDS.iter().find(|c| c.name() == ipc::ASK).unwrap();
                let args = json!({"chat": "chat-1", "name": format!("K{i}_KEY"), "reason": "r"});
                set.spawn(call_future(&h, cmd, &h.vault.clone(), args));
            }
            let start = std::time::Instant::now();
            while h.chat.signals.lock().unwrap().len() < 200 {
                assert!(
                    start.elapsed() < crate::test_script::PATIENCE,
                    "the calls did not all wait"
                );
                tokio::task::yield_now().await;
            }
            h.chat.answer(CardAnswer::Said {
                text: "done".into(),
                ok: true,
            });
            let mut done = 0;
            while let Some(r) = set.join_next().await {
                assert_eq!(r.unwrap().unwrap()["answer"], "done");
                done += 1;
            }
            assert_eq!(done, 200);
        });
    }

    /// A caller that goes away mid-wait (the server drops the call's future): the wait is dropped
    /// with it, so the user's later approval finds no taker (the session sends it as a note), and
    /// nothing runs: the engine is not asked a second time.
    #[test]
    fn a_dropped_call_takes_no_answer_and_runs_nothing() {
        let (h, _) = host();
        patient(&h);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let cmd = ipc::COMMANDS
                .iter()
                .find(|c| c.name() == ipc::RUN_ONLINE)
                .unwrap();
            let mut set = tokio::task::JoinSet::new();
            set.spawn(call_future(&h, cmd, &h.vault.clone(), run_args("echo hi")));
            while h.chat.signals.lock().unwrap().is_empty() {
                tokio::task::yield_now().await;
            }
            set.abort_all();
            while set.join_next().await.is_some() {}
            // the engine's blocking pass may still be finishing: the wait is dropped when it ends
            let start = std::time::Instant::now();
            while !h.chat.signals.lock().unwrap().iter().all(|t| t.is_closed()) {
                assert!(
                    start.elapsed() < crate::test_script::PATIENCE,
                    "the wait was not dropped"
                );
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            *h.chat.approved.lock().unwrap() = true;
            assert!(
                !h.chat.answer(CardAnswer::Approved),
                "nobody waits any more: the answer is the session's note"
            );
            assert_eq!(
                h.chat.runs.lock().unwrap().len(),
                1,
                "one ask, no second pass"
            );
        });
    }

    /// The same on the skill-script route (the point `agent.skill-script`): the point's blocking
    /// part only decides and hands back the part that waits, which is awaited on the async side. Two
    /// hundred such calls wait on a runtime of ONE thread, and every blocking part has returned
    /// while they all still wait.
    #[test]
    fn many_waiting_skill_script_calls_hold_no_thread() {
        let (h, _) = host();
        patient(&h);
        let returned = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (chat, count) = (h.chat.clone(), returned.clone());
        h.points.provide_raw(
            &crate::agent::api::SKILL_SCRIPT,
            "waiting-probe",
            move |ask| {
                let (chat, code) = (chat.clone(), ask.code.clone());
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Some(crate::agent::api::SkillScriptReply::Then(Box::new(
                    move || {
                        Box::pin(async move {
                            let limit = chat.card_wait();
                            let text = match chat.waiter().wait(limit).await {
                                crate::ipc::Waited::Answered(CardAnswer::Said { text, .. }) => text,
                                _ => "still waiting".into(),
                            };
                            crate::agent::api::SkillScriptAnswer {
                                ok: true,
                                text: format!("{code}: {text}"),
                            }
                        })
                    },
                )))
            },
        );
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let mut set = tokio::task::JoinSet::new();
            for i in 0..200 {
                let cmd = ipc::COMMANDS
                    .iter()
                    .find(|c| c.name() == ipc::RUN_ONLINE)
                    .unwrap();
                let args = json!({"code": format!("echo {i}"), "chat": "chat-1"});
                set.spawn(call_future(&h, cmd, &h.vault.clone(), args));
            }
            let start = std::time::Instant::now();
            while h.chat.signals.lock().unwrap().len() < 200 {
                assert!(
                    start.elapsed() < crate::test_script::PATIENCE,
                    "the calls did not all wait"
                );
                tokio::task::yield_now().await;
            }
            assert_eq!(
                returned.load(std::sync::atomic::Ordering::SeqCst),
                200,
                "every blocking part returned before the wait"
            );
            h.chat.answer(CardAnswer::Said {
                text: "done".into(),
                ok: true,
            });
            let mut done = 0;
            while let Some(r) = set.join_next().await {
                let v = r.unwrap().unwrap();
                assert!(v["text"].as_str().unwrap().ends_with(": done"), "{v}");
                done += 1;
            }
            assert_eq!(done, 200);
        });
    }

    /// A run with a lot of output answers under the socket's frame limit, with both ends kept and a
    /// marker, and no value in it (the answer is built after scrubbing).
    #[test]
    fn a_run_with_a_lot_of_output_answers_under_the_frame_limit() {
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
        assert!(
            serde_json::to_string(&escapes).unwrap().len()
                < crate::ipc::protocol::MAX_MESSAGE_BYTES
        );
    }

    /// Stopping the Python feature kills a run's process group: nothing is left running and the
    /// call returns.
    #[test]
    fn stopping_the_feature_scope_kills_the_runs_process_group() {
        let (h, _) = host();
        *h.chat.approved.lock().unwrap() = true;
        let pid_file = h.vault.join("pid");
        // (neither ends by itself before the start was waited for and the bound below is over)
        let code = format!("sleep 300 &\necho $! > {}\nwait", pid_file.display());
        let mut args = run_args(&code);
        args["timeout"] = json!("300");
        let runner = {
            let h = Arc::clone(&h);
            std::thread::spawn(move || call(&h, ipc::RUN_ONLINE, args))
        };
        let end = std::time::Instant::now() + crate::test_script::PATIENCE;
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
            t.elapsed() < std::time::Duration::from_secs(100),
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
                let fut = crate::ipc::registry::call_endpoint_json(
                    cmd,
                    host,
                    Some(crate::ipc::registry::Vault {
                        root: h.vault.clone(),
                        open: true,
                    }),
                    crate::ipc::peer::testkit::agent_peer().into(),
                    shape.clone(),
                );
                let answer = tauri::async_runtime::block_on(async {
                    tokio::time::timeout(timeout, fut).await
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
                Some(crate::agent::api::SkillScriptReply::Done(
                    crate::agent::api::SkillScriptAnswer {
                        ok,
                        text: format!("answered {}", ask.code),
                    },
                ))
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
        let reply = |found: Option<bool>, ok: Option<bool>, text: Option<&str>| {
            super::ipc::RunOnlineReply {
                ok,
                text: text.map(str::to_string),
                found,
            }
        };
        assert_eq!(
            cli::found_of(&reply(Some(true), Some(false), Some("no"))),
            Some((false, "no".to_string()))
        );
        assert_eq!(
            cli::found_of(&reply(Some(true), Some(true), Some("yes"))),
            Some((true, "yes".to_string()))
        );
        for other in [
            reply(Some(false), Some(true), Some("no")),
            reply(None, Some(true), Some("a run")),
            reply(None, None, None),
        ] {
            assert_eq!(cli::found_of(&other), None, "{other:?}");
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
                answer(Some(&data), None, ask)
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
    struct FakeRunOnline;
    impl crate::ipc::Rpc for FakeRunOnline {
        type Args = super::ipc::RunOnlineArgs;
        type Reply = Value;
        fn name(&self) -> &'static str {
            ipc::RUN_ONLINE
        }
        fn call(
            &self,
            _: Call,
            args: super::ipc::RunOnlineArgs,
        ) -> BoxFuture<'static, Result<Value, IpcError>> {
            Box::pin(async move {
                let code = args.code;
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
                if code.contains("APP-RUNS-IT") {
                    return Ok(json!({"ok": true, "text": "the app ran it"}));
                }
                Ok(json!({"found": false}))
            })
        }
    }
    static FAKE_RUN_ONLINE_EP: crate::ipc::Adapted<FakeRunOnline> = crate::ipc::Adapted::new(
        FakeRunOnline,
        crate::ipc::CommandDescriptor {
            vault: crate::ipc::VaultRule::MustBeOpen,
            timeout: std::time::Duration::from_secs(5),
            feature: None,
            tools: &[],
        },
    );
    static FAKE_RUN_ONLINE: crate::ipc::IpcCommand = crate::ipc::IpcCommand {
        endpoint: &FAKE_RUN_ONLINE_EP,
    };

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
            std::sync::Arc::new(crate::ipc::server::Dispatcher::new(
                crate::ipc::Registry::new([&FAKE_RUN_ONLINE]),
                h.clone(),
            )),
        )
        .unwrap();
        let marker = h.vault.join("ran-here");
        let env = Env::for_tests(Some(data.path().to_path_buf()));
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

    /// ADR 2026-12-15: a chat-bound tool served in-process (no socket, no key) opens its card in the
    /// chat whose channel carried the call, and a call carried by a chat that is gone opens nothing.
    #[test]
    fn an_in_process_secret_request_opens_its_card_in_the_chat_that_carried_it_only() {
        let (h, _) = host();
        let data = tempfile::tempdir().unwrap();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(1)
            .build()
            .unwrap();
        let dispatcher = std::sync::Arc::new(crate::ipc::server::Dispatcher::new(
            crate::ipc::Registry::new(ipc::COMMANDS.iter()),
            h.clone(),
        ));
        let ask = |chat: &str| {
            let link = crate::ipc::server::DirectLink {
                dispatcher: dispatcher.clone(),
                runtime: rt.handle().clone(),
                caller: crate::ipc::InAppCaller {
                    chat: chat.into(),
                    tool_call: Some("toolu_1".into()),
                },
                alive: std::sync::Arc::new(|| true),
            };
            let env = Env::for_chat(
                data.path().to_path_buf(),
                chat,
                crate::features::scope::Spawner::detached(),
                std::sync::Arc::new(link),
            );
            let argv = vec![
                format!("vault={}", h.vault.display()),
                "ask_user_for_secret".to_string(),
                "name=NEW_KEY".to_string(),
                "reason=to update the sprint".to_string(),
            ];
            let inv = crate::cli::args::parse(&argv).unwrap();
            execute_invocation(&inv, &h.vault, &env)
        };
        // the call waits on the card and takes the person's answer as its result (D8)
        patient(&h);
        let line = "The user added `NEW_KEY`.";
        let out = std::thread::scope(|s| {
            let waiting = s.spawn(|| ask("chat-1"));
            until_waiting(&h, 1);
            assert!(h.chat.answer(CardAnswer::Said {
                text: line.into(),
                ok: true
            }));
            waiting.join().unwrap()
        });
        assert_eq!(out.code, crate::cli::EXIT_OK, "{}", out.stderr);
        assert!(out.stdout.contains(line), "{}", out.stdout);
        assert_eq!(h.chat.asked.lock().unwrap().len(), 1, "one card, in chat-1");
        let out = ask("chat-2");
        assert_ne!(out.code, crate::cli::EXIT_OK);
        assert_eq!(h.chat.asked.lock().unwrap().len(), 1, "nothing opened");
    }

    /// Issue #79, CLI and in-process route: `writer ask_user_for_secret ... update` and a
    /// `secrets` item with `"update": true` carry the update intent to the card the same way.
    #[test]
    fn the_shell_and_in_process_routes_carry_an_update_request_to_the_card() {
        let (h, _) = host();
        let data = tempfile::tempdir().unwrap();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(1)
            .build()
            .unwrap();
        let dispatcher = std::sync::Arc::new(crate::ipc::server::Dispatcher::new(
            crate::ipc::Registry::new(ipc::COMMANDS.iter()),
            h.clone(),
        ));
        let ask = |argv: Vec<String>| {
            let link = crate::ipc::server::DirectLink {
                dispatcher: dispatcher.clone(),
                runtime: rt.handle().clone(),
                caller: crate::ipc::InAppCaller {
                    chat: "chat-1".into(),
                    tool_call: None,
                },
                alive: std::sync::Arc::new(|| true),
            };
            let env = Env::for_chat(
                data.path().to_path_buf(),
                "chat-1",
                crate::features::scope::Spawner::detached(),
                std::sync::Arc::new(link),
            );
            let inv = crate::cli::args::parse(&argv).unwrap();
            execute_invocation(&inv, &h.vault, &env)
        };
        patient(&h);
        for (extra, update, line) in [
            (
                vec![
                    "name=JIRA_TOKEN".to_string(),
                    "reason=the GitHub API returned 401".to_string(),
                    "update".to_string(),
                ],
                true,
                "The user updated `JIRA_TOKEN`.",
            ),
            (
                vec![
                    r#"secrets=[{"name":"JIRA_TOKEN","reason":"rotated","update":true}]"#
                        .to_string(),
                ],
                true,
                "The user updated `JIRA_TOKEN`.",
            ),
        ] {
            let start = h.chat.asked.lock().unwrap().len();
            let argv = [
                vec![
                    format!("vault={}", h.vault.display()),
                    "ask_user_for_secret".into(),
                ],
                extra,
            ]
            .concat();
            let out = std::thread::scope(|s| {
                let waiting = s.spawn(|| ask(argv));
                until_waiting(&h, 1);
                {
                    let asked = h.chat.asked.lock().unwrap();
                    assert_eq!(asked.len(), start + 1);
                    let (name, _, _, exists, is_update) = &asked[start];
                    assert_eq!(name, "JIRA_TOKEN");
                    assert!(*exists);
                    assert_eq!(*is_update, update);
                }
                assert!(h.chat.answer(CardAnswer::Said {
                    text: line.into(),
                    ok: true
                }));
                waiting.join().unwrap()
            });
            assert_eq!(out.code, crate::cli::EXIT_OK, "{}", out.stderr);
            assert!(out.stdout.contains(line), "{}", out.stdout);
        }
        // a pending answer uses neutral wording: an update request for an ungranted name is an
        // ordinary add/grant ask, so the wait does not claim the user was asked to update it
        *h.chat.limit.lock().unwrap() = std::time::Duration::from_millis(20);
        let out = ask(vec![
            format!("vault={}", h.vault.display()),
            "ask_user_for_secret".into(),
            "name=NEW_KEY".into(),
            "reason=why".into(),
            "update".into(),
        ]);
        assert_eq!(out.code, crate::cli::EXIT_OK, "{}", out.stderr);
        assert!(
            out.stdout.contains("Asked the user about `NEW_KEY`"),
            "{}",
            out.stdout
        );
        assert!(!out.stdout.contains("update"), "{}", out.stdout);
    }

    /// ADR 2026-12-15, review fix 2: with two live chats of the vault, an in-process secret request
    /// opens its card in the chat whose channel carried it, whatever chat its arguments name.
    #[test]
    fn an_in_process_secret_request_never_reaches_another_live_chats_card() {
        let (h, _) = host();
        let second = Arc::new(FakeChat::of(h.vault.clone()));
        *h.second.lock().unwrap() = Some(Arc::clone(&second));
        let data = tempfile::tempdir().unwrap();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(1)
            .build()
            .unwrap();
        let dispatcher = Arc::new(crate::ipc::server::Dispatcher::new(
            crate::ipc::Registry::new(ipc::COMMANDS.iter()),
            h.clone(),
        ));
        // `carrier` made the call; the arguments name `named` (the environment's chat)
        let ask = |carrier: &str, named: &str| {
            let link = crate::ipc::server::DirectLink {
                dispatcher: dispatcher.clone(),
                runtime: rt.handle().clone(),
                caller: crate::ipc::InAppCaller {
                    chat: carrier.into(),
                    tool_call: None,
                },
                alive: Arc::new(|| true),
            };
            let env = Env::for_chat(
                data.path().to_path_buf(),
                named,
                crate::features::scope::Spawner::refusing(),
                Arc::new(link),
            );
            let argv = vec![
                format!("vault={}", h.vault.display()),
                "ask_user_for_secret".to_string(),
                "name=NEW_KEY".to_string(),
                "reason=r".to_string(),
            ];
            let inv = crate::cli::args::parse(&argv).unwrap();
            execute_invocation(&inv, &h.vault, &env)
        };
        let out = ask("chat-1", "chat-2");
        assert_eq!(out.code, crate::cli::EXIT_OK, "{}", out.stderr);
        assert_eq!(h.chat.asked.lock().unwrap().len(), 1, "the carrier's card");
        assert!(
            second.asked.lock().unwrap().is_empty(),
            "never the named chat's"
        );
        let out = ask("chat-2", "chat-1");
        assert_eq!(out.code, crate::cli::EXIT_OK, "{}", out.stderr);
        assert_eq!(second.asked.lock().unwrap().len(), 1);
        assert_eq!(h.chat.asked.lock().unwrap().len(), 1);
    }

    /// ADR 2026-12-15, review fix 1: inside the app an offline run of the vault alone (whatever the
    /// vault's layer, `Mounts` included) is the app's: one request to it, nothing started here.
    #[test]
    fn an_in_app_offline_run_is_the_apps_and_starts_nothing_here() {
        /// An app that answers each run, or that does not answer at all (`NotRunning`).
        struct RunLink(std::sync::Mutex<Vec<(String, Map<String, Value>)>>, bool);
        impl crate::cli::AppLink for RunLink {
            fn call(
                &self,
                _: &Env,
                cmd: &str,
                _: Option<&Path>,
                _: crate::ipc::protocol::Routing,
                args: rmpv::Value,
            ) -> Result<rmpv::Value, crate::ipc::client::ClientError> {
                let args = crate::cli::cmd_app::wire_to_json(args);
                self.0.lock().unwrap().push((
                    cmd.to_string(),
                    args.as_object().cloned().unwrap_or_default(),
                ));
                if !self.1 {
                    return Err(crate::ipc::client::ClientError::NotRunning);
                }
                Ok(
                    crate::ipc::protocol::to_wire(&json!({"ok": true, "text": "ran in the app"}))
                        .unwrap(),
                )
            }
        }
        let vault = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let run = |answers: bool| {
            let link = std::sync::Arc::new(RunLink(Default::default(), answers));
            let env = Env::for_chat(
                data.path().to_path_buf(),
                "5328964b-5fe4-4e06-8843-5cf92bdc9e7c",
                // a thread or a process started here would fail the run
                crate::features::scope::Spawner::refusing(),
                link.clone(),
            );
            let argv = vec![
                format!("vault={}", vault.path().display()),
                "run_python".to_string(),
                "code=print(1)".to_string(),
            ];
            let inv = crate::cli::args::parse(&argv).unwrap();
            (execute_invocation(&inv, vault.path(), &env), link)
        };
        // an app that does not answer: the run fails as not run, with one request and no second
        // look or local run (the `writer` process would run it here, on any layer)
        let (out, link) = run(false);
        assert_ne!(out.code, crate::cli::EXIT_OK);
        assert!(
            out.stderr.contains("Writer app is not running"),
            "{}",
            out.stderr
        );
        assert_eq!(link.0.lock().unwrap().len(), 1, "one request, nothing else");
        let (out, link) = run(true);
        assert_eq!(out.code, crate::cli::EXIT_OK, "{}", out.stderr);
        assert!(out.stdout.contains("ran in the app"), "{}", out.stdout);
        let calls = link.0.lock().unwrap();
        assert_eq!(calls.len(), 1, "one request");
        assert_eq!(calls[0].0, ipc::RUN_ONLINE);
        assert_eq!(calls[0].1[ipc::ONLINE], json!(false));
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

    /// Where the vault is copy-on-write, a Writer chat's offline run is one request to the app
    /// (which looks for a skill's script itself), not a lookup and then a run: a plugin call's
    /// registration is spent once.
    #[test]
    fn a_layered_offline_agent_run_is_one_request_to_the_app() {
        let (out, ran) = agent_run_against_app(|m| {
            format!("open('{}', 'w')  # APP-RUNS-IT one-request", m.display())
        });
        let dir = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let layered = crate::pysandbox::Engine::system(data.path().to_path_buf(), None)
            .unwrap()
            .layer_for(&dir.path().canonicalize().unwrap())
            != crate::pysandbox::Layer::Mounts;
        let seen = SEEN
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.contains("one-request"))
            .count();
        if layered {
            assert_eq!(out.code, crate::cli::EXIT_OK, "{}", out.stderr);
            assert!(out.stdout.contains("the app ran it"), "{}", out.stdout);
            assert!(!ran);
            assert_eq!(seen, 1, "one request, no separate look");
        }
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
            let call = super::ipc::RunOnlineArgs {
                code: "exec(open('a/scripts/run.py').read())".into(),
                dependencies: None,
                files: None,
                timeout: None,
                secrets: None,
                skills_only: None,
                online: Some(false),
            };
            let mut routing = crate::ipc::protocol::Routing::default();
            for (k, v) in extra {
                match *k {
                    "chat" => routing.chat = Some((*v).into()),
                    "session" => routing.session = Some((*v).into()),
                    "call" => routing.call = Some((*v).into()),
                    "chat_key" => routing.chat_key = Some((*v).into()),
                    _ => {}
                }
            }
            let first = call.code.clone();
            let sent = Mutex::new(0);
            let out = cli::look_for_skill_script(call, &routing, "x = 'y'", |c, _| {
                *sent.lock().unwrap() += 1;
                // like the chat proof: a changed request is another call
                if *sent.lock().unwrap() > 1 && c.code != first {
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
        let env = Env::for_tests(Some(data.path().to_path_buf()));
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
            let want = NETWORK_OFF;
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
        let data = tempfile::tempdir().unwrap();
        std::fs::write(data.path().join("config"), "agent.python.network = true\n").unwrap();
        let vault = tempfile::tempdir().unwrap();
        let marker = vault.path().join("ran");
        let env = Env::for_tests(Some(data.path().to_path_buf()));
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
            out.stderr.contains("need the app's approval"),
            "{}",
            out.stderr
        );
        assert!(!marker.exists());
    }

    /// The routing line of `run_python`: with the network on, an agent's online call (the process
    /// knows its chat) is the app's to approve and run, and with the app not running nothing runs;
    /// the same call from a plain shell (no chat) is no different.
    #[test]
    fn an_online_call_goes_to_the_app_with_a_chat_or_without_one() {
        let run = |agent: Option<AgentCall>| {
            let data = tempfile::tempdir().unwrap();
            std::fs::write(data.path().join("config"), "agent.python.network = true\n").unwrap();
            let vault = tempfile::tempdir().unwrap();
            let marker = vault.path().join("ran");
            let env = Env::for_tests(Some(data.path().to_path_buf()));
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
            out.stderr.contains("need the app's approval"),
            "{}",
            out.stderr
        );
        assert!(!ran, "an agent's online call never runs in this process");
        // no chat (a person's shell, or an agent that cleared its variables) is no way round: the
        // network is the app's to approve for anyone, and nothing runs here
        let (out, ran) = run(None);
        assert_ne!(out.code, crate::cli::EXIT_OK);
        assert!(
            out.stderr.contains("need the app's approval"),
            "{}",
            out.stderr
        );
        assert!(!ran, "an online call never runs in this process");
    }

    /// With no chat and no app, a call that asks for the network, a folder outside the vault or a
    /// secret is refused and never runs here; the same call offline in the vault alone still runs.
    #[test]
    fn a_call_with_no_chat_that_needs_the_apps_approval_is_refused_and_never_runs_here() {
        let vault = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        std::fs::write(data.path().join("config"), "agent.python.network = true\n").unwrap();
        let marker = vault.path().join("ran-here");
        let code = format!("code=open('{}', 'w')", marker.display());
        for (what, extra) in [
            ("online", "online"),
            ("a home folder", "files=~/.kube"),
            ("a secret", "secrets=JIRA_TOKEN"),
        ] {
            let env = Env::for_tests(Some(data.path().to_path_buf()));
            let argv = vec![
                format!("vault={}", vault.path().display()),
                "run_python".to_string(),
                code.clone(),
                extra.to_string(),
            ];
            let inv = crate::cli::args::parse(&argv).unwrap();
            let out = execute_invocation(&inv, vault.path(), &env);
            assert_ne!(out.code, crate::cli::EXIT_OK, "{what}: {}", out.stderr);
            assert!(!marker.exists(), "{what} ran here");
            // refused for the network setting on Linux, else for the app's approval: never run
            assert!(
                out.stderr.contains("need the app's approval")
                    || out.stderr.contains("Network is not available"),
                "{what}: {}",
                out.stderr
            );
        }
    }

    /// What an offline call with no folder and no secret does when the app cannot take it: it runs
    /// where it is (and applies nothing, the run's own note); a call that needs the app is told why
    /// it did not run.
    #[test]
    fn a_call_the_app_cannot_take_runs_here_only_when_it_asks_for_nothing() {
        use crate::ipc::client::ClientError;
        use crate::ipc::protocol::RemoteError;
        let remote = |code: &str| {
            ClientError::Remote(RemoteError {
                code: code.into(),
                message: "x".into(),
            })
        };
        let too_large = || remote(crate::ipc::ErrorCode::TooLarge.as_str());
        // the app's answer is the result either way
        let ok = || super::ipc::RunOnlineReply {
            ok: Some(true),
            text: Some("fine".into()),
            found: None,
        };
        assert_eq!(
            cli::from_app(Ok(ok()), true).unwrap().as_deref(),
            Some("fine")
        );
        assert_eq!(
            cli::from_app(Ok(ok()), false).unwrap().as_deref(),
            Some("fine")
        );
        assert!(cli::from_app(
            Ok(super::ipc::RunOnlineReply {
                ok: Some(false),
                text: Some("bad".into()),
                found: None,
            }),
            true
        )
        .is_err());
        // no app, or a script past its socket: here when it asks for nothing
        assert_eq!(
            cli::from_app(Err(ClientError::NotRunning), true).unwrap(),
            None
        );
        assert_eq!(cli::from_app(Err(too_large()), true).unwrap(), None);
        // and said, never run, when it needs the app
        let e = cli::from_app(Err(ClientError::NotRunning), false).unwrap_err();
        assert!(e.text().contains("not running"), "{e:?}");
        let e = cli::from_app(Err(too_large()), false).unwrap_err();
        assert!(
            e.text().contains(&format!(
                "{} KiB",
                crate::ipc::protocol::MAX_MESSAGE_BYTES / 1024
            )),
            "{e:?}"
        );
        // any other refusal of the app is the call's answer, here or not
        assert!(cli::from_app(Err(remote("unavailable")), true).is_err());
    }

    /// A tool server nothing in Writer started (`writer mcp` on its own, no chat) and an agent whose
    /// app is not running both run an offline call where they are: only the app's own approval or
    /// record keeps a call from running, never the route.
    #[test]
    fn an_offline_call_with_no_writer_chat_or_no_app_still_runs() {
        let code = "code=print(1)";
        let bound = AgentCall {
            chat: Some("chat-1".into()),
            session: None,
            call: None,
            key: Some(TEST_KEY.into()),
            native_chat_bound: false,
        };
        for agent in [AgentCall::default(), bound] {
            let out = run_cli(&["run_python", code], Some(agent.clone()));
            assert!(
                !out.stderr.contains("need the app's approval"),
                "{agent:?}: {}",
                out.stderr
            );
        }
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

    /// A sandbox that offers a copy-on-write vault the machine then cannot make (the probe fails).
    struct OffersButCannot;

    impl crate::pysandbox::Sandbox for OffersButCannot {
        fn name(&self) -> &'static str {
            "offers-but-cannot"
        }
        fn check(&self) -> Result<(), String> {
            Ok(())
        }
        fn wrap(
            &self,
            _: &crate::pysandbox::Policy,
            program: &Path,
            args: &[std::ffi::OsString],
        ) -> Result<crate::pysandbox::Wrapped, String> {
            Ok(crate::pysandbox::Wrapped {
                program: program.to_path_buf(),
                args: args.to_vec(),
                confine: None,
                seccomp: None,
            })
        }
        fn layer(&self, _: &Path) -> crate::pysandbox::Layer {
            crate::pysandbox::Layer::Overlay
        }
        fn overlay_usable(&self, _: &crate::pysandbox::Overlay) -> bool {
            false
        }
    }

    /// ADR 2026-12-11, 6: where the probe says the machine cannot make the layer, the run is on the
    /// 2026-12-10 rules through the app's card: a vault ` rw` line is a row, and the approved run
    /// writes that path (and the failure is not kept, so a later call asks again).
    #[test]
    fn a_failed_layer_probe_keeps_the_vault_rw_line_in_the_card_and_the_run_writes_it() {
        let (mut h, _home) = host_with_home();
        Arc::get_mut(&mut Arc::get_mut(&mut h).unwrap().engine)
            .unwrap()
            .sandbox = Box::new(OffersButCannot);
        std::fs::write(h.vault.join("a.md"), "a").unwrap();
        let args = json!({
            "code": "echo b > a.md", "files": "a.md rw", "online": false, "chat": "chat-1"
        });
        let e = call(&h, ipc::RUN_ONLINE, args.clone()).unwrap_err();
        assert_eq!(e.message, crate::pysandbox::secrets::WAITING);
        assert_eq!(
            h.chat.folders.lock().unwrap().as_slice(),
            [(vec!["vault:a.md rw".to_string()], false)]
        );
        *h.chat.approved.lock().unwrap() = true;
        let out = call(&h, ipc::RUN_ONLINE, args).unwrap();
        assert_eq!(out["ok"], true, "{out}");
        assert_eq!(
            std::fs::read_to_string(h.vault.join("a.md")).unwrap(),
            "b\n"
        );
        assert_eq!(
            h.engine.layer_for(&h.vault),
            crate::pysandbox::Layer::Mounts
        );
    }

    /// ADR 2026-12-11: both guides say up front that a script starts at the vault root, sees the
    /// whole vault and has every change applied with no approval, and say what the fallback is.
    #[test]
    fn the_guidance_says_scripts_start_at_the_vault_root_and_every_change_is_applied() {
        let python = include_str!("../skills/writer-python/SKILL.md");
        let skills = include_str!("../../skills/skills/writer-skills/SKILL.md");
        for (name, text) in [("writer-python", python), ("writer-skills", skills)] {
            assert!(text.contains("vault root"), "{name}");
            assert!(text.contains("applies every change"), "{name}");
            assert!(text.contains("Undo") || text.contains("undo"), "{name}");
            assert!(text.contains("no copy-on-write layer"), "{name}");
            assert!(text.contains("200 files or 50 MiB"), "{name}");
        }
        assert!(python.contains("open(\"Management/Team Time Away.md\")"));
        // the fallback's own words in the answer
        assert!(crate::pysandbox::writeback::DISCARD_NOTE
            .contains("Only the vault paths approved with ` rw` persist"));
    }
}

/// A `run_python` script whose only requirements are inline (PEP 723, no `dependencies`
/// argument) still counts the install allowance in its worst case, like one with the argument.
#[test]
fn an_inline_only_script_needs_the_install_allowance() {
    let install = crate::pysandbox::Limits::default().install_timeout;
    let timeout = std::time::Duration::from_secs(30);
    let req = |code: &str, dependencies: &str| crate::pysandbox::Request {
        staged_skill: Vec::new(),
        staged_entry: None,
        skill_view: None,
        code: code.into(),
        dependencies: dependencies.into(),
        files: Vec::new(),
        args: Vec::new(),
        staged_digest: None,
        approved_folders: None,
        approved_sockets: None,
        allowed: Default::default(),
        grants: Vec::new(),
        timeout,
        secrets: Vec::new(),
        ignored_vault_lines: Vec::new(),
        agent_results: None,
        reach_named: false,
        staged_root: None,
        chat_tmp: None,
        timeout_raise: None,
    };
    let inline = "# /// script\n# dependencies = [\"requests\"]\n# ///\nprint(1)\n";
    assert_eq!(ipc::run_worst_case(&req(inline, "")), timeout + install);
    assert_eq!(
        ipc::run_worst_case(&req("print(1)\n", "requests")),
        timeout + install
    );
    assert_eq!(ipc::run_worst_case(&req("print(1)\n", "")), timeout);
    // a malformed block fails before any install
    let malformed = "# /// script\n# dependencies = [\n# ///\nprint(1)\n";
    assert_eq!(ipc::run_worst_case(&req(malformed, "")), timeout);
}
