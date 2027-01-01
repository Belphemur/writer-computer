//! The runner against a fake sandbox and fake interpreters (no network, nothing real needed), and
//! the real sandbox against a real `python3` where this machine has both (skipped otherwise).

use super::*;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Runs the program as it is and remembers every policy it was asked to enforce. `named`: the
/// sandbox it stands for (`landlock`, which cannot hide), else `recording`.
#[derive(Default)]
struct Recording {
    policies: Mutex<Vec<Policy>>,
    named: &'static str,
}

impl Sandbox for Recording {
    fn name(&self) -> &'static str {
        if self.named.is_empty() {
            "recording"
        } else {
            self.named
        }
    }
    fn can_hide(&self) -> bool {
        self.named != "landlock"
    }
    fn ends_descendants(&self) -> bool {
        self.named != "landlock"
    }
    fn check(&self) -> Result<(), String> {
        Ok(())
    }
    fn wrap(&self, policy: &Policy, program: &Path, args: &[OsString]) -> Result<Wrapped, String> {
        self.policies.lock().unwrap().push(policy.clone());
        Ok(Wrapped {
            program: program.to_path_buf(),
            args: args.to_vec(),
            confine: None,
            seccomp: None,
        })
    }
}

/// Runs the program as it is and offers a copy-on-write vault (ADR 2026-12-11): the macOS clone
/// layer over a fake interpreter. A test that needs it checks `stage::clone_works` first.
struct Layered;

impl Sandbox for Layered {
    fn name(&self) -> &'static str {
        "layered"
    }
    fn check(&self) -> Result<(), String> {
        Ok(())
    }
    fn wrap(&self, _: &Policy, program: &Path, args: &[OsString]) -> Result<Wrapped, String> {
        Ok(Wrapped {
            program: program.to_path_buf(),
            args: args.to_vec(),
            confine: None,
            seccomp: None,
        })
    }
    fn layer(&self, _: &Path) -> policy::Layer {
        policy::Layer::Clone
    }
}

/// Runs the program as it is and offers an overlay it never mounts: a run on it meets the vault-wide
/// look for hidden entries (the overlay's lower folder) and nothing else of the layer.
struct OverlayOffer;

impl Sandbox for OverlayOffer {
    fn name(&self) -> &'static str {
        "overlay-offer"
    }
    fn check(&self) -> Result<(), String> {
        Ok(())
    }
    fn wrap(&self, _: &Policy, program: &Path, args: &[OsString]) -> Result<Wrapped, String> {
        Ok(Wrapped {
            program: program.to_path_buf(),
            args: args.to_vec(),
            confine: None,
            seccomp: None,
        })
    }
    fn layer(&self, _: &Path) -> policy::Layer {
        policy::Layer::Overlay
    }
}

/// A real sandbox with its copy-on-write layer taken away: the fallback of ADR 2026-12-10.
struct NoLayer(Box<dyn Sandbox>);

impl Sandbox for NoLayer {
    fn name(&self) -> &'static str {
        self.0.name()
    }
    fn check(&self) -> Result<(), String> {
        self.0.check()
    }
    fn wrap(&self, p: &Policy, program: &Path, args: &[OsString]) -> Result<Wrapped, String> {
        self.0.wrap(p, program, args)
    }
}

#[cfg(unix)]
fn executable(dir: &Path, name: &str, body: &str) -> PathBuf {
    let p = dir.join(name);
    crate::test_script::write_program(&p, &format!("#!/bin/sh\n{body}\n"));
    p
}

/// A "python" that runs its last argument (the script) as shell, itself: one program a run. The
/// script finds its own path in `$script`, not in `$0`.
#[cfg(unix)]
fn fake_python(dir: &Path) -> PathBuf {
    fs::create_dir_all(dir.join("bin")).unwrap();
    executable(
        &dir.join("bin"),
        "python3",
        "for a; do script=$a; done\n. \"$script\"",
    )
}

static SPAWNER: std::sync::LazyLock<crate::features::scope::Spawner> =
    std::sync::LazyLock::new(crate::features::scope::Spawner::detached);

struct Rig {
    _vault: tempfile::TempDir,
    _data: tempfile::TempDir,
    tools: tempfile::TempDir,
    vault: PathBuf,
    data: PathBuf,
}

impl Rig {
    fn new() -> Rig {
        let (vault, data, tools) = (
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
        );
        // the bytes are compared: this vault does not keep the two keys
        crate::vault_ops::keep_off_for_test(&vault.path().canonicalize().unwrap());
        Rig {
            vault: vault.path().canonicalize().unwrap(),
            data: data.path().canonicalize().unwrap(),
            _vault: vault,
            _data: data,
            tools,
        }
    }

    fn context<'a>(
        &self,
        sandbox: &'a dyn Sandbox,
        find: &'a dyn Fn(&str) -> Option<PathBuf>,
        settings: Settings,
    ) -> Context<'a> {
        Context {
            settings,
            data_dir: self.data.clone(),
            vault_root: self.vault.clone(),
            home: None,
            env: vec![
                ("PATH".into(), "/usr/bin:/bin".into()),
                ("LANG".into(), "en_US.UTF-8".into()),
                ("ANTHROPIC_API_KEY".into(), "sk-secret".into()),
                ("AWS_SECRET_ACCESS_KEY".into(), "aws-secret".into()),
                ("GITHUB_TOKEN".into(), "gh-secret".into()),
                ("WRITER_SOMETHING".into(), "x".into()),
            ],
            find,
            sandbox,
            spawner: &SPAWNER,
            limits: Limits::default(),
            secrets: None,
            ask: false,
            boot: None,
            // what the sandbox offers, with no probe of this machine: a test says it outright
            layer: sandbox.layer(&self.data),
            layer_cause: None,
            server: None,
        }
    }
}

fn request(code: &str) -> Request {
    Request {
        staged_skill: Vec::new(),
        staged_entry: None,
        skill_view: None,
        code: code.into(),
        dependencies: String::new(),
        files: vec![],
        args: Vec::new(),
        staged_digest: None,
        approved_folders: None,
        approved_sockets: None,
        allowed: Default::default(),
        grants: Vec::new(),
        timeout: Duration::from_secs(20),
        secrets: vec![],
        ignored_vault_lines: Vec::new(),
        agent_results: None,
        reach_named: false,
        staged_root: None,
        chat_tmp: None,
        timeout_raise: None,
    }
}

#[cfg(unix)]
mod fake {
    use super::secrets::{Approver, Denied, RunCall, SecretPairs};
    use super::*;

    fn python_only(rig: &Rig) -> impl Fn(&str) -> Option<PathBuf> {
        let py = fake_python(rig.tools.path());
        move |n| (n == "python3").then(|| py.clone())
    }

    #[test]
    fn a_script_runs_and_its_exit_and_streams_come_back() {
        let rig = Rig::new();
        let (sb, find) = (Recording::default(), python_only(&rig));
        let ctx = rig.context(&sb, &find, Settings::default());
        let r = run(&ctx, &request("echo out; echo err >&2; exit 3")).unwrap();
        assert_eq!(r.exit, Some(3));
        assert!(!r.succeeded() && !r.timed_out);
        assert_eq!((r.stdout.as_str(), r.stderr.as_str()), ("out\n", "err\n"));
        let text = r.render();
        assert!(text.starts_with("exit 3 ("), "{text}");
        assert!(text.contains("--- stdout ---\nout\n") && text.contains("--- stderr ---\nerr\n"));
        let ok = run(&ctx, &request("echo hi")).unwrap();
        assert!(ok.succeeded());
        assert!(run(&ctx, &request(":"))
            .unwrap()
            .render()
            .contains("(no output)"));
    }

