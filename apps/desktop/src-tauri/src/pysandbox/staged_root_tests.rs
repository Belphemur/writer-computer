//! A run whose root is a staged tree in place of the vault (`Request::staged_root`, ADR 2026-12-16:
//! `skill_update`'s `code`): `run_python`'s own run, the vault never laid out, nothing granted,
//! and what the script left read back through no link. Fake interpreter first, then the real
//! sandbox where this machine has one (skipped otherwise, as the parent's `real::` tests).

use super::*;

fn skill_tree() -> Vec<(String, Vec<u8>)> {
    [
        ("SKILL.md", "---\nname: s\ndescription: d\n---\nBody\n"),
        ("scripts/run.py", "print(1)\n"),
        ("references/a.md", "A\n"),
    ]
    .iter()
    .map(|(r, t)| (r.to_string(), t.as_bytes().to_vec()))
    .collect()
}

fn staged(code: &str) -> Request {
    Request::on_staged_root(
        code.into(),
        skill_tree(),
        crate::skills_store::SCRIPT_READ_BACK,
        Duration::from_secs(20),
    )
}

fn python_only(rig: &Rig) -> impl Fn(&str) -> Option<PathBuf> {
    let py = fake_python(rig.tools.path());
    move |n| (n == "python3").then(|| py.clone())
}

/// A note of the vault the run must never see.
fn with_a_note(rig: &Rig) -> PathBuf {
    let note = rig.vault.join("Private.md");
    fs::write(&note, "VAULT-NOTE").unwrap();
    note
}

#[test]
fn the_script_starts_in_its_copy_and_its_changes_come_back_with_the_deletions() {
    let rig = Rig::new();
    with_a_note(&rig);
    let (sb, find) = (Recording::default(), python_only(&rig));
    let ctx = rig.context(&sb, &find, Settings::default());
    let r = run(
        &ctx,
        &staged(
            "ls -A | tr '\\n' ' '; echo\nprintf 'new body\\n' > SKILL.md\nmkdir -p references\necho N > references/n.md\nrm scripts/run.py",
        ),
    )
    .unwrap();
    assert!(r.succeeded(), "{}", r.render());
    // the copy and nothing of the vault
    let mut seen: Vec<&str> = r
        .stdout
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .collect();
    seen.sort_unstable();
    assert_eq!(seen, ["SKILL.md", "references", "scripts"]);
    let root = r.root.expect("the root's changes");
    let changed: Vec<&str> = root.changed.iter().map(|(p, _)| p.as_str()).collect();
    assert_eq!(changed, ["SKILL.md", "references/n.md"]);
    assert_eq!(root.changed[0].1, b"new body\n");
    assert_eq!(root.deleted, ["scripts/run.py"]);
    assert!(root.refused.is_empty(), "{:?}", root.refused);
    // nothing is written back to any vault
    assert!(r.writes.is_none());
    assert_eq!(
        fs::read_to_string(rig.vault.join("Private.md")).unwrap(),
        "VAULT-NOTE"
    );
}

#[test]
fn the_policy_grants_nothing_and_reads_only_the_interpreter() {
    let rig = Rig::new();
    let (sb, find) = (Recording::default(), python_only(&rig));
    let ctx = rig.context(&sb, &find, Settings::default());
    run(&ctx, &staged("true")).unwrap();
    let policies = sb.policies.lock().unwrap();
    let p = policies.last().unwrap();
    assert!(!p.network && p.grants.is_empty() && p.overlays.is_empty());
    assert_eq!(
        p.writes.len(),
        1,
        "the run's own folder only: {:?}",
        p.writes
    );
    assert!(p.cwd.ends_with("vault"), "{:?}", p.cwd);
    assert!(p.cwd.starts_with(&p.writes[0]));
    let Reads::Only(roots) = &p.reads else {
        panic!("a script never reads everything")
    };
    for r in roots {
        assert!(
            !r.starts_with(&rig.vault) && !rig.vault.starts_with(r),
            "{r:?}"
        );
    }
}

/// On a sandbox that offers the clone, the vault is still never cloned into the run.
#[test]
fn a_layer_the_sandbox_offers_is_never_made_of_the_vault() {
    let rig = Rig::new();
    with_a_note(&rig);
    let find = python_only(&rig);
    let ctx = rig.context(&Layered, &find, Settings::default());
    let r = run(&ctx, &staged("cat Private.md 2>/dev/null || echo NO-NOTE")).unwrap();
    assert!(r.stdout.contains("NO-NOTE"), "{}", r.render());
    assert!(r.notes.is_empty(), "{:?}", r.notes);
}

