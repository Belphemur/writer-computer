//! The Skills feature's answer to the agent's point `agent.skill-script` (ADR 2026-12-02,
//! addendum 2026-12-03): is this `run_python` call a skill's script, and what then. The Python
//! feature asks before it runs a call of an agent and never names this feature; with Skills off
//! nothing answers and `run_python` runs as asked.
//!
//! The recognising is `skills_run::recognise` over the folders of the skills Writer lists
//! (`write::listed`, the listing `skill_run` finds its skill in); the checks and the run are
//! `skill_run`'s own (`ipc::run_checked`), never a copy of them:
//!
//! - the same text as a script: runs as `skill_run` of that script with no arguments, the call's
//!   `files` as `files`; the result's first line says so. A secret name the skill does not declare
//!   refuses the call; nothing is added; the same for a folder of the home folder (`files=` lines
//!   starting with `~`) its skill does not declare;
//! - a reference to the file or its folder: refused with the redirect, nothing runs;
//! - a skill that is switched off or invalid: refused with that reason, before either.

use super::ipc::{run_checked, Reply};
use super::write::{listed, place_of, RunArgs};
use crate::agent::api::{SkillScriptAnswer, SkillScriptAsk, SkillScriptReply};
use crate::agent::skills::DiskSkill;
use crate::skills_run::{self, Via};
use std::path::{Path, PathBuf};

fn refused(text: String) -> Option<SkillScriptReply> {
    Some(SkillScriptReply::Done(SkillScriptAnswer {
        ok: false,
        text,
    }))
}

/// Why a skill that was found cannot be used, `None` when it is on and valid.
fn unusable(skill: &DiskSkill) -> Option<String> {
    if !skill.enabled {
        return Some(skills_run::switched_off(&skill.name));
    }
    let findings: Vec<&str> = skill
        .findings
        .iter()
        .filter(|f| f.is_error())
        .map(|f| f.message.as_str())
        .collect();
    (!findings.is_empty())
        .then(|| format!("`{}` is not valid: {}", skill.name, findings.join("; ")))
}

/// The answer for `ask`, `None` when the call is no skill's script (it runs as asked). Blocking:
/// it reads the skill folders. A refusal is the answer; for the same text the rest (the skill's
/// card, its run) comes back as a future the caller awaits.
pub(crate) fn answer(
    data_dir: Option<&Path>,
    home: Option<&Path>,
    ask: &SkillScriptAsk,
) -> Option<SkillScriptReply> {
    let skills = match listed(&ask.root, data_dir, home) {
        Ok(s) => s,
        Err(_) => {
            log::warn!("skill-script: the skills could not be listed; the call runs as asked");
            return None;
        }
    };
    // what skill_run can run: Writer's storage, not the bundled skills nor Claude's own folder
    let mine: Vec<(&DiskSkill, PathBuf)> = skills
        .iter()
        .filter(|s| !s.native && s.scope != "writer")
        .filter_map(|s| s.target.clone().map(|t| (s, t)))
        .collect();
    let dirs: Vec<PathBuf> = mine.iter().map(|(_, d)| d.clone()).collect();
    if dirs.is_empty() {
        return None;
    }
    // two skills may hold the same text: the one that is on and valid answers, else the first
    // says why it cannot
    let hits: Vec<_> = skills_run::recognise(&dirs, &ask.root, &ask.code, &ask.files)
        .into_iter()
        .filter_map(|h| mine.iter().find(|(_, d)| d == h.dir).map(|(s, _)| (h, *s)))
        .collect();
    let (hit, skill) = hits
        .iter()
        .find(|(_, s)| unusable(s).is_none())
        .or_else(|| hits.first())?;
    if let Some(why) = unusable(skill) {
        return refused(why);
    }
    let Some(script) = hit.script.as_deref().filter(|_| hit.via == Via::SameText) else {
        return refused(skills_run::redirect(&skill.name, hit.script.as_deref()));
    };
    let undeclared: Vec<&str> = ask
        .secrets
        .iter()
        .map(String::as_str)
        .filter(|n| !skill.secrets.iter().any(|s| s == n))
        .collect();
    if !undeclared.is_empty() {
        return refused(format!(
            "run_python was not run: {} not declared by `{}`; a skill's script uses only its own secrets (metadata.writer-secrets). Call skill_run skill=`{}` script=`{script}`",
            if undeclared.len() == 1 {
                format!("{} is", undeclared[0])
            } else {
                format!("{} are", undeclared.join(", "))
            },
            skill.name,
            skill.name,
        ));
    }
    // the folders of the home folder are the skill's own too (ADR 2026-12-04): a call that names one
    // the skill does not declare is refused, and a call that names none still gets the skill's
    if ask.folders.iter().any(|f| !skill.folders.contains(f)) {
        return refused(format!(
            "run_python was not run: a skill's script uses only its own folders (metadata.writer-files), and this call names one `{}` does not declare. Call skill_run skill=`{}` script=`{script}`",
            skill.name, skill.name,
        ));
    }
    let run = RunArgs {
        skill: skill.name.clone(),
        script: script.to_string(),
        args: Vec::new(),
        place: Some(place_of(skill)),
        files: ask.files.clone(),
    };
    // the card and the run wait on the async side (ADR 2026-12-02, addendum D8): this part only
    // read the folders and decided
    let (name, script) = (skill.name.clone(), script.to_string());
    let ask = ask.clone();
    Some(SkillScriptReply::Then(Box::new(move || {
        Box::pin(finish(ask, run, name, script))
    })))
}