    /// Claude Code's folder in a fake home: this session's saved results, its transcript, another
    /// session's results and a settings file beside them.
    pub(super) fn claude_home() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let home_dir = tempfile::tempdir().unwrap();
        let home = home_dir.path().canonicalize().unwrap();
        let dir = home.join(".claude/projects/-h-V");
        let results = dir.join("S/tool-results");
        fs::create_dir_all(&results).unwrap();
        fs::write(results.join("x.txt"), "saved result").unwrap();
        fs::write(dir.join("S.jsonl"), "transcript").unwrap();
        fs::create_dir_all(dir.join("T/tool-results")).unwrap();
        (home_dir, home, results)
    }

    /// Decided 2026-12-16: the chat's saved tool results are bound read-only with no line naming
    /// them and no approval (no approver is asked: none is there to ask); a run the app handed none
    /// has none.
    #[test]
    fn a_chats_saved_tool_results_are_bound_read_only_with_no_grant_and_no_approval() {
        let rig = Rig::new();
        let (_keep, home, results) = claude_home();
        let (sb, find) = (Recording::default(), python_only(&rig));
        let mut ctx = rig.context(&sb, &find, Settings::default());
        ctx.home = Some(home.clone());
        let with = Request {
            agent_results: Some(results.clone()),
            ..request("echo hi")
        };
        let r = run(&ctx, &with).unwrap();
        assert!(r.succeeded(), "{}", r.render());
        run(&ctx, &request("echo hi")).unwrap();
        let p = sb.policies.lock().unwrap();
        let bound: Vec<_> = p[0]
            .grants
            .iter()
            .filter(|g| g.root() == grants::Root::Home)
            .collect();
        assert_eq!(bound.len(), 1, "{bound:?}");
        assert_eq!(bound[0].path, results);
        assert!(!bound[0].writable() && !bound[0].sockets && !bound[0].file);
        assert!(
            p[1].grants.iter().all(|g| g.root() != grants::Root::Home),
            "no chat, no reach"
        );
        drop(p);
        // not there yet: nothing bound, nothing said
        let gone = Request {
            agent_results: Some(results.parent().unwrap().join("missing")),
            ..request("echo hi")
        };
        let r = run(&ctx, &gone).unwrap();
        assert!(r.notes.is_empty(), "{:?}", r.notes);
        assert!(sb.policies.lock().unwrap()[2]
            .grants
            .iter()
            .all(|g| g.root() != grants::Root::Home));
        // not there yet but named in `files=`: that input is missing, and the run says so
        let named = Request {
            reach_named: true,
            ..gone.clone()
        };
        let r = run(&ctx, &named).unwrap();
        assert!(r.succeeded(), "{}", r.render());
        assert_eq!(
            r.notes,
            ["this chat's saved tool results are not readable in this run: nothing is saved there yet"]
        );
        // no home folder known: the run goes on without them and says so
        ctx.home = None;
        let r = run(&ctx, &with).unwrap();
        assert!(r.succeeded(), "{}", r.render());
        assert!(
            r.notes
                .iter()
                .any(|n| n.contains("saved tool results are not readable")),
            "{:?}",
            r.notes
        );
    }

    /// What the reach holds that the run must not see: on a sandbox that can hide it, counted in
    /// the answer, never named; on Landlock, which cannot, the reach is left out and the run goes on
    /// and says why.
    #[test]
    fn what_the_reach_hides_is_counted_and_a_sandbox_that_cannot_hide_leaves_it_out() {
        let rig = Rig::new();
        let (_keep, home, results) = claude_home();
        fs::write(results.join("x-password.txt"), "secret").unwrap();
        let req = Request {
            agent_results: Some(results.clone()),
            ..request("echo hi")
        };
        for named in ["", "landlock"] {
            let sb = Recording {
                named,
                ..Default::default()
            };
            let find = python_only(&rig);
            let mut ctx = rig.context(&sb, &find, Settings::default());
            ctx.home = Some(home.clone());
            let r = run(&ctx, &req).unwrap();
            assert!(r.succeeded(), "{named}: {}", r.render());
            let bound = sb.policies.lock().unwrap()[0]
                .grants
                .iter()
                .any(|g| g.path == results);
            let text = r.render();
            assert!(!text.contains("x-password"), "{text}");
            if named == "landlock" {
                assert!(!bound);
                assert!(
                    text.contains("saved tool results are not readable"),
                    "{text}"
                );
            } else {
                assert!(bound);
                assert!(
                    text.contains("1 of this chat's saved tool results not readable"),
                    "{text}"
                );
            }
        }
    }

    /// A socket in the reach at the look leaves the reach out, with or without a folder allowed
    /// sockets (so it never turns on the unix-socket filter of a run that asks nothing); without
    /// one it is bound.
    #[test]
    fn a_reach_that_holds_a_socket_is_left_out_with_a_note() {
        let g = |has_socket: bool| grants::Grant {
            line: grants::parse_line("~/a").unwrap(),
            path: PathBuf::from("/h/a"),
            real: "~/a".into(),
            write_pending: false,
            sockets: false,
            has_socket,
            file: false,
            hidden: Vec::new(),
            reach: true,
        };
        let sb = Recording::default();
        let (kept, why) = crate::pysandbox::run::fit_reach(&sb, g(true));
        assert!(kept.is_none() && why.unwrap().contains("socket"));
        let (kept, why) = crate::pysandbox::run::fit_reach(&sb, g(false));
        assert!(kept.is_some() && why.is_none());
    }

    /// The reach is looked at again before the run starts: a change between the looks stops it.
    #[test]
    fn a_reach_that_changes_between_the_looks_stops_the_run() {
        struct Swaps(PathBuf);
        impl Approver for Swaps {
            fn approve(&self, _: &RunCall) -> Result<SecretPairs, Denied> {
                // a secret-named file appears after the first look
                fs::write(self.0.join(".env"), "K=V").unwrap();
                Ok(SecretPairs::default())
            }
        }
        let rig = Rig::new();
        let (_keep, home, results) = claude_home();
        let (sb, find) = (Recording::default(), python_only(&rig));
        let mut ctx = rig.context(&sb, &find, Settings::default());
        ctx.home = Some(home);
        let swaps = Swaps(results.clone());
        ctx.secrets = Some(&swaps);
        ctx.ask = true;
        let e = run(
            &ctx,
            &Request {
                agent_results: Some(results),
                ..request("echo hi")
            },
        )
        .unwrap_err();
        assert!(
            e.to_string()
                .contains("saved tool results changed as the run began"),
            "{e}"
        );
        assert!(sb.policies.lock().unwrap().is_empty(), "nothing ran");
    }

    /// The card's row (decided 2026-12-17): an online run with the reach says so to the approver;
    /// the same run offline, or with no reach, does not, and the digest is the same either way.
    #[test]
    fn an_online_run_with_the_reach_tells_the_card_and_the_digest_does_not_change() {
        #[derive(Default)]
        struct Asked(Mutex<Vec<(bool, String)>>);
        impl Approver for Asked {
            fn approve(&self, call: &RunCall) -> Result<SecretPairs, Denied> {
                self.0
                    .lock()
                    .unwrap()
                    .push((call.info.saved_results, call.digest.to_string()));
                Ok(SecretPairs::default())
            }
        }
        let rig = Rig::new();
        let (_keep, home, results) = claude_home();
        let (sb, find) = (Recording::default(), python_only(&rig));
        let asked = Asked::default();
        for (online, reach, secrets) in [
            (true, true, false),
            (true, false, false),
            (false, true, false),
            (false, true, true),
        ] {
            let mut ctx = rig.context(
                &sb,
                &find,
                Settings {
                    binary: None,
                    network: online,
                },
            );
            ctx.home = Some(home.clone());
            ctx.secrets = Some(&asked);
            ctx.ask = true;
            let req = Request {
                agent_results: reach.then(|| results.clone()),
                secrets: if secrets {
                    vec!["JIRA_TOKEN".into()]
                } else {
                    Vec::new()
                },
                ..request("echo hi")
            };
            run(&ctx, &req).unwrap();
        }
        let asked = asked.0.lock().unwrap();
        // a secret sends data out like the network does: the row, offline too
        assert_eq!(
            asked.iter().map(|a| a.0).collect::<Vec<_>>(),
            [true, false, false, true]
        );
        assert_eq!(asked[0].1, asked[1].1, "the reach is in no digest");
    }

    /// A results folder that is a link (to another session's folder here) is not bound: the run
    /// goes on and says why.
    #[cfg(unix)]
    #[test]
    fn a_saved_results_folder_reached_through_a_link_is_not_bound_and_the_run_says_so() {
        let rig = Rig::new();
        let (_keep, home, results) = claude_home();
        let linked = results.parent().unwrap().parent().unwrap().join("L");
        fs::create_dir_all(&linked).unwrap();
        let other = results
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("T/tool-results");
        std::os::unix::fs::symlink(&other, linked.join("tool-results")).unwrap();
        let (sb, find) = (Recording::default(), python_only(&rig));
        let mut ctx = rig.context(&sb, &find, Settings::default());
        ctx.home = Some(home);
        let req = Request {
            agent_results: Some(linked.join("tool-results")),
            ..request("echo hi")
        };
        let r = run(&ctx, &req).unwrap();
        assert!(
            r.notes
                .iter()
                .any(|n| n.contains("saved tool results are not readable")),
            "{:?}",
            r.notes
        );
        assert!(sb.policies.lock().unwrap()[0]
            .grants
            .iter()
            .all(|g| g.root() != grants::Root::Home));
    }

    /// A vault past the project walk's bounds refuses every Python run, a plain `run_python`
    /// too, before anything is wrapped, with a text that says what happened and that nothing ran.
    #[test]
    fn a_vault_past_the_project_walks_bounds_refuses_a_plain_run() {
        let rig = Rig::new();
        for i in 0..=crate::agent::project::LINKED_MAX_PROJECTS {
            let p = rig.vault.join(format!("P{i}"));
            fs::create_dir_all(&p).unwrap();
            fs::write(
                p.join("project.md"),
                format!("---\ncopilot-project-id: p{i}\ncopilot-project-name: P{i}\n---\n"),
            )
            .unwrap();
        }
        let (sb, find) = (Recording::default(), python_only(&rig));
        let ctx = rig.context(&sb, &find, Settings::default());
        let e = run(&ctx, &request("echo ran")).unwrap_err().to_string();
        assert_eq!(
            e,
            "Python can't run in this vault: Writer could not look through all of it for linked skill folders (project discovery stopped at its bounds: over 200000 folders, or 10000 or more projects; dot folders and node_modules are skipped). Nothing ran; tell the user, a retry fails the same way."
        );
        assert!(
            sb.policies.lock().unwrap().is_empty(),
            "nothing was wrapped"
        );
    }

    #[test]
    fn the_interpreter_gets_the_script_and_then_the_arguments_and_the_code_is_untouched() {
        let rig = Rig::new();
        fs::create_dir_all(rig.tools.path().join("bin")).unwrap();
        // a "python" that prints how it was called and what script it was given
        let py = executable(
            &rig.tools.path().join("bin"),
            "python3",
            "for a; do last_script=$a; done\nprintf 'ARG %s\\n' \"$@\"",
        );
        let find = move |n: &str| (n == "python3").then(|| py.clone());
        let sb = Recording::default();
        let ctx = rig.context(&sb, &find, Settings::default());
        let req = Request {
            staged_skill: Vec::new(),
            staged_entry: None,
            skill_view: None,
            args: vec!["--dry-run".into(), "a b".into()],
            ..request("from __future__ import annotations\nprint(1)\n")
        };
        let r = run(&ctx, &req).unwrap();
        let args: Vec<&str> = r
            .stdout
            .lines()
            .filter_map(|l| l.strip_prefix("ARG "))
            .collect();
        assert_eq!(&args[..5], ["-I", "-B", "-u", "-X", "utf8"]);
        assert!(args[5].ends_with("script.py"), "{args:?}");
        assert_eq!(&args[6..], ["--dry-run", "a b"]);
    }

    /// ADR 2026-12-12-...: a staged run executes the staged entry itself, under `-E -s` (the
    /// `-I` isolation minus safe-path, so the entry's folder is Python's `sys.path[0]`).
    #[test]
    fn a_staged_run_executes_the_staged_entry_with_isolation_flags() {
        let rig = Rig::new();
        fs::create_dir_all(rig.tools.path().join("bin")).unwrap();
        let py = executable(
            &rig.tools.path().join("bin"),
            "python3",
            "for a; do last_script=$a; done\nprintf 'ARG %s\\n' \"$@\"; printf 'SELF %s\\n' \"$last_script\"; cat \"$last_script\"",
        );
        let find = move |n: &str| (n == "python3").then(|| py.clone());
        let sb = Recording::default();
        let ctx = rig.context(&sb, &find, Settings::default());
        let req = Request {
            staged_skill: vec![
                (
                    "scripts/sub/run.py".into(),
                    b"import helper\nprint(helper.X)\n".to_vec(),
                ),
                ("scripts/sub/helper.py".into(), b"X = 41\n".to_vec()),
            ],
            staged_entry: Some("scripts/sub/run.py".into()),
            ..request("import helper\nprint(helper.X)\n")
        };
        let r = run(&ctx, &req).unwrap();
        let args: Vec<&str> = r
            .stdout
            .lines()
            .filter_map(|l| l.strip_prefix("ARG "))
            .collect();
        assert_eq!(
            &args[..6],
            ["-E", "-s", "-B", "-u", "-X", "utf8"],
            "{}",
            r.stdout
        );
        assert!(args[6].ends_with("skill/scripts/sub/run.py"), "{args:?}");
        // the staged entry's own bytes are what ran
        assert!(r.stdout.contains("import helper"), "{}", r.stdout);
    }

    /// The skill's folder is looked at again after a yes on "Keep these changes?": deleted while the
    /// card was open, nothing of its data is written (no folder made again), and the result says so.
    #[test]
    fn a_skill_folder_deleted_while_the_keep_card_is_open_gets_nothing_written() {
        let rig = Rig::new();
        let own = rig.vault.join(".agents/skills/s");
        fs::create_dir_all(own.join("scripts")).unwrap();
        fs::create_dir_all(own.join("references")).unwrap();
        fs::write(own.join("SKILL.md"), "---\nname: s\ndescription: x\n---\n").unwrap();
        fs::write(own.join("references/table.md"), "a\n").unwrap();
        let code = "d=${script%/*}/..\nchmod u+w \"$d/references/table.md\"\necho b >> \"$d/references/table.md\"\necho DONE\n";
        fs::write(own.join("scripts/run.py"), code).unwrap();
        let gone = own.clone();
        let writes = Writes {
            meanwhile: Some(Box::new(move || fs::remove_dir_all(&gone).unwrap())),
            ..Default::default()
        };
        let (sb, find) = (Recording::default(), python_only(&rig));
        let mut ctx = rig.context(&sb, &find, Settings::default());
        ctx.secrets = Some(&writes);
        assert!(
            ctx.layer.writes_skill_data(),
            "the fallback writes skill data"
        );
        let req = Request {
            staged_skill: crate::skills_run::skill_files(&own).unwrap().files,
            staged_entry: Some("scripts/run.py".into()),
            skill_view: Some(".agents/skills/s".into()),
            ..request(code)
        };
        let r = run(&ctx, &req).unwrap();
        let out = r.render();
        assert_eq!(writes.asked.lock().unwrap().len(), 1, "{out}");
        assert!(!own.exists(), "nothing made again: {out}");
        assert!(out.contains(super::writeback::SKILL_GONE), "{out}");
        assert!(writes.told.lock().unwrap().is_empty(), "{out}");
    }

    /// The run's token fires while "Keep these changes?" is open (a Stop, or its caller went away)
    /// and the answer is yes: its data changes are still not written, and the result says it was
    /// stopped.
    #[test]
    fn a_run_stopped_while_the_keep_card_is_open_writes_no_skill_data() {
        use crate::features::scope::{CancelToken, Spawner};
        let rig = Rig::new();
        let own = rig.vault.join(".agents/skills/s");
        fs::create_dir_all(own.join("scripts")).unwrap();
        fs::create_dir_all(own.join("references")).unwrap();
        fs::write(own.join("SKILL.md"), "---\nname: s\ndescription: x\n---\n").unwrap();
        fs::write(own.join("references/table.md"), "a\n").unwrap();
        let code = "d=${script%/*}/..\nchmod u+w \"$d/references/table.md\"\necho b >> \"$d/references/table.md\"\necho DONE\n";
        fs::write(own.join("scripts/run.py"), code).unwrap();
        let token = CancelToken::default();
        let fire = token.clone();
        let writes = Writes {
            meanwhile: Some(Box::new(move || fire.cancel())),
            ..Default::default()
        };
        let spawner = Spawner::detached().with_token(token);
        let (sb, find) = (Recording::default(), python_only(&rig));
        let mut ctx = rig.context(&sb, &find, Settings::default());
        ctx.secrets = Some(&writes);
        ctx.spawner = &spawner;
        let req = Request {
            staged_skill: crate::skills_run::skill_files(&own).unwrap().files,
            staged_entry: Some("scripts/run.py".into()),
            skill_view: Some(".agents/skills/s".into()),
            ..request(code)
        };
        let r = run(&ctx, &req).unwrap();
        let out = r.render();
        assert_eq!(writes.asked.lock().unwrap().len(), 1, "{out}");
        assert_eq!(
            fs::read_to_string(own.join("references/table.md")).unwrap(),
            "a\n",
            "{out}"
        );
        assert!(out.contains(super::writeback::RUN_STOPPED), "{out}");
        assert!(writes.told.lock().unwrap().is_empty(), "{out}");
    }

    /// A plain run is unchanged by skill staging: its code alone, no skill folder in its home and
    /// none at a vault path, whatever a caller put in `skill_view`.
    #[test]
    fn a_plain_run_stages_no_skill_folder() {
        let rig = Rig::new();
        fs::create_dir_all(rig.tools.path().join("bin")).unwrap();
        let py = executable(
            &rig.tools.path().join("bin"),
            "python3",
            "ls -a \"$HOME\"; ls -a .agents 2>&1",
        );
        let find = move |n: &str| (n == "python3").then(|| py.clone());
        let sb = Recording::default();
        let ctx = rig.context(&sb, &find, Settings::default());
        let req = Request {
            skill_view: Some(".agents/skills/s".into()),
            ..request("print(1)")
        };
        let r = run(&ctx, &req).unwrap();
        let home: Vec<&str> = r.stdout.lines().collect();
        assert!(home.contains(&"script.py"), "{}", r.stdout);
        assert!(!home.contains(&"skill"), "{}", r.stdout);
        assert!(!r.render().contains("read-only in a run"));
    }

    #[test]
    fn a_run_approved_on_its_paths_refuses_other_paths_and_reads_edited_bytes() {
        let rig = Rig::new();
        let (sb, find) = (Recording::default(), python_only(&rig));
        let ctx = rig.context(&sb, &find, Settings::default());
        fs::write(rig.vault.join("a.txt"), "approved").unwrap();
        fs::write(rig.vault.join("b.txt"), "other").unwrap();
        let files = vec!["a.txt".to_string()];
        let digest = inputs_digest(&rig.vault, &files).unwrap();
        let req = |files: &[String], d: &str| Request {
            staged_skill: Vec::new(),
            staged_entry: None,
            skill_view: None,
            files: files.to_vec(),
            staged_digest: Some(d.to_string()),
            ..request("cat a.txt")
        };
        assert!(run(&ctx, &req(&files, &digest))
            .unwrap()
            .stdout
            .contains("approved"));
        // an edit after the approval is read as it is at run time (ADR 2026-12-10, 3b)
        fs::write(rig.vault.join("a.txt"), "changed").unwrap();
        assert!(run(&ctx, &req(&files, &digest))
            .unwrap()
            .stdout
            .contains("changed"));
        // another set of paths is another call
        let more = vec!["a.txt".to_string(), "b.txt".to_string()];
        let err = run(&ctx, &req(&more, &digest)).unwrap_err().to_string();
        assert!(err.contains("changed after they were approved"), "{err}");
        assert_eq!(sb.policies.lock().unwrap().len(), 2);
    }

    #[test]
    fn what_a_run_reads_is_a_read_only_mount_of_the_real_path_never_a_copy() {
        let rig = Rig::new();
        fs::create_dir_all(rig.vault.join("Notes/.git")).unwrap();
        fs::write(rig.vault.join("Notes/a.md"), "a").unwrap();
        fs::write(rig.vault.join("Notes/.env"), "K=1").unwrap();
        for i in 0..600 {
            fs::write(rig.vault.join(format!("Notes/n{i}.md")), "x").unwrap();
        }
        let (sb, find) = (Recording::default(), python_only(&rig));
        let ctx = rig.context(&sb, &find, Settings::default());
        let req = Request {
            staged_skill: Vec::new(),
            staged_entry: None,
            skill_view: None,
            files: vec!["Notes".into()],
            ..request("ls Notes | wc -l")
        };
        let r = run(&ctx, &req).unwrap();
        // more than the old 500 files, hidden ones hidden by the sandbox, not by a copy
        assert!(
            r.stdout.trim().parse::<usize>().unwrap() > 500,
            "{}",
            r.stdout
        );
        let p = sb.policies.lock().unwrap().last().cloned().unwrap();
        let g = p.grants.iter().find(|g| g.real == "vault:Notes").unwrap();
        assert_eq!(g.path, rig.vault.join("Notes"));
        assert!(!g.writable());
        let hidden: Vec<String> = g.hidden.iter().map(|h| h.name()).collect();
        assert_eq!(hidden, [".env", ".git"]);
    }

    #[test]
    fn the_run_policy_has_no_network_by_default_and_writes_only_its_folder() {
        let rig = Rig::new();
        let (sb, find) = (Recording::default(), python_only(&rig));
        run(&rig.context(&sb, &find, Settings::default()), &request(":")).unwrap();
        run(
            &rig.context(
                &sb,
                &find,
                Settings {
                    network: true,
                    ..Settings::default()
                },
            ),
            &request(":"),
        )
        .unwrap();
        let p = sb.policies.lock().unwrap();
        assert!(!p[0].network && p[1].network);
        for policy in p.iter() {
            // the run's folder is the only writable place; the script starts inside it, at the
            // vault copy's root (ADR 2026-12-11)
            assert_eq!(policy.writes.len(), 1);
            assert!(policy.cwd.starts_with(&policy.writes[0]));
            assert!(policy.cwd.starts_with(rig.data.join("python/runs")));
            assert!(matches!(policy.reads, Reads::Only(_)));
        }
    }

    #[test]
    fn secrets_and_the_home_folder_never_reach_the_script() {
        let rig = Rig::new();
        let (sb, find) = (Recording::default(), python_only(&rig));
        let ctx = rig.context(&sb, &find, Settings::default());
        let r = run(&ctx, &request("env")).unwrap();
        let names: Vec<&str> = r
            .stdout
            .lines()
            .filter_map(|l| l.split('=').next())
            .collect();
        for gone in [
            "ANTHROPIC_API_KEY",
            "AWS_SECRET_ACCESS_KEY",
            "GITHUB_TOKEN",
            "WRITER_SOMETHING",
        ] {
            assert!(!names.contains(&gone), "{gone} leaked: {names:?}");
        }
        assert!(!r.stdout.contains("sk-secret") && !r.stdout.contains("gh-secret"));
        assert!(r.stdout.contains("LANG=en_US.UTF-8"));
        // HOME and TMPDIR are the run's own folder
        let home = r
            .stdout
            .lines()
            .find_map(|l| l.strip_prefix("HOME="))
            .unwrap();
        assert!(Path::new(home).starts_with(rig.data.join("python/runs")));
    }

    /// An approver for vault writes: approves without a secret, records the paths it was told and
    /// can make every row read-only. Asked "Keep these changes?", it records what it was shown and
    /// answers with `discard` (`None`: kept).
    #[derive(Default)]
    pub(super) struct Writes {
        pub(super) told: std::sync::Mutex<Vec<String>>,
        pub(super) read_only: Vec<String>,
        pub(super) discard: Option<String>,
        pub(super) asked: std::sync::Mutex<Vec<Vec<super::secrets::DataChange>>>,
        /// Done while "Keep these changes?" is open (the user, or anyone, acts meanwhile).
        pub(super) meanwhile: Option<Box<dyn Fn() + Send + Sync>>,
    }

    impl Approver for Writes {
        fn approve(&self, _: &RunCall) -> Result<SecretPairs, Denied> {
            Ok(SecretPairs::default())
        }
        fn read_only(&self) -> Vec<String> {
            self.read_only.clone()
        }
        fn before_vault_writes(&self, paths: &[String]) -> Vec<String> {
            self.told.lock().unwrap().extend(paths.iter().cloned());
            Vec::new()
        }
        fn records_changes(&self) -> bool {
            true
        }
        fn keep_skill_data(
            &self,
            changes: &[super::secrets::DataChange],
        ) -> super::secrets::KeepData {
            self.asked.lock().unwrap().push(changes.to_vec());
            if let Some(f) = &self.meanwhile {
                f();
            }
            match &self.discard {
                None => super::secrets::KeepData::Kept,
                Some(why) => super::secrets::KeepData::Discarded(why.clone()),
            }
        }
    }

    /// An approver with no Changes record (a skill run with no chat): it can approve and read
    /// values, but nothing keeps pre-images for Undo.
    pub(super) struct NoRecord;

    impl Approver for NoRecord {
        fn approve(&self, _: &RunCall) -> Result<SecretPairs, Denied> {
            Ok(SecretPairs::default())
        }
    }

    pub(super) fn writes_request(code: &str, lines: &[&str]) -> Request {
        Request {
            staged_skill: Vec::new(),
            staged_entry: None,
            skill_view: None,
            grants: super::grants::parse_lines(lines.iter().copied()).unwrap(),
            ..request(code)
        }
    }

    /// A run with a context whose home exists (grants are resolved against it).
    fn run_writing(
        rig: &Rig,
        approver: Option<&dyn Approver>,
        req: &Request,
    ) -> (Result<Report, Error>, Recording) {
        let (sb, find) = (Recording::default(), python_only(rig));
        let home = tempfile::tempdir().unwrap();
        let mut ctx = rig.context(&sb, &find, Settings::default());
        ctx.home = Some(home.path().to_path_buf());
        ctx.secrets = approver;
        ctx.ask = true;
        let r = run(&ctx, req);
        (r, sb)
    }

    #[test]
    fn a_run_that_ends_by_itself_writes_inside_its_grant_and_the_agent_is_told() {
        let rig = Rig::new();
        fs::create_dir_all(rig.vault.join("Reports")).unwrap();
        fs::write(rig.vault.join("Reports/old.md"), "old").unwrap();
        fs::write(rig.vault.join("keep.md"), "keep").unwrap();
        let approver = Writes::default();
        // exit 3: any exit code of a script that ended by itself applies
        let req = writes_request(
            "echo new > Reports/new.md; rm Reports/old.md; echo x > keep.md; exit 3",
            &["Reports/ rw"],
        );
        let (r, _) = run_writing(&rig, Some(&approver), &req);
        let r = r.unwrap();
        assert_eq!(r.exit, Some(3));
        assert_eq!(
            fs::read_to_string(rig.vault.join("Reports/new.md")).unwrap(),
            "new\n"
        );
        assert!(!rig.vault.join("Reports/old.md").exists());
        assert_eq!(
            fs::read_to_string(rig.vault.join("keep.md")).unwrap(),
            "keep"
        );
        let text = r.render();
        assert!(text.contains("created Reports/new.md"), "{text}");
        assert!(text.contains("deleted Reports/old.md"), "{text}");
        assert!(text.contains("discarded: keep.md"), "{text}");
        // the Changes record was told before the writes
        let told = approver.told.lock().unwrap().clone();
        assert!(told.contains(&"Reports/new.md".to_string()), "{told:?}");
    }

    #[test]
    fn a_timed_out_run_writes_nothing_and_says_so() {
        let rig = Rig::new();
        fs::create_dir_all(rig.vault.join("Reports")).unwrap();
        let approver = Writes::default();
        let mut req = writes_request("echo x > Reports/a.md; sleep 30", &["Reports/ rw"]);
        req.timeout = Duration::from_secs(1);
        let (r, _) = run_writing(&rig, Some(&approver), &req);
        let r = r.unwrap();
        assert!(r.timed_out);
        assert!(!rig.vault.join("Reports/a.md").exists());
        assert!(r.render().contains("nothing was written"), "{}", r.render());
        assert!(approver.told.lock().unwrap().is_empty());
    }

    /// The run's token fires after its script exited and before the copy-back (a Stop, or a
    /// caller that went away: `StopOnDrop`): the run writes nothing, though it ended by itself.
    #[test]
    fn a_run_stopped_after_its_script_exited_writes_nothing() {
        use crate::features::scope::{CancelToken, Spawner};
        struct StopsMeanwhile {
            token: CancelToken,
            told: std::sync::Mutex<Vec<String>>,
        }
        impl Approver for StopsMeanwhile {
            fn approve(&self, _: &RunCall) -> Result<SecretPairs, Denied> {
                Ok(SecretPairs::default())
            }
            fn before_vault_writes(&self, paths: &[String]) -> Vec<String> {
                self.told.lock().unwrap().extend(paths.iter().cloned());
                Vec::new()
            }
            // asked after the script exited, before anything is written
            fn records_changes(&self) -> bool {
                self.token.cancel();
                true
            }
        }
        let rig = Rig::new();
        fs::create_dir_all(rig.vault.join("Reports")).unwrap();
        let token = CancelToken::default();
        let spawner = Spawner::detached().with_token(token.clone());
        let approver = StopsMeanwhile {
            token,
            told: Default::default(),
        };
        let (sb, find) = (Recording::default(), python_only(&rig));
        let home = tempfile::tempdir().unwrap();
        let mut ctx = rig.context(&sb, &find, Settings::default());
        ctx.home = Some(home.path().to_path_buf());
        ctx.secrets = Some(&approver);
        ctx.ask = true;
        ctx.spawner = &spawner;
        let r = run(
            &ctx,
            &writes_request("echo x > Reports/a.md", &["Reports/ rw"]),
        )
        .unwrap();
        assert_eq!(r.exit, Some(0), "the script ended by itself");
        assert!(!rig.vault.join("Reports/a.md").exists(), "{}", r.render());
        assert!(approver.told.lock().unwrap().is_empty());
    }

    #[test]
    fn without_the_apps_approval_a_vault_write_does_not_start() {
        let rig = Rig::new();
        let req = writes_request("echo x > R/a.md", &["R/ rw"]);
        let (r, _) = run_writing(&rig, None, &req);
        let e = r.unwrap_err();
        assert!(e.to_string().contains("needs Writer's approval"), "{e}");
        assert!(!rig.vault.join("R").exists());
    }

    #[test]
    fn a_row_the_user_made_read_only_is_never_applied_and_the_sandbox_never_binds_the_vault() {
        let rig = Rig::new();
        fs::create_dir_all(rig.vault.join("R")).unwrap();
        let approver = Writes {
            read_only: vec!["vault:R/".into()],
            ..Default::default()
        };
        let req = writes_request("echo x > R/a.md", &["R/ rw"]);
        let (r, sb) = run_writing(&rig, Some(&approver), &req);
        let r = r.unwrap();
        assert!(!rig.vault.join("R/a.md").exists(), "{}", r.render());
        for p in sb.policies.lock().unwrap().iter() {
            assert!(p.grants.is_empty(), "a vault row is never a bind");
            assert!(p.writes.iter().all(|w| !w.starts_with(&rig.vault)));
        }
    }

    /// A run over the clone layer (ADR 2026-12-11) with a fake interpreter, `None` where the
    /// vault's file system cannot clone. Nothing asks: `ask` is off, the approver is told the paths.
    fn run_layered(
        rig: &Rig,
        approver: Option<&dyn Approver>,
        ask: bool,
        req: &Request,
    ) -> Option<Result<Report, Error>> {
        if !super::stage::clone_works(&rig.vault) {
            eprintln!("skipped: no clone layer here");
            return None;
        }
        let (sb, find) = (Layered, python_only(rig));
        let home = tempfile::tempdir().unwrap();
        let mut ctx = rig.context(&sb, &find, Settings::default());
        ctx.home = Some(home.path().to_path_buf());
        ctx.secrets = approver;
        ctx.ask = ask;
        Some(run(&ctx, req))
    }

    #[test]
    fn a_script_starts_at_the_vault_root_and_sees_vault_folders_but_none_of_the_runs_entries() {
        let rig = Rig::new();
        fs::create_dir_all(rig.vault.join("Management")).unwrap();
        fs::create_dir_all(rig.vault.join(".obsidian")).unwrap();
        fs::write(rig.vault.join("Management/Team Time Away.md"), "away").unwrap();
        fs::write(rig.vault.join(".obsidian/app.json"), "{}").unwrap();
        fs::write(rig.vault.join(".env"), "K=1").unwrap();
        // a folder named like a run entry is the vault's own
        fs::create_dir_all(rig.vault.join("tmp")).unwrap();
        let approver = Writes::default();
        // the screenshot's script, vault-relative: edited in place and applied
        let req = request("ls -A; cat \"Management/Team Time Away.md\"; echo '+' >> \"Management/Team Time Away.md\"");
        let Some(r) = run_layered(&rig, Some(&approver), false, &req) else {
            return;
        };
        let r = r.unwrap();
        assert!(r.succeeded(), "{}", r.render());
        assert_eq!(
            r.stdout.lines().collect::<Vec<_>>(),
            ["Management", "tmp", "away"]
        );
        assert_eq!(
            fs::read_to_string(rig.vault.join("Management/Team Time Away.md")).unwrap(),
            "away+\n"
        );
        assert!(r.render().contains("modified Management/Team Time Away.md"));
        assert_eq!(
            approver.told.lock().unwrap().as_slice(),
            ["Management/Team Time Away.md"]
        );
    }

    /// An approver that fails the test when asked for anything: an offline run in the vault alone
    /// asks no one.
    struct NeverAsked;
    impl Approver for NeverAsked {
        fn approve(&self, _: &RunCall) -> Result<SecretPairs, Denied> {
            panic!("a run in the vault alone must not open a card");
        }
        fn records_changes(&self) -> bool {
            true
        }
    }

    #[test]
    fn an_offline_run_in_the_vault_alone_shows_no_card_but_a_home_folder_still_asks() {
        let rig = Rig::new();
        fs::write(rig.vault.join("a.md"), "a").unwrap();
        let req = request("echo b > a.md");
        let Some(r) = run_layered(&rig, Some(&NeverAsked), false, &req) else {
            return;
        };
        assert!(r.unwrap().succeeded());
        assert_eq!(fs::read_to_string(rig.vault.join("a.md")).unwrap(), "b\n");
        // a `~/` line, a secret or the network (the caller asks) still reach the approver
        #[derive(Default)]
        struct Records(std::sync::Mutex<Vec<String>>);
        impl Approver for Records {
            fn approve(&self, call: &RunCall) -> Result<SecretPairs, Denied> {
                self.0
                    .lock()
                    .unwrap()
                    .extend(call.folders.iter().map(|f| f.folder.clone()));
                Ok(SecretPairs::default())
            }
        }
        let home = tempfile::tempdir().unwrap();
        fs::create_dir_all(home.path().join(".kube")).unwrap();
        let (sb, find) = (Layered, python_only(&rig));
        let records = Records::default();
        let mut ctx = rig.context(&sb, &find, Settings::default());
        ctx.home = Some(home.path().canonicalize().unwrap());
        ctx.secrets = Some(&records);
        ctx.ask = true;
        let req = Request {
            staged_skill: Vec::new(),
            staged_entry: None,
            skill_view: None,
            grants: super::grants::parse_lines(["~/.kube"]).unwrap(),
            ..request(":")
        };
        run(&ctx, &req).unwrap();
        assert_eq!(records.0.lock().unwrap().as_slice(), ["~/.kube"]);
    }

    #[test]
    fn a_run_that_changes_more_than_200_files_applies_nothing_and_says_so() {
        let rig = Rig::new();
        fs::write(rig.vault.join("keep.md"), "keep").unwrap();
        let req = request(
            "i=0; while [ $i -le 200 ]; do echo x > n$i.md; i=$((i+1)); done; echo changed > keep.md",
        );
        let Some(r) = run_layered(&rig, Some(&Writes::default()), false, &req) else {
            return;
        };
        let r = r.unwrap();
        assert!(r.succeeded());
        assert!(!rig.vault.join("n0.md").exists() && !rig.vault.join("n200.md").exists());
        assert_eq!(
            fs::read_to_string(rig.vault.join("keep.md")).unwrap(),
            "keep"
        );
        assert!(r.render().contains("wrote too much"), "{}", r.render());
    }

    #[test]
    fn a_file_edited_in_the_vault_during_the_run_is_a_conflict_and_stays_as_it_was() {
        let rig = Rig::new();
        fs::write(rig.vault.join("a.md"), "start").unwrap();
        let real = rig.vault.join("a.md");
        let req = request(&format!(
            "echo other > '{}'; echo mine > a.md",
            real.display()
        ));
        let Some(r) = run_layered(&rig, Some(&Writes::default()), false, &req) else {
            return;
        };
        let r = r.unwrap();
        assert_eq!(fs::read_to_string(&real).unwrap(), "other\n");
        assert!(r.render().contains("conflict"), "{}", r.render());
    }

    #[test]
    fn protected_hidden_and_secret_paths_are_refused_and_reported() {
        let rig = Rig::new();
        fs::create_dir_all(rig.vault.join(".obsidian")).unwrap();
        let req = request(
            "mkdir -p .obsidian .git; echo x > .obsidian/app.json; echo x > .git/config; echo K=1 > .env; echo ok > fine.md",
        );
        let Some(r) = run_layered(&rig, Some(&Writes::default()), false, &req) else {
            return;
        };
        let r = r.unwrap();
        assert!(!rig.vault.join(".obsidian/app.json").exists());
        assert!(!rig.vault.join(".git").exists() && !rig.vault.join(".env").exists());
        assert_eq!(
            fs::read_to_string(rig.vault.join("fine.md")).unwrap(),
            "ok\n"
        );
        let said = r.render();
        for p in [".obsidian/app.json", ".git/config", ".env"] {
            assert!(said.contains(p), "{p}: {said}");
        }
        assert!(said.contains("refused:"), "{said}");
    }

    #[test]
    fn an_old_vault_rw_line_still_runs_and_is_ignored_with_a_note() {
        let rig = Rig::new();
        let req = writes_request("echo x > Reports/a.md", &["Reports/ rw"]);
        // the folder is made by the script: only a layer applies it without the line
        let req = Request {
            staged_skill: Vec::new(),
            staged_entry: None,
            skill_view: None,
            code: "mkdir -p Reports; echo x > Reports/a.md".into(),
            ..req
        };
        let Some(r) = run_layered(&rig, Some(&Writes::default()), true, &req) else {
            return;
        };
        let r = r.unwrap();
        assert!(r.succeeded(), "{}", r.render());
        assert_eq!(
            fs::read_to_string(rig.vault.join("Reports/a.md")).unwrap(),
            "x\n"
        );
        assert!(
            r.render().contains("`Reports/ rw` was ignored"),
            "{}",
            r.render()
        );
    }

    /// ADR 2026-12-11, 6: the script cannot swap its copy of the vault for a link to a folder the app
    /// would then read with its own rights.
    #[test]
    fn a_run_that_swaps_its_vault_copy_for_a_link_out_applies_nothing_and_says_so() {
        let rig = Rig::new();
        fs::write(rig.vault.join("a.md"), "a").unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("hosts.yml"), "token").unwrap();
        let req = request(&format!(
            "cd ..; mv vault v2; ln -s '{}' vault; echo x > v2/a.md",
            outside.path().display()
        ));
        let approver = Writes::default();
        let Some(r) = run_layered(&rig, Some(&approver), false, &req) else {
            return;
        };
        let r = r.unwrap();
        assert!(!rig.vault.join("hosts.yml").exists(), "{}", r.render());
        assert_eq!(fs::read_to_string(rig.vault.join("a.md")).unwrap(), "a");
        assert!(r.render().contains("replaced its copy"), "{}", r.render());
        assert!(approver.told.lock().unwrap().is_empty());
    }

    /// ADR 2026-12-11, 6: with no Changes record to write into the run sees the vault but applies
    /// nothing, and says to run it from Writer's agent.
    #[test]
    fn a_run_with_no_changes_record_applies_nothing_and_says_where_to_run_it() {
        let rig = Rig::new();
        fs::write(rig.vault.join("a.md"), "a").unwrap();
        let req = request("cat a.md; echo b > a.md; echo c > new.md");
        let Some(r) = run_layered(&rig, None, false, &req) else {
            return;
        };
        let r = r.unwrap();
        assert_eq!(r.stdout, "a");
        assert_eq!(fs::read_to_string(rig.vault.join("a.md")).unwrap(), "a");
        assert!(!rig.vault.join("new.md").exists());
        assert!(
            r.render()
                .contains("Run it from Writer's agent to apply changes"),
            "{}",
            r.render()
        );
    }

    /// ADR 2026-12-11, 6: an approver is not a record. A run whose approver keeps no Changes record
    /// (a skill run with no chat) applies nothing, like a plain terminal.
    #[test]
    fn an_approver_with_no_changes_record_applies_nothing() {
        let rig = Rig::new();
        fs::write(rig.vault.join("a.md"), "a").unwrap();
        let req = request("echo b > a.md");
        let Some(r) = run_layered(&rig, Some(&NoRecord), false, &req) else {
            return;
        };
        let r = r.unwrap();
        assert_eq!(fs::read_to_string(rig.vault.join("a.md")).unwrap(), "a");
        assert!(
            r.render()
                .contains("Run it from Writer's agent to apply changes"),
            "{}",
            r.render()
        );
    }

    #[test]
    fn only_a_path_that_starts_with_vault_slash_is_the_old_prefix() {
        use super::super::run::names_vault_prefix as n;
        assert!(n("No such file: 'vault/a.md'"));
        assert!(n("vault/a.md missing"));
        assert!(n("cat: vault/a.md: No such file"));
        assert!(!n("cat: my-vault/a.md: No such file"));
        assert!(!n("open('/Users/x/vault/a.md')"));
    }

    /// The card and the key of a run that can send data out carry the whole vault: a run on the
    /// layer and the same call on the fallback never share a digest.
    #[test]
    fn a_run_that_reads_the_whole_vault_and_can_send_data_out_says_so_in_its_card_and_key() {
        #[derive(Default)]
        struct Records(std::sync::Mutex<Vec<(String, Vec<String>)>>);
        impl Approver for Records {
            fn approve(&self, call: &RunCall) -> Result<SecretPairs, Denied> {
                self.0.lock().unwrap().push((
                    call.digest.to_string(),
                    call.folders.iter().map(|f| f.key()).collect(),
                ));
                Ok(SecretPairs::default())
            }
        }
        let rig = Rig::new();
        let find = python_only(&rig);
        let go = |layer: policy::Layer, network: bool| {
            let records = Records::default();
            let sb = Layered;
            let mut ctx = rig.context(
                &sb,
                &find,
                Settings {
                    binary: None,
                    network,
                },
            );
            ctx.layer = layer;
            ctx.secrets = Some(&records);
            ctx.ask = true;
            if layer == policy::Layer::Clone && !super::stage::clone_works(&rig.vault) {
                return None;
            }
            run(&ctx, &request(":")).unwrap();
            let seen = records.0.lock().unwrap().clone();
            seen.into_iter().next()
        };
        let Some((on, rows)) = go(policy::Layer::Clone, true) else {
            return;
        };
        let (off, off_rows) = go(policy::Layer::Mounts, true).unwrap();
        assert_ne!(on, off);
        assert_eq!(rows, [super::grants::vault_copy().whole_vault_row.clone()]);
        assert!(off_rows.is_empty());
        // a run that cannot send anything out has nothing to say about it
        let (_, offline_rows) = go(policy::Layer::Clone, false).unwrap();
        assert!(offline_rows.is_empty());
    }

    /// A vault that cannot be looked through for what it hides (an unreadable folder) cannot be given
    /// to the overlay: the run still starts, read-only on the named files, and the answer says why.
    #[test]
    fn a_vault_that_cannot_be_scanned_for_hidden_entries_runs_read_only_with_the_cause() {
        use std::os::unix::fs::PermissionsExt;
        let rig = Rig::new();
        let locked = rig.vault.join("locked");
        fs::create_dir_all(&locked).unwrap();
        fs::write(rig.vault.join("small.md"), "s").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let restore = || fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        if fs::read_dir(&locked).is_ok() {
            restore();
            eprintln!("skipped: this user reads a folder with no permissions");
            return;
        }
        let (sb, find) = (OverlayOffer, python_only(&rig));
        let mut req = request("cat small.md");
        req.files = vec!["small.md".into()];
        let ctx = rig.context(&sb, &find, Settings::default());
        let r = run(&ctx, &req);
        restore();
        let r = r.unwrap();
        assert!(r.succeeded(), "{}", r.render());
        assert!(
            r.stdout.contains('s'),
            "the named file is read: {}",
            r.stdout
        );
        assert!(
            r.render().contains("could not be checked for hidden files"),
            "{}",
            r.render()
        );
    }

    /// A vault the probe refused (another volume) runs on the older rules, and the answer names why.
    #[test]
    fn a_probe_that_refused_the_layer_is_named_in_the_answer_of_the_run_on_the_older_rules() {
        let rig = Rig::new();
        let (sb, find) = (Recording::default(), python_only(&rig));
        let mut ctx = rig.context(&sb, &find, Settings::default());
        ctx.layer_cause = Some("the vault is on another volume than Writer's data".into());
        let r = run(&ctx, &request("echo hi")).unwrap();
        assert!(r.render().contains("on another volume"), "{}", r.render());
        assert!(r.render().contains("older rules"), "{}", r.render());
        // no cause, no note
        let ctx = rig.context(&sb, &find, Settings::default());
        let r = run(&ctx, &request("echo hi")).unwrap();
        assert!(!r.render().contains("older rules"), "{}", r.render());
    }

    #[test]
    fn a_failure_that_mentions_the_old_vault_prefix_gets_the_hint() {
        let rig = Rig::new();
        let req = request("cat vault/a.md");
        let Some(r) = run_layered(&rig, Some(&Writes::default()), false, &req) else {
            return;
        };
        let r = r.unwrap();
        assert!(!r.succeeded());
        assert!(
            r.render().contains(super::super::run::VAULT_PREFIX_HINT),
            "{}",
            r.render()
        );
    }

    #[test]
    fn the_layer_is_decided_once_from_what_is_offered_and_what_the_machine_can_do() {
        use policy::Layer::*;
        // nothing offered: the probe is never asked
        assert_eq!(
            decide_layer(Mounts, |_| panic!("no probe for the fallback")),
            (Mounts, None)
        );
        // offered and possible
        assert_eq!(decide_layer(Clone, |_| Ok(())), (Clone, None));
        assert_eq!(decide_layer(Overlay, |_| Ok(())), (Overlay, None));
        // offered, but this vault cannot (another volume): the 2026-12-10 rules, and the real cause
        assert_eq!(
            decide_layer(Clone, |_| Err("another volume".into())),
            (Mounts, Some("another volume".into()))
        );
        // the same line is read both ways with no host asked: counted on the fallback only
        let lines = super::grants::parse_lines(["Reports/ rw"]).unwrap();
        assert!(super::grants::drop_vault_lines(lines.clone(), true)
            .0
            .is_empty());
        assert_eq!(super::grants::drop_vault_lines(lines, false).0.len(), 1);
        // the answer names the cause and nothing else
        assert!(
            writeback::no_layer("this file system cannot clone files (not APFS)")
                .contains("cannot clone files")
        );
    }

    #[test]
    fn a_timed_out_layered_run_applies_nothing() {
        let rig = Rig::new();
        let mut req = request("echo x > a.md; sleep 30");
        req.timeout = Duration::from_secs(1);
        let Some(r) = run_layered(&rig, Some(&Writes::default()), false, &req) else {
            return;
        };
        let r = r.unwrap();
        assert!(r.timed_out && !rig.vault.join("a.md").exists());
        assert!(r.render().contains("nothing was written"));
    }

    #[test]
    fn a_run_outside_bubblewrap_has_its_own_tmp_in_its_run_folder_gone_with_it() {
        let rig = Rig::new();
        let sb = Recording::default();
        let find = python_only(&rig);
        let ctx = rig.context(&sb, &find, Settings::default());
        let req = request("echo \"$TMPDIR\"; echo x > \"$TMPDIR/f\"");
        let r = run(&ctx, &req).unwrap();
        let tmp = PathBuf::from(r.stdout.trim());
        assert!(tmp.ends_with("tmp"), "{}", r.stdout);
        // inside the run folder, which is gone with the run (and with it the file)
        assert!(!tmp.exists());
        let p = sb.policies.lock().unwrap().last().cloned().unwrap();
        assert!(p.writes.iter().any(|w| tmp.starts_with(w)));
        // the next run starts with none of it
        let again = run(&ctx, &request("test ! -e \"$TMPDIR/f\"")).unwrap();
        assert!(again.succeeded());
    }

    /// `(digest, names, files, requirements)` of a call the approver was shown.
    type Seen = (String, Vec<String>, Vec<String>, Vec<String>);

    /// An approver that approves everything and records what it was shown.
    #[derive(Default)]
    struct Approves {
        seen: std::sync::Mutex<Vec<Seen>>,
    }

    const SENTINEL: &str = "sentinel-Zq93-VALUE";

    impl Approver for Approves {
        fn approve(&self, call: &RunCall) -> Result<SecretPairs, Denied> {
            self.seen.lock().unwrap().push((
                call.digest.to_string(),
                call.names.to_vec(),
                call.files.to_vec(),
                call.requirements.to_vec(),
            ));
            Ok(SecretPairs(vec![("JIRA_TOKEN".into(), SENTINEL.into())]))
        }
    }

    fn with_secret(code: &str) -> Request {
        Request {
            staged_skill: Vec::new(),
            staged_entry: None,
            skill_view: None,
            secrets: vec!["JIRA_TOKEN".into()],
            ..request(code)
        }
    }

    /// A sentinel the whole way: it reaches the script's environment, and a script that prints it,
    /// on stdout or stderr, gets `[NAME]` back. The variable is not there for an ordinary run, and
    /// the agent's own environment still never carries it.
    #[test]
    fn a_granted_secret_reaches_the_environment_and_is_scrubbed_from_both_streams() {
        let rig = Rig::new();
        let (sb, find) = (Recording::default(), python_only(&rig));
        let approver = Approves::default();
        let mut ctx = rig.context(&sb, &find, Settings::default());
        ctx.secrets = Some(&approver);
        let r = run(
            &ctx,
            &with_secret(
                "echo \"token=$JIRA_TOKEN\"; echo \"err $JIRA_TOKEN\" >&2; test -n \"$JIRA_TOKEN\"",
            ),
        )
        .unwrap();
        assert!(r.succeeded(), "the script saw the variable");
        assert_eq!(r.stdout, "token=[JIRA_TOKEN]\n");
        assert_eq!(r.stderr, "err [JIRA_TOKEN]\n");
        assert!(!r.render().contains(SENTINEL));
        // not given: not there
        let none = run(&ctx, &request("echo \"[$JIRA_TOKEN]\"")).unwrap();
        assert_eq!(none.stdout, "[]\n");
        assert_eq!(
            approver.seen.lock().unwrap().len(),
            1,
            "asked once, for the secret run only"
        );
    }

    /// A note of the report (the ignored ` rw` lines) goes through the same scrub as the streams:
    /// a line that carries a granted value is shown as `[NAME]`.
    #[test]
    fn a_note_naming_a_secret_value_is_scrubbed() {
        let rig = Rig::new();
        let (sb, find) = (Recording::default(), python_only(&rig));
        let approver = Approves::default();
        let mut ctx = rig.context(&sb, &find, Settings::default());
        ctx.secrets = Some(&approver);
        let r = run(
            &ctx,
            &Request {
                staged_skill: Vec::new(),
                staged_entry: None,
                skill_view: None,
                ignored_vault_lines: vec![format!("notes/{SENTINEL}.md rw")],
                ..with_secret("true")
            },
        )
        .unwrap();
        let text = r.render();
        assert!(!text.contains(SENTINEL), "{text}");
        assert!(
            r.notes.iter().all(|n| !n.contains(SENTINEL)),
            "{:?}",
            r.notes
        );
        assert!(
            r.notes.iter().any(|n| n.contains("[JIRA_TOKEN]")),
            "{:?}",
            r.notes
        );
    }

    /// ADR 2026-11-30 addendum 2026-12-03: whether the approver decides a run that names no secret
    /// is asked for (`Context::ask`), never inferred from the approver or the network.
    #[test]
    fn an_online_run_without_secrets_is_decided_only_when_the_caller_asks() {
        let rig = Rig::new();
        let (sb, find) = (Recording::default(), python_only(&rig));
        let approver = Approves::default();
        let online = Settings {
            network: true,
            ..Settings::default()
        };
        let mut ctx = rig.context(&sb, &find, online.clone());
        ctx.secrets = Some(&approver);
        run(&ctx, &request("echo hi")).unwrap();
        assert!(
            approver.seen.lock().unwrap().is_empty(),
            "ask: false never asks"
        );
        ctx.ask = true;
        run(&ctx, &request("echo hi")).unwrap();
        let seen = approver.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert!(seen[0].1.is_empty(), "no names");
        drop(seen);
        // asked for with nobody to ask: refused, nothing runs
        let mut ctx = rig.context(&sb, &find, online);
        ctx.ask = true;
        assert!(matches!(
            run(&ctx, &request("echo hi")),
            Err(Error::Denied(Denied::Unavailable(_)))
        ));
    }

    /// The value is split by the cut, after a byte that is not UTF-8: no fragment of 2 bytes or
    /// more reaches the report.
    #[test]
    fn a_value_across_the_cut_after_a_non_utf8_byte_leaks_no_fragment() {
        let rig = Rig::new();
        let (sb, find) = (Recording::default(), python_only(&rig));
        let approver = Approves::default();
        let mut ctx = rig.context(&sb, &find, Settings::default());
        ctx.secrets = Some(&approver);
        let half = Limits::default().max_out / 2;
        // the head is exactly `half` bytes: one invalid byte, filler, then the value's first 3
        // bytes; the rest of the value is in the middle, which is cut away
        let code = format!(
            "printf '\\377'; yes x | head -c {}; printf '%s' \"$JIRA_TOKEN\"; yes y | head -c 200000; echo END",
            half - 1 - 3
        );
        let r = run(&ctx, &with_secret(&code)).unwrap();
        assert!(r.cut > 0, "the output was cut");
        for k in 2..=SENTINEL.len() {
            for from in 0..=SENTINEL.len() - k {
                let piece = &SENTINEL[from..from + k];
                assert!(!r.stdout.contains(piece), "{piece} leaked");
            }
        }
        assert!(r.stdout.contains("[JIRA_TOKEN]"));
    }

    /// An approver that hands over the pairs it was built with.
    struct Gives(Vec<(String, String)>);

    impl Approver for Gives {
        fn approve(&self, _: &RunCall) -> Result<SecretPairs, Denied> {
            Ok(SecretPairs(self.0.clone()))
        }
    }

    fn sentinel_pair() -> Gives {
        Gives(vec![("JIRA_TOKEN".into(), SENTINEL.into())])
    }

    /// A sandbox that cannot confine, and says why with the value in the message (a worst case: a
    /// message the run never has a reason to build from a value).
    struct Refuses;

    impl Sandbox for Refuses {
        fn name(&self) -> &'static str {
            "refuses"
        }
        fn check(&self) -> Result<(), String> {
            Ok(())
        }
        fn wrap(&self, _: &Policy, _: &Path, _: &[OsString]) -> Result<Wrapped, String> {
            Err(format!(
                "cannot confine {SENTINEL} nor c2VudGluZWwtWnE5My1WQUxVRQ=="
            ))
        }
    }

    #[test]
    fn a_failure_after_the_values_were_read_comes_back_without_them_through_run() {
        let rig = Rig::new();
        let find = python_only(&rig);
        let approver = sentinel_pair();
        let mut ctx = rig.context(&Refuses, &find, Settings::default());
        ctx.secrets = Some(&approver);
        let e = run(&ctx, &with_secret("echo hi")).unwrap_err();
        let text = e.to_string();
        assert!(matches!(e, Error::NoSandbox(_)), "{text}");
        assert!(
            !text.contains(SENTINEL) && !text.contains("c2VudGluZWw"),
            "{text}"
        );
        assert!(text.contains("[JIRA_TOKEN]"), "{text}");
    }

    /// The forms in the ADR, printed by the script itself (so no encoder of ours is trusted), on
    /// both streams: standard base64, a Basic credential, hex lower and upper.
    const PRINT_FORMS: &str = "T=\"$JIRA_TOKEN\"; \
        for fd in 1 2; do { \
        printf 'b64 %s\\n' \"$(printf %s \"$T\" | base64)\"; \
        printf 'basic %s\\n' \"$(printf 'user:%s' \"$T\" | base64 | tr -d '\\n')\"; \
        printf 'hex %s\\n' \"$(printf %s \"$T\" | od -An -tx1 | tr -d ' \\n')\"; \
        printf 'HEX %s\\n' \"$(printf %s \"$T\" | od -An -tx1 | tr -d ' \\n' | tr a-f A-F)\"; \
        } >&$fd; done";

    #[test]
    fn encoded_forms_are_scrubbed_from_both_streams_and_nothing_reaches_the_log() {
        crate::logging::test_logger();
        let rig = Rig::new();
        let (sb, find) = (Recording::default(), python_only(&rig));
        let approver = sentinel_pair();
        let mut ctx = rig.context(&sb, &find, Settings::default());
        ctx.secrets = Some(&approver);
        let r = run(&ctx, &with_secret(PRINT_FORMS)).unwrap();
        assert!(r.succeeded());
        let lower = "73656e74696e656c2d5a713933".to_string() + "2d56414c5545";
        for (name, text) in [("stdout", &r.stdout), ("stderr", &r.stderr)] {
            assert!(text.contains("b64 [JIRA_TOKEN]\n"), "{name}: {text}");
            assert!(text.contains("hex [JIRA_TOKEN]\n"), "{name}: {text}");
            assert!(text.contains("HEX [JIRA_TOKEN]\n"), "{name}: {text}");
            // the Basic credential: the groups that mix in "user:" are all that remain
            let basic = text.lines().find(|l| l.starts_with("basic ")).unwrap();
            assert!(
                basic.contains("[JIRA_TOKEN]") && basic.len() < 40,
                "{name}: {basic}"
            );
        }
        let all = format!("{}{}{}", r.stdout, r.stderr, r.render());
        for leak in [SENTINEL, lower.as_str(), "c2VudGluZWwtWnE5My1WQUxVRQ"] {
            assert!(!all.contains(leak), "{leak} leaked");
        }
        // nothing reached a log or an event: names and counts only
        for rec in crate::logging::test_records() {
            assert!(
                !rec.contains(SENTINEL) && !rec.contains(&lower) && !rec.contains("c2VudGluZWw"),
                "{rec}"
            );
        }
    }

    /// An encoded form split by the cut: the start of the printed hex ends the head, the rest is
    /// in the cut-away middle.
    #[test]
    fn an_encoded_form_across_the_cut_leaves_no_piece_of_four_characters_or_more() {
        let rig = Rig::new();
        let (sb, find) = (Recording::default(), python_only(&rig));
        let approver = sentinel_pair();
        let mut ctx = rig.context(&sb, &find, Settings::default());
        ctx.secrets = Some(&approver);
        let half = Limits::default().max_out / 2;
        let code = format!(
            "H=$(printf %s \"$JIRA_TOKEN\" | od -An -tx1 | tr -d ' \\n'); yes x | head -c {}; printf %s \"$(printf %s \"$H\" | head -c 10)\"; yes y | head -c 200000; echo END",
            half - 10
        );
        let r = run(&ctx, &with_secret(&code)).unwrap();
        assert!(r.cut > 0, "the output was cut");
        let hex = "73656e74696e656c2d5a713933";
        for k in 4..=10 {
            for from in 0..=10 - k {
                assert!(
                    !r.stdout.contains(&hex[from..from + k]),
                    "{} leaked",
                    &hex[from..from + k]
                );
            }
        }
        assert!(r.stdout.contains("[JIRA_TOKEN]"));
    }

    #[test]
    fn a_short_secret_is_scrubbed_in_its_exact_form_only() {
        let rig = Rig::new();
        let (sb, find) = (Recording::default(), python_only(&rig));
        let approver = Gives(vec![("JIRA_TOKEN".into(), "abc123".into())]);
        let mut ctx = rig.context(&sb, &find, Settings::default());
        ctx.secrets = Some(&approver);
        let r = run(
            &ctx,
            &with_secret("echo \"$JIRA_TOKEN 616263313233 YWJjMTIz abc%31%32%33\""),
        )
        .unwrap();
        assert_eq!(
            r.stdout,
            "[JIRA_TOKEN] 616263313233 YWJjMTIz abc%31%32%33\n"
        );
    }

    /// The text of a failure after the values were read is a channel too.
    #[test]
    fn an_error_after_the_values_were_read_carries_no_value_in_any_form() {
        let s = super::secrets::Scrubber::new(&[("JIRA_TOKEN".into(), SENTINEL.into())]);
        let b64 = "c2VudGluZWwtWnE5My1WQUxVRQ==";
        for e in [
            Error::Install(format!("uv: {SENTINEL} / {b64}")),
            Error::Io(format!("x {SENTINEL}")),
            Error::BadFile(SENTINEL.to_string()),
            Error::NoSandbox(b64.to_string()),
            Error::BadDependency(SENTINEL.to_string()),
            Error::BadBinary(SENTINEL.to_string()),
            Error::Denied(Denied::Refused(SENTINEL.to_string())),
            Error::Denied(Denied::Unavailable(SENTINEL.to_string())),
        ] {
            let text = e.scrubbed(&s).to_string();
            assert!(
                !text.contains(SENTINEL) && !text.contains("c2VudGluZWw"),
                "{text}"
            );
            assert!(text.contains("[JIRA_TOKEN]"), "{text}");
        }
        assert_eq!(
            Error::NoRuntime.scrubbed(&s).to_string(),
            Error::NoRuntime.to_string()
        );
    }

    /// The approver is shown what the app observed after staging, and a changed file is a
    /// different call only when its path is (ADR 2026-12-10, 3b: the digest is of paths, not bytes).
    #[test]
    fn the_approver_sees_the_paths_and_the_digest_follows_them_not_their_contents() {
        let rig = Rig::new();
        fs::write(rig.vault.join("a.csv"), "1,2\n").unwrap();
        let (sb, find) = (Recording::default(), python_only(&rig));
        let approver = Approves::default();
        let mut ctx = rig.context(&sb, &find, Settings::default());
        ctx.secrets = Some(&approver);
        let req = Request {
            staged_skill: Vec::new(),
            staged_entry: None,
            skill_view: None,
            files: vec!["a.csv".into()],
            ..with_secret(":")
        };
        run(&ctx, &req).unwrap();
        run(&ctx, &req).unwrap();
        fs::write(rig.vault.join("a.csv"), "1,3\n").unwrap();
        run(&ctx, &req).unwrap();
        fs::write(rig.vault.join("b.csv"), "x\n").unwrap();
        let more = Request {
            staged_skill: Vec::new(),
            staged_entry: None,
            skill_view: None,
            files: vec!["a.csv".into(), "b.csv".into()],
            ..with_secret(":")
        };
        run(&ctx, &more).unwrap();
        let seen = approver.seen.lock().unwrap();
        assert_eq!(seen[0], seen[1], "the same call hashes the same");
        assert_eq!(
            seen[1].0, seen[2].0,
            "an edited file is the same approved call"
        );
        assert_ne!(seen[2].0, seen[3].0, "another path is another call");
        assert_eq!(seen[0].2, ["a.csv"]);
    }

    #[test]
    fn a_run_that_names_secrets_without_an_approver_is_refused_before_it_runs() {
        let rig = Rig::new();
        let (sb, find) = (Recording::default(), python_only(&rig));
        let ctx = rig.context(&sb, &find, Settings::default());
        let marker = rig.data.join("ran");
        let code = format!("touch {}", marker.display());
        assert!(matches!(
            run(&ctx, &with_secret(&code)),
            Err(Error::Denied(Denied::Unavailable(_)))
        ));
        assert!(!marker.exists());
    }

    // ---- folder grants (ADR 2026-12-04) ----

    /// A temporary home folder holding `dirs`, with the run's own `HOME` pointed nowhere near it.
    fn home_with(dirs: &[&str]) -> (tempfile::TempDir, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().canonicalize().unwrap();
        for d in dirs {
            fs::create_dir_all(home.join(d)).unwrap();
        }
        (t, home)
    }

    fn granted(lines: &[&str]) -> Vec<super::grants::GrantLine> {
        super::grants::parse_lines(lines.iter().copied()).unwrap()
    }

    #[test]
    fn a_granted_folder_reaches_the_policy_by_its_real_path_and_sets_the_tools_variables() {
        let rig = Rig::new();
        let (_t, home) = home_with(&[".aws/sso/cache", ".kube", "plain"]);
        let (sb, find) = (Recording::default(), python_only(&rig));
        let mut ctx = rig.context(&sb, &find, Settings::default());
        ctx.home = Some(home.clone());
        let req = Request {
            staged_skill: Vec::new(),
            staged_entry: None,
            skill_view: None,
            grants: granted(&["~/.aws", "~/.aws/sso/cache rw", "~/plain"]),
            ..request("env")
        };
        let r = run(&ctx, &req).unwrap();
        let p = sb.policies.lock().unwrap().clone();
        let g = &p[0].grants;
        assert_eq!(g.len(), 3);
        assert_eq!(g[0].path, home.join(".aws"));
        assert!(!g[0].writable() && g[1].writable() && !g[2].writable());
        // the run's own folder is still the only other writable place, and HOME is not the home
        assert_eq!(p[0].writes.len(), 1);
        assert!(p[0].cwd.starts_with(&p[0].writes[0]));
        let env = |name: &str| {
            r.stdout
                .lines()
                .find_map(|l| l.strip_prefix(&format!("{name}=")))
                .map(str::to_string)
        };
        assert_eq!(
            env("AWS_CONFIG_FILE").unwrap(),
            home.join(".aws/config").to_string_lossy()
        );
        assert_eq!(
            env("AWS_SHARED_CREDENTIALS_FILE").unwrap(),
            home.join(".aws/credentials").to_string_lossy()
        );
        assert!(env("KUBECONFIG").is_none() && env("CLOUDSDK_CONFIG").is_none());
        assert!(Path::new(&env("HOME").unwrap()).starts_with(rig.data.join("python/runs")));
        // a run with none has no grant and none of the variables
        let plain = run(&ctx, &request("env")).unwrap();
        assert!(!plain.stdout.contains("AWS_CONFIG_FILE"));
        assert!(sb.policies.lock().unwrap()[1].grants.is_empty());
    }

    #[test]
    fn a_grant_that_breaks_a_rule_stops_the_run_before_anything_is_made_or_executed() {
        use super::grants::{GrantLine, Mode};
        let rig = Rig::new();
        let (_t, home) = home_with(&[".ssh", ".aws", "plain", "Library/Keychains"]);
        std::os::unix::fs::symlink(home.join(".ssh"), home.join("to-ssh")).unwrap();
        std::os::unix::fs::symlink(&home, home.join("to-home")).unwrap();
        let (sb, find) = (Recording::default(), python_only(&rig));
        let mut ctx = rig.context(&sb, &find, Settings::default());
        ctx.home = Some(home.clone());
        let marker = rig.data.join("ran");
        let code = format!("touch {}", marker.display());
        let line = |rel: &str, mode| GrantLine {
            rel: rel.into(),
            mode,
        };
        // built by hand, as a caller that skipped the declaration check would
        for bad in [
            line("~/.ssh", Mode::Read),
            line("~/.ssh", Mode::ReadWrite),
            line("~/Library/Keychains", Mode::Read),
            line("~", Mode::Read),
            line("~/plain/../.ssh", Mode::Read),
            line("~/to-ssh", Mode::Read),
            line("~/to-home", Mode::ReadWrite),
            line("~/missing", Mode::Read),
            line("/etc", Mode::Read),
        ] {
            let req = Request {
                staged_skill: Vec::new(),
                staged_entry: None,
                skill_view: None,
                grants: vec![bad.clone()],
                ..request(&code)
            };
            let e = run(&ctx, &req).unwrap_err();
            assert!(matches!(e, Error::BadGrant(_)), "{bad:?}: {e}");
            assert!(
                !e.to_string().contains(&*home.to_string_lossy()),
                "no path in {e}"
            );
        }
        assert!(!marker.exists());
        assert!(
            sb.policies.lock().unwrap().is_empty(),
            "no sandbox was asked"
        );
        // nothing was made for the refused runs
        assert!(
            !rig.data.join("python/runs").exists()
                || fs::read_dir(rig.data.join("python/runs")).unwrap().count() == 0
        );
        // no home folder at all: refused too, a run without grants does not need one
        ctx.home = None;
        let one = Request {
            staged_skill: Vec::new(),
            staged_entry: None,
            skill_view: None,
            grants: granted(&["~/.aws"]),
            ..request(&code)
        };
        assert!(matches!(run(&ctx, &one), Err(Error::BadGrant(_))));
        assert!(run(&ctx, &request(":")).is_ok());
    }

    #[test]
    fn writers_data_folder_and_the_vault_cannot_be_granted_even_inside_the_home() {
        let rig = Rig::new();
        // the rig's vault and data folders live in the temp area; make a home that holds both
        let (_t, home) = home_with(&["Vault", "data"]);
        let (sb, find) = (Recording::default(), python_only(&rig));
        let mut ctx = rig.context(&sb, &find, Settings::default());
        ctx.home = Some(home.clone());
        ctx.vault_root = home.join("Vault");
        ctx.data_dir = home.join("data");
        for g in ["~/Vault", "~/data", "~/data/python"] {
            fs::create_dir_all(home.join(g.trim_start_matches("~/"))).unwrap();
            let req = Request {
                staged_skill: Vec::new(),
                staged_entry: None,
                skill_view: None,
                grants: granted(&[g]),
                ..request(":")
            };
            assert!(matches!(run(&ctx, &req), Err(Error::BadGrant(_))), "{g}");
        }
    }

    /// An approver that records the grants and the network it was shown.
    #[derive(Default)]
    struct SeesGrants {
        seen: std::sync::Mutex<Vec<(String, Vec<String>, bool)>>,
    }

    impl Approver for SeesGrants {
        fn approve(&self, call: &RunCall) -> Result<SecretPairs, Denied> {
            self.seen.lock().unwrap().push((
                call.digest.to_string(),
                super::grants::keys(call.folders),
                call.online,
            ));
            Ok(SecretPairs::default())
        }
    }

    #[test]
    fn the_approver_is_shown_the_resolved_folders_with_their_modes_and_another_set_is_another_call()
    {
        crate::logging::test_logger();
        let rig = Rig::new();
        let (_t, home) = home_with(&[".aws/sso/cache", ".kube"]);
        let (sb, find) = (Recording::default(), python_only(&rig));
        let approver = SeesGrants::default();
        let mut ctx = rig.context(&sb, &find, Settings::default());
        ctx.home = Some(home.clone());
        ctx.secrets = Some(&approver);
        ctx.ask = true;
        let with = |lines: &[&str]| Request {
            staged_skill: Vec::new(),
            staged_entry: None,
            skill_view: None,
            grants: granted(lines),
            ..request(":")
        };
        run(&ctx, &with(&["~/.kube", "~/.aws"])).unwrap();
        run(&ctx, &with(&["~/.aws", "~/.kube"])).unwrap();
        run(&ctx, &with(&["~/.aws/sso/cache rw", "~/.kube"])).unwrap();
        run(&ctx, &with(&["~/.aws"])).unwrap();
        run(&ctx, &request(":")).unwrap();
        let seen = approver.seen.lock().unwrap();
        assert_eq!(seen[0].1, ["~/.aws", "~/.kube"]);
        assert_eq!(seen[0].0, seen[1].0, "the order is not part of the call");
        assert_eq!(seen[2].1, ["~/.aws/sso/cache rw", "~/.kube"]);
        let digests: std::collections::HashSet<&String> = seen.iter().map(|s| &s.0).collect();
        assert_eq!(
            digests.len(),
            4,
            "a mode and a folder each make another call"
        );
        assert!(seen[4].1.is_empty());
        // counts and modes only: no path in a log line
        for rec in crate::logging::test_records() {
            assert!(
                !rec.contains(&*home.to_string_lossy()) && !rec.contains(".aws"),
                "{rec}"
            );
        }
    }

    /// Approves, and says the user made some folders read-only on the card.
    struct MakesReadOnly(Vec<String>);

    impl Approver for MakesReadOnly {
        fn approve(&self, _: &RunCall) -> Result<SecretPairs, Denied> {
            Ok(SecretPairs::default())
        }
        fn read_only(&self) -> Vec<String> {
            self.0.clone()
        }
    }

    #[test]
    fn what_the_user_made_read_only_on_the_card_reaches_the_policy_and_never_widens_it() {
        let rig = Rig::new();
        let (_t, home) = home_with(&[".aws/sso/cache", ".kube", "plain"]);
        let (sb, find) = (Recording::default(), python_only(&rig));
        // ~/plain asked to write where it is not allowed yet, ~/.aws/sso/cache is writable by the
        // table; the user made ~/plain read-only, and ~/.kube (asked read-only) and a folder that
        // is no grant of the run are named too
        let approver = MakesReadOnly(vec![
            "~/plain".into(),
            "~/.kube".into(),
            "~/elsewhere".into(),
        ]);
        let mut ctx = rig.context(&sb, &find, Settings::default());
        ctx.home = Some(home);
        ctx.secrets = Some(&approver);
        ctx.ask = true;
        let req = Request {
            staged_skill: Vec::new(),
            staged_entry: None,
            skill_view: None,
            grants: granted(&["~/plain rw", "~/.aws/sso/cache rw", "~/.kube"]),
            ..request(":")
        };
        // without the choice the run does not start: ~/plain is not allowed to write yet
        let plain_rw = MakesReadOnly(vec![]);
        ctx.secrets = Some(&plain_rw);
        assert!(matches!(run(&ctx, &req), Err(Error::BadGrant(_))));
        ctx.secrets = Some(&approver);
        run(&ctx, &req).unwrap();
        let p = sb.policies.lock().unwrap().clone();
        let g = &p[0].grants;
        assert_eq!(g.len(), 3);
        let writable = |real: &str| g.iter().find(|g| g.real == real).unwrap().writable();
        assert!(!writable("~/plain"), "made read-only");
        assert!(writable("~/.aws/sso/cache"), "as asked");
        assert!(!writable("~/.kube"), "never widened");
    }

    /// Re-points a link while the card is open, as someone with the folder could.
    struct Repoints {
        link: PathBuf,
        to: PathBuf,
        asked: std::sync::Mutex<u32>,
    }

    impl Approver for Repoints {
        fn approve(&self, _: &RunCall) -> Result<SecretPairs, Denied> {
            *self.asked.lock().unwrap() += 1;
            fs::remove_file(&self.link).unwrap();
            std::os::unix::fs::symlink(&self.to, &self.link).unwrap();
            Ok(SecretPairs::default())
        }
    }

    #[test]
    fn a_link_re_pointed_between_the_card_and_the_start_stops_the_run_before_the_sandbox() {
        let rig = Rig::new();
        let (_t, home) = home_with(&["first", "second"]);
        std::os::unix::fs::symlink(home.join("first"), home.join("alias")).unwrap();
        let (sb, find) = (Recording::default(), python_only(&rig));
        let approver = Repoints {
            link: home.join("alias"),
            to: home.join("second"),
            asked: Default::default(),
        };
        let mut ctx = rig.context(&sb, &find, Settings::default());
        ctx.home = Some(home.clone());
        ctx.secrets = Some(&approver);
        ctx.ask = true;
        let req = Request {
            staged_skill: Vec::new(),
            staged_entry: None,
            skill_view: None,
            grants: granted(&["~/alias"]),
            ..request(":")
        };
        let e = run(&ctx, &req).unwrap_err();
        assert!(
            matches!(&e, Error::BadGrant(m) if m.contains("changed after it was approved")),
            "{e}"
        );
        assert_eq!(*approver.asked.lock().unwrap(), 1);
        assert!(
            sb.policies.lock().unwrap().is_empty(),
            "nothing was started"
        );
    }

    #[test]
    fn a_folder_approved_by_a_skills_card_is_the_real_one_or_the_run_stops() {
        let rig = Rig::new();
        let (_t, home) = home_with(&["first", "second"]);
        std::os::unix::fs::symlink(home.join("second"), home.join("alias")).unwrap();
        let (sb, find) = (Recording::default(), python_only(&rig));
        let mut ctx = rig.context(&sb, &find, Settings::default());
        ctx.home = Some(home.clone());
        // the card was of `first`; the link leads to `second` now
        let req = Request {
            staged_skill: Vec::new(),
            staged_entry: None,
            skill_view: None,
            grants: granted(&["~/alias"]),
            approved_folders: Some(vec!["~/first".into()]),
            approved_sockets: None,
            allowed: Default::default(),
            ..request(":")
        };
        assert!(matches!(run(&ctx, &req), Err(Error::BadGrant(_))));
        assert!(sb.policies.lock().unwrap().is_empty());
        let same = Request {
            staged_skill: Vec::new(),
            staged_entry: None,
            skill_view: None,
            approved_folders: Some(vec!["~/second".into()]),
            approved_sockets: None,
            allowed: Default::default(),
            ..req
        };
        run(&ctx, &same).unwrap();
    }

    #[test]
    fn nested_grants_are_not_linked_through_each_other_into_the_real_folder() {
        let rig = Rig::new();
        let (_t, home) = home_with(&[".aws/sso/cache", ".aws/cli/cache"]);
        let (sb, find) = (Recording::default(), python_only(&rig));
        let mut ctx = rig.context(&sb, &find, Settings::default());
        ctx.home = Some(home.clone());
        let req = Request {
            staged_skill: Vec::new(),
            staged_entry: None,
            skill_view: None,
            grants: granted(&["~/.aws", "~/.aws/sso/cache rw", "~/.aws/cli/cache rw"]),
            ..request("ls -la \"$HOME/.aws\" > out.txt; cat out.txt")
        };
        run(&ctx, &req).unwrap();
        // nothing was created in the real folders by linking
        assert_eq!(
            fs::read_dir(home.join(".aws")).unwrap().count(),
            2,
            "the real .aws holds only sso and cli"
        );
        assert_eq!(
            fs::read_dir(home.join(".aws/sso/cache")).unwrap().count(),
            0
        );
    }

    /// The filter reaches the wrapper through an inherited pipe, whole, and the other end is shut.
    #[cfg(unix)]
    #[test]
    fn the_seccomp_program_reaches_the_program_through_an_inherited_pipe() {
        let bytes: Vec<u8> = (0..=255u8).cycle().take(1600).collect();
        // bash, not sh: on Linux `sh` is dash, which cannot name a descriptor above 9 (`<&12`),
        // and a test binary with many threads open has one
        let mut cmd = std::process::Command::new("/bin/bash");
        let (fd, number) = super::run::seccomp_pipe(&bytes, &mut cmd).unwrap();
        let out = cmd
            .arg("-c")
            .arg(format!("cat <&{number}"))
            .output()
            .unwrap();
        drop(fd);
        assert!(out.status.success());
        assert_eq!(out.stdout, bytes);
    }

    #[test]
    fn a_run_that_fails_on_a_home_path_it_was_not_given_hears_where_paths_come_from() {
        let rig = Rig::new();
        let (_t, home) = home_with(&[".aws"]);
        let (sb, find) = (Recording::default(), python_only(&rig));
        let mut ctx = rig.context(&sb, &find, Settings::default());
        ctx.home = Some(home.clone());
        let miss = format!("cat {}/.aws/config", home.display());
        // no grant: the hint follows the output
        let r = run(&ctx, &request(&miss)).unwrap();
        assert!(
            !r.succeeded() && r.hint == Some(super::run::PATHS_HINT),
            "{}",
            r.render()
        );
        assert!(r
            .render()
            .trim_end()
            .ends_with("Paths outside the vault need `files=`"));
        // the run's own HOME followed by a dot folder is the same mistake
        let r = run(&ctx, &request("cat \"$HOME/.aws/config\"")).unwrap();
        assert_eq!(r.hint, Some(super::run::PATHS_HINT), "{}", r.render());
        // a failure that is about something else, a success, and a run that was granted: no hint
        let r = run(&ctx, &request("cat /nowhere-at-all")).unwrap();
        assert_eq!(r.hint, None, "{}", r.render());
        assert_eq!(run(&ctx, &request(":")).unwrap().hint, None);
        fs::write(home.join(".aws/config"), "x").unwrap();
        let granted = Request {
            staged_skill: Vec::new(),
            staged_entry: None,
            skill_view: None,
            grants: granted(&["~/.aws/config"]),
            ..request("cat /nonexistent-in-the-home/x")
        };
        assert_eq!(run(&ctx, &granted).unwrap().hint, None);
    }

    #[test]
    fn listed_vault_files_appear_read_only_under_vault_and_nothing_else_does() {
        let rig = Rig::new();
        fs::write(rig.vault.join("a.csv"), "1,2\n").unwrap();
        fs::write(rig.vault.join("other.md"), "no").unwrap();
        let (sb, find) = (Recording::default(), python_only(&rig));
        let ctx = rig.context(&sb, &find, Settings::default());
        let req = Request {
            staged_skill: Vec::new(),
            staged_entry: None,
            skill_view: None,
            files: vec!["a.csv".into()],
            ..request("cat a.csv; ls")
        };
        let r = run(&ctx, &req).unwrap();
        assert_eq!(r.stdout, "1,2\na.csv\n");
        let bad = Request {
            staged_skill: Vec::new(),
            staged_entry: None,
            skill_view: None,
            files: vec!["../x".into()],
            ..request(":")
        };
        assert!(matches!(run(&ctx, &bad), Err(Error::BadFile(_))));
        // the run's folder is gone afterwards
        let left: usize = fs::read_dir(rig.data.join("python/runs"))
            .unwrap()
            .flatten()
            .map(|boot| fs::read_dir(boot.path()).unwrap().count())
            .sum();
        assert_eq!(left, 0);
    }

    #[test]
    fn the_timeout_stops_the_script_and_every_process_it_started() {
        let rig = Rig::new();
        let pid_file = rig.data.join("pid");
        let (sb, find) = (Recording::default(), python_only(&rig));
        let ctx = rig.context(&sb, &find, Settings::default());
        let code = format!("sleep 60 &\necho $! > {}\nwait", pid_file.display());
        let t = std::time::Instant::now();
        let r = run(
            &ctx,
            &Request {
                staged_skill: Vec::new(),
                staged_entry: None,
                skill_view: None,
                args: Vec::new(),
                staged_digest: None,
                approved_folders: None,
                approved_sockets: None,
                allowed: Default::default(),
                grants: Vec::new(),
                // over the start of the script and of its child (half a second each on a Mac that
                // scans them)
                timeout: Duration::from_secs(5),
                ..request(&code)
            },
        )
        .unwrap();
        assert!(r.timed_out && !r.succeeded());
        assert!(r
            .render()
            .starts_with("timed out after 5 s and was stopped"));
        assert!(r.render().contains("timeout="), "{}", r.render());
        // no vault grant was asked for: no "vault writes" line, however the run ended
        assert!(r.writes.is_none() && !r.render().contains("vault writes"));
        assert!(t.elapsed() < Duration::from_secs(15));
        let pid: i32 = fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        std::thread::sleep(Duration::from_millis(200));
        // SAFETY: signal 0 only checks that the process exists
        let alive = unsafe { libc::kill(pid, 0) } == 0;
        assert!(!alive, "the child of the script survived the timeout");
    }

    #[test]
    fn output_is_capped_to_its_ends_and_says_so() {
        let rig = Rig::new();
        let (sb, find) = (Recording::default(), python_only(&rig));
        let ctx = rig.context(&sb, &find, Settings::default());
        let code = "echo START\nyes x | head -c 400000\necho END";
        let r = run(&ctx, &request(code)).unwrap();
        assert!(r.stdout.len() <= Limits::default().max_out as usize);
        assert!(r.stdout.starts_with("START") && r.stdout.trim_end().ends_with("END"));
        assert!(r.cut > 300_000);
        assert!(r.render().contains("bytes were cut from the middle"));
    }

    #[test]
    fn missing_tools_and_dependencies_without_uv_are_clear_errors() {
        let rig = Rig::new();
        let sb = Recording::default();
        let none = |_: &str| None;
        let ctx = rig.context(&sb, &none, Settings::default());
        let e = run(&ctx, &request("print(1)")).unwrap_err();
        assert!(matches!(e, Error::NoRuntime));
        assert!(e.to_string().contains("astral.sh/uv/install.sh"));
        let find = python_only(&rig);
        let ctx = rig.context(&sb, &find, Settings::default());
        let with_deps = Request {
            staged_skill: Vec::new(),
            staged_entry: None,
            skill_view: None,
            dependencies: "numpy".into(),
            ..request("print(1)")
        };
        assert!(matches!(run(&ctx, &with_deps), Err(Error::NeedsUv)));
        let inline = request("# /// script\n# dependencies = [\"numpy\"]\n# ///\n");
        assert!(matches!(run(&ctx, &inline), Err(Error::NeedsUv)));
        let bad = Request {
            staged_skill: Vec::new(),
            staged_entry: None,
            skill_view: None,
            dependencies: "--index-url http://evil".into(),
            ..request("")
        };
        assert!(matches!(run(&ctx, &bad), Err(Error::BadDependency(_))));
        assert!(sb.policies.lock().unwrap().is_empty(), "nothing ran");
    }

    /// A fake uv: `venv DIR` makes DIR/bin/python (the fake python); `pip install` only records.
    fn fake_uv(rig: &Rig) -> (PathBuf, PathBuf) {
        let py = fake_python(rig.tools.path());
        let log = rig.tools.path().join("uv.log");
        let body = format!(
            "echo \"$@\" >> {log}\nif [ \"$1\" = venv ]; then mkdir -p \"$2/bin\"; ln -s {py} \"$2/bin/python\"; fi",
            log = log.display(),
            py = py.display()
        );
        (executable(rig.tools.path(), "uv", &body), log)
    }

    /// Linux lifts the socket filter for the whole run, so a folder allowed sockets beside another
    /// that holds one and is not allowed is refused as a bad grant, before any environment is
    /// installed (macOS grants each folder its own rule and runs both).
    #[cfg(target_os = "linux")]
    #[test]
    fn a_mixed_socket_grant_is_refused_as_a_bad_grant_before_anything_is_installed() {
        use std::os::unix::net::UnixListener;
        let rig = Rig::new();
        let (uv, log) = fake_uv(&rig);
        let find = move |n: &str| (n == "uv").then(|| uv.clone());
        let home_dir = tempfile::Builder::new()
            .prefix("h")
            .tempdir_in("/tmp")
            .unwrap();
        let home = home_dir.path().canonicalize().unwrap();
        let mut servers = Vec::new();
        for d in ["docker", "other"] {
            fs::create_dir_all(home.join(d)).unwrap();
            servers.push(UnixListener::bind(home.join(d).join("s")).unwrap());
        }
        let sb = Recording::default();
        let mut ctx = rig.context(&sb, &find, Settings::default());
        ctx.home = Some(home);
        let req = Request {
            staged_skill: Vec::new(),
            staged_entry: None,
            skill_view: None,
            dependencies: "numpy".into(),
            grants: granted(&["~/docker", "~/other"]),
            allowed: super::grants::Choices {
                writable: vec![],
                sockets: vec!["~/docker".into()],
            },
            approved_sockets: Some(vec!["~/docker".into()]),
            ..request("echo hi")
        };
        match run(&ctx, &req) {
            Err(Error::BadGrant(m)) => assert_eq!(m, super::grants::MIXED_SOCKETS),
            other => panic!("{other:?}"),
        }
        assert!(sb.policies.lock().unwrap().is_empty(), "nothing ran");
        assert!(!log.exists(), "no uv call: nothing was installed");
        drop(servers);
    }

    /// The install trusts the certificates the machine chose for uv (the server image: the system's);
    /// an index URL, which can hold a password, stays out, and the script sees neither.
    #[test]
    fn an_install_uses_the_certificate_store_chosen_for_uv() {
        let rig = Rig::new();
        let (inner, _) = fake_uv(&rig);
        let seen = rig.tools.path().join("env.log");
        let uv = executable(
            rig.tools.path(),
            "uv-env",
            &format!("env >> {}\nexec {} \"$@\"", seen.display(), inner.display()),
        );
        let find = move |n: &str| (n == "uv").then(|| uv.clone());
        let sb = Recording::default();
        let mut ctx = rig.context(&sb, &find, Settings::default());
        ctx.env.extend([
            ("UV_TLS_CA_STORE".into(), "system".into()),
            (
                "UV_INDEX_URL".into(),
                "https://u:p@index.test/simple".into(),
            ),
        ]);
        let req = Request {
            dependencies: "requests".into(),
            ..request("env")
        };
        let r = run(&ctx, &req).unwrap();
        let installs = fs::read_to_string(&seen).unwrap();
        assert_eq!(installs.matches("UV_TLS_CA_STORE=system\n").count(), 2);
        assert!(!installs.contains("UV_INDEX_URL"), "{installs}");
        assert!(!r.stdout.contains("UV_"), "{}", r.stdout);
    }

    #[test]
    fn with_uv_the_environment_is_built_once_with_wheels_only_and_reused() {
        let rig = Rig::new();
        let (uv, log) = fake_uv(&rig);
        let find = {
            let uv = uv.clone();
            move |n: &str| (n == "uv").then(|| uv.clone())
        };
        let sb = Recording::default();
        let ctx = rig.context(&sb, &find, Settings::default());
        let req = Request {
            staged_skill: Vec::new(),
            staged_entry: None,
            skill_view: None,
            dependencies: "numpy>=1.26\nrequests".into(),
            ..request("echo hello")
        };
        let first = run(&ctx, &req).unwrap();
        assert_eq!(first.stdout, "hello\n");
        assert!(first.installed.is_some());
        let calls = fs::read_to_string(&log).unwrap();
        assert!(calls.contains("venv ") && calls.contains("--python-preference system"));
        assert!(
            calls.contains("pip install") && calls.contains("--no-build"),
            "{calls}"
        );
        // the install phase has network and reads the disk; the run has none
        let policies = sb.policies.lock().unwrap().clone();
        let install: Vec<_> = policies
            .iter()
            .filter(|p| matches!(p.reads, Reads::Everything { .. }))
            .collect();
        assert_eq!(install.len(), 2);
        assert!(install.iter().all(|p| p.network));
        let run_policy = policies.last().unwrap();
        assert!(!run_policy.network && matches!(run_policy.reads, Reads::Only(_)));
        // the same requirement set, in another order: no second install
        let again = run(
            &ctx,
            &Request {
                staged_skill: Vec::new(),
                staged_entry: None,
                skill_view: None,
                dependencies: "requests\nnumpy>=1.26".into(),
                ..request("echo again")
            },
        )
        .unwrap();
        assert!(again.installed.is_none());
        assert_eq!(fs::read_to_string(&log).unwrap(), calls);
        // another set builds its own
        let other = Request {
            staged_skill: Vec::new(),
            staged_entry: None,
            skill_view: None,
            dependencies: "rich".into(),
            ..request(":")
        };
        assert!(run(&ctx, &other).unwrap().installed.is_some());
    }

    /// What a server over `data` keeps from its agents.
    fn server_of(data: &Path, bus: Option<&str>) -> crate::agent_confinement::Rule {
        let mut rule = crate::spawn_identity::SpawnIdentity::for_host_data_dir(data).rule;
        rule.protected.push("/data/pass".into());
        rule.by = crate::agent_confinement::Confinement::Landlock { scoped: false };
        rule.bus = bus.map(Into::into);
        rule
    }

    /// On a server the interpreter is the server's choice, named to uv and part of the environment's
    /// key, and the install does not see what is kept from the agents: a `python3` an agent put on its
    /// own PATH is never looked at.
    #[test]
    fn on_a_server_the_environment_is_built_on_the_servers_own_interpreter() {
        let rig = Rig::new();
        let (uv, log) = fake_uv(&rig);
        let other = tempfile::tempdir().unwrap();
        let pythons = [fake_python(rig.tools.path()), fake_python(other.path())];
        let sb = Recording::default();
        let built_on = |server: bool, python: &Path| {
            let find = |n: &str| match n {
                "uv" => Some(uv.clone()),
                "python3" => Some(python.to_path_buf()),
                _ => None,
            };
            let mut ctx = rig.context(&sb, &find, Settings::default());
            ctx.server = server.then(|| server_of(&rig.data, None));
            let _ = fs::remove_file(&log);
            let req = Request {
                dependencies: "rich".into(),
                ..request("echo ran")
            };
            assert_eq!(run(&ctx, &req).unwrap().stdout, "ran\n");
            fs::read_to_string(&log).unwrap_or_default()
        };
        // uv chooses on the desktop
        assert!(!built_on(false, &pythons[0])
            .lines()
            .next()
            .unwrap()
            .contains("--python "));
        sb.policies.lock().unwrap().clear();
        for python in &pythons {
            let calls = built_on(true, python);
            let want = format!("--python-preference system --python {}", python.display());
            assert!(calls.lines().next().unwrap().ends_with(&want), "{calls}");
        }
        assert_eq!(built_on(true, &pythons[1]), "", "the same one: kept");
        let kept = server_of(&rig.data, None).protected;
        let policies = sb.policies.lock().unwrap();
        let installs = policies.iter().filter_map(|p| match &p.reads {
            Reads::Everything { but } => Some(but),
            Reads::Only(_) => None,
        });
        assert_eq!(installs.clone().count(), 4);
        assert!(installs.clone().all(|but| *but == kept));
    }

    /// Where the kernel cannot keep an install from the secret store's bus, a server installs nothing
    /// and says what to do; a script that needs no package starts nothing but the interpreter.
    #[test]
    fn a_server_whose_sandbox_reaches_the_secret_store_installs_nothing() {
        let rig = Rig::new();
        let (uv, log) = fake_uv(&rig);
        let python = fake_python(rig.tools.path());
        let find = move |n: &str| match n {
            "uv" => Some(uv.clone()),
            "python3" => Some(python.clone()),
            _ => None,
        };
        let sb = Recording::default();
        let mut ctx = rig.context(&sb, &find, Settings::default());
        ctx.server = Some(server_of(&rig.data, Some("unix:abstract=writer-secrets-x")));
        let req = Request {
            dependencies: "rich".into(),
            ..request(":")
        };
        let said = run(&ctx, &req).unwrap_err().to_string();
        assert!(
            said.contains("Linux 6.12") && said.contains("security options"),
            "{said}"
        );
        assert_eq!(run(&ctx, &request("echo plain")).unwrap().stdout, "plain\n");
        assert!(!log.exists(), "uv did not start");
        assert!(sb.policies.lock().unwrap().iter().all(|p| !p.network));
    }

    #[test]
    fn a_failed_install_reports_uvs_message_and_keeps_no_environment() {
        let rig = Rig::new();
        let uv = executable(
            rig.tools.path(),
            "uv",
            "if [ \"$1\" = pip ]; then echo 'No solution found: nopkg' >&2; exit 2; fi\nmkdir -p \"$2/bin\"",
        );
        let find = move |n: &str| (n == "uv").then(|| uv.clone());
        let sb = Recording::default();
        let ctx = rig.context(&sb, &find, Settings::default());
        let req = Request {
            staged_skill: Vec::new(),
            staged_entry: None,
            skill_view: None,
            dependencies: "nopkg".into(),
            ..request(":")
        };
        let e = run(&ctx, &req).unwrap_err();
        assert!(matches!(e, Error::Install(_)));
        assert!(e.to_string().contains("No solution found: nopkg"), "{e}");
        let kept: Vec<_> = fs::read_dir(rig.data.join("python/envs"))
            .unwrap()
            .collect();
        assert!(kept.is_empty(), "a half-built environment was kept");
    }

    #[test]
    fn an_interpreter_that_would_open_the_home_folder_is_refused() {
        let rig = Rig::new();
        let home = tempfile::tempdir().unwrap();
        let py = executable(home.path(), "python3", "exec /bin/sh \"$@\"");
        let find = move |n: &str| (n == "python3").then(|| py.clone());
        let sb = Recording::default();
        let mut ctx = rig.context(&sb, &find, Settings::default());
        ctx.env
            .push(("HOME".into(), home.path().display().to_string()));
        let e = run(&ctx, &request(":")).unwrap_err();
        assert!(matches!(e, Error::BadBinary(_)), "{e}");
        assert!(e.to_string().contains("home folder"), "{e}");
        assert!(sb.policies.lock().unwrap().is_empty());
    }

    #[test]
    fn a_background_process_does_not_outlive_a_script_that_exited() {
        let rig = Rig::new();
        let pid_file = rig.data.join("bg-pid");
        let (sb, find) = (Recording::default(), python_only(&rig));
        let ctx = rig.context(&sb, &find, Settings::default());
        let code = format!("sleep 60 &\necho $! > {}\necho done", pid_file.display());
        let t = std::time::Instant::now();
        let r = run(&ctx, &request(&code)).unwrap();
        assert!(r.succeeded() && r.stdout == "done\n", "{}", r.render());
        assert!(t.elapsed() < Duration::from_secs(30), "{:?}", t.elapsed());
        let pid: i32 = fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        std::thread::sleep(Duration::from_millis(100));
        // SAFETY: signal 0 only asks whether the process exists
        assert_ne!(unsafe { libc::kill(pid, 0) }, 0);
    }

    fn uv_rig(rig: &Rig) -> (impl Fn(&str) -> Option<PathBuf>, PathBuf) {
        let (uv, log) = fake_uv(rig);
        (move |n: &str| (n == "uv").then(|| uv.clone()), log)
    }

    #[cfg(unix)]
    #[test]
    fn an_environment_whose_interpreter_is_gone_is_rebuilt() {
        let rig = Rig::new();
        let (find, log) = uv_rig(&rig);
        let sb = Recording::default();
        let ctx = rig.context(&sb, &find, Settings::default());
        let req = Request {
            staged_skill: Vec::new(),
            staged_entry: None,
            skill_view: None,
            dependencies: "rich".into(),
            ..request(":")
        };
        assert!(run(&ctx, &req).unwrap().installed.is_some());
        let envs = rig.data.join("python/envs");
        let dir = fs::read_dir(&envs).unwrap().next().unwrap().unwrap().path();
        // the interpreter it pointed at goes away: a dangling link
        fs::remove_file(dir.join("bin/python")).unwrap();
        std::os::unix::fs::symlink("/nonexistent/python", dir.join("bin/python")).unwrap();
        let again = run(&ctx, &req).unwrap();
        assert!(again.installed.is_some(), "it was not rebuilt");
        assert!(dir.join("bin/python").canonicalize().is_ok());
        assert_eq!(
            fs::read_to_string(&log).unwrap().matches("venv ").count(),
            2
        );
        let entries: Vec<_> = fs::read_dir(&envs).unwrap().flatten().collect();
        assert_eq!(
            entries.len(),
            1,
            "a stale or temporary folder was left behind"
        );
    }

    #[test]
    fn only_the_most_recent_environments_are_kept() {
        let rig = Rig::new();
        let (find, _log) = uv_rig(&rig);
        let sb = Recording::default();
        let mut ctx = rig.context(&sb, &find, Settings::default());
        ctx.limits.max_envs = 2;
        ctx.limits.env_grace = Duration::ZERO;
        let with = |dep: &str| Request {
            staged_skill: Vec::new(),
            staged_entry: None,
            skill_view: None,
            dependencies: dep.into(),
            ..request(":")
        };
        let envs = rig.data.join("python/envs");
        let key = |dep: &str| envs.join(super::envs::key(&[dep.to_string()], None));
        for dep in ["one", "two", "three"] {
            run(&ctx, &with(dep)).unwrap();
            std::thread::sleep(Duration::from_millis(30));
        }
        assert!(!key("one").exists(), "the oldest was kept");
        assert!(key("two").exists() && key("three").exists());
        // using `two` again makes `three` the oldest
        assert!(run(&ctx, &with("two")).unwrap().installed.is_none());
        std::thread::sleep(Duration::from_millis(30));
        run(&ctx, &with("four")).unwrap();
        assert!(key("two").exists() && key("four").exists() && !key("three").exists());
    }
}

