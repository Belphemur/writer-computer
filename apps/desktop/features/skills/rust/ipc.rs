//! The skill tools over the CLI-to-app socket (ADR 2026-12-02 Addendum): `skills:write` for
//! `skill_create` / `skill_update` and `skills:run` for `skill_run`. The `writer mcp` process
//! forwards the call here and the app decides (`write.rs`): it writes, runs or records a review
//! the user answers on a card in the chat. The backend's permission mode is never consulted; a
//! call that carries no approval does nothing.
//!
//! The socket carries 64 KiB a request, so a skill whose files are larger than that is refused
//! with a message that says so.

use super::outcome::Outcome;
use super::outcome::Status;
use super::review;
use super::run_allow::Allowances;
use super::secrets::{self, AgentSecrets};
use super::write::{self, Approved, Env, RunArgs, RunDecision, Write};
use crate::ipc::{boxed, identity, BoxFuture, Call, IpcCommand, IpcError, ToolBinding, VaultRule};
use crate::pysandbox::app_run;
use crate::pysandbox::secrets::{Approver, Denied, RunCall, SecretPairs};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

/// What the handlers know of the running app that a socket call does not carry: set when the
/// feature starts (`install`), read by every call.
pub(crate) struct App {
    pub data_dir: Option<PathBuf>,
    pub secrets: Arc<dyn AgentSecrets>,
    pub allow: Arc<dyn Allowances>,
}

static APP: RwLock<Option<Arc<App>>> = RwLock::new(None);

/// Wires the handlers to the running app. In a test, [`tests::wire_for_tests`] may have set
/// `TEST_APP`, which `app()` reads before this: a test that needs the handlers to work wires it
/// first, and what `install` stores (a mock app's store, which panics when asked) is then never
/// read.
pub(crate) fn install(app: App) {
    *APP.write().unwrap_or_else(|p| p.into_inner()) = Some(Arc::new(app));
}

fn app() -> Option<Arc<App>> {
    #[cfg(test)]
    if let Some(mine) = tests::TEST_APP.get() {
        return Some(mine.clone());
    }
    APP.read().unwrap_or_else(|p| p.into_inner()).clone()
}

/// The app these handlers are wired to, or why they cannot be: read once by the call, on its own
/// thread, and handed down.
fn running() -> Result<Arc<App>, IpcError> {
    app().ok_or_else(|| {
        IpcError::new(
            crate::ipc::ErrorCode::Unavailable,
            "the Skills feature is not running",
        )
    })
}

const fn command(
    name: &'static str,
    timeout: Duration,
    tools: &'static [ToolBinding],
    run: crate::ipc::registry::Handler,
) -> IpcCommand {
    IpcCommand {
        name,
        vault: VaultRule::MustBeOpen,
        timeout,
        feature: Some(super::ID),
        tools,
        run,
    }
}

pub static COMMANDS: &[IpcCommand] = &[
    command(
        "skills:write",
        Duration::from_secs(10),
        // two tools share it: the request's `tool` argument says which
        &[
            ToolBinding {
                tool: "skill_create",
                selector: Some("skill_create"),
                keys: super::cli::WRITE_KEYS,
                normalize: identity,
            },
            ToolBinding {
                tool: "skill_update",
                selector: Some("skill_update"),
                keys: super::cli::WRITE_KEYS,
                normalize: identity,
            },
        ],
        write_handler,
    ),
    // a run lasts as long as `python:run_online` does: the one wait, `app_run::RUN_WAIT`
    command(
        "skills:run",
        app_run::RUN_WAIT,
        &[ToolBinding {
            tool: "skill_run",
            selector: None,
            keys: super::cli::RUN_KEYS,
            normalize: identity,
        }],
        run_handler,
    ),
];

/// The work reads and writes files, so it runs off the async threads.
async fn off_thread(
    f: impl FnOnce() -> Result<Value, IpcError> + Send + 'static,
) -> Result<Value, IpcError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| IpcError::new(crate::ipc::ErrorCode::Internal, "the skill call failed"))?
}