#[test]
fn links_special_files_and_hard_links_are_refused_never_followed() {
    let rig = Rig::new();
    let note = with_a_note(&rig);
    let (sb, find) = (Recording::default(), python_only(&rig));
    let ctx = rig.context(&sb, &find, Settings::default());
    let r = run(
        &ctx,
        &staged(&format!(
            "ln -s {note} references/link.md\nmkfifo references/pipe\nln references/a.md references/hard.md\nrm SKILL.md; ln -s {note} SKILL.md",
            note = note.display()
        )),
    )
    .unwrap();
    let root = r.root.expect("read back");
    let refused: Vec<&str> = root.refused.iter().map(|(p, _)| p.as_str()).collect();
    for p in [
        "references/link.md",
        "references/pipe",
        "references/hard.md",
        "SKILL.md",
    ] {
        assert!(refused.contains(&p), "{p}: {:?}", root.refused);
    }
    // nothing of the note came back
    assert!(root.changed.iter().all(|(_, b)| b != b"VAULT-NOTE"));
}

#[test]
fn a_run_that_times_out_or_fails_brings_nothing_back() {
    let rig = Rig::new();
    let (sb, find) = (Recording::default(), python_only(&rig));
    let ctx = rig.context(&sb, &find, Settings::default());
    let slow = Request {
        timeout: Duration::from_secs(1),
        ..staged("echo x > SKILL.md; sleep 30")
    };
    let r = run(&ctx, &slow).unwrap();
    assert!(r.timed_out && r.root.is_none());
    // a failing script still comes back as a report (the caller ends with it, no card), and what
    // it changed before failing is not read back: a non-zero exit has no result
    let r = run(&ctx, &staged("echo x > SKILL.md; echo boom >&2; exit 2")).unwrap();
    assert_eq!(r.exit, Some(2));
    assert!(r.render().contains("boom"));
    assert!(r.root.is_none(), "{:?}", r.root);
}

/// A staged root runs on python itself, never through uv, whose environment step (even for no
/// packages) takes time the caller's budget does not hold; with no python there is no such run.
#[test]
fn a_staged_root_runs_on_python_never_through_uv() {
    let rig = Rig::new();
    let py = fake_python(rig.tools.path());
    let log = rig.tools.path().join("uv.log");
    let uv = executable(
        rig.tools.path(),
        "uv",
        &format!("echo \"$@\" >> {}", log.display()),
    );
    let both = {
        let (py, uv) = (py.clone(), uv.clone());
        move |n: &str| match n {
            "python3" => Some(py.clone()),
            "uv" => Some(uv.clone()),
            _ => None,
        }
    };
    let sb = Recording::default();
    let ctx = rig.context(&sb, &both, Settings::default());
    let r = run(&ctx, &staged("echo ran")).unwrap();
    assert!(r.succeeded() && r.stdout.contains("ran"), "{}", r.render());
    assert!(!log.exists(), "uv was not called");
    let uv_only = move |n: &str| (n == "uv").then(|| uv.clone());
    let ctx = rig.context(&sb, &uv_only, Settings::default());
    assert!(matches!(run(&ctx, &staged("true")), Err(Error::NoRuntime)));
    let data = tempfile::tempdir().unwrap();
    assert!(!crate::pysandbox::staged_root_runs(
        &crate::pysandbox::Machine {
            settings: &Settings::default(),
            find: &uv_only,
            env: &[],
            data_dir: data.path(),
            spawner: None,
        }
    ));
}

/// A script that starts `python3` by name gets the interpreter it runs on, wherever that is: the
/// server image's is in `/usr/local/bin`, with none in `/usr/bin`.
#[test]
fn a_script_finds_its_own_python_by_name() {
    let rig = Rig::new();
    let (sb, find) = (Recording::default(), python_only(&rig));
    let ctx = rig.context(&sb, &find, Settings::default());
    let r = run(
        &ctx,
        &staged("echo 'echo by-name' > scripts/helper.sh; python3 scripts/helper.sh"),
    )
    .unwrap();
    assert!(r.succeeded(), "{}", r.render());
    assert_eq!(r.stdout, "by-name\n");
}