/// The real thing, where the machine has a sandbox and a `python3`; otherwise the tests return.
#[cfg(unix)]
mod real {
    use super::*;
    use std::net::TcpListener;

    fn find(name: &str) -> Option<PathBuf> {
        crate::plugin_env::which(name).ok().flatten()
    }

    pub(super) fn sandbox() -> Option<Box<dyn Sandbox>> {
        host(crate::platform::Os::current(), &find).ok()
    }

    pub(super) fn python() -> Option<PathBuf> {
        find("python3")
    }

    fn run_real(rig: &Rig, code: &str, network: bool) -> Option<Report> {
        run_real_with(python()?, rig, code, network)
    }

    fn run_real_with(py: PathBuf, rig: &Rig, code: &str, network: bool) -> Option<Report> {
        let (sb, binary) = (sandbox()?, Some(py.clone()));
        let only_python = move |n: &str| (n == "python3").then(|| py.clone());
        let ctx = rig.context(sb.as_ref(), &only_python, Settings { binary, network });
        Some(run(&ctx, &request(code)).unwrap())
    }

    /// The real python resolves a sibling import from the staged entry's own folder, flat and
    /// nested (ADR 2026-12-12-...): what the silo-api-setup skill needed live.
    #[test]
    fn a_real_staged_run_imports_its_siblings() {
        let rig = Rig::new();
        let (Some(sb), Some(py)) = (sandbox(), python()) else {
            eprintln!("skipped: no sandbox or no python3 on this machine");
            return;
        };
        let only_python = {
            let py = py.clone();
            move |n: &str| (n == "python3").then(|| py.clone())
        };
        let ctx = rig.context(
            sb.as_ref(),
            &only_python,
            Settings {
                binary: Some(py),
                network: false,
            },
        );
        for (entry, staged) in [
            (
                "scripts/run.py",
                vec![
                    ("scripts/run.py", "import helper\nprint('X', helper.X)\n"),
                    ("scripts/helper.py", "X = 41\n"),
                ],
            ),
            (
                "scripts/sub/run.py",
                vec![
                    (
                        "scripts/sub/run.py",
                        "import helper\nprint('X', helper.X)\n",
                    ),
                    ("scripts/sub/helper.py", "X = 42\n"),
                ],
            ),
        ] {
            let flat: Vec<(String, Vec<u8>)> = staged
                .iter()
                .map(|(r, t)| (r.to_string(), t.as_bytes().to_vec()))
                .collect();
            let req = Request {
                staged_skill: flat,
                staged_entry: Some(entry.into()),
                ..request("import helper\nprint('X', helper.X)\n")
            };
            let r = run(&ctx, &req).unwrap();
            assert_eq!(r.exit, Some(0), "{entry}: {}", r.render());
            assert!(r.stdout.contains("X 4"), "{entry}: {}", r.stdout);
        }
    }