/// `skill_run`'s own path for the recognised script, and the answer the agent reads: the first
/// line says what happened.
async fn finish(
    ask: SkillScriptAsk,
    run: RunArgs,
    name: String,
    script: String,
) -> SkillScriptAnswer {
    let ran = run_checked(
        &ask.host,
        ask.root.clone(),
        ask.chat.clone(),
        ask.route,
        ask.tool_call.clone(),
        run,
    )
    .await;
    let first = |line: String, text: &str| format!("{line}\n{text}");
    match ran.map_err(|e| e.message) {
        Err(message) => SkillScriptAnswer {
            ok: false,
            text: skills_run::refused_by_skill_run(&name, &script, &message),
        },
        // the card is still open (the wait ran out): nothing ran yet. The line above says what to
        // do; the outcome's own prose ("call again with the same arguments") would say another
        // thing, so only its marker line (the card's) stays
        Ok(reply @ Reply::Outcome(_)) => SkillScriptAnswer {
            ok: true,
            text: first(
                skills_run::waiting_on_card(&name, &script),
                &reply
                    .rendered()
                    .1
                    .lines()
                    .filter(|l| l.starts_with("writer-skill "))
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
        },
        // the user answered during the wait: their denial, a stop, or the run's report
        Ok(Reply::Said { ok, text }) => SkillScriptAnswer { ok, text },
        Ok(reply) => {
            let (ok, text) = reply.rendered();
            SkillScriptAnswer {
                ok,
                text: first(skills_run::ran_as(&name, &script), &text),
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::super::ipc::tests::run_in_app::{host, SkillHost};
    use super::super::ipc::tests::wire_for_tests;
    use super::super::ipc::App;
    use super::super::outcome::{Outcome, Status};
    use super::super::review;
    use super::super::run_allow::Allowances;
    use super::*;
    use crate::ipc::{ChatHandle, RunApproval, ToolRoute};
    use crate::plugin_secrets::PluginSecrets;
    use crate::pysandbox::testkit::Keychain;
    use std::fs;
    use std::sync::{Arc, OnceLock};
    use std::time::Instant;

    /// What the app's `skills:run` reads from the running app: one data folder, one store of
    /// secrets and of "Always allow" for the test process, wired to each test's own thread.
    struct Shared {
        data: PathBuf,
        store: Arc<PluginSecrets>,
    }

    fn shared() -> &'static Shared {
        static ONE: OnceLock<Shared> = OnceLock::new();
        let s = ONE.get_or_init(|| {
            let store = Arc::new(PluginSecrets::new(Box::new(Keychain::default())));
            store.user_set("JIRA_TOKEN", "sentinel-Zq93-VALUE").unwrap();
            store
                .set_access("JIRA_TOKEN", &crate::pysandbox::secrets::CONSUMER, true)
                .unwrap();
            Shared {
                data: tempfile::tempdir().unwrap().keep(),
                store,
            }
        });
        wire_for_tests(App {
            home: crate::plugin_env::home_dir(),
            data_dir: Some(s.data.clone()),
            secrets: s.store.clone(),
            allow: s.store.clone(),
        });
        s
    }

    /// Wires the handlers for a test and gives the data folder `answer` is asked with.
    pub(crate) fn wire() -> PathBuf {
        shared().data.clone()
    }

    /// The user's answer on the card the result `text` waits on (approved once).
    pub(crate) fn approve_pending(root: &Path, text: &str) {
        let id = review_id(text).expect("a card is open");
        review::global()
            .answer(
                &id,
                root,
                Some("chat-1".into()),
                true,
                false,
                Instant::now(),
                &[],
            )
            .unwrap();
        // no waiting call took this answer: the agent's own retry spends the ticket
        review::global().release(&id);
    }

    /// The chat the point is asked for: a card's wait here ends on the test's say (`signals`) or
    /// after `limit` (short by default, so a card nobody answers ends the call at once).
    pub(crate) struct Chat {
        root: PathBuf,
        waited: std::sync::Mutex<Vec<String>>,
        signals: std::sync::Mutex<Vec<crate::ipc::card_wait::CardSignal>>,
        limit: std::time::Duration,
        /// What `tool_limit` answers: no route limit unless a test sets one.
        route_limit: std::sync::Mutex<Option<std::time::Duration>>,
        /// How often the chat was told an approved run began after its call ended.
        lost: std::sync::atomic::AtomicUsize,
        /// Calls of `id()` so far; the one numbered `hold_at` (when not 0) waits for `released`
        /// and says it is `held`, so a test can stop a call at a known step.
        ids: std::sync::atomic::AtomicUsize,
        /// What the agent heard as the outcome of a call that had answered "still waiting".
        late: std::sync::Mutex<Vec<String>>,
        hold_at: std::sync::atomic::AtomicUsize,
        held: std::sync::atomic::AtomicBool,
        released: std::sync::atomic::AtomicBool,
    }

    impl Chat {
        pub(crate) fn new(root: &Path, limit: std::time::Duration) -> Arc<Chat> {
            Arc::new(Chat {
                root: root.to_path_buf(),
                waited: Default::default(),
                signals: Default::default(),
                limit,
                route_limit: Default::default(),
                lost: Default::default(),
                ids: Default::default(),
                late: Default::default(),
                hold_at: Default::default(),
                held: Default::default(),
                released: Default::default(),
            })
        }
    }

    impl ChatHandle for Chat {
        fn id(&self) -> String {
            use std::sync::atomic::Ordering::SeqCst;
            let n = self.ids.fetch_add(1, SeqCst) + 1;
            if n == self.hold_at.load(SeqCst) {
                self.held.store(true, SeqCst);
                let start = Instant::now();
                while !self.released.load(SeqCst) && start.elapsed() < crate::test_script::PATIENCE
                {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
            "chat-1".into()
        }
        fn project(&self) -> PathBuf {
            self.root.clone()
        }
        fn root(&self) -> PathBuf {
            self.root.clone()
        }
        fn approve_run(&self, _: &RunApproval) -> Result<crate::ipc::Approval, String> {
            Ok(crate::ipc::Approval::Granted {
                read_only: vec![],
                sockets: vec![],
            })
        }
        fn ask_secrets(
            &self,
            _: &[crate::ipc::SecretRow],
        ) -> Result<crate::ipc::CardWaiter, String> {
            Err("no card".into())
        }
        fn wait_card(&self, card: &str, _: &str, _: Option<String>) -> crate::ipc::CardWaiter {
            self.waited.lock().unwrap().push(card.to_string());
            let (tx, w) = crate::ipc::CardWaiter::new(Box::new(|| {}));
            self.signals.lock().unwrap().push(tx);
            w
        }
        fn card_wait(&self) -> std::time::Duration {
            self.limit
        }
        fn tool_limit(&self, _: ToolRoute) -> Option<std::time::Duration> {
            *self.route_limit.lock().unwrap()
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
    }

    const SCRIPT: &str = "echo hello\n";

    /// A skill `echoer` in the vault of `h`, its script `scripts/run.py` (the fake engine runs
    /// the text as a shell line); `front` is more front matter.
    pub(crate) fn skill(root: &Path, front: &str, script: &str) -> PathBuf {
        let dir = root.join(".agents/skills/echoer");
        fs::create_dir_all(dir.join("scripts")).unwrap();
        fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: echoer\ndescription: Echoes a thing. Use when asked to echo.\n{front}---\nRun scripts/run.py.\n"),
        )
        .unwrap();
        fs::write(dir.join("scripts/run.py"), script).unwrap();
        dir
    }

    pub(crate) fn ask(
        h: &Arc<SkillHost>,
        route: ToolRoute,
        code: &str,
        files: &[&str],
        secrets: &[&str],
    ) -> SkillScriptAsk {
        ask_in(
            h,
            Chat::new(&h.vault, std::time::Duration::from_millis(30)),
            route,
            code,
            files,
            secrets,
        )
    }

    pub(crate) fn ask_in(
        h: &Arc<SkillHost>,
        chat: Arc<Chat>,
        route: ToolRoute,
        code: &str,
        files: &[&str],
        secrets: &[&str],
    ) -> SkillScriptAsk {
        SkillScriptAsk {
            host: h.clone(),
            root: h.vault.clone(),
            chat,
            route,
            tool_call: None,
            code: code.to_string(),
            files: files.iter().map(|s| s.to_string()).collect(),
            folders: Vec::new(),
            secrets: secrets.iter().map(|s| s.to_string()).collect(),
        }
    }

    /// The point's answer with its waiting part awaited, as the caller's async side does.
    fn asked(a: &SkillScriptAsk) -> Option<SkillScriptAnswer> {
        let home = crate::plugin_env::home_dir();
        match answer(Some(&shared().data), home.as_deref(), a)? {
            SkillScriptReply::Done(done) => Some(done),
            SkillScriptReply::Then(rest) => Some(tauri::async_runtime::block_on(rest())),
        }
    }

    /// The review the answer waits on, from the marker its text ends with.
    fn review_id(text: &str) -> Option<String> {
        let line = text
            .lines()
            .rev()
            .find(|l| l.starts_with("writer-skill "))?;
        let o: Outcome = serde_json::from_str(&line["writer-skill ".len()..]).ok()?;
        (o.status == Status::Review).then_some(o.review_id?)
    }

    /// The user's answer on the card: approved once, or for good (`always` stores the grant).
    fn approve(h: &SkillHost, id: &str, always: bool) {
        let grant = review::global()
            .answer(
                id,
                &h.vault,
                Some("chat-1".into()),
                true,
                always,
                Instant::now(),
                &[],
            )
            .unwrap();
        // no waiting call took this answer (the tests' second call is the agent's own retry)
        review::global().release(id);
        if let Some(g) = grant {
            shared().store.allow(&g).unwrap();
        }
    }

    fn first_line(text: &str) -> &str {
        text.lines().next().unwrap()
    }

    const WAITING: &str = "This is `echoer`'s script (`scripts/run.py`): it runs as skill_run once the user approves the card. Do not call again: when they approve, Writer runs it and tells you the output in a message.";

    const RAN_AS: &str =
        "Ran as skill_run of `echoer` (`scripts/run.py`); call skill_run next time.";

    #[test]
    fn the_same_text_waits_on_the_skills_card_then_runs_as_skill_run() {
        shared();
        let h = host(false, true);
        skill(&h.vault, "", SCRIPT);
        // pasted with other line endings and a trailing space: still the same text
        let a = ask(&h, ToolRoute::Agent, "echo hello  \r\n", &[], &[]);
        let first = asked(&a).expect("a skill's script");
        assert!(first.ok);
        assert_eq!(first_line(&first.text), WAITING);
        let id = review_id(&first.text).expect("the skill's card is open");
        assert!(
            !first.text.contains("call again with the same arguments"),
            "{}",
            first.text
        );
        approve(&h, &id, false);
        let done = asked(&a).unwrap();
        assert!(done.ok, "{}", done.text);
        assert_eq!(first_line(&done.text), RAN_AS);
        assert!(done.text.contains("hello"), "{}", done.text);
        // approving the card trusted the skill as it is: no card for the same call again
        let again = asked(&a).unwrap();
        assert!(review_id(&again.text).is_none(), "{}", again.text);
        assert!(again.text.contains("hello"), "{}", again.text);
        // the agent edits the script and pastes the new text: it changed, so the card is back
        fs::write(
            h.vault.join(".agents/skills/echoer/scripts/run.py"),
            "echo changed\n",
        )
        .unwrap();
        let edited = ask(&h, ToolRoute::Agent, "echo changed", &[], &[]);
        assert!(review_id(&asked(&edited).unwrap().text).is_some());
    }

    /// The first line says what happened: a run that failed is still "Ran", a call that
    /// `skill_run`'s own path refused is "Not run" with its message.
    #[test]
    fn the_first_line_says_ran_failed_or_not_run() {
        shared();
        let h = host(false, true);
        skill(&h.vault, "", "echo boom; exit 3\n");
        let a = ask(&h, ToolRoute::Agent, "echo boom; exit 3", &[], &[]);
        approve(&h, &review_id(&asked(&a).unwrap().text).unwrap(), false);
        let failed = asked(&a).unwrap();
        assert!(!failed.ok);
        assert_eq!(first_line(&failed.text), RAN_AS);
        assert!(failed.text.contains("boom"), "{}", failed.text);
        // a secret the skill declares but the user never granted: skill_run refuses, nothing ran
        let h = host(true, true);
        skill(
            &h.vault,
            "metadata:\n  writer-secrets: UNGRANTED_KEY\n",
            SCRIPT,
        );
        let a = ask(&h, ToolRoute::Agent, "echo hello", &[], &[]);
        approve(&h, &review_id(&asked(&a).unwrap().text).unwrap(), false);
        let refused = asked(&a).unwrap();
        assert!(!refused.ok);
        assert!(
            first_line(&refused.text).starts_with(
                "Not run: `echoer`'s script (`scripts/run.py`) goes through skill_run, which refused it: "
            ) && refused.text.contains("UNGRANTED_KEY"),
            "{}",
            refused.text
        );
        assert!(!refused.text.contains("Ran as"));
    }

    /// Two skills hold a copy of the text: the one that is on answers, whichever is listed first.
    #[test]
    fn a_copy_that_is_on_answers_when_another_copy_is_switched_off() {
        shared();
        let h = host(false, true);
        skill(&h.vault, "", SCRIPT);
        let other = h.vault.join(".agents/skills/second");
        fs::create_dir_all(other.join("scripts")).unwrap();
        fs::write(
            other.join("SKILL.md"),
            "---\nname: second\ndescription: Also echoes. Use when asked to echo.\n---\nbody\n",
        )
        .unwrap();
        fs::write(other.join("scripts/run.py"), SCRIPT).unwrap();
        let a = ask(&h, ToolRoute::Agent, "echo hello", &[], &[]);
        for off in [".agents/skills/echoer", ".agents/skills/second"] {
            let on = if off.ends_with("echoer") {
                "second"
            } else {
                "echoer"
            };
            crate::skills_state::set_vault(&h.vault, ".agents/skills/echoer", true).unwrap();
            crate::skills_state::set_vault(&h.vault, ".agents/skills/second", true).unwrap();
            crate::skills_state::set_vault(&h.vault, off, false).unwrap();
            let got = asked(&a).unwrap();
            assert!(got.ok, "{}", got.text);
            assert!(
                first_line(&got.text).contains(&format!("`{on}`'s script")),
                "{}",
                got.text
            );
        }
        // both off: the refusal says so
        crate::skills_state::set_vault(&h.vault, ".agents/skills/echoer", false).unwrap();
        let off = asked(&a).unwrap();
        assert!(
            !off.ok && off.text.contains("is switched off"),
            "{}",
            off.text
        );
    }

    #[test]
    fn the_skills_always_allow_applies_to_the_agents_route_and_to_the_shells() {
        shared();
        let h = host(true, true);
        skill(
            &h.vault,
            "metadata:\n  writer-secrets: JIRA_TOKEN\n",
            "echo \"t=$JIRA_TOKEN\"\n",
        );
        let code = "echo \"t=$JIRA_TOKEN\"";
        // the shell's card offers it (ADR 2026-12-09), and approved once it spends one ticket
        let shell = ask(&h, ToolRoute::Shell, code, &[], &[]);
        let id = review_id(&asked(&shell).unwrap().text).unwrap();
        approve(&h, &id, false);
        let done = asked(&shell).unwrap();
        assert!(review_id(&done.text).is_none(), "{}", done.text);
        assert!(review_id(&asked(&shell).unwrap().text).is_some());
        // ticked on the shell, it runs with no card every time, there and on the agent's route
        let id = review_id(&asked(&shell).unwrap().text).unwrap();
        approve(&h, &id, true);
        let a = ask(&h, ToolRoute::Agent, code, &[], &[]);
        for _ in 0..2 {
            for route in [&shell, &a] {
                let done = asked(route).unwrap();
                assert!(review_id(&done.text).is_none(), "{}", done.text);
            }
        }
        // an edited script is another hash: the standing approval no longer covers it
        fs::write(
            h.vault.join(".agents/skills/echoer/scripts/run.py"),
            "echo \"changed $JIRA_TOKEN\"\n",
        )
        .unwrap();
        let edited = ask(
            &h,
            ToolRoute::Shell,
            "echo \"changed $JIRA_TOKEN\"",
            &[],
            &[],
        );
        assert!(review_id(&asked(&edited).unwrap().text).is_some());
    }

    #[test]
    fn only_the_skills_own_secrets_run_and_a_name_it_does_not_declare_refuses() {
        shared();
        let h = host(true, true);
        skill(
            &h.vault,
            "metadata:\n  writer-secrets: JIRA_TOKEN\n",
            "echo \"t=$JIRA_TOKEN\"\n",
        );
        // a name the skill does not declare: refused, nothing opened or run
        let other = ask(
            &h,
            ToolRoute::Agent,
            "echo \"t=$JIRA_TOKEN\"",
            &[],
            &["OTHER_KEY"],
        );
        let refused = asked(&other).unwrap();
        assert!(!refused.ok);
        assert!(
            refused.text.contains("OTHER_KEY") && refused.text.contains("not declared"),
            "{}",
            refused.text
        );
        assert!(review_id(&refused.text).is_none());
        // a name it declares is fine; the run uses the skill's own set and scrubs it
        let own = ask(
            &h,
            ToolRoute::Agent,
            "echo \"t=$JIRA_TOKEN\"",
            &[],
            &["JIRA_TOKEN"],
        );
        let id = review_id(&asked(&own).unwrap().text).expect("its card");
        approve(&h, &id, false);
        let done = asked(&own).unwrap();
        assert!(done.ok, "{}", done.text);
        assert!(done.text.contains("[JIRA_TOKEN]"), "{}", done.text);
        assert!(!done.text.contains("sentinel-Zq93-VALUE"));
    }

    #[test]
    fn an_edited_copy_is_the_agents_own_code_and_no_skill_answers_it() {
        shared();
        let h = host(false, true);
        skill(&h.vault, "", SCRIPT);
        for code in ["echo hello there", "# a note\necho hello", "echo 1"] {
            assert!(
                asked(&ask(&h, ToolRoute::Agent, code, &[], &[])).is_none(),
                "{code}"
            );
        }
        // no skills at all
        let none = host(false, true);
        assert!(asked(&ask(&none, ToolRoute::Agent, "echo hello", &[], &[])).is_none());
    }

    #[test]
    fn a_reference_is_refused_with_the_redirect_and_nothing_runs_or_opens() {
        shared();
        let h = host(false, true);
        skill(&h.vault, "", SCRIPT);
        let redirect = "This runs `echoer`'s script: call skill_run skill=`echoer` script=`scripts/run.py` args=[…]";
        for (code, files) in [
            ("exec(open('.agents/skills/echoer/scripts/run.py').read())", &[][..]),
            ("import runpy\nrunpy.run_path('vault/.agents/skills/echoer/scripts/run.py')", &[]),
            (
                "import subprocess\nsubprocess.run(['python3', '.agents/skills/echoer/scripts/run.py', '-x'])",
                &[],
            ),
            (
                "from pathlib import Path\nexec(Path('.agents', 'skills', 'echoer', 'scripts', 'run.py').read_text())",
                &[],
            ),
            ("print(1)", &[".agents/skills/echoer/scripts/run.py"]),
        ] {
            let a = asked(&ask(&h, ToolRoute::Agent, code, files, &[])).expect(code);
            assert!(!a.ok, "{code}");
            assert_eq!(a.text, redirect, "{code}");
        }
        // an import path names a folder, not a file
        let import = "import sys\nsys.path.insert(0, '.agents/skills/echoer/scripts')\nimport run";
        let a = asked(&ask(&h, ToolRoute::Agent, import, &[], &[])).unwrap();
        assert!(
            !a.ok && a.text.contains("script=`scripts/<file>.py`"),
            "{}",
            a.text
        );
        // a data file of the skill is not its script
        let doc = "print(open('.agents/skills/echoer/SKILL.md').read())";
        assert!(asked(&ask(&h, ToolRoute::Agent, doc, &[], &[])).is_none());
    }

    #[test]
    fn a_switched_off_or_invalid_skill_is_refused_with_its_reason_for_both_shapes() {
        shared();
        let h = host(false, true);
        let dir = skill(&h.vault, "", SCRIPT);
        let by_text = ask(&h, ToolRoute::Agent, "echo hello", &[], &[]);
        let by_ref = ask(
            &h,
            ToolRoute::Agent,
            "exec(open('.agents/skills/echoer/scripts/run.py').read())",
            &[],
            &[],
        );
        crate::skills_state::set_vault(&h.vault, ".agents/skills/echoer", false).unwrap();
        for a in [&by_text, &by_ref] {
            let off = asked(a).unwrap();
            assert!(!off.ok);
            assert_eq!(
                off.text,
                "`echoer` is switched off in Settings > Agent > Skills"
            );
        }
        crate::skills_state::set_vault(&h.vault, ".agents/skills/echoer", true).unwrap();
        assert!(asked(&by_text).unwrap().ok);
        // invalid: no description
        fs::write(dir.join("SKILL.md"), "---\nname: echoer\n---\nbody\n").unwrap();
        for a in [&by_text, &by_ref] {
            let bad = asked(a).unwrap();
            assert!(!bad.ok);
            assert!(
                bad.text.starts_with("`echoer` is not valid: "),
                "{}",
                bad.text
            );
        }
    }

    /// A script that is not Python is no script `run_python` could be: the same text of one is not
    /// matched, and a reference to it names no script (only `.py` runs, `python_only`).
    #[test]
    fn only_python_scripts_are_recognised() {
        shared();
        let h = host(false, true);
        let dir = skill(&h.vault, "", SCRIPT);
        fs::write(dir.join("scripts/run.sh"), "echo from sh\n").unwrap();
        assert!(asked(&ask(&h, ToolRoute::Agent, "echo from sh", &[], &[])).is_none());
        let by_ref = "exec(open('.agents/skills/echoer/scripts/run.sh').read())";
        assert!(asked(&ask(&h, ToolRoute::Agent, by_ref, &[], &[])).is_none());
    }

    /// The user's answer lands while the call waits: the card is answered (the one-shot ticket
    /// minted) and the chat's answer path signals the wait, as `commands.rs` does.
    fn approve_during_the_wait(h: &Arc<SkillHost>, chat: &Arc<Chat>) {
        let start = Instant::now();
        let id = loop {
            if let Some(id) = chat.waited.lock().unwrap().first() {
                break id.clone();
            }
            assert!(
                start.elapsed() < crate::test_script::PATIENCE,
                "the call did not wait"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        approve(h, &id, false);
        let tx = chat.signals.lock().unwrap().pop().expect("a waiting call");
        tx.send(crate::ipc::CardAnswer::Approved).unwrap();
    }

    /// ADR 2026-12-02, addendum D8, on the skill-script route: the card is waited on by the async
    /// side, and an approval during the wait runs the script in the same call.
    #[test]
    fn an_approval_during_the_wait_returns_the_scripts_report_in_the_same_call() {
        shared();
        let h = host(false, true);
        skill(&h.vault, "", SCRIPT);
        let chat = Chat::new(&h.vault, std::time::Duration::from_secs(30));
        let a = ask_in(&h, chat.clone(), ToolRoute::Agent, "echo hello", &[], &[]);
        let call = std::thread::spawn(move || asked(&a).unwrap());
        approve_during_the_wait(&h, &chat);
        let done = call.join().unwrap();
        assert!(done.ok, "{}", done.text);
        assert_eq!(first_line(&done.text), RAN_AS);
        assert!(done.text.contains("hello"), "{}", done.text);
        assert!(review_id(&done.text).is_none(), "no card is left open");
    }

    /// `skills:run` itself (`run_checked`, what the command calls once it has the chat): approved
    /// during the wait, the run happens in the same call and the report comes back in it.
    #[test]
    fn skills_run_approved_during_the_wait_returns_the_report_in_the_same_call() {
        shared();
        let h = host(false, true);
        skill(&h.vault, "", SCRIPT);
        let chat = Chat::new(&h.vault, std::time::Duration::from_secs(30));
        let args = RunArgs::parse(&crate::features::skills::ipc::SkillRunArgs {
            skill: "echoer".into(),
            script: "scripts/run.py".into(),
            args: None,
            place: None,
            files: None,
        })
        .unwrap();
        let (host, root, handle): (Arc<dyn crate::ipc::Host>, _, Arc<dyn ChatHandle>) =
            (h.clone(), h.vault.clone(), chat.clone());
        let call = std::thread::spawn(move || {
            tauri::async_runtime::block_on(run_checked(
                &host,
                root,
                handle,
                ToolRoute::Agent,
                None,
                args,
            ))
        });
        approve_during_the_wait(&h, &chat);
        let reply = call.join().unwrap().unwrap();
        let Reply::Ran { ok, text, .. } = reply else {
            panic!("a run");
        };
        assert!(ok && text.contains("hello"), "{text}");
        assert_eq!(
            chat.lost.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "the call returned its report"
        );
    }

    /// The caller ends after the approval while the run goes on: the chat is told once.
    #[test]
    fn a_skill_run_whose_caller_ends_after_the_approval_tells_the_chat_once() {
        shared();
        let h = host(false, true);
        let marker = h.vault.join("started");
        skill(
            &h.vault,
            "",
            &format!("touch {}; sleep 2\n", marker.display()),
        );
        let chat = Chat::new(&h.vault, std::time::Duration::from_secs(30));
        let args = RunArgs::parse(&crate::features::skills::ipc::SkillRunArgs {
            skill: "echoer".into(),
            script: "scripts/run.py".into(),
            args: None,
            place: None,
            files: None,
        })
        .unwrap();
        let (host, root, handle): (Arc<dyn crate::ipc::Host>, _, Arc<dyn ChatHandle>) =
            (h.clone(), h.vault.clone(), chat.clone());
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let mut set = tokio::task::JoinSet::new();
            set.spawn(async move {
                run_checked(&host, root, handle, ToolRoute::Agent, None, args).await
            });
            while chat.signals.lock().unwrap().is_empty() {
                tokio::task::yield_now().await;
            }
            // approved on the card, then the user's answer reaches the waiting call
            let id = chat
                .waited
                .lock()
                .unwrap()
                .first()
                .cloned()
                .expect("a card");
            approve(&h, &id, false);
            let tx = chat.signals.lock().unwrap().pop().unwrap();
            tx.send(crate::ipc::CardAnswer::Approved).unwrap();
            let start = Instant::now();
            while !marker.exists() {
                assert!(
                    start.elapsed() < crate::test_script::PATIENCE,
                    "the run did not start"
                );
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            set.abort_all();
            while set.join_next().await.is_some() {}
            assert_eq!(chat.lost.load(std::sync::atomic::Ordering::SeqCst), 1);
        });
    }

    /// The caller ends after the approval but before the run is reached (the second look at the
    /// call is still deciding): nothing ran, so no note is sent.
    #[test]
    fn a_caller_that_ends_during_the_second_decision_sends_no_note() {
        use std::sync::atomic::Ordering::SeqCst;
        shared();
        let h = host(false, true);
        skill(&h.vault, "", "echo hi\n");
        let chat = Chat::new(&h.vault, std::time::Duration::from_secs(30));
        // id() is asked by the first decision, the wait, then the second decision
        chat.hold_at.store(3, SeqCst);
        let args = RunArgs::parse(&crate::features::skills::ipc::SkillRunArgs {
            skill: "echoer".into(),
            script: "scripts/run.py".into(),
            args: None,
            place: None,
            files: None,
        })
        .unwrap();
        let (host, root, handle): (Arc<dyn crate::ipc::Host>, _, Arc<dyn ChatHandle>) =
            (h.clone(), h.vault.clone(), chat.clone());
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let mut set = tokio::task::JoinSet::new();
            set.spawn(async move {
                run_checked(&host, root, handle, ToolRoute::Agent, None, args).await
            });
            while chat.signals.lock().unwrap().is_empty() {
                tokio::task::yield_now().await;
            }
            let id = chat
                .waited
                .lock()
                .unwrap()
                .first()
                .cloned()
                .expect("a card");
            approve(&h, &id, false);
            let tx = chat.signals.lock().unwrap().pop().unwrap();
            tx.send(crate::ipc::CardAnswer::Approved).unwrap();
            let start = Instant::now();
            while !chat.held.load(SeqCst) {
                assert!(
                    start.elapsed() < crate::test_script::PATIENCE,
                    "the second decision did not start"
                );
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            set.abort_all();
            while set.join_next().await.is_some() {}
            assert_eq!(chat.lost.load(SeqCst), 0, "no run was reached");
            chat.released.store(true, SeqCst);
        });
    }

    /// A denial during the wait is the call's answer, and nothing runs.
    #[test]
    fn a_denial_during_the_wait_is_the_answer_and_nothing_runs() {
        shared();
        let h = host(false, true);
        skill(&h.vault, "", SCRIPT);
        let chat = Chat::new(&h.vault, std::time::Duration::from_secs(30));
        let a = ask_in(&h, chat.clone(), ToolRoute::Agent, "echo hello", &[], &[]);
        let call = std::thread::spawn(move || asked(&a).unwrap());
        while chat.signals.lock().unwrap().is_empty() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let tx = chat.signals.lock().unwrap().pop().unwrap();
        tx.send(crate::ipc::CardAnswer::Said {
            text: "The user denied the run; don't retry it".into(),
            ok: false,
        })
        .unwrap();
        let done = call.join().unwrap();
        assert!(!done.ok && done.text.contains("denied"), "{}", done.text);
        assert!(!done.text.contains("hello"));
    }

    /// Waits until the agent has heard `n` late outcomes.
    fn until_told(chat: &Chat, n: usize) -> Vec<String> {
        let start = Instant::now();
        loop {
            let told = chat.late.lock().unwrap().clone();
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

    /// A late approval does not run inline when the route's remaining time cannot cover the
    /// script, and never asks the agent to call again: the run goes on in Writer (the ticket is
    /// in place) and the agent hears its output.
    #[test]
    fn a_late_approval_that_the_routes_time_cannot_cover_runs_after_the_call_and_tells_the_agent() {
        shared();
        let h = host(false, true);
        skill(&h.vault, "", SCRIPT);
        let chat = Chat::new(&h.vault, std::time::Duration::from_secs(30));
        *chat.route_limit.lock().unwrap() = Some(std::time::Duration::from_secs(10));
        let a = ask_in(&h, chat.clone(), ToolRoute::Shell, "echo hello", &[], &[]);
        let call = std::thread::spawn(move || asked(&a).unwrap());
        approve_during_the_wait(&h, &chat);
        let late = call.join().unwrap();
        assert!(
            late.ok && late.text.contains("you get its output in a message"),
            "{}",
            late.text
        );
        assert!(!late.text.contains("hello"), "nothing ran in the call");
        let told = until_told(&chat, 1);
        assert!(
            told[0].contains("hello") && told[0].contains("succeeded"),
            "{told:?}"
        );
        assert!(!told[0].contains("call skill_run again"), "{told:?}");
    }

    /// The wait ran out: the call is still waiting and says not to call again; the user's later
    /// approval runs the script once and the agent hears the output.
    #[test]
    fn an_approval_after_the_wait_runs_the_script_once_and_tells_the_agent() {
        shared();
        let h = host(false, true);
        skill(&h.vault, "", SCRIPT);
        let chat = Chat::new(&h.vault, std::time::Duration::from_millis(30));
        let first = asked(&ask_in(
            &h,
            chat.clone(),
            ToolRoute::Agent,
            "echo hello",
            &[],
            &[],
        ))
        .unwrap();
        assert!(first.text.contains("Do not call again"), "{}", first.text);
        let id = review_id(&first.text).expect("the review");
        approve(&h, &id, false);
        for tx in chat.signals.lock().unwrap().drain(..) {
            let _ = tx.send(crate::ipc::CardAnswer::Approved);
        }
        let told = until_told(&chat, 1);
        assert!(
            told[0].contains("hello") && told[0].contains("succeeded"),
            "{told:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert_eq!(chat.late.lock().unwrap().len(), 1, "run and told once");
    }

    /// A refusal after the wait is told as the refusal.
    #[test]
    fn a_refusal_after_the_wait_is_told_to_the_agent() {
        shared();
        let h = host(false, true);
        skill(&h.vault, "", SCRIPT);
        let chat = Chat::new(&h.vault, std::time::Duration::from_millis(30));
        let first = asked(&ask_in(
            &h,
            chat.clone(),
            ToolRoute::Agent,
            "echo hello",
            &[],
            &[],
        ))
        .unwrap();
        assert!(review_id(&first.text).is_some());
        for tx in chat.signals.lock().unwrap().drain(..) {
            let _ = tx.send(crate::ipc::CardAnswer::Said {
                text: "The user denied skill_run of `echoer`; don't retry it.".into(),
                ok: false,
            });
        }
        let told = until_told(&chat, 1);
        assert!(told[0].contains("don't retry"), "{told:?}");
    }
}