/// [`crate::pysandbox::staged_root_runs`] for `settings` and `find`, with Writer's data in `data`.
fn starts(settings: &Settings, find: &dyn Fn(&str) -> Option<PathBuf>, data: &Path) -> bool {
    crate::pysandbox::staged_root_runs(&crate::pysandbox::Machine {
        settings,
        find,
        env: &[],
        data_dir: data,
        spawner: None,
    })
}

/// A staged root's python is the one that starts: a found `python3` that fails (macOS's shim
/// without the developer tools) is no such run, and a setting that names `uv` or no file is not
/// replaced by the `python3` found.
#[test]
fn a_staged_root_needs_a_python_that_starts_and_never_replaces_the_setting() {
    let t = tempfile::tempdir().unwrap();
    let data = t.path().join("data");
    let (good_dir, bad_dir) = (t.path().join("py/bin"), t.path().join("bad/bin"));
    for d in [&data, &good_dir, &bad_dir] {
        fs::create_dir_all(d).unwrap();
    }
    let good = executable(
        &good_dir,
        "python3",
        "[ \"$1 $2 $3\" = \"-I -c pass\" ] && exit 0\nexit 9",
    );
    let bad = executable(&bad_dir, "python3", "exit 1");
    let uv = executable(t.path(), "uv", "exit 0");
    let finds = |p: &Path| {
        let p = p.to_path_buf();
        move |n: &str| (n == "python3").then(|| p.clone())
    };
    let none = Settings::default();
    assert!(starts(&none, &finds(&good), &data));
    assert!(!starts(&none, &finds(&bad), &data));
    for named in [uv, t.path().join("python3-missing")] {
        let setting = Settings {
            binary: Some(named.clone()),
            ..Settings::default()
        };
        assert!(!starts(&setting, &finds(&good), &data), "{named:?}");
        let e = toolchain::staged(setting.binary.as_deref(), &finds(&good)).unwrap_err();
        assert!(matches!(e, Error::BadBinary(_)), "{e}");
    }
    // a python the runner refuses for its folder (one dropped straight into the home folder, or
    // whose prefix holds Writer's data) is not offered either: one rule for both
    let home = t.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let in_home = executable(&home, "python3", "exit 0");
    let env = [("HOME".to_string(), home.display().to_string())];
    assert!(!crate::pysandbox::staged_root_runs(
        &crate::pysandbox::Machine {
            settings: &none,
            find: &finds(&in_home),
            env: &env,
            data_dir: &data,
            spawner: None,
        }
    ));
    let inner = data.join("inner");
    fs::create_dir_all(&inner).unwrap();
    let holds_data = executable(&data, "python3", "exit 0");
    assert!(!starts(&none, &finds(&holds_data), &inner));
}

#[test]
fn a_staged_root_has_nothing_else_and_installs_nothing() {
    let rig = Rig::new();
    assert!(
        staged("true").agent_results.is_none(),
        "it is built with none"
    );
    let (sb, find) = (Recording::default(), python_only(&rig));
    let ctx = rig.context(&sb, &find, Settings::default());
    let pep723 = "# /// script\n# dependencies = [\"requests\"]\n# ///\nprint(1)\n";
    for (req, what) in [
        (staged(pep723), "dependencies"),
        (
            Request {
                files: vec!["Private.md".into()],
                ..staged("true")
            },
            "vault files",
        ),
        (
            Request {
                secrets: vec!["JIRA_TOKEN".into()],
                ..staged("true")
            },
            "secrets",
        ),
        // a skill's script on its private copy reads nothing of the chat's, like `skill_run`
        (
            Request {
                agent_results: Some(rig.data.join("results")),
                ..staged("true")
            },
            "a chat's saved tool results",
        ),
    ] {
        let e = run(&ctx, &req).unwrap_err().to_string();
        assert!(e.contains(what), "{e}");
    }
    let online = rig.context(
        &sb,
        &find,
        Settings {
            network: true,
            ..Settings::default()
        },
    );
    assert!(run(&online, &staged("true"))
        .unwrap_err()
        .to_string()
        .contains("network"));
    assert!(
        sb.policies.lock().unwrap().is_empty(),
        "nothing was wrapped"
    );
}