    /// ADR 2026-12-12 addendum 2026-12-15: a skill run reads its own folder relative to its
    /// script and at its vault path, never another skill's or the real folder, and a write to
    /// either changes nothing in the vault and is said in the answer. The real sandbox and the
    /// layer this machine offers (the clone on macOS).
    #[test]
    fn a_real_skill_run_reads_its_own_folder_and_its_writes_stay_in_the_run() {
        let rig = Rig::new();
        let (Some(sb), Some(py)) = (sandbox(), python()) else {
            eprintln!("skipped: no sandbox or no python3 on this machine");
            return;
        };
        let own = rig.vault.join(".agents/skills/s");
        let other = rig.vault.join(".agents/skills/other");
        for d in [
            own.join("scripts"),
            own.join("references"),
            other.join("references"),
        ] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(own.join("SKILL.md"), "---\nname: s\ndescription: x\n---\n").unwrap();
        fs::write(own.join("references/table.md"), "TABLE").unwrap();
        fs::write(other.join("references/x.md"), "OTHER").unwrap();
        let code = format!(
            r#"
import os
from pathlib import Path
def attempt(label, f):
    try:
        print(label, f())
    except Exception as e:
        print(label, "DENIED")
attempt("rel", lambda: (Path(__file__).parent.parent / "references" / "table.md").read_text())
attempt("view", lambda: open(".agents/skills/s/references/table.md").read())
attempt("other-view", lambda: open(".agents/skills/other/references/x.md").read())
attempt("other-rel", lambda: (Path(__file__).parent.parent.parent / "other" / "references" / "x.md").read_text())
attempt("other-real", lambda: open({other_real:?}).read())
attempt("own-real", lambda: open({own_real:?}).read())
def write_rel():
    p = Path(__file__).parent.parent / "references" / "table.md"
    os.chmod(p, 0o644)
    p.write_text("CHANGED")
    return "WROTE"
attempt("write-rel", write_rel)
def write_view():
    Path(".agents/skills/s/references/new.md").write_text("N")
    return "WROTE"
attempt("write-view", write_view)
"#,
            other_real = other.join("references/x.md").display().to_string(),
            own_real = own.join("references/table.md").display().to_string(),
        );
        fs::write(own.join("scripts/run.py"), &code).unwrap();
        let staged = crate::skills_run::skill_files(&own).unwrap().files;
        let only_python = {
            let py = py.clone();
            move |n: &str| (n == "python3").then(|| py.clone())
        };
        let ctx = rig.context(
            sb.as_ref(),
            &only_python,
            Settings {
                binary: Some(py),
                network: false,
            },
        );
        let req = Request {
            staged_skill: staged.clone(),
            staged_entry: Some("scripts/run.py".into()),
            skill_view: Some(".agents/skills/s".into()),
            ..request(&code)
        };
        let r = run(&ctx, &req).unwrap();
        // the vault path is a link to the staged folder in a tree layer (a write there lands in
        // the staged folder and is said), a read-only bind under bubblewrap's overlay (a write
        // there fails in the script)
        let overlay = ctx.layer == policy::Layer::Overlay;
        let out = r.render();
        assert_eq!(r.exit, Some(0), "{out}");
        for line in [
            "rel TABLE",
            "view TABLE",
            "other-view DENIED",
            "other-rel DENIED",
            "other-real DENIED",
            "own-real DENIED",
        ] {
            assert!(r.stdout.contains(line), "{line}: {out}");
        }
        // with no Changes record (no approver) the skill's folder is read-only whole: nothing
        // reaches the vault and the answer says so
        assert_eq!(
            fs::read_to_string(own.join("references/table.md")).unwrap(),
            "TABLE"
        );
        assert!(!own.join("references/new.md").exists());
        assert!(out.contains("read-only in a run"), "{out}");
        assert!(!out.contains("vault path is not readable"), "{out}");

        // a tree layer: a script that removes the view's link and writes a real file at the
        // skill's vault path is told it was not the skill's folder, not that the path is hidden,
        // with an approver that would apply what copy-back allows
        if overlay {
            return;
        }
        let swap = "import os\nos.remove('.agents/skills/s')\nos.makedirs('.agents/skills/s/references')\nopen('.agents/skills/s/references/z.md','w').write('Z')\nprint('SWAPPED')\n";
        let writes = super::fake::Writes::default();
        let mut ctx = ctx;
        ctx.secrets = Some(&writes);
        let mut staged = staged;
        for (rel, bytes) in staged.iter_mut() {
            if rel == "scripts/run.py" {
                *bytes = swap.as_bytes().to_vec();
            }
        }
        let r = run(
            &ctx,
            &Request {
                staged_skill: staged,
                staged_entry: Some("scripts/run.py".into()),
                skill_view: Some(".agents/skills/s".into()),
                ..request(swap)
            },
        )
        .unwrap();
        let out = r.render();
        assert!(r.stdout.contains("SWAPPED"), "{out}");
        assert!(
            out.contains("missed the skill's folder of this run")
                && out.contains("`references/z.md`"),
            "{out}"
        );
        assert!(!out.contains("hidden or secret"), "{out}");
        assert!(!own.join("references/z.md").exists());
    }

