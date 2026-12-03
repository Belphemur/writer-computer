//! The runner against a fake sandbox and fake interpreters (no network, nothing real needed), and
//! the real sandbox against a real `python3` where this machine has both (skipped otherwise).

use super::*;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Runs the program as it is and remembers every policy it was asked to enforce.
#[derive(Default)]
struct Recording {
    policies: Mutex<Vec<Policy>>,
}

impl Sandbox for Recording {
    fn name(&self) -> &'static str {
        "recording"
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
        })
    }
}

#[cfg(unix)]
fn executable(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let p = dir.join(name);
    fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    p
}

/// A "python" that runs its last argument (the script) with `sh`.
#[cfg(unix)]
fn fake_python(dir: &Path) -> PathBuf {
    fs::create_dir_all(dir.join("bin")).unwrap();
    executable(
        &dir.join("bin"),
        "python3",
        "for a; do last=$a; done\nexec /bin/sh \"$last\"",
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
        }
    }
}

fn request(code: &str) -> Request {
    Request {
        code: code.into(),
        dependencies: String::new(),
        files: vec![],
        args: Vec::new(),
        staged_digest: None,
        timeout: Duration::from_secs(20),
        secrets: vec![],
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

    #[test]
    fn a_run_approved_on_its_files_digest_refuses_other_bytes_before_it_executes() {
        let rig = Rig::new();
        let (sb, find) = (Recording::default(), python_only(&rig));
        let ctx = rig.context(&sb, &find, Settings::default());
        fs::write(rig.vault.join("a.txt"), "approved").unwrap();
        let files = vec!["a.txt".to_string()];
        let digest = inputs_digest(&rig.data, &rig.vault, &files, &Limits::default()).unwrap();
        let req = |d: &str| Request {
            files: files.clone(),
            staged_digest: Some(d.to_string()),
            ..request("cat vault/a.txt")
        };
        assert!(run(&ctx, &req(&digest))
            .unwrap()
            .stdout
            .contains("approved"));
        fs::write(rig.vault.join("a.txt"), "changed").unwrap();
        let err = run(&ctx, &req(&digest)).unwrap_err().to_string();
        assert!(err.contains("changed after they were approved"), "{err}");
        // nothing ran: the sandbox was never asked to wrap a program for the refused run
        assert_eq!(sb.policies.lock().unwrap().len(), 1);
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
            assert_eq!(policy.writes, std::slice::from_ref(&policy.cwd));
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
    /// different call.
    #[test]
    fn the_approver_sees_the_staged_files_and_the_digest_follows_their_contents() {
        let rig = Rig::new();
        fs::write(rig.vault.join("a.csv"), "1,2\n").unwrap();
        let (sb, find) = (Recording::default(), python_only(&rig));
        let approver = Approves::default();
        let mut ctx = rig.context(&sb, &find, Settings::default());
        ctx.secrets = Some(&approver);
        let req = Request {
            files: vec!["a.csv".into()],
            ..with_secret(":")
        };
        run(&ctx, &req).unwrap();
        run(&ctx, &req).unwrap();
        fs::write(rig.vault.join("a.csv"), "1,3\n").unwrap();
        run(&ctx, &req).unwrap();
        let seen = approver.seen.lock().unwrap();
        assert_eq!(seen[0], seen[1], "the same call hashes the same");
        assert_ne!(seen[1].0, seen[2].0, "a changed file is a different call");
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

    #[test]
    fn listed_vault_files_appear_read_only_under_vault_and_nothing_else_does() {
        let rig = Rig::new();
        fs::write(rig.vault.join("a.csv"), "1,2\n").unwrap();
        fs::write(rig.vault.join("other.md"), "no").unwrap();
        let (sb, find) = (Recording::default(), python_only(&rig));
        let ctx = rig.context(&sb, &find, Settings::default());
        let req = Request {
            files: vec!["a.csv".into()],
            ..request("cat vault/a.csv; ls vault")
        };
        let r = run(&ctx, &req).unwrap();
        assert_eq!(r.stdout, "1,2\na.csv\n");
        let bad = Request {
            files: vec!["../x".into()],
            ..request(":")
        };
        assert!(matches!(run(&ctx, &bad), Err(Error::BadFile(_))));
        // the run's folder is gone afterwards
        let left = fs::read_dir(rig.data.join("python/runs")).unwrap().count();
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
                args: Vec::new(),
                staged_digest: None,
                timeout: Duration::from_secs(1),
                ..request(&code)
            },
        )
        .unwrap();
        assert!(r.timed_out && !r.succeeded());
        assert!(r.render().starts_with("timed out after 1 s"));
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
            dependencies: "numpy".into(),
            ..request("print(1)")
        };
        assert!(matches!(run(&ctx, &with_deps), Err(Error::NeedsUv)));
        let inline = request("# /// script\n# dependencies = [\"numpy\"]\n# ///\n");
        assert!(matches!(run(&ctx, &inline), Err(Error::NeedsUv)));
        let bad = Request {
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
            .filter(|p| p.reads == Reads::Everything)
            .collect();
        assert_eq!(install.len(), 2);
        assert!(install.iter().all(|p| p.network));
        let run_policy = policies.last().unwrap();
        assert!(!run_policy.network && matches!(run_policy.reads, Reads::Only(_)));
        // the same requirement set, in another order: no second install
        let again = run(
            &ctx,
            &Request {
                dependencies: "requests\nnumpy>=1.26".into(),
                ..request("echo again")
            },
        )
        .unwrap();
        assert!(again.installed.is_none());
        assert_eq!(fs::read_to_string(&log).unwrap(), calls);
        // another set builds its own
        let other = Request {
            dependencies: "rich".into(),
            ..request(":")
        };
        assert!(run(&ctx, &other).unwrap().installed.is_some());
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
        assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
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
            dependencies: dep.into(),
            ..request(":")
        };
        let envs = rig.data.join("python/envs");
        let key = |dep: &str| envs.join(super::envs::key(&[dep.to_string()]));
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

    fn sandbox() -> Option<Box<dyn Sandbox>> {
        host(crate::platform::Os::current(), &find).ok()
    }

    fn python() -> Option<PathBuf> {
        find("python3")
    }

    fn run_real(rig: &Rig, code: &str, network: bool) -> Option<Report> {
        let (sb, py) = (sandbox()?, python()?);
        let only_python = move |n: &str| (n == "python3").then(|| py.clone());
        let ctx = rig.context(
            sb.as_ref(),
            &only_python,
            Settings {
                binary: python(),
                network,
            },
        );
        Some(run(&ctx, &request(code)).unwrap())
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
                args: Vec::new(),
                staged_digest: None,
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

    /// A Homebrew Python's own OpenSSL finds its certificates when the network is on.
    #[cfg(target_os = "macos")]
    #[test]
    fn real_online_run_with_homebrew_python_has_its_ca_certificates() {
        let homebrew = python()
            .and_then(|p| p.canonicalize().ok())
            .is_some_and(|p| p.starts_with("/opt/homebrew"));
        if sandbox().is_none() || !homebrew {
            eprintln!("skipped: no sandbox, or python3 is not from Homebrew");
            return;
        }
        let r = run_real(
            &Rig::new(),
            "import ssl; print('CA', ssl.create_default_context().cert_store_stats()['x509_ca'])",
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