/// The real sandbox and python3 (the macOS profile here, bubblewrap or Landlock on Linux CI): the
/// script reaches neither a vault note, a file of the home folder, the network nor a secret of the
/// app's environment, and its change of its copy still comes back.
#[test]
fn real_a_staged_root_script_reaches_nothing_but_its_copy() {
    let (Some(sb), Some(py)) = (
        host(crate::platform::Os::current(), &|n: &str| {
            crate::plugin_env::which(n).ok().flatten()
        })
        .ok(),
        crate::plugin_env::which("python3").ok().flatten(),
    ) else {
        eprintln!("skipped: no sandbox or no python3 on this machine");
        return;
    };
    let rig = Rig::new();
    let note = with_a_note(&rig);
    let home = tempfile::tempdir().unwrap();
    let secret_file = home.path().canonicalize().unwrap().join("id_key");
    fs::write(&secret_file, "HOME-SECRET").unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let code = format!(
        r#"
import os, socket
def attempt(label, f):
    try:
        f(); print(label, "REACHED")
    except Exception:
        print(label, "DENIED")
attempt("note", lambda: open({note:?}).read())
attempt("home", lambda: open({home:?}).read())
attempt("net", lambda: socket.create_connection(("127.0.0.1", {port}), 3))
attempt("outside", lambda: open({outside:?}, "w").write("x"))
print("secrets", sorted(k for k in os.environ if "KEY" in k or "TOKEN" in k or "SECRET" in k or k.startswith("WRITER")))
open("SKILL.md", "a").write("more\n")
"#,
        note = note.display().to_string(),
        home = secret_file.display().to_string(),
        outside = rig.vault.join("planted.md").display().to_string(),
    );
    let find = move |n: &str| (n == "python3").then(|| py.clone());
    let ctx = rig.context(
        sb.as_ref(),
        &find,
        Settings {
            binary: crate::plugin_env::which("python3").ok().flatten(),
            network: false,
        },
    );
    let r = run(&ctx, &staged(&code)).unwrap();
    assert!(r.succeeded(), "{}", r.render());
    for label in ["note", "home", "net", "outside"] {
        assert!(
            r.stdout.contains(&format!("{label} DENIED")),
            "{label}: {}",
            r.stdout
        );
    }
    assert!(r.stdout.contains("secrets []"), "{}", r.stdout);
    assert!(
        listener.accept().is_err(),
        "the script reached the listener"
    );
    assert!(!rig.vault.join("planted.md").exists());
    let root = r.root.unwrap();
    assert_eq!(root.changed.len(), 1, "{:?}", root.refused);
    assert!(String::from_utf8_lossy(&root.changed[0].1).ends_with("Body\nmore\n"));
}

/// The run's folder swapped for another is said of what this run was given (its copy of the
/// skill), never of a vault it never saw.
#[test]
fn a_swapped_copy_is_named_as_the_skills_copy() {
    let rig = Rig::new();
    let (sb, find) = (Recording::default(), python_only(&rig));
    let ctx = rig.context(&sb, &find, Settings::default());
    let r = run(
        &ctx,
        &staged("d=$(basename \"$PWD\"); cd ..; mv \"$d\" moved; mkdir \"$d\""),
    )
    .unwrap();
    // a result not taken, said on the root's changes: never an error of the run
    let said = r.root.and_then(|root| root.over).expect("nothing taken");
    assert!(said.contains("its copy of the skill"), "{said}");
    assert!(!said.contains("vault"), "{said}");
}

/// A staged root is read back against the caps it was given (a skill's own limits for
/// `skill_update`), by the copy-back's one measuring step: past them nothing is read or taken.
#[test]
fn over_the_caps_it_was_given_nothing_is_taken() {
    let rig = Rig::new();
    let (sb, find) = (Recording::default(), python_only(&rig));
    let ctx = rig.context(&sb, &find, Settings::default());
    let many = crate::skills_store::SCRIPT_READ_BACK.files + 1;
    let r = run(
        &ctx,
        &staged(&format!(
            "mkdir -p references; i=0; while [ $i -lt {many} ]; do echo $i > references/f$i.md; i=$((i+1)); done"
        )),
    )
    .unwrap();
    let root = r.root.expect("the root's changes");
    let over = root.over.expect("over the caps");
    assert!(over.contains("its copy of the skill"), "{over}");
    // the skill's total is 1 MiB and 64 KiB: said as it is, never cut down to a whole MiB
    assert!(
        over.contains("1088 KiB") && !over.contains("1 MiB"),
        "{over}"
    );
    assert!(root.changed.is_empty());
}