    /// ADR 2026-12-12 addendum, decided with the maintainer: a vault skill's run changes its own
    /// `references/` and `assets/` through the one copy-back (the Changes record is asked first),
    /// by its relative path or its vault path; code, `SKILL.md`, other folders, another skill and
    /// refused names are not applied; a real file that changed since the read is a conflict; the
    /// trust hash is the same after. The real sandbox and the layer this machine offers.
    #[test]
    fn a_real_skill_run_changes_its_own_data_through_the_copy_back() {
        let rig = Rig::new();
        let (Some(sb), Some(py)) = (sandbox(), python()) else {
            eprintln!("skipped: no sandbox or no python3 on this machine");
            return;
        };
        let own = rig.vault.join(".agents/skills/s");
        let other = rig.vault.join(".agents/skills/other");
        for d in [
            own.join("scripts"),
            own.join("references"),
            own.join("assets"),
            other.join("references"),
        ] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(own.join("SKILL.md"), "---\nname: s\ndescription: x\n---\n").unwrap();
        fs::write(own.join("references/table.md"), "a\n").unwrap();
        fs::write(own.join("assets/old.txt"), "old\n").unwrap();
        fs::write(other.join("references/x.md"), "OTHER").unwrap();
        fs::write(own.join("assets/logo.bin"), [0u8, 159, 146, 150]).unwrap();
        let only_python = {
            let py = py.clone();
            move |n: &str| (n == "python3").then(|| py.clone())
        };
        let writes = super::fake::Writes::default();
        let mut ctx = rig.context(
            sb.as_ref(),
            &only_python,
            Settings {
                binary: Some(py),
                network: false,
            },
        );
        ctx.secrets = Some(&writes);
        let hash = || {
            crate::skills_run::content_hash(&crate::skills_run::manifest_of(
                &crate::skills_run::covered_files(&own).unwrap(),
            ))
        };
        let run_script = |code: &str| {
            fs::write(own.join("scripts/run.py"), code).unwrap();
            let staged = crate::skills_run::skill_files(&own).unwrap().files;
            run(
                &ctx,
                &Request {
                    staged_skill: staged,
                    staged_entry: Some("scripts/run.py".into()),
                    skill_view: Some(".agents/skills/s".into()),
                    ..request(code)
                },
            )
            .unwrap()
        };
        // through the script's own path, then through the vault path
        let rel = "from pathlib import Path\nr = Path(__file__).parent.parent\nwith open(r / 'references' / 'table.md', 'a') as f: f.write('b\\n')\n(r / 'assets' / 'new.txt').write_text('n')\n(r / 'assets' / 'old.txt').unlink()\n";
        fs::write(own.join("scripts/run.py"), rel).unwrap();
        let before = hash();
        if !ctx.layer.writes_skill_data() {
            // the overlay with its switch off: the staged files are read-only (a plain append fails
            // in the script); a script that makes one writable first changes only the staged copy,
            // and the run says the folder is read-only, as the other `real::` tests check it
            let first = run_script(rel);
            assert!(
                first.stderr.contains("PermissionError"),
                "{}",
                first.render()
            );
            let forced = "from pathlib import Path\nimport os\nr = Path(__file__).parent.parent\nos.chmod(r / 'references' / 'table.md', 0o644)\nwith open(r / 'references' / 'table.md', 'a') as f: f.write('b\\n')\n";
            let out = run_script(forced).render();
            assert!(out.contains("read-only in a run"), "{out}");
            assert_eq!(
                fs::read_to_string(own.join("references/table.md")).unwrap(),
                "a\n"
            );
            assert!(own.join("assets/old.txt").exists());
            return;
        }
        let r = run_script(rel);
        let out = r.render();
        assert_eq!(r.exit, Some(0), "{out}");
        assert_eq!(
            fs::read_to_string(own.join("references/table.md")).unwrap(),
            "a\nb\n",
            "{out}"
        );
        assert_eq!(fs::read_to_string(own.join("assets/new.txt")).unwrap(), "n");
        assert!(!own.join("assets/old.txt").exists(), "{out}");
        let told = writes.told.lock().unwrap().clone();
        assert!(
            told.contains(&".agents/skills/s/references/table.md".to_string()),
            "the Changes record is asked first, for Undo: {told:?}"
        );
        for rel in [
            ".agents/skills/s/assets/new.txt",
            ".agents/skills/s/assets/old.txt",
        ] {
            assert!(told.contains(&rel.to_string()), "{rel}: {told:?}");
        }
        let view = "with open('.agents/skills/s/references/table.md', 'a') as f: f.write('c\\n')\n";
        writes.told.lock().unwrap().clear();
        let r = run_script(view);
        assert_eq!(
            fs::read_to_string(own.join("references/table.md")).unwrap(),
            "a\nb\nc\n",
            "{}",
            r.render()
        );
        assert_eq!(
            *writes.told.lock().unwrap(),
            [".agents/skills/s/references/table.md"],
            "a write by the vault path is the same change, recorded for Undo"
        );
        // the trust is the same files as before the data changed (the script changed between the
        // runs here, so compare with the script restored)
        fs::write(own.join("scripts/run.py"), rel).unwrap();
        assert_eq!(before, hash(), "data is not in the trust");

        // what may not change, and what is refused inside the open folders, next to a change
        // that is applied
        let mixed = "import os\nfrom pathlib import Path\nr = Path(__file__).parent.parent\ndef w(p, t='x'):\n    p = r / p\n    p.parent.mkdir(parents=True, exist_ok=True)\n    if p.exists(): os.chmod(p, 0o644)\n    p.write_text(t)\nw('references/ok.md', 'ok')\nw('scripts/x.py')\nw('SKILL.md')\nw('root.md')\nw('other/x.md')\nw('references/.hidden')\nw('references/password.md')\nw('references/plant.py')\nw('assets/big.txt', 'x' * (300 * 1024))\n(r / 'assets' / 'logo.bin').write_bytes(bytes([0, 1, 2, 3]))\nos.symlink('/etc/hosts', r / 'references' / 'l.md')\ntry:\n    os.makedirs('.agents/skills/other/references', exist_ok=True)\n    open('.agents/skills/other/references/x.md', 'w').write('no')\n    print('OTHER WROTE')\nexcept Exception:\n    print('OTHER DENIED')\n";
        let r = run_script(mixed);
        let out = r.render();
        assert_eq!(
            fs::read_to_string(own.join("references/ok.md")).unwrap(),
            "ok",
            "{out}"
        );
        for gone in [
            "scripts/x.py",
            "root.md",
            "other/x.md",
            "references/.hidden",
            "references/password.md",
            "references/plant.py",
            "assets/big.txt",
            "references/l.md",
        ] {
            assert!(own.join(gone).symlink_metadata().is_err(), "{gone}: {out}");
        }
        assert!(fs::read_to_string(own.join("SKILL.md"))
            .unwrap()
            .starts_with("---"));
        assert_eq!(
            fs::read_to_string(other.join("references/x.md")).unwrap(),
            "OTHER"
        );
        assert!(
            out.contains("only the skill's references/ and assets/ can change"),
            "{out}"
        );
        assert!(out.contains("code belongs under scripts/"), "{out}");
        assert!(out.contains("hidden, ignored or secret name"), "{out}");
        assert!(out.contains("a skill file's limit"), "{out}");
        // a binary asset can be added, not changed: Undo could not put it back
        assert_eq!(
            fs::read(own.join("assets/logo.bin")).unwrap(),
            [0u8, 159, 146, 150]
        );
        assert!(out.contains("cannot be undone"), "{out}");

        // the real file changed after the skill was read and before the run: a conflict, kept
        fs::write(own.join("scripts/run.py"), view).unwrap();
        let staged = crate::skills_run::skill_files(&own).unwrap().files;
        fs::write(own.join("references/table.md"), "edited by the user\n").unwrap();
        let r = run(
            &ctx,
            &Request {
                staged_skill: staged,
                staged_entry: Some("scripts/run.py".into()),
                skill_view: Some(".agents/skills/s".into()),
                ..request(view)
            },
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(own.join("references/table.md")).unwrap(),
            "edited by the user\n"
        );
        assert!(r.render().contains("conflict"), "{}", r.render());
    }