fn write_handler(call: Call) -> BoxFuture<'static, Result<Value, IpcError>> {
    boxed(off_thread(move || write(call)))
}

fn run_handler(call: Call) -> BoxFuture<'static, Result<Value, IpcError>> {
    boxed(run(call))
}

fn refused(e: String) -> IpcError {
    IpcError::invalid_args(e)
}

/// A skill's standing "Always allow" never covers a run that came by the agent's shell (ADR
/// 2026-12-02, D4: the shell's key is readable by every process of the agent): the store answers
/// "not allowed" so the skill's card opens every time. Every other call is the store's.
struct NoStanding<'a>(&'a dyn Allowances);

impl Allowances for NoStanding<'_> {
    fn allowed(&self, _: &str, _: &str) -> bool {
        false
    }
    fn allow(&self, grant: &super::run_allow::Grant) -> Result<(), String> {
        self.0.allow(grant)
    }
    fn list(&self, root: &std::path::Path) -> Result<Vec<super::run_allow::Allowance>, String> {
        self.0.list(root)
    }
    fn revoke_allowance(&self, key: &str) -> Result<(), String> {
        self.0.revoke_allowance(key)
    }
    fn follow_move(&self, root: &std::path::Path, from: &str, to: &str) -> Result<(), String> {
        self.0.follow_move(root, from, to)
    }
    fn follow_delete(&self, root: &std::path::Path, rel: &str) -> Result<(), String> {
        self.0.follow_delete(root, rel)
    }
}