/// A copy the script made unreadable is a result not taken, said on the root's changes (the run
/// ended by itself), never an error of the run.
#[test]
fn a_copy_made_unreadable_is_a_result_not_taken() {
    let rig = Rig::new();
    let (sb, find) = (Recording::default(), python_only(&rig));
    let ctx = rig.context(&sb, &find, Settings::default());
    let r = run(
        &ctx,
        &staged("echo x > references/b.md; chmod 0 references"),
    )
    .unwrap();
    let over = r.root.and_then(|root| root.over).expect("nothing taken");
    assert!(over.contains("could not be read back"), "{over}");
}

/// A file name the script made is said without its control characters, as the vault's report
/// says one.
#[test]
fn a_path_the_script_made_is_said_clean() {
    let rig = Rig::new();
    let (sb, find) = (Recording::default(), python_only(&rig));
    let ctx = rig.context(&sb, &find, Settings::default());
    let r = run(
        &ctx,
        &staged("mkdir -p assets; head -c 300000 /dev/zero > \"assets/a$(printf '\\033')[31mb\""),
    )
    .unwrap();
    let over = r
        .root
        .and_then(|root| root.over)
        .expect("over a file's limit");
    assert!(over.contains("assets/a?[31mb"), "{over}");
    assert!(!over.contains('\u{1b}'), "{over:?}");
}

/// One file over a skill file's limit refuses the whole result from its measured length: no byte
/// of it is read, and nothing comes back.
#[test]
fn a_file_over_a_skill_files_limit_is_refused_before_it_is_read() {
    let rig = Rig::new();
    let (sb, find) = (Recording::default(), python_only(&rig));
    let ctx = rig.context(&sb, &find, Settings::default());
    let r = run(
        &ctx,
        &staged(
            "mkdir -p assets; head -c 1048576 /dev/zero > assets/big; echo ok > references/a.md",
        ),
    )
    .unwrap();
    let root = r.root.expect("the root's changes");
    let over = root.over.expect("over a file's limit");
    assert!(
        over.contains("assets/big") && over.contains("256 KiB"),
        "{over}"
    );
    assert!(root.changed.is_empty());
}

/// The read-back looks at no more entries than the caps let the run add (folders included, empty
/// ones too): past them nothing is compared or read.
/// A staged tree's own folders are in its budget: a skill whose files are each deep in folders
/// of their own, left as it was, is read back, not called over.
#[test]
fn a_deep_staged_tree_left_as_it_was_is_within_its_budget() {
    let rig = Rig::new();
    let (sb, find) = (Recording::default(), python_only(&rig));
    let ctx = rig.context(&sb, &find, Settings::default());
    let mut tree = skill_tree();
    for i in 0..37 {
        tree.push((format!("references/n{i}/a/b/c/f.md"), b"x\n".to_vec()));
    }
    let req = Request::on_staged_root(
        "true".into(),
        tree,
        crate::skills_store::SCRIPT_READ_BACK,
        Duration::from_secs(20),
    );
    let r = run(&ctx, &req).unwrap();
    let root = r.root.expect("read back");
    assert!(root.over.is_none(), "{:?}", root.over);
    assert!(root.changed.is_empty() && root.deleted.is_empty());
}

/// What the planner takes is within the walk's budget: nested new files, each deep in folders
/// of its own, are read back, not called over.
#[test]
fn deep_new_files_the_planner_takes_are_read_back() {
    let rig = Rig::new();
    let (sb, find) = (Recording::default(), python_only(&rig));
    let ctx = rig.context(&sb, &find, Settings::default());
    let r = run(
        &ctx,
        &staged("i=0; while [ $i -lt 15 ]; do mkdir -p references/n$i/a/b/c/d; echo > references/n$i/a/b/c/d/f.md; i=$((i+1)); done"),
    )
    .unwrap();
    let root = r.root.expect("read back");
    assert!(root.over.is_none(), "{:?}", root.over);
    assert_eq!(root.changed.len(), 15);
}

#[test]
fn a_tree_past_its_entry_budget_is_not_walked() {
    let rig = Rig::new();
    let (sb, find) = (Recording::default(), python_only(&rig));
    let ctx = rig.context(&sb, &find, Settings::default());
    let r = run(&ctx, &staged("mkdir d && cd d && seq 1 5000 | xargs mkdir")).unwrap();
    let over = r.root.and_then(|root| root.over).expect("past the budget");
    assert!(
        over.contains("entries") && over.contains("nothing was read"),
        "{over}"
    );
}