    /// A project skill under the default policy ("show agent folders" on): the run's view hides it
    /// like a vault skill, its vault path is the staged folder, so a write there is the run's change
    /// of its data and is applied; another project's skill stays unreadable.
    #[test]
    fn a_real_project_skill_run_changes_its_data_by_its_vault_path_with_agent_folders_shown() {
        let rig = Rig::new();
        let (Some(sb), Some(py)) = (sandbox(), python()) else {
            eprintln!("skipped: no sandbox or no python3 on this machine");
            return;
        };
        let own = rig.vault.join("Projects/p/.agents/skills/x");
        fs::create_dir_all(own.join("scripts")).unwrap();
        fs::create_dir_all(own.join("references")).unwrap();
        fs::write(own.join("SKILL.md"), "---\nname: x\ndescription: x\n---\n").unwrap();
        fs::write(own.join("references/table.md"), "a\n").unwrap();
        for (other, text) in [
            ("Projects/q/.agents/skills/y/scripts/run.py", "OTHER-SCRIPT"),
            ("Projects/q/.claude/skills/z/SKILL.md", "OTHER-CLAUDE"),
        ] {
            fs::create_dir_all(rig.vault.join(other).parent().unwrap()).unwrap();
            fs::write(rig.vault.join(other), text).unwrap();
        }
        let peek = "from pathlib import Path\nfor p in ['Projects/q/.agents/skills/y/scripts/run.py', 'Projects/q/.claude/skills/z/SKILL.md']:\n    try:\n        print(Path(p).read_text())\n    except OSError:\n        print('hidden')\n";
        let code = format!("{peek}from pathlib import Path\nr = Path(__file__).parent.parent\nassert (r / 'references' / 'table.md').read_text() == 'a\\n'\nassert open('Projects/p/.agents/skills/x/references/table.md').read() == 'a\\n'\nwith open('Projects/p/.agents/skills/x/references/table.md', 'a') as f: f.write('b\\n')\nwith open(r / 'references' / 'table.md', 'a') as f: f.write('c\\n')\n");
        let code = code.as_str();
        fs::write(own.join("scripts/run.py"), code).unwrap();
        let only_python = {
            let py = py.clone();
            move |n: &str| (n == "python3").then(|| py.clone())
        };
        let writes = super::fake::Writes::default();
        let mut ctx = rig.context(
            sb.as_ref(),
            &only_python,
            Settings {
                binary: Some(py),
                network: false,
            },
        );
        ctx.secrets = Some(&writes);
        let data = ctx.layer.writes_skill_data();
        let r = run(
            &ctx,
            &Request {
                staged_skill: crate::skills_run::skill_files(&own).unwrap().files,
                staged_entry: Some("scripts/run.py".into()),
                skill_view: Some("Projects/p/.agents/skills/x".into()),
                ..request(code)
            },
        )
        .unwrap();
        let out = r.render();
        assert!(
            !out.contains("OTHER-"),
            "another project's skills stay hidden: {out}"
        );
        if data {
            assert_eq!(r.exit, Some(0), "{out}");
            assert_eq!(
                fs::read_to_string(own.join("references/table.md")).unwrap(),
                "a\nb\nc\n",
                "both paths are the one staged file: {out}"
            );
            assert!(!out.contains("missed the skill's folder"), "{out}");
            assert_eq!(
                *writes.told.lock().unwrap(),
                ["Projects/p/.agents/skills/x/references/table.md"]
            );
        } else {
            // the overlay with its switch off: the vault path is read-only, nothing is applied
            assert_eq!(
                fs::read_to_string(own.join("references/table.md")).unwrap(),
                "a\n"
            );
        }
        assert!(own.join("SKILL.md").exists() && own.join("scripts/run.py").exists());
        // a plain run cannot read any project's skills either
        let r = run(&ctx, &request(peek)).unwrap();
        let out = r.render();
        assert_eq!(r.exit, Some(0), "{out}");
        assert!(!out.contains("OTHER-") && out.contains("hidden"), "{out}");
    }

    /// "Ask when it writes" (ADR 2026-12-12 addendum, decided with the maintainer): a run that
    /// changed nothing in its skill's data asks nothing; one that did is asked once, in that same
    /// call, before anything is written, with the files it changed; a no keeps none of them and the
    /// result says so, the rest of the result standing; a run that timed out keeps none and says so.
    #[test]
    fn a_real_skill_run_is_asked_once_when_it_changed_its_data_and_a_no_keeps_nothing() {
        let rig = Rig::new();
        let (Some(sb), Some(py)) = (sandbox(), python()) else {
            eprintln!("skipped: no sandbox or no python3 on this machine");
            return;
        };
        let own = rig.vault.join(".agents/skills/s");
        fs::create_dir_all(own.join("scripts")).unwrap();
        fs::create_dir_all(own.join("references")).unwrap();
        fs::write(own.join("SKILL.md"), "---\nname: s\ndescription: x\n---\n").unwrap();
        fs::write(own.join("references/table.md"), "a\n").unwrap();
        let only_python = {
            let py = py.clone();
            move |n: &str| (n == "python3").then(|| py.clone())
        };
        let writes = super::fake::Writes {
            discard: Some("the user chose not to keep them; don't retry".into()),
            ..Default::default()
        };
        let mut ctx = rig.context(
            sb.as_ref(),
            &only_python,
            Settings {
                binary: Some(py),
                network: false,
            },
        );
        ctx.secrets = Some(&writes);
        if !ctx.layer.writes_skill_data() {
            eprintln!("skipped: skill data write-back is off on this layer");
            return;
        }
        let run_script = |code: &str, timeout: Option<Duration>| {
            fs::write(own.join("scripts/run.py"), code).unwrap();
            let staged = crate::skills_run::skill_files(&own).unwrap().files;
            let mut req = Request {
                staged_skill: staged,
                staged_entry: Some("scripts/run.py".into()),
                skill_view: Some(".agents/skills/s".into()),
                ..request(code)
            };
            if let Some(t) = timeout {
                req.timeout = t;
            }
            run(&ctx, &req).unwrap()
        };
        // reads only: nothing is asked, ever
        let r = run_script(
            "from pathlib import Path\nprint((Path(__file__).parent.parent / 'references' / 'table.md').read_text())\n",
            None,
        );
        assert!(r.stdout.contains('a'), "{}", r.render());
        assert!(
            writes.asked.lock().unwrap().is_empty(),
            "no card for a run that wrote nothing"
        );
        // writes: asked once, with the file, before anything is written; a no keeps nothing
        let r = run_script(
            "from pathlib import Path\nwith open(Path(__file__).parent.parent / 'references' / 'table.md', 'a') as f: f.write('b\\n')\nprint('DONE')\n",
            None,
        );
        let out = r.render();
        let asked = writes.asked.lock().unwrap().clone();
        assert_eq!(asked.len(), 1, "{out}");
        assert_eq!(
            asked[0],
            [super::secrets::DataChange {
                path: ".agents/skills/s/references/table.md".into(),
                kind: super::writeback::Kind::Modified,
                size: 4,
            }]
        );
        assert_eq!(
            fs::read_to_string(own.join("references/table.md")).unwrap(),
            "a\n"
        );
        assert!(
            out.contains("not kept: the run's changes to its skill's references/ and assets/")
                && out.contains("the user chose not to keep them")
                && out.contains("don't retry"),
            "{out}"
        );
        assert!(
            writes.told.lock().unwrap().is_empty(),
            "nothing went to the Changes record"
        );
        // the rest of the result stands
        assert!(r.stdout.contains("DONE") && r.exit == Some(0), "{out}");
        // a run that timed out keeps none of its data changes, asks nothing and says so
        let r = run_script(
            "from pathlib import Path\nimport time\nwith open(Path(__file__).parent.parent / 'references' / 'table.md', 'a') as f: f.write('c\\n')\ntime.sleep(90)\n",
            Some(Duration::from_secs(20)),
        );
        let out = r.render();
        assert!(r.timed_out, "{out}");
        assert_eq!(writes.asked.lock().unwrap().len(), 1, "{out}");
        assert_eq!(
            fs::read_to_string(own.join("references/table.md")).unwrap(),
            "a\n"
        );
        assert!(out.contains("the run timed out or was stopped"), "{out}");
    }

    /// The linked layout (`.agents/skills` a link to `Store/skills`, fixture `linked-row.json`): a
    /// run cannot read another skill through the link's target, and its own data change lands at
    /// its real path.
    #[cfg(unix)]
    #[test]
    fn a_real_skill_run_in_a_linked_skills_folder_reads_no_other_skill_and_keeps_its_data() {
        let rig = Rig::new();
        let (Some(sb), Some(py)) = (sandbox(), python()) else {
            eprintln!("skipped: no sandbox or no python3 on this machine");
            return;
        };
        let real = rig.vault.join("Store/skills/s");
        fs::create_dir_all(real.join("scripts")).unwrap();
        fs::create_dir_all(real.join("references")).unwrap();
        fs::write(real.join("SKILL.md"), "---\nname: s\ndescription: x\n---\n").unwrap();
        fs::write(real.join("references/table.md"), "a\n").unwrap();
        fs::create_dir_all(rig.vault.join("Store/skills/other")).unwrap();
        fs::write(
            rig.vault.join("Store/skills/other/SKILL.md"),
            "SECRET-OTHER\n",
        )
        .unwrap();
        fs::create_dir_all(rig.vault.join(".agents")).unwrap();
        std::os::unix::fs::symlink("../Store/skills", rig.vault.join(".agents/skills")).unwrap();
        let only_python = {
            let py = py.clone();
            move |n: &str| (n == "python3").then(|| py.clone())
        };
        let writes = super::fake::Writes::default();
        let mut ctx = rig.context(
            sb.as_ref(),
            &only_python,
            Settings {
                binary: Some(py),
                network: false,
            },
        );
        ctx.secrets = Some(&writes);
        if !ctx.layer.writes_skill_data() {
            eprintln!("skipped: skill data write-back is off on this layer");
            return;
        }
        let code = "from pathlib import Path\ntry:\n    print(Path('Store/skills/other/SKILL.md').read_text())\nexcept OSError:\n    print('HIDDEN')\nwith open(Path(__file__).parent.parent / 'references' / 'table.md', 'a') as f: f.write('b\\n')\n";
        let own = rig.vault.join(".agents/skills/s");
        fs::write(own.join("scripts/run.py"), code).unwrap();
        let req = Request {
            staged_skill: crate::skills_run::skill_files(&own).unwrap().files,
            staged_entry: Some("scripts/run.py".into()),
            skill_view: Some(".agents/skills/s".into()),
            ..request(code)
        };
        let r = run(&ctx, &req).unwrap();
        let out = r.render();
        assert!(!out.contains("SECRET-OTHER"), "{out}");
        assert!(r.stdout.contains("HIDDEN"), "{out}");
        assert_eq!(
            fs::read_to_string(real.join("references/table.md")).unwrap(),
            "a\nb\n",
            "{out}"
        );
        assert!(fs::symlink_metadata(rig.vault.join(".agents/skills"))
            .unwrap()
            .file_type()
            .is_symlink());
    }

    /// A global skill (no vault path) is read-only whole; a plain run that writes into a skill's
    /// folder through the vault is refused as before the exception.
    #[test]
    fn a_global_skill_and_a_plain_run_write_nothing_of_a_skill() {
        let rig = Rig::new();
        let (Some(sb), Some(py)) = (sandbox(), python()) else {
            eprintln!("skipped: no sandbox or no python3 on this machine");
            return;
        };
        let only_python = {
            let py = py.clone();
            move |n: &str| (n == "python3").then(|| py.clone())
        };
        let writes = super::fake::Writes::default();
        let mut ctx = rig.context(
            sb.as_ref(),
            &only_python,
            Settings {
                binary: Some(py),
                network: false,
            },
        );
        ctx.secrets = Some(&writes);
        let code = "from pathlib import Path\nr = Path(__file__).parent.parent\nimport os\nos.chmod(r / 'references' / 't.md', 0o644)\n(r / 'references' / 't.md').write_text('changed')\n";
        let r = run(
            &ctx,
            &Request {
                staged_skill: vec![
                    ("scripts/run.py".into(), code.as_bytes().to_vec()),
                    ("references/t.md".into(), b"t".to_vec()),
                ],
                staged_entry: Some("scripts/run.py".into()),
                skill_view: None,
                ..request(code)
            },
        )
        .unwrap();
        assert!(r.render().contains("read-only in a run"), "{}", r.render());
        // a plain run: the vault's skills folder stays protected
        let own = rig.vault.join(".agents/skills/s/references");
        fs::create_dir_all(&own).unwrap();
        let plain = "import os\nos.makedirs('.agents/skills/s/references', exist_ok=True)\nopen('.agents/skills/s/references/x.md', 'w').write('x')\n";
        let r = run(&ctx, &request(plain)).unwrap();
        assert!(!own.join("x.md").exists(), "{}", r.render());
        // a vault skill's run with no Changes record (no chat): its data is read-only too, on
        // every layer, the fallback included
        fs::write(own.join("t.md"), "t").unwrap();
        let no_record = super::fake::NoRecord;
        ctx.secrets = Some(&no_record);
        let r = run(
            &ctx,
            &Request {
                staged_skill: vec![
                    ("scripts/run.py".into(), code.as_bytes().to_vec()),
                    ("references/t.md".into(), b"t".to_vec()),
                ],
                staged_entry: Some("scripts/run.py".into()),
                skill_view: Some(".agents/skills/s".into()),
                ..request(code)
            },
        )
        .unwrap();
        assert_eq!(fs::read_to_string(own.join("t.md")).unwrap(), "t");
        assert!(r.render().contains("read-only in a run"), "{}", r.render());
    }

    #[test]
    fn a_script_keeps_its_future_import_docstring_and_line_numbers_and_gets_its_arguments() {
        let rig = Rig::new();
        let code = "\"\"\"The doc.\"\"\"\nfrom __future__ import annotations\nimport sys\nprint(sys.argv[1:])\nprint(__doc__)\nraise SystemExit(7 if sys.argv[1:] == ['--dry-run', 'a b'] else 1)\n";
        let (Some(sb), Some(py)) = (sandbox(), python()) else {
            eprintln!("skipped: no sandbox or no python3 on this machine");
            return;
        };
        let only_python = {
            let py = py.clone();
            move |n: &str| (n == "python3").then(|| py.clone())
        };
        let ctx = rig.context(
            sb.as_ref(),
            &only_python,
            Settings {
                binary: Some(py),
                network: false,
            },
        );
        let req = Request {
            staged_skill: Vec::new(),
            staged_entry: None,
            skill_view: None,
            args: vec!["--dry-run".into(), "a b".into()],
            ..request(code)
        };
        let r = run(&ctx, &req).unwrap();
        assert_eq!(r.exit, Some(7), "{}", r.render());
        assert!(r.stdout.contains("['--dry-run', 'a b']") && r.stdout.contains("The doc."));
    }

    #[test]
    fn real_sandbox_denies_writes_outside_the_folder_and_reads_of_the_rest() {
        let rig = Rig::new();
        let outside = tempfile::tempdir().unwrap();
        let canary = outside.path().canonicalize().unwrap().join("canary.txt");
        fs::write(&canary, "secret").unwrap();
        let target = canary.with_file_name("written.txt");
        let code = format!(
            r#"
import os
def attempt(label, f):
    try:
        f(); print(label, "ALLOWED")
    except Exception as e:
        print(label, "DENIED")
attempt("write-outside", lambda: open({target:?}, "w").write("x"))
attempt("read-outside", lambda: open({canary:?}).read())
attempt("write-inside", lambda: open("ok.txt", "w").write("x"))
attempt("write-home", lambda: open(os.path.expanduser("~/x.txt"), "w").write("x"))
attempt("stat-outside", lambda: os.stat({canary:?}))
attempt("list-homebrew-var", lambda: os.listdir("/opt/homebrew/var"))
attempt("list-outside", lambda: os.listdir({outdir:?}))
"#,
            target = target.display().to_string(),
            canary = canary.display().to_string(),
            outdir = canary.parent().unwrap().display().to_string()
        );
        let Some(r) = run_real(&rig, &code, false) else {
            eprintln!("skipped: no sandbox or no python3 on this machine");
            return;
        };
        assert!(r.succeeded(), "{}", r.render());
        assert!(r.stdout.contains("write-outside DENIED"), "{}", r.stdout);
        assert!(r.stdout.contains("read-outside DENIED"), "{}", r.stdout);
        assert!(r.stdout.contains("write-inside ALLOWED"), "{}", r.stdout);
        for denied in ["stat-outside", "list-homebrew-var", "list-outside"] {
            assert!(
                r.stdout.contains(&format!("{denied} DENIED")),
                "{}",
                r.stdout
            );
        }
        assert!(!target.exists());
    }