fn with_env<T>(
    app: &App,
    chat: &str,
    route: crate::ipc::ToolRoute,
    project: &Path,
    prompt: &dyn Fn() -> Result<(), String>,
    f: impl FnOnce(&Env<'_>) -> T,
) -> Result<T, IpcError> {
    let auto = app
        .data_dir
        .as_deref()
        .and_then(|d| crate::config::read_global_string(d, "agent.skills.auto-create"))
        .is_some_and(|v| v.trim() == "automatic");
    let home = crate::plugin_env::home_dir();
    let no_standing = NoStanding(app.allow.as_ref());
    let env = Env {
        data_dir: app.data_dir.as_deref(),
        home: home.as_deref(),
        secrets: app.secrets.as_ref(),
        allow: if route == crate::ipc::ToolRoute::Shell {
            &no_standing
        } else {
            app.allow.as_ref()
        },
        reviews: review::global(),
        chat,
        project,
        prompt,
        auto,
        now: Instant::now(),
    };
    Ok(f(&env))
}

fn args_of(call: &Call, allowed: &[&str]) -> Result<Map<String, Value>, IpcError> {
    call.only_args(allowed)?;
    Ok(call.args.clone())
}

fn write(call: Call) -> Result<Value, IpcError> {
    let args = args_of(
        &call,
        &[
            "chat",
            "tool",
            "name",
            "description",
            "body",
            "place",
            "files",
            "secrets",
        ],
    )?;
    let tool = args
        .get("tool")
        .and_then(Value::as_str)
        .ok_or_else(|| IpcError::invalid_args("tool is required"))?
        .to_string();
    let w = Write::parse(&tool, &args).map_err(refused)?;
    let root = call.vault()?.root.clone();
    // the chat the call comes from: a ticket is spent only there
    let (handle, route) = call.chat_routed()?;
    let chat = handle.id();
    let project = handle.project();
    let app = running()?;
    let outcome = with_env(
        &app,
        &chat,
        route,
        &project,
        &|| handle.count_secret_prompt(),
        |env| write::handle_write(env, &root, w),
    )?
    .map_err(refused)?;
    Ok(json!({ "outcome": outcome }))
}

/// A skill's approved script runs HERE, in the app (the Python engine of `pysandbox::app_run`,
/// the run owned by the Python feature's scope, the answer scrubbed and capped), with the skill's
/// own `metadata.writer-secrets` and never names the agent gave. The skill's card is the user's
/// approval of this exact run (script, arguments, files, secrets, network), so the secrets' values
/// are only looked up (`app_run::values`: granted to Agent, the read-time rules, the Keychain).
async fn run(call: Call) -> Result<Value, IpcError> {
    call.only_args(&["chat", "skill", "script", "args", "place", "files"])?;
    let run = RunArgs::parse(&call.args).map_err(refused)?;
    let root = call.vault()?.root.clone();
    let host = call.host.clone();
    let (handle, route) = call.chat_routed()?;
    run_checked(&host, root, handle, route, run).await
}

/// `skill_run` for a chat the socket already resolved: what `skills:run` does after it has read
/// its request, and what a `run_python` call that is a skill's script goes through
/// (`script.rs`), so the two are one path: the same card, "Always allow" bound to the skill's
/// hash (never on the shell route), its own secrets only and its own network.
pub(crate) async fn run_checked(
    host: &Arc<dyn crate::ipc::Host>,
    root: PathBuf,
    handle: Arc<dyn crate::ipc::ChatHandle>,
    route: crate::ipc::ToolRoute,
    run: RunArgs,
) -> Result<Value, IpcError> {
    let chat = handle.id();
    // the project the run is in: a secret limited to other projects is refused here
    let project = handle.project();
    let app = running()?;
    let decided = {
        let root = root.clone();
        let project = project.clone();
        off_thread(move || {
            Ok(
                match with_env(
                    &app,
                    &chat,
                    route,
                    &project,
                    &|| handle.count_secret_prompt(),
                    |env| write::handle_run(env, &root, run),
                )?
                .map_err(refused)?
                {
                    RunDecision::Review(o) => json!({ "outcome": *o }),
                    RunDecision::Approved(a) => json!({ "approved": *a }),
                },
            )
        })
        .await?
    };
    let Some(approved) = decided.get("approved") else {
        return Ok(decided);
    };
    let approved: Approved = serde_json::from_value(approved.clone()).map_err(|_| {
        IpcError::new(
            crate::ipc::ErrorCode::Internal,
            "the run was not understood",
        )
    })?;
    execute(host, root, project, approved).await
}

/// The run of an approved skill script (see [`run`]).
async fn execute(
    host: &Arc<dyn crate::ipc::Host>,
    root: PathBuf,
    project: PathBuf,
    approved: Approved,
) -> Result<Value, IpcError> {
    let request = crate::pysandbox::Request {
        code: approved.code.clone(),
        dependencies: String::new(),
        files: approved.files.clone(),
        args: approved.args.clone(),
        staged_digest: Some(approved.staged.clone()),
        timeout: Duration::from_secs(crate::pysandbox::DEFAULT_TIMEOUT_SECS),
        secrets: approved.secrets.clone(),
    };
    let approver: Option<Box<dyn Approver + Send>> = (!approved.secrets.is_empty()).then(|| {
        Box::new(SkillApprover {
            host: host.clone(),
            project,
        }) as Box<dyn Approver + Send>
    });
    let report = app_run::run_in_app(
        host,
        app_run::AppRun {
            vault: root,
            request,
            network: approved.online,
            approver,
            ask: false,
        },
    )
    .await?;
    log::info!(
        "skill run finished: secrets={}, online={}",
        approved.secrets.len(),
        approved.online
    );
    let mut line = app_run::answer(report.succeeded(), &report.render());
    line["outcome"] = json!(Outcome {
        status: Status::Ran,
        ..approved.outcome
    });
    Ok(json!({ "ran": line }))
}

/// What a run of a skill asks for its secrets: only their values. The approval was the skill's
/// card; `skill_run` is the tool the messages name.
struct SkillApprover {
    host: Arc<dyn crate::ipc::Host>,
    /// The chat's project: where a secret limited to some projects may be used.
    project: PathBuf,
}

impl Approver for SkillApprover {
    fn approve(&self, call: &RunCall) -> Result<SecretPairs, Denied> {
        app_run::values(self.host.as_ref(), &self.project, call.names, "skill_run")
    }
}

/// What the CLI half reads back.
pub(crate) enum Reply {
    Outcome(Box<Outcome>),
    /// A run that happened: the scrubbed report and whether the script succeeded.
    Ran {
        outcome: Box<Outcome>,
        ok: bool,
        text: String,
    },
}

impl Reply {
    /// What the agent reads, and whether the call succeeded: a run that failed is a failed tool
    /// call whose text is the whole report. The one rendering of `skill_run`'s answer, for the
    /// tool and for a `run_python` call it takes over.
    pub(crate) fn rendered(&self) -> (bool, String) {
        match self {
            Reply::Outcome(o) => (true, o.render(None)),
            Reply::Ran { outcome, ok, text } if *ok => (true, outcome.render(Some(text))),
            Reply::Ran { text, .. } => (false, text.clone()),
        }
    }
}

pub(crate) fn reply_of(v: &Value) -> Result<Reply, String> {
    if let Some(r) = v.get("ran") {
        let unknown = || "Writer answered a run in a shape this version does not know".to_string();
        let outcome = serde_json::from_value(r.get("outcome").cloned().ok_or_else(unknown)?)
            .map_err(|_| unknown())?;
        return Ok(Reply::Ran {
            outcome: Box::new(outcome),
            ok: r.get("ok").and_then(Value::as_bool).ok_or_else(unknown)?,
            text: r
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(unknown)?
                .to_string(),
        });
    }
    v.get("outcome")
        .and_then(|o| serde_json::from_value(o.clone()).ok())
        .map(|o| Reply::Outcome(Box::new(o)))
        .ok_or_else(|| "Writer answered in a shape this version does not know".into())
}

/// The store the app wires for the secrets seam; one place for `start` and the commands.
pub(crate) fn secrets_for<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Arc<dyn AgentSecrets> {
    secrets::of(app)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The app the handlers are wired to in tests that need them to work: one process-wide value,
    /// set once (`wire_for_tests`) and read before the real one, which every test that starts the
    /// feature replaces with a store of its own mock app.
    pub(super) static TEST_APP: std::sync::OnceLock<Arc<App>> = std::sync::OnceLock::new();

    /// Wires the handlers to `app`, unless a test already did (the first wiring stays).
    pub(crate) fn wire_for_tests(app: App) {
        TEST_APP.get_or_init(|| Arc::new(app));
    }

    #[test]
    fn the_commands_are_named_for_the_feature_and_need_an_open_vault() {
        for c in COMMANDS {
            assert!(c.name.starts_with("skills:"), "{}", c.name);
            assert_eq!(c.feature, Some("skills"));
            assert_eq!(c.vault, VaultRule::MustBeOpen);
        }
    }

    #[test]
    fn a_reply_is_an_outcome_or_a_run_that_happened() {
        let o = json!({"status":"review","tool":"skill_create","name":"x","place":"vault","reviewId":"r"});
        assert!(matches!(
            reply_of(&json!({ "outcome": o })).unwrap(),
            Reply::Outcome(_)
        ));
        assert!(reply_of(&json!({})).is_err());
        assert!(reply_of(&json!({"ran": {"ok": true}})).is_err());
        let ran = json!({"ran": {"ok": false, "text": "boom", "outcome": {"status":"ran","tool":"skill_run","name":"x","place":"vault"}}});
        match reply_of(&ran).unwrap() {
            Reply::Ran { ok, text, .. } => assert!(!ok && text == "boom"),
            Reply::Outcome(_) => panic!("a run"),
        }
    }

    // ---- a skill's run in the app, with the sentinel ----------------------------------------

    pub(crate) mod run_in_app {
        use super::*;
        use crate::ipc::{BoxFuture, Host};
        use crate::plugin_secrets::PluginSecrets;
        use crate::pysandbox::testkit::{fake_engine, Keychain};
        use crate::pysandbox::Engine;
        use std::path::Path;

        const SENTINEL: &str = "sentinel-Zq93-VALUE";

        pub(crate) struct SkillHost {
            _dir: tempfile::TempDir,
            pub(crate) vault: PathBuf,
            store: PluginSecrets,
            engine: Arc<Engine>,
            scope: Option<crate::features::scope::FeatureScope>,
        }

        impl Host for SkillHost {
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
                Box::pin(async { Err(IpcError::new(crate::ipc::ErrorCode::Internal, "no window")) })
            }
            fn secrets(&self) -> Option<&PluginSecrets> {
                Some(&self.store)
            }
            fn data_dir(&self) -> Option<PathBuf> {
                Some(self.engine.data_dir.clone())
            }
            fn python_engine(&self) -> Option<Arc<Engine>> {
                Some(self.engine.clone())
            }
            fn python_spawner(&self) -> Option<crate::features::scope::Spawner> {
                self.scope.as_ref().map(|s| s.spawner())
            }
        }

        pub(crate) fn host(network: bool, running: bool) -> Arc<SkillHost> {
            let dir = tempfile::tempdir().unwrap();
            let vault = dir.path().join("vault");
            std::fs::create_dir_all(&vault).unwrap();
            let store = PluginSecrets::new(Box::new(Keychain::default()));
            store.user_set("JIRA_TOKEN", SENTINEL).unwrap();
            store
                .set_access("JIRA_TOKEN", &crate::pysandbox::secrets::CONSUMER, true)
                .unwrap();
            store.user_set("UNGRANTED_KEY", "another-87654321").unwrap();
            let engine = fake_engine(dir.path(), network);
            Arc::new(SkillHost {
                vault: vault.canonicalize().unwrap(),
                store,
                engine,
                scope: running.then(|| crate::features::scope::FeatureScope::new("python", None)),
                _dir: dir,
            })
        }

        fn approved(code: &str, secrets: &[&str], online: bool) -> Approved {
            Approved {
                outcome: Outcome {
                    status: Status::Review,
                    tool: "skill_run".into(),
                    name: "jira-sprint".into(),
                    place: "vault".into(),
                    folder: Some(".agents/skills/jira-sprint".into()),
                    files: vec!["scripts/run.py".into()],
                    secrets: secrets.iter().map(|s| s.to_string()).collect(),
                    hints: vec![],
                    reads: vec![],
                    review_id: None,
                    update: false,
                },
                code: code.into(),
                args: vec![],
                files: vec![],
                staged: String::new(),
                secrets: secrets.iter().map(|s| s.to_string()).collect(),
                online,
            }
        }

        /// The digest the card approved for these files, as `handle_run` computes it.
        fn digest_of(h: &SkillHost, files: &[String]) -> String {
            crate::pysandbox::inputs_digest(
                &h.engine.data_dir,
                &h.vault,
                files,
                &crate::pysandbox::Limits::default(),
            )
            .unwrap()
        }

        fn go(h: &Arc<SkillHost>, mut a: Approved) -> Result<Value, IpcError> {
            if a.staged.is_empty() {
                a.staged = digest_of(h, &a.files);
            }
            let host: Arc<dyn Host> = h.clone();
            let root = h.vault.clone();
            tauri::async_runtime::block_on(execute(&host, root, PathBuf::from("/vault"), a))
        }

        #[test]
        fn the_approved_arguments_reach_the_script() {
            let h = host(false, true);
            let mut a = approved("echo \"argv: $*\"", &[], false);
            a.args = vec![
                "--start".into(),
                "2026-10".into(),
                "--end".into(),
                "a b".into(),
            ];
            let v = go(&h, a).unwrap();
            let Reply::Ran { ok, text, .. } = reply_of(&v).unwrap() else {
                panic!("a run");
            };
            assert!(
                ok && text.contains("argv: --start 2026-10 --end a b"),
                "{text}"
            );
        }

        #[test]
        fn an_offline_skill_runs_in_the_app_and_answers_a_ran_outcome() {
            let h = host(false, true);
            let v = go(&h, approved("echo hello", &[], false)).unwrap();
            let Reply::Ran { outcome, ok, text } = reply_of(&v).unwrap() else {
                panic!("a run");
            };
            assert!(ok && text.contains("hello"), "{text}");
            assert_eq!(outcome.status, Status::Ran);
            assert_eq!(
                outcome.folder.as_deref(),
                Some(".agents/skills/jira-sprint")
            );
        }

        #[test]
        fn a_run_longer_than_the_writes_wait_answers_ran_because_it_waits_like_the_online_tool() {
            let run = COMMANDS.iter().find(|c| c.name == "skills:run").unwrap();
            let write = COMMANDS.iter().find(|c| c.name == "skills:write").unwrap();
            assert_eq!(run.timeout, app_run::RUN_WAIT);
            assert!(run.timeout > write.timeout);
            // the one wait of every command that runs a script
            let online = crate::features::python::ipc::COMMANDS
                .iter()
                .find(|c| c.name == crate::features::python::ipc::RUN_ONLINE)
                .unwrap();
            assert_eq!(online.timeout, run.timeout);
            // a run of 11 s, past the 10 s of a write, under the wait the server applies
            let h = host(false, true);
            let host: Arc<dyn Host> = h.clone();
            let root = h.vault.clone();
            let v = tauri::async_runtime::block_on(async {
                tokio::time::timeout(
                    run.timeout,
                    execute(&host, root, PathBuf::from("/vault"), {
                        let mut a = approved("sleep 11; echo late", &[], false);
                        a.staged = digest_of(&h, &[]);
                        a
                    }),
                )
                .await
            })
            .expect("not cut off")
            .unwrap();
            let Reply::Ran { ok, text, .. } = reply_of(&v).unwrap() else {
                panic!("a run");
            };
            assert!(ok && text.contains("late"), "{text}");
        }

        #[test]
        fn a_run_goes_on_only_with_the_bytes_that_were_approved() {
            let h = host(false, true);
            std::fs::write(h.vault.join("data.txt"), "approved").unwrap();
            let mut a = approved("cat vault/data.txt", &[], false);
            a.files = vec!["data.txt".into()];
            a.staged = digest_of(&h, &a.files);
            // the same bytes: it runs on them
            let v = go(&h, a.clone()).unwrap();
            assert!(v.to_string().contains("approved"), "{v}");
            // the file changed between the card and the run: nothing executes
            std::fs::write(h.vault.join("data.txt"), "changed").unwrap();
            let e = go(&h, a).unwrap_err();
            assert!(
                e.message.contains("changed after they were approved"),
                "{}",
                e.message
            );
        }

        #[test]
        fn the_skills_own_secret_is_in_the_run_and_never_in_the_answer() {
            let h = host(true, true);
            let v = go(
                &h,
                approved("echo \"token=$JIRA_TOKEN\"", &["JIRA_TOKEN"], true),
            )
            .unwrap();
            let line = v.to_string();
            assert!(!line.contains(SENTINEL), "the value never leaves the run");
            assert!(
                line.contains("[JIRA_TOKEN]"),
                "scrubbed to its name: {line}"
            );
        }

        #[test]
        fn a_secret_not_granted_to_agent_refuses_the_run_by_name() {
            let h = host(true, true);
            let e = go(&h, approved("echo run", &["UNGRANTED_KEY"], true)).unwrap_err();
            assert!(e.message.contains("UNGRANTED_KEY") && e.message.contains("skill_run"));
            assert!(!e.message.contains("another-87654321"));
        }

        #[test]
        fn an_online_skill_follows_the_python_settings_and_a_stopped_feature_runs_nothing() {
            // the network setting is off: the same refusal the online tool gives
            let e = go(&host(false, true), approved("echo x", &[], true)).unwrap_err();
            assert!(e.message.contains("online"), "{}", e.message);
            // the Python feature is not running: nothing runs unowned
            let e = go(&host(true, false), approved("echo x", &[], false)).unwrap_err();
            assert!(e.message.contains("Python feature is not running"));
        }
    }
}