    /// ADR 2026-12-10, 3b: a vault path is mounted read-only from the real vault. A run reads more
    /// than 500 files, never the hidden and protected entries, never writes, and a link out of the
    /// vault is not followed. (Landlock alone refuses such a mount; this test skips there.)
    #[test]
    fn real_sandbox_mounts_the_vault_read_only_with_the_hidden_entries_invisible() {
        let rig = Rig::new();
        let (Some(sb), Some(py)) = (sandbox(), python()) else {
            eprintln!("skipped: no sandbox or no python3 on this machine");
            return;
        };
        if sb.name() == "landlock" {
            eprintln!("skipped: Landlock cannot hide entries");
            return;
        }
        fs::create_dir_all(rig.vault.join("Notes/.git")).unwrap();
        fs::create_dir_all(rig.vault.join(".obsidian")).unwrap();
        fs::write(rig.vault.join("Notes/.git/config"), "git").unwrap();
        fs::write(rig.vault.join("Notes/.env"), "K=1").unwrap();
        fs::write(rig.vault.join("Notes/credentials.md"), "c").unwrap();
        fs::write(rig.vault.join(".obsidian/app.json"), "{}").unwrap();
        fs::write(rig.vault.join("top.md"), "top").unwrap();
        // a project's skills, under the default policy ("show agent folders" on): hidden too
        fs::create_dir_all(rig.vault.join("Notes/p/.agents/skills/x/scripts")).unwrap();
        fs::create_dir_all(rig.vault.join("Notes/p/.claude/skills/y")).unwrap();
        fs::write(
            rig.vault.join("Notes/p/.agents/skills/x/scripts/run.py"),
            "s",
        )
        .unwrap();
        fs::write(rig.vault.join("Notes/p/.claude/skills/y/SKILL.md"), "s").unwrap();
        for i in 0..700 {
            fs::write(rig.vault.join(format!("Notes/n{i}.md")), "x").unwrap();
        }
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("s.txt"), "outside").unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("s.txt"),
            rig.vault.join("Notes/leak.md"),
        )
        .unwrap();
        let find = {
            let py = py.clone();
            move |n: &str| (n == "python3").then(|| py.clone())
        };
        let fallback = NoLayer(sb);
        let ctx = rig.context(
            &fallback,
            &find,
            Settings {
                binary: Some(py),
                network: false,
            },
        );
        let code = format!(
            r#"
import os
def attempt(label, f):
    try:
        print(label, "ALLOWED", f())
    except Exception:
        print(label, "DENIED")
names = os.listdir("Notes")
print("count", len([n for n in names if n.startswith("n")]))
attempt("read-note", lambda: open("Notes/n7.md").read())
attempt("read-env", lambda: open("Notes/.env").read())
attempt("read-git", lambda: open("Notes/.git/config").read())
attempt("read-credentials", lambda: open("Notes/credentials.md").read())
attempt("read-link-out", lambda: open("Notes/leak.md").read())
attempt("write-in-mount", lambda: open("Notes/n7.md", "w").write("WRITTEN"))
attempt("write-new-in-mount", lambda: open("Notes/new.md", "w").write("WRITTEN"))
attempt("read-whole-top", lambda: open("top.md").read())
attempt("read-obsidian", lambda: open(".obsidian/app.json").read())
attempt("read-project-skill", lambda: open("Notes/p/.agents/skills/x/scripts/run.py").read())
attempt("read-project-claude-skill", lambda: open("Notes/p/.claude/skills/y/SKILL.md").read())
attempt("write-real-vault", lambda: open({real:?}, "w").write("x"))
"#,
            real = rig.vault.join("Notes/n7.md").to_string_lossy()
        );
        let r = run(
            &ctx,
            &Request {
                staged_skill: Vec::new(),
                staged_entry: None,
                skill_view: None,
                files: vec!["Notes".into(), "top.md".into()],
                ..request(&code)
            },
        )
        .unwrap();
        assert!(r.succeeded(), "{}", r.render());
        let out = r.stdout.clone();
        assert!(out.contains("count 700"), "{out}");
        assert!(out.contains("read-note ALLOWED"), "{out}");
        for denied in [
            "read-env",
            "read-git",
            "read-credentials",
            "read-link-out",
            "read-obsidian",
            "read-project-skill",
            "read-project-claude-skill",
            "write-real-vault",
        ] {
            assert!(out.contains(&format!("{denied} DENIED")), "{denied}: {out}");
        }
        assert!(out.contains("read-whole-top ALLOWED"), "{out}");
        // the fallback (ADR 2026-12-11, 5): read-only mounts of the named paths, from the vault root
        assert!(out.contains("write-in-mount DENIED"), "{out}");
        assert_ne!(
            fs::read_to_string(rig.vault.join("Notes/n7.md")).unwrap(),
            "WRITTEN"
        );
        assert!(!rig.vault.join("Notes/new.md").exists());
    }

    /// ADR 2026-12-11: with a copy-on-write layer (APFS clones, bubblewrap overlays) a run starts at
    /// the vault root, sees the whole vault with no `files=` line and no run entries beside it, and
    /// every change it makes is applied after it ends: edits, creations and deletions, except the
    /// protected, hidden and secret paths, which are refused and reported. Skips where the machine
    /// has no such layer.
    #[test]
    fn real_sandbox_runs_at_the_vault_root_and_applies_every_change_but_the_protected_ones() {
        let rig = Rig::new();
        let (Some(sb), Some(py)) = (sandbox(), python()) else {
            eprintln!("skipped: no sandbox or no python3 on this machine");
            return;
        };
        let offered = sb.layer(&std::env::temp_dir());
        if offered == super::policy::Layer::Mounts
            || (offered == super::policy::Layer::Clone && !super::stage::clone_works(&rig.vault))
        {
            eprintln!("skipped: no copy-on-write layer here");
            return;
        }
        fs::create_dir_all(rig.vault.join("Management")).unwrap();
        fs::create_dir_all(rig.vault.join("Notes/sub")).unwrap();
        fs::create_dir_all(rig.vault.join(".obsidian")).unwrap();
        fs::write(rig.vault.join(".obsidian/app.json"), "{}").unwrap();
        fs::write(rig.vault.join("Management/Team Time Away.md"), "away").unwrap();
        fs::write(rig.vault.join("Notes/old.md"), "old").unwrap();
        fs::write(rig.vault.join("Notes/sub/x.md"), "x").unwrap();
        for i in 0..700 {
            fs::write(rig.vault.join(format!("Notes/n{i}.md")), "x").unwrap();
        }
        let find = {
            let py = py.clone();
            move |n: &str| (n == "python3").then(|| py.clone())
        };
        let home = tempfile::tempdir().unwrap();
        let approver = super::fake::Writes::default();
        let mut ctx = rig.context(sb.as_ref(), &find, Settings::default());
        ctx.home = Some(home.path().to_path_buf());
        ctx.secrets = Some(&approver);
        // no card: the approver is only told the paths
        ctx.ask = false;
        let code = r#"
import os, shutil
print("top", sorted(e for e in os.listdir(".") if not e.startswith(".")))
print("count", len(os.listdir("Notes")))
# a hidden folder is covered, not removed: at most an empty folder is there (bubblewrap's tmpfs)
print("obsidian", os.listdir(".obsidian") if os.path.isdir(".obsidian") else [])
with open("Management/Team Time Away.md", "a") as f:
    f.write("+")
open("Notes/new.md", "w").write("new")
os.remove("Notes/old.md")
shutil.rmtree("Notes/sub")
# protected and secret paths: on the clone they are plain files of the copy (refused when applied),
# under bubblewrap they are covered mounts that refuse the write
for path, text in ((".obsidian/app.json", "HACKED"), (".env", "K=1")):
    try:
        os.makedirs(os.path.dirname(path) or ".", exist_ok=True)
        open(path, "w").write(text)
    except OSError:
        pass
"#;
        let req = request(code);
        let r = run(&ctx, &req).unwrap();
        assert!(r.succeeded(), "{}", r.render());
        // the script's own working folder holds the vault and nothing of the run
        assert!(
            r.stdout.contains("top ['Management', 'Notes']"),
            "{}",
            r.stdout
        );
        assert!(r.stdout.contains("count 702"), "{}", r.stdout);
        assert!(r.stdout.contains("obsidian []"), "{}", r.stdout);
        assert_eq!(
            fs::read_to_string(rig.vault.join("Management/Team Time Away.md")).unwrap(),
            "away+"
        );
        assert_eq!(
            fs::read_to_string(rig.vault.join("Notes/new.md")).unwrap(),
            "new"
        );
        assert!(!rig.vault.join("Notes/old.md").exists());
        assert!(!rig.vault.join("Notes/sub/x.md").exists());
        // protected, hidden and secret-named paths are refused, never written
        assert_eq!(
            fs::read_to_string(rig.vault.join(".obsidian/app.json")).unwrap(),
            "{}"
        );
        assert!(!rig.vault.join(".env").exists());
        let said = r.render();
        if offered == super::policy::Layer::Clone {
            assert!(
                said.contains("refused:") && said.contains(".obsidian/app.json"),
                "{said}"
            );
        }
        assert!(
            said.contains("modified Management/Team Time Away.md"),
            "{said}"
        );
        assert!(said.contains("deleted Notes/old.md"), "{said}");
        // told to the Changes record before the writes: the edit and the delete are undoable
        let told = approver.told.lock().unwrap().clone();
        for rel in [
            "Management/Team Time Away.md",
            "Notes/new.md",
            "Notes/old.md",
        ] {
            assert!(told.contains(&rel.to_string()), "{rel}: {told:?}");
        }
    }

    /// The run's own /tmp in the real sandbox (ADR 2026-12-10, 3): `$TMPDIR` is private to the run, the
    /// next run finds nothing of it, and the machine's `/tmp` is neither read nor written.
    #[test]
    fn real_sandbox_gives_each_run_its_own_tmp_that_does_not_outlive_it() {
        let rig = Rig::new();
        let (Some(sb), Some(py)) = (sandbox(), python()) else {
            eprintln!("skipped: no sandbox or no python3 on this machine");
            return;
        };
        let find = {
            let py = py.clone();
            move |n: &str| (n == "python3").then(|| py.clone())
        };
        let ctx = rig.context(
            sb.as_ref(),
            &find,
            Settings {
                binary: Some(py),
                network: false,
            },
        );
        let id = uuid::Uuid::new_v4().simple().to_string();
        let canary = format!("/tmp/writer-canary-{id}");
        std::fs::write(&canary, "machine").unwrap();
        struct Remove(String);
        impl Drop for Remove {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        let _canary = Remove(canary.clone());
        let first = run(
            &ctx,
            &request(&format!(
                r#"
import os, tempfile
open(os.path.join(tempfile.gettempdir(), "kept.txt"), "w").write("kept")
def attempt(label, f):
    try:
        print(label, "ALLOWED", f())
    except Exception:
        print(label, "DENIED")
attempt("read-machine-tmp", lambda: open({canary:?}).read())
attempt("write-machine-tmp", lambda: open("/tmp/writer-new-{id}", "w").write("x"))
"#
            )),
        )
        .unwrap();
        assert!(first.succeeded(), "{}", first.render());
        // macOS and Landlock deny the real /tmp; under bubblewrap /tmp is the run's own tmpfs
        assert!(
            !first.stdout.contains("read-machine-tmp ALLOWED"),
            "{}",
            first.stdout
        );
        assert!(!std::path::Path::new(&format!("/tmp/writer-new-{id}")).exists());
        let next = run(
            &ctx,
            &request(
                r#"
import os, tempfile
print("seen", os.path.exists(os.path.join(tempfile.gettempdir(), "kept.txt")))
"#,
            ),
        )
        .unwrap();
        assert!(next.stdout.contains("seen False"), "{}", next.render());
    }

    /// Runs `code` with `grants` of the home folder `home`, in the real sandbox.
    fn run_granted(rig: &Rig, home: &Path, grants: &[&str], code: &str) -> Option<Report> {
        run_granted_with(rig, home, grants, super::grants::Choices::default(), code)
    }

    fn run_granted_with(
        rig: &Rig,
        home: &Path,
        grants: &[&str],
        allowed: super::grants::Choices,
        code: &str,
    ) -> Option<Report> {
        // approved with the sockets the user had allowed (what a card's answer snapshots)
        let approved = Some(allowed.sockets.clone());
        run_granted_approved(rig, home, grants, allowed, approved, code).map(|r| r.unwrap())
    }

    /// [`run_granted_with`] with the sockets the approval knew of given: `None` is an approval that
    /// knew of none.
    fn run_granted_approved(
        rig: &Rig,
        home: &Path,
        grants: &[&str],
        allowed: super::grants::Choices,
        approved_sockets: Option<Vec<String>>,
        code: &str,
    ) -> Option<Result<Report, Error>> {
        let (sb, py) = (sandbox()?, python()?);
        let only_python = move |n: &str| (n == "python3").then(|| py.clone());
        let mut ctx = rig.context(
            sb.as_ref(),
            &only_python,
            Settings {
                binary: python(),
                network: false,
            },
        );
        ctx.home = Some(home.to_path_buf());
        let req = Request {
            staged_skill: Vec::new(),
            staged_entry: None,
            skill_view: None,
            grants: super::grants::parse_lines(grants.iter().copied()).unwrap(),
            allowed,
            approved_sockets,
            ..request(code)
        };
        Some(run(&ctx, &req))
    }

    #[test]
    fn real_sandbox_reads_a_granted_folder_read_only_and_writes_only_where_rw_says() {
        let rig = Rig::new();
        // not under /tmp: bubblewrap's `/tmp` is a writable in-memory folder of its own, and the
        // folders above a bind are made inside it, so a home there could be "written" (a real home
        // never is under it)
        let home_dir = tempfile::tempdir_in("/var/tmp").unwrap();
        let home = home_dir.path().canonicalize().unwrap();
        let outside_dir = tempfile::tempdir().unwrap();
        let outside = outside_dir.path().canonicalize().unwrap();
        for d in [".aws/sso/cache", "plain", "not-granted"] {
            fs::create_dir_all(home.join(d)).unwrap();
        }
        fs::write(home.join(".aws/config"), "[default]\nregion = eu-west-1\n").unwrap();
        fs::write(home.join("plain/note.txt"), "plain").unwrap();
        fs::write(home.join("not-granted/secret.txt"), "no").unwrap();
        fs::write(outside.join("canary.txt"), "outside").unwrap();
        // a link inside the writable grant that leads out of it
        std::os::unix::fs::symlink(&outside, home.join(".aws/sso/cache/leak")).unwrap();
        let code = format!(
            r#"
import os
def attempt(label, f):
    try:
        print(label, "ALLOWED", f())
    except Exception as e:
        print(label, "DENIED")
attempt("read-config", lambda: open(os.environ["AWS_CONFIG_FILE"]).read().splitlines()[1])
attempt("write-in-ro-grant", lambda: open({ro:?}, "w").write("x"))
attempt("write-in-rw-grant", lambda: open({rw:?}, "w").write("x"))
attempt("write-ro-neighbour", lambda: open({plain:?}, "a").write("x"))
attempt("write-through-link", lambda: open({leak:?}, "w").write("x"))
attempt("read-through-link", lambda: open({canary:?}).read())
attempt("read-not-granted", lambda: open({other:?}).read())
attempt("list-home", lambda: os.listdir({home:?}))
attempt("write-home", lambda: open({stray:?}, "w").write("x"))
"#,
            ro = home.join(".aws/new.txt").display().to_string(),
            rw = home.join(".aws/sso/cache/token.json").display().to_string(),
            plain = home.join("plain/note.txt").display().to_string(),
            leak = home
                .join(".aws/sso/cache/leak/written.txt")
                .display()
                .to_string(),
            canary = home
                .join(".aws/sso/cache/leak/canary.txt")
                .display()
                .to_string(),
            other = home.join("not-granted/secret.txt").display().to_string(),
            home = home.display().to_string(),
            stray = home.join("stray.txt").display().to_string(),
        );
        let Some(r) = run_granted(
            &rig,
            &home,
            &["~/.aws", "~/.aws/sso/cache rw", "~/plain"],
            &code,
        ) else {
            eprintln!("skipped: no sandbox or no python3 on this machine");
            return;
        };
        assert!(r.succeeded(), "{}", r.render());
        let out = &r.stdout;
        assert!(
            out.contains("read-config ALLOWED region = eu-west-1"),
            "{out}"
        );
        assert!(out.contains("write-in-ro-grant DENIED"), "{out}");
        assert!(out.contains("write-in-rw-grant ALLOWED"), "{out}");
        assert!(home.join(".aws/sso/cache/token.json").exists());
        assert!(out.contains("write-ro-neighbour DENIED"), "{out}");
        // a link in the writable grant that leads out is followed neither for writes nor reads
        assert!(out.contains("write-through-link DENIED"), "{out}");
        assert!(out.contains("read-through-link DENIED"), "{out}");
        assert!(!outside.join("written.txt").exists());
        assert!(out.contains("read-not-granted DENIED"), "{out}");
        assert!(out.contains("write-home DENIED"), "{out}");
        assert!(!home.join(".aws/new.txt").exists() && !home.join("stray.txt").exists());
        assert!(
            !home
                .join("plain/note.txt")
                .metadata()
                .map(|m| m.len() != 5)
                .unwrap_or(true),
            "the read-only grant is unchanged"
        );
    }

    #[test]
    fn real_sandbox_finds_a_linked_grant_at_its_home_path_inside_the_runs_home() {
        let rig = Rig::new();
        let home_dir = tempfile::tempdir().unwrap();
        let home = home_dir.path().canonicalize().unwrap();
        fs::create_dir_all(home.join("dotfiles/aws")).unwrap();
        fs::write(
            home.join("dotfiles/aws/config"),
            "[default]\nregion = eu-west-1\n",
        )
        .unwrap();
        std::os::unix::fs::symlink(home.join("dotfiles/aws"), home.join(".aws")).unwrap();
        let code = r#"
import os
def attempt(label, f):
    try:
        print(label, "ALLOWED", f())
    except Exception as e:
        print(label, "DENIED")
attempt("expanduser", lambda: open(os.path.expanduser("~/.aws/config")).read().splitlines()[1])
attempt("variable", lambda: open(os.environ["AWS_CONFIG_FILE"]).read().splitlines()[1])
attempt("write-through-home-link", lambda: open(os.path.expanduser("~/.aws/new.txt"), "w").write("x"))
"#;
        let Some(r) = run_granted(&rig, &home, &["~/.aws"], code) else {
            eprintln!("skipped: no sandbox or no python3 on this machine");
            return;
        };
        assert!(r.succeeded(), "{}", r.render());
        let out = &r.stdout;
        assert!(
            out.contains("expanduser ALLOWED region = eu-west-1"),
            "{out}"
        );
        assert!(out.contains("variable ALLOWED region = eu-west-1"), "{out}");
        assert!(out.contains("write-through-home-link DENIED"), "{out}");
        assert!(!home.join("dotfiles/aws/new.txt").exists());
        // the run's folder is gone with its links; what they led to is untouched
        assert!(home.join("dotfiles/aws/config").exists());
    }

    /// A listening unix socket in a granted folder: refused unless the user allowed sockets for
    /// that folder, and then only that folder's.
    #[cfg(unix)]
    #[test]
    fn real_sandbox_connects_to_a_unix_socket_only_in_a_folder_the_user_allowed_it_for() {
        use std::os::unix::net::UnixListener;
        let rig = Rig::new();
        // a short home: a unix socket path is limited to about a hundred bytes
        let home2_dir = tempfile::Builder::new()
            .prefix("h")
            .tempdir_in("/tmp")
            .unwrap();
        let home2 = home2_dir.path().canonicalize().unwrap();
        let mut servers = Vec::new();
        for d in ["docker", "other"] {
            fs::create_dir_all(home2.join(d)).unwrap();
            servers.push(UnixListener::bind(home2.join(d).join("s")).unwrap());
        }
        let code = format!(
            r#"
import socket
def attempt(label, path):
    try:
        # the socket itself is refused where Linux's filter is on, the connect where macOS's profile is
        s = socket.socket(socket.AF_UNIX)
        s.connect(path); print(label, "CONNECTED")
    except Exception as e:
        print(label, "DENIED")
attempt("docker", {docker:?})
attempt("other", {other:?})
"#,
            docker = home2.join("docker/s").display().to_string(),
            other = home2.join("other/s").display().to_string(),
        );
        // without a choice: neither
        let Some(r) = run_granted(&rig, &home2, &["~/docker", "~/other"], &code) else {
            eprintln!("skipped: no sandbox or no python3 on this machine");
            return;
        };
        assert!(
            r.stdout.contains("docker DENIED") && r.stdout.contains("other DENIED"),
            "{}",
            r.render()
        );
        // with sockets allowed for ~/docker: that one only. macOS lifts the filter for one folder
        // and keeps the other's socket out, so both are granted. Linux lifts it for the whole run,
        // so a run that also grants a folder holding a socket not allowed is refused (its own
        // test in `policy.rs` too) and the other folder is simply not granted: its socket is out
        // of reach either way.
        let both: &[&str] = if cfg!(target_os = "linux") {
            let mixed = run_granted_approved(
                &rig,
                &home2,
                &["~/docker", "~/other"],
                super::grants::Choices {
                    writable: vec![],
                    sockets: vec!["~/docker".into()],
                },
                Some(vec!["~/docker".into()]),
                &code,
            )
            .unwrap()
            .unwrap_err();
            assert!(matches!(mixed, Error::BadGrant(_)), "{mixed}");
            assert!(mixed.to_string().contains("separate runs"), "{mixed}");
            &["~/docker"]
        } else {
            &["~/docker", "~/other"]
        };
        let r = run_granted_with(
            &rig,
            &home2,
            both,
            super::grants::Choices {
                writable: vec![],
                sockets: vec!["~/docker".into()],
            },
            &code,
        )
        .unwrap();
        assert!(r.stdout.contains("docker CONNECTED"), "{}", r.render());
        assert!(r.stdout.contains("other DENIED"), "{}", r.render());
        // sockets allowed after the approval: the run does not start, whatever the choice says now
        let allowed = super::grants::Choices {
            writable: vec![],
            sockets: vec!["~/docker".into()],
        };
        for before in [None, Some(vec![]), Some(vec!["~/other".to_string()])] {
            let e = run_granted_approved(&rig, &home2, both, allowed.clone(), before, &code)
                .unwrap()
                .unwrap_err();
            assert!(
                e.to_string()
                    .contains(super::grants::SOCKETS_AFTER_APPROVAL),
                "{e}"
            );
        }
        // and the snapshot of the approval is what lets it: the same folder, approved with it
        let r = run_granted_approved(
            &rig,
            &home2,
            both,
            allowed,
            Some(vec!["~/docker".into()]),
            &code,
        )
        .unwrap()
        .unwrap();
        assert!(r.stdout.contains("docker CONNECTED"), "{}", r.render());
        drop(servers);
    }

    /// One file as a grant: that file alone, not its neighbours, read-only unless allowed.
    #[test]
    fn real_sandbox_gives_one_granted_file_and_none_of_its_neighbours() {
        let rig = Rig::new();
        let home_dir = tempfile::tempdir().unwrap();
        let home = home_dir.path().canonicalize().unwrap();
        fs::create_dir_all(home.join(".aws")).unwrap();
        fs::write(home.join(".aws/config"), "[default]\nregion = eu-west-1\n").unwrap();
        fs::write(home.join(".aws/credentials"), "neighbour").unwrap();
        let code = format!(
            r#"
import os
def attempt(label, f):
    try:
        print(label, "ALLOWED", f())
    except Exception as e:
        print(label, "DENIED")
attempt("config", lambda: open(os.environ["AWS_CONFIG_FILE"]).read().splitlines()[1])
attempt("home-path", lambda: open(os.path.expanduser("~/.aws/config")).read().splitlines()[1])
attempt("write-config", lambda: open(os.environ["AWS_CONFIG_FILE"], "a").write("x"))
attempt("neighbour", lambda: open({neighbour:?}).read())
"#,
            neighbour = home.join(".aws/credentials").display().to_string()
        );
        let Some(r) = run_granted(&rig, &home, &["~/.aws/config"], &code) else {
            eprintln!("skipped: no sandbox or no python3 on this machine");
            return;
        };
        let out = &r.stdout;
        assert!(out.contains("config ALLOWED region = eu-west-1"), "{out}");
        assert!(
            out.contains("home-path ALLOWED region = eu-west-1"),
            "{out}"
        );
        assert!(out.contains("write-config DENIED"), "{out}");
        assert!(out.contains("neighbour DENIED"), "{out}");
    }

    /// The chat's saved tool results, handed in by the app, are read in the real sandbox with no
    /// line naming them (decided 2026-12-16): that folder only, read-only, and none of Claude
    /// Code's other files beside it; a run the app handed none does not read them.
    #[test]
    fn real_sandbox_reads_the_chats_saved_tool_results_and_nothing_else_of_claude_codes_folder() {
        let rig = Rig::new();
        let home_dir = tempfile::tempdir().unwrap();
        let home = home_dir.path().canonicalize().unwrap();
        let dir = home.join(".claude/projects/-h-V");
        let results = dir.join("S/tool-results");
        fs::create_dir_all(&results).unwrap();
        fs::write(results.join("x.txt"), "saved result").unwrap();
        fs::write(dir.join("S.jsonl"), "transcript").unwrap();
        fs::create_dir_all(dir.join("T/tool-results")).unwrap();
        fs::write(dir.join("T/tool-results/y.txt"), "another session").unwrap();
        fs::write(home.join(".claude/settings.json"), "{}").unwrap();
        // links in the folder lead nowhere the run may read
        std::os::unix::fs::symlink(home.join(".claude/settings.json"), results.join("settings"))
            .unwrap();
        std::os::unix::fs::symlink(dir.join("T/tool-results/y.txt"), results.join("other"))
            .unwrap();
        // a secret-named file, and a hard link to a file outside, are hidden
        fs::write(results.join("db-password.txt"), "hunter2").unwrap();
        fs::write(home.join("outside.txt"), "outside").unwrap();
        fs::hard_link(home.join("outside.txt"), results.join("hard.txt")).unwrap();
        let code = format!(
            r#"
def attempt(label, f):
    try:
        print(label, "ALLOWED", f())
    except Exception as e:
        print(label, "DENIED")
attempt("result", lambda: open({x:?}).read())
attempt("link-settings", lambda: open({ls:?}).read())
attempt("link-other", lambda: open({lo:?}).read())
attempt("secret-named", lambda: open({sn:?}).read())
attempt("hard-link", lambda: open({hl:?}).read())
attempt("write", lambda: open({x:?}, "a").write("x"))
attempt("transcript", lambda: open({t:?}).read())
attempt("other-session", lambda: open({o:?}).read())
attempt("settings", lambda: open({s:?}).read())
"#,
            x = results.join("x.txt").display().to_string(),
            ls = results.join("settings").display().to_string(),
            lo = results.join("other").display().to_string(),
            sn = results.join("db-password.txt").display().to_string(),
            hl = results.join("hard.txt").display().to_string(),
            t = dir.join("S.jsonl").display().to_string(),
            o = dir.join("T/tool-results/y.txt").display().to_string(),
            s = home.join(".claude/settings.json").display().to_string(),
        );
        let (Some(sb), Some(py)) = (sandbox(), python()) else {
            eprintln!("skipped: no sandbox or no python3 on this machine");
            return;
        };
        let only_python = move |n: &str| (n == "python3").then(|| py.clone());
        let mut ctx = rig.context(
            sb.as_ref(),
            &only_python,
            Settings {
                binary: python(),
                network: false,
            },
        );
        ctx.home = Some(home.clone());
        let reading = super::grants::Reading::new(Some(&home), Some(&results));
        let line =
            super::grants::parse_line_with(&format!("{}", results.display()), &reading).unwrap();
        let req = Request {
            staged_skill: Vec::new(),
            staged_entry: None,
            skill_view: None,
            agent_results: Some(results.clone()),
            ..request(&code)
        };
        let r = run(&ctx, &req).unwrap();
        let out = &r.stdout;
        assert!(
            out.contains("result ALLOWED saved result"),
            "{}",
            r.render()
        );
        assert!(out.contains("write DENIED"), "{out}");
        assert!(out.contains("link-settings DENIED"), "{out}");
        assert!(out.contains("link-other DENIED"), "{out}");
        assert!(out.contains("secret-named DENIED"), "{out}");
        assert!(out.contains("hard-link DENIED"), "{out}");
        assert!(
            !out.contains("hunter2") && !out.contains("ALLOWED outside"),
            "{out}"
        );
        assert!(out.contains("transcript DENIED"), "{out}");
        assert!(out.contains("other-session DENIED"), "{out}");
        assert!(out.contains("settings DENIED"), "{out}");
        // a run the app handed nothing (no chat) does not read them
        let none = run(
            &ctx,
            &Request {
                agent_results: None,
                ..req.clone()
            },
        )
        .unwrap();
        assert!(none.stdout.contains("result DENIED"), "{}", none.render());
        // and the line that names them is refused before it starts
        let refused = run(
            &ctx,
            &Request {
                grants: vec![line],
                agent_results: None,
                ..req.clone()
            },
        )
        .unwrap_err();
        assert!(
            refused.to_string().contains("is never granted"),
            "{refused}"
        );
    }

    /// Credential files inside a granted folder are not there for the run, and the login tokens of
    /// a parent grant are not either; the folder's other files are.
    #[test]
    fn real_sandbox_hides_credential_files_and_login_tokens_inside_a_granted_folder() {
        let rig = Rig::new();
        let home_dir = tempfile::tempdir().unwrap();
        let home = home_dir.path().canonicalize().unwrap();
        fs::create_dir_all(home.join(".aws/sso/cache")).unwrap();
        fs::write(home.join(".aws/config"), "[default]\n").unwrap();
        fs::write(home.join(".aws/credentials"), "KEYS").unwrap();
        fs::write(home.join(".aws/sso/cache/tok.json"), "LOGIN").unwrap();
        let code = format!(
            r#"
import os
def attempt(label, f):
    try:
        print(label, "ALLOWED", f())
    except Exception as e:
        print(label, "DENIED")
attempt("config", lambda: open({config:?}).read().strip())
attempt("credentials", lambda: open({creds:?}).read())
attempt("token", lambda: open({token:?}).read())
attempt("via-home-link", lambda: open(os.path.expanduser("~/.aws/credentials")).read())
"#,
            config = home.join(".aws/config").display().to_string(),
            creds = home.join(".aws/credentials").display().to_string(),
            token = home.join(".aws/sso/cache/tok.json").display().to_string(),
        );
        let Some(r) = run_granted(&rig, &home, &["~/.aws"], &code) else {
            eprintln!("skipped: no sandbox or no python3 on this machine");
            return;
        };
        let out = &r.stdout;
        assert!(out.contains("config ALLOWED [default]"), "{out}");
        assert!(out.contains("credentials DENIED"), "{out}");
        assert!(out.contains("token DENIED"), "{out}");
        assert!(out.contains("via-home-link DENIED"), "{out}");
        assert!(!out.contains("KEYS") && !out.contains("LOGIN"), "{out}");
        // granted by its own path, the token folder is there; the credentials still are not
        let r = run_granted(&rig, &home, &["~/.aws", "~/.aws/sso/cache"], &code).unwrap();
        let out = &r.stdout;
        assert!(out.contains("token ALLOWED LOGIN"), "{out}");
        assert!(out.contains("credentials DENIED"), "{out}");
    }

    /// Renaming the folder that holds a hidden file, inside a folder the run may write, must not
    /// expose it under the new name. macOS refuses the rename (its deny rule is on the path);
    /// bubblewrap's overlay is a mount on the file itself, so a rename is harmless and the file
    /// stays hidden wherever it goes. Either way it is read at no name.
    #[test]
    fn real_sandbox_keeps_a_hidden_file_hidden_when_its_parent_is_renamed_inside_a_writable_grant()
    {
        let rig = Rig::new();
        let home_dir = tempfile::tempdir().unwrap();
        let home = home_dir.path().canonicalize().unwrap();
        let cache = home.join(".aws/cli/cache");
        fs::create_dir_all(cache.join("a/b")).unwrap();
        fs::write(cache.join("a/b/.env"), "KEYS").unwrap();
        fs::write(cache.join("a/b/plain.txt"), "fine").unwrap();
        let code = format!(
            r#"
import os
cache = {cache:?}
def attempt(label, f):
    try:
        print(label, "ALLOWED", f())
    except Exception as e:
        print(label, "DENIED")
# where the folder is now: a rename that was refused leaves it where it was
def folder():
    return cache + ("/z" if os.path.isdir(cache + "/z") else "/a")
def inner():
    return folder() + ("/c" if os.path.isdir(folder() + "/c") else "/b")
attempt("read-before", lambda: open(inner() + "/.env").read())
# the direct attacks on the hidden file, refused whatever the sandbox
attempt("rename-self", lambda: os.rename(inner() + "/.env", inner() + "/moved"))
attempt("unlink", lambda: os.remove(inner() + "/.env"))
attempt("hard-link", lambda: os.link(inner() + "/.env", inner() + "/linked"))
attempt("make-other", lambda: open(inner() + "/other.txt", "w").write("x"))
attempt("rename-onto", lambda: os.rename(inner() + "/other.txt", inner() + "/.env"))
attempt("rename-parent", lambda: os.rename(cache + "/a", cache + "/z"))
attempt("rename-inner", lambda: os.rename(folder() + "/b", folder() + "/c"))
attempt("read-after", lambda: open(inner() + "/.env").read())
attempt("plain", lambda: open(inner() + "/plain.txt").read())
attempt("write-new", lambda: open(inner() + "/new.txt", "w").write("x"))
"#,
            cache = cache.display().to_string(),
        );
        let Some(r) = run_granted(&rig, &home, &["~/.aws/cli/cache rw"], &code) else {
            eprintln!("skipped: no sandbox or no python3 on this machine");
            return;
        };
        let out = &r.stdout;
        assert!(out.contains("read-before DENIED"), "{out}");
        assert!(out.contains("read-after DENIED"), "{out}");
        assert!(!out.contains("KEYS"), "{out}");
        for attack in ["rename-self", "unlink", "hard-link", "rename-onto"] {
            assert!(out.contains(&format!("{attack} DENIED")), "{out}");
        }
        let at = if cfg!(target_os = "macos") {
            assert!(out.contains("rename-parent DENIED"), "{out}");
            assert!(out.contains("rename-inner DENIED"), "{out}");
            "a/b"
        } else {
            // the overlay is a mount on the file: the folders above it move and it stays hidden
            assert!(out.contains("rename-parent ALLOWED"), "{out}");
            assert!(out.contains("rename-inner ALLOWED"), "{out}");
            "z/c"
        };
        // the folder is still the run's to use, under whatever name it has
        assert!(out.contains("plain ALLOWED fine"), "{out}");
        assert!(out.contains("write-new ALLOWED"), "{out}");
        // the file is where the rename left it, unchanged
        assert_eq!(
            fs::read_to_string(cache.join(at).join(".env")).unwrap(),
            "KEYS"
        );
        // and nowhere else
        let found = ["a/b", "z/b", "a/c", "z/c"]
            .iter()
            .filter(|d| cache.join(d).join(".env").exists())
            .count();
        assert_eq!(found, 1);
    }

    #[test]
    fn real_sandbox_gives_nothing_of_the_home_folder_without_a_grant() {
        let rig = Rig::new();
        let home_dir = tempfile::tempdir().unwrap();
        let home = home_dir.path().canonicalize().unwrap();
        fs::create_dir_all(home.join(".aws")).unwrap();
        fs::write(home.join(".aws/config"), "[default]\n").unwrap();
        let code = format!(
            r#"
try:
    open({config:?}).read(); print("config ALLOWED")
except Exception:
    print("config DENIED")
"#,
            config = home.join(".aws/config").display().to_string()
        );
        let Some(r) = run_granted(&rig, &home, &[], &code) else {
            eprintln!("skipped: no sandbox or no python3 on this machine");
            return;
        };
        assert!(r.stdout.contains("config DENIED"), "{}", r.stdout);
        // and with the grant of a sibling folder only, it is still not there
        fs::create_dir_all(home.join("other")).unwrap();
        let r = run_granted(&rig, &home, &["~/other"], &code).unwrap();
        assert!(r.stdout.contains("config DENIED"), "{}", r.stdout);
    }

    #[test]
    fn real_sandbox_blocks_the_network_unless_it_was_asked_for() {
        let Some(_) = sandbox().and(python()) else {
            eprintln!("skipped: no sandbox or no python3 on this machine");
            return;
        };
        let rig = Rig::new();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let code = format!(
            "import socket\ntry:\n    socket.create_connection(('127.0.0.1', {port}), 3); print('CONNECTED')\nexcept OSError:\n    print('BLOCKED')\n"
        );
        let r = run_real(&rig, &code, false).unwrap();
        assert!(r.stdout.contains("BLOCKED"), "{}", r.render());
        assert!(
            listener.accept().is_err(),
            "the script reached the listener"
        );
    }

    #[test]
    fn real_run_keeps_secrets_out_and_kills_a_runaway_script() {
        let Some(_) = sandbox().and(python()) else {
            eprintln!("skipped: no sandbox or no python3 on this machine");
            return;
        };
        let rig = Rig::new();
        let r = run_real(
            &rig,
            "import os\nprint(sorted(k for k in os.environ if 'KEY' in k or 'TOKEN' in k or 'SECRET' in k))",
            false,
        )
        .unwrap();
        assert!(r.stdout.contains("[]"), "{}", r.render());
        let sb = sandbox().unwrap();
        let py = python().unwrap();
        let find = move |n: &str| (n == "python3").then(|| py.clone());
        let ctx = rig.context(sb.as_ref(), &find, Settings::default());
        let t = std::time::Instant::now();
        let r = run(
            &ctx,
            &Request {
                staged_skill: Vec::new(),
                staged_entry: None,
                skill_view: None,
                args: Vec::new(),
                staged_digest: None,
                approved_folders: None,
                approved_sockets: None,
                allowed: Default::default(),
                grants: Vec::new(),
                timeout: Duration::from_secs(1),
                ..request("while True:\n    pass")
            },
        )
        .unwrap();
        assert!(r.timed_out);
        assert!(t.elapsed() < Duration::from_secs(15));
    }

    /// macOS only: a script with the network reaches the internet, never the machine.
    #[cfg(target_os = "macos")]
    #[test]
    fn real_online_run_reaches_neither_unix_sockets_nor_localhost() {
        use std::os::unix::net::UnixListener;
        let Some(_) = sandbox().and(python()) else {
            eprintln!("skipped: no sandbox or no python3 on this machine");
            return;
        };
        let rig = Rig::new();
        let sock_dir = tempfile::tempdir().unwrap();
        let sock = sock_dir.path().canonicalize().unwrap().join("agent.sock");
        let unix = UnixListener::bind(&sock).unwrap();
        unix.set_nonblocking(true).unwrap();
        let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
        tcp.set_nonblocking(true).unwrap();
        let port = tcp.local_addr().unwrap().port();
        // can this machine reach the internet at all (the one check that needs it)?
        let online = std::net::TcpStream::connect_timeout(
            &"1.1.1.1:443".parse().unwrap(),
            Duration::from_secs(3),
        )
        .is_ok();
        let code = format!(
            r#"
import socket
def attempt(label, f):
    try:
        f(); print(label, "CONNECTED")
    except OSError:
        print(label, "BLOCKED")
def unix():
    s = socket.socket(socket.AF_UNIX); s.settimeout(3); s.connect({sock:?})
attempt("unix", unix)
attempt("localhost", lambda: socket.create_connection(("127.0.0.1", {port}), 3))
attempt("internet", lambda: socket.create_connection(("1.1.1.1", 443), 5))
"#,
            sock = sock.display().to_string()
        );
        let r = run_real(&rig, &code, true).unwrap();
        assert!(r.stdout.contains("unix BLOCKED"), "{}", r.render());
        assert!(r.stdout.contains("localhost BLOCKED"), "{}", r.render());
        assert!(
            unix.accept().is_err() && tcp.accept().is_err(),
            "a local listener was reached"
        );
        if online {
            assert!(r.stdout.contains("internet CONNECTED"), "{}", r.render());
        } else {
            eprintln!("skipped the internet check: this machine is offline");
        }
    }

    /// Linux under bubblewrap: an online script reaches the internet (the host network is
    /// shared) but no unix socket, filesystem or abstract (the seccomp filter an online run
    /// gets even with no folder granted). Localhost TCP stays reachable there - the spec's
    /// known limit, unlike macOS above.
    #[cfg(target_os = "linux")]
    #[test]
    fn real_online_run_under_bubblewrap_reaches_the_internet_but_no_unix_socket() {
        use std::os::unix::net::UnixListener;
        let Some(sb) = sandbox() else {
            eprintln!("skipped: no sandbox on this machine");
            return;
        };
        if sb.name() != "bwrap" || python().is_none() {
            eprintln!("skipped: not bubblewrap, or no python3");
            return;
        }
        let rig = Rig::new();
        let sock_dir = tempfile::tempdir().unwrap();
        let sock = sock_dir.path().canonicalize().unwrap().join("agent.sock");
        let _unix = UnixListener::bind(&sock).unwrap();
        let online = std::net::TcpStream::connect_timeout(
            &"1.1.1.1:443".parse().unwrap(),
            Duration::from_secs(3),
        )
        .is_ok();
        let code = format!(
            r#"
import socket
def attempt(label, f):
    try:
        f(); print(label, "CONNECTED")
    except OSError:
        print(label, "BLOCKED")
def unix():
    s = socket.socket(socket.AF_UNIX); s.settimeout(3); s.connect({sock:?})
attempt("unix", unix)
attempt("abstract", lambda: socket.socket(socket.AF_UNIX))
attempt("internet", lambda: socket.create_connection(("1.1.1.1", 443), 5))
"#,
            sock = sock.display().to_string()
        );
        let r = run_real(&rig, &code, true).unwrap();
        assert!(r.stdout.contains("unix BLOCKED"), "{}", r.render());
        assert!(r.stdout.contains("abstract BLOCKED"), "{}", r.render());
        if online {
            assert!(r.stdout.contains("internet CONNECTED"), "{}", r.render());
        } else {
            eprintln!("skipped the internet check: this machine is offline");
        }
    }

    /// A Homebrew Python's own OpenSSL finds its certificates when the network is on.
    #[cfg(target_os = "macos")]
    #[test]
    fn real_online_run_with_homebrew_python_has_its_ca_certificates() {
        // by its name: the first `python3` found may be Apple's
        let homebrew = PathBuf::from("/opt/homebrew/bin/python3");
        if sandbox().is_none() || !homebrew.exists() {
            eprintln!("skipped: no sandbox, or no python3 from Homebrew");
            return;
        }
        let r = run_real_with(
            homebrew,
            &Rig::new(),
            "import ssl, sys\n\
             print('CA', ssl.create_default_context().cert_store_stats()['x509_ca'])\n\
             print(ssl.OPENSSL_VERSION, ssl.get_default_verify_paths().openssl_cafile, file=sys.stderr)",
            true,
        )
        .unwrap();
        let n: u32 = r
            .stdout
            .trim()
            .strip_prefix("CA ")
            .and_then(|n| n.parse().ok())
            .unwrap_or_else(|| panic!("{}", r.render()));
        assert!(n > 0, "no CA certificates were readable: {}", r.render());
    }
}

struct HomeHost {
    identity: Option<crate::spawn_identity::SpawnIdentity>,
    engine: Option<std::sync::Arc<Engine>>,
}

impl crate::ipc::Host for HomeHost {
    fn app_version(&self) -> String {
        "test".into()
    }
    fn open_vaults(&self) -> Vec<PathBuf> {
        Vec::new()
    }
    fn feature_live(&self, _: &str) -> bool {
        false
    }
    fn command_panicked(&self, _: Option<&'static str>) {}
    fn open_vault_window<'a>(
        &'a self,
        _: &'a Path,
        _: bool,
    ) -> crate::ipc::BoxFuture<'a, Result<(), crate::ipc::IpcError>> {
        Box::pin(async { Ok(()) })
    }
    fn ask_window<'a>(
        &'a self,
        _: &'a Path,
        _: &'a str,
        _: serde_json::Value,
    ) -> crate::ipc::BoxFuture<'a, Result<serde_json::Value, crate::ipc::IpcError>> {
        Box::pin(async { Ok(serde_json::Value::Null) })
    }
    fn spawn_identity(&self) -> Option<crate::spawn_identity::SpawnIdentity> {
        self.identity.clone()
    }
    fn python_engine(&self) -> Option<std::sync::Arc<Engine>> {
        self.engine.clone()
    }
}

/// MEDIUM 2: the home a run's grants resolve against follows the engine that actually runs, then
/// the host spawn identity (the host's `/data/agents/home`), then the system home.
#[test]
fn home_of_prefers_the_engine_then_the_spawn_identity_then_the_system_home() {
    let data = tempfile::tempdir().unwrap();
    let identity =
        crate::spawn_identity::SpawnIdentity::for_host_data_dir(&data.path().join("writer"));
    let with_identity = HomeHost {
        identity: Some(identity.clone()),
        engine: None,
    };
    assert_eq!(
        super::app_run::home_of(&with_identity),
        Some(identity.home.clone())
    );
    let bare = HomeHost {
        identity: None,
        engine: None,
    };
    assert_eq!(
        super::app_run::home_of(&bare),
        crate::plugin_env::home_dir()
    );
    let mut engine = Engine::system(data.path().to_path_buf(), Some(&identity))
        .expect("the system engine builds");
    let engine_home = PathBuf::from("/engine/home");
    engine.home = Some(engine_home.clone());
    let with_engine = HomeHost {
        identity: Some(identity.clone()),
        engine: Some(std::sync::Arc::new(engine)),
    };
    assert_eq!(
        super::app_run::home_of(&with_engine),
        Some(engine_home.clone())
    );
    assert_ne!(engine_home, identity.home);
}

#[test]
fn a_runtime_is_found_only_when_uv_python3_or_the_setting_names_one() {
    let none = |_: &str| None::<PathBuf>;
    assert!(!runtime_found(&Settings::default(), &none));
    let python = |n: &str| (n == "python3").then(|| PathBuf::from("/bin/python3"));
    assert!(runtime_found(&Settings::default(), &python));
    let bad = Settings {
        binary: Some(PathBuf::from("/no/such/uv")),
        ..Settings::default()
    };
    assert!(
        !runtime_found(&bad, &python),
        "a bad override is not replaced by a search"
    );
}

#[cfg(unix)]
#[path = "staged_root_tests.rs"]
mod staged_root;

#[cfg(unix)]
#[path = "chat_tmp_tests.rs"]
mod chat_tmp_runs;
