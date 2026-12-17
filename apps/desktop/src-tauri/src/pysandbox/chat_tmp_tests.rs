//! A chat's temp folder in a run (ADR 2026-12-17): the run's `TMPDIR`, shared by the runs of one
//! chat and no other, in no approval, with a temp of its own for a run of no chat and a staged
//! root. Fake interpreter first, then the real sandbox where this machine has one (skipped
//! otherwise, as the parent's `real::` tests).

use super::chat_tmp::ChatTemp;
use super::secrets::{Approver, Denied, RunCall, SecretPairs};
use super::*;

fn python_only(rig: &Rig) -> impl Fn(&str) -> Option<PathBuf> {
    let py = fake_python(rig.tools.path());
    move |n| (n == "python3").then(|| py.clone())
}

fn in_chat(temp: &ChatTemp, code: &str) -> Request {
    Request {
        chat_tmp: Some(temp.path().to_path_buf()),
        ..request(code)
    }
}

/// The value of `name` in a run's `env` output.
fn var<'a>(stdout: &'a str, name: &str) -> Option<&'a str> {
    stdout
        .lines()
        .find_map(|l| l.strip_prefix(&format!("{name}=")))
}

#[test]
fn two_runs_of_one_chat_share_its_temp_folder_and_another_chat_does_not() {
    let rig = Rig::new();
    let (sb, find) = (Recording::default(), python_only(&rig));
    let ctx = rig.context(&sb, &find, Settings::default());
    let (one, two) = (
        ChatTemp::make(&rig.data).unwrap(),
        ChatTemp::make(&rig.data).unwrap(),
    );
    let wrote = run(
        &ctx,
        &in_chat(&one, "echo pack > \"$TMPDIR/pack.txt\"; env"),
    )
    .unwrap();
    assert!(wrote.succeeded(), "{}", wrote.render());
    // TMPDIR, TMP and TEMP name the chat's folder by its real path
    for name in ["TMPDIR", "TMP", "TEMP"] {
        assert_eq!(
            var(&wrote.stdout, name),
            Some(one.path().to_str().unwrap()),
            "{name}"
        );
    }
    // HOME stays the run's own
    assert_ne!(
        var(&wrote.stdout, "HOME"),
        Some(one.path().to_str().unwrap())
    );
    let read = run(&ctx, &in_chat(&one, "cat \"$TMPDIR/pack.txt\"")).unwrap();
    assert_eq!(read.stdout, "pack\n", "{}", read.render());
    let other = run(
        &ctx,
        &in_chat(&two, "cat \"$TMPDIR/pack.txt\" || echo none"),
    )
    .unwrap();
    assert!(other.stdout.contains("none"), "{}", other.render());
    // the policy has it as the run's temp, never as a grant (no socket rule moves)
    let p = sb.policies.lock().unwrap();
    assert_eq!(p[0].tmp.as_deref(), Some(one.path()));
    assert_eq!(p[2].tmp.as_deref(), Some(two.path()));
    assert!(p.iter().all(|p| p.grants.is_empty()), "{:?}", p[0].grants);
    assert!(p.iter().all(|p| !p.writes.iter().any(|w| w == one.path())));
}

#[test]
fn a_run_of_no_chat_keeps_a_temp_of_its_own_and_a_staged_root_cannot_have_the_chats() {
    let rig = Rig::new();
    let (sb, find) = (Recording::default(), python_only(&rig));
    let ctx = rig.context(&sb, &find, Settings::default());
    let r = run(&ctx, &request("echo x > \"$TMPDIR/x\"; env")).unwrap();
    assert!(r.succeeded(), "{}", r.render());
    let tmpdir = var(&r.stdout, "TMPDIR").unwrap().to_string();
    assert!(
        tmpdir.starts_with(rig.data.join("python/runs").to_str().unwrap()),
        "{tmpdir}"
    );
    // deleted with the run
    assert!(!Path::new(&tmpdir).exists());
    assert!(sb.policies.lock().unwrap()[0].tmp.is_none());
    // a script on a private copy of a skill shares nothing of a chat (ADR 2026-12-16 and 17)
    let temp = ChatTemp::make(&rig.data).unwrap();
    let staged = Request {
        chat_tmp: Some(temp.path().to_path_buf()),
        ..Request::on_staged_root(
            "echo hi".into(),
            vec![("SKILL.md".into(), b"---\nname: s\n---\n".to_vec())],
            crate::skills_store::SCRIPT_READ_BACK,
            Duration::from_secs(20),
        )
    };
    let e = run(&ctx, &staged).unwrap_err();
    assert!(e.to_string().contains("a chat's temp folder"), "{e}");
    assert!(Request::on_staged_root(
        String::new(),
        Vec::new(),
        crate::skills_store::SCRIPT_READ_BACK,
        Duration::from_secs(1)
    )
    .chat_tmp
    .is_none());
}

/// Records what each approval was asked with.
#[derive(Default)]
struct Asked(Mutex<Vec<(String, Vec<String>, bool)>>);

impl Approver for Asked {
    fn approve(&self, call: &RunCall) -> Result<SecretPairs, Denied> {
        self.0.lock().unwrap().push((
            call.digest.to_string(),
            super::grants::keys(call.folders),
            call.reads_results,
        ));
        Ok(SecretPairs::default())
    }
}

#[test]
fn the_chats_temp_folder_changes_no_digest_key_or_card_and_a_run_that_asked_nothing_asks_nothing() {
    let rig = Rig::new();
    let (sb, find) = (Recording::default(), python_only(&rig));
    let temp = ChatTemp::make(&rig.data).unwrap();
    let asked = Asked::default();
    // an online run asks the card: the same digest, folders and rows with and without the folder
    let mut ctx = rig.context(
        &sb,
        &find,
        Settings {
            binary: None,
            network: true,
        },
    );
    ctx.secrets = Some(&asked);
    ctx.ask = true;
    run(&ctx, &request("echo hi")).unwrap();
    run(&ctx, &in_chat(&temp, "echo hi")).unwrap();
    let seen = asked.0.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0], seen[1]);
    drop(seen);
    // an offline run that asks nothing is asked of no one, with the folder too
    let offline = rig.context(&sb, &find, Settings::default());
    assert!(offline.secrets.is_none() && !offline.ask);
    let r = run(&offline, &in_chat(&temp, "echo hi")).unwrap();
    assert!(r.succeeded(), "{}", r.render());
    assert_eq!(asked.0.lock().unwrap().len(), 2);
}

#[test]
fn a_full_chat_temp_folder_refuses_the_run_in_one_line_before_anything_is_asked() {
    let rig = Rig::new();
    let (sb, find) = (Recording::default(), python_only(&rig));
    let temp = ChatTemp::make(&rig.data).unwrap();
    // what makes a folder refused without filling 2 GiB: a hard link the agent planted (the walk's
    // other refusal; the cap's sum is `chat_tmp`'s own test)
    fs::write(temp.path().join("own"), "x").unwrap();
    fs::hard_link(temp.path().join("own"), temp.path().join("again")).unwrap();
    let asked = Asked::default();
    let mut ctx = rig.context(&sb, &find, Settings::default());
    ctx.secrets = Some(&asked);
    ctx.ask = true;
    let e = run(&ctx, &in_chat(&temp, "echo hi")).unwrap_err();
    let text = e.to_string();
    assert!(text.starts_with("this chat's temp folder"), "{text}");
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(asked.0.lock().unwrap().is_empty(), "nobody was asked");
    assert!(sb.policies.lock().unwrap().is_empty(), "nothing ran");
}

#[test]
fn a_run_allowed_unix_sockets_under_bubblewrap_keeps_a_temp_of_its_own() {
    use super::grants::{Grant, GrantLine, Mode};
    let granted = |sockets| Grant {
        line: GrantLine {
            rel: "~/.docker".into(),
            mode: Mode::Read,
        },
        path: "/home/u/.docker".into(),
        real: "~/.docker".into(),
        write_pending: false,
        sockets,
        has_socket: sockets,
        file: false,
        hidden: vec![],
    };
    let bwrap = Recording {
        named: "bwrap",
        ..Default::default()
    };
    let (seatbelt, landlock) = (
        Recording {
            named: "sandbox-exec",
            ..Default::default()
        },
        Recording {
            named: "landlock",
            ..Default::default()
        },
    );
    let reaches = |sb: &Recording, g: &[Grant], network, has_socket| {
        super::run::reaches_sockets_in_tmp(sb, g, network, has_socket)
    };
    // the filter lifted: whatever the folder holds now
    assert!(reaches(&bwrap, &[granted(true)], false, false));
    // no filter (offline, no folder) and a socket there now
    assert!(reaches(&bwrap, &[], false, true));
    assert!(!reaches(&bwrap, &[], false, false));
    // the filter on (a folder with no sockets, or the network): nothing changes
    assert!(!reaches(&bwrap, &[granted(false)], false, true));
    assert!(!reaches(&bwrap, &[], true, true));
    // seatbelt never lets a written folder's socket be reached; Landlock refuses socket grants
    for sb in [&seatbelt, &landlock] {
        assert!(!reaches(sb, &[granted(true)], false, true));
        assert!(!reaches(sb, &[], false, true));
    }
}

#[test]
fn a_refused_write_to_the_machines_tmp_gets_the_hint_that_names_the_chats_temp_folder() {
    let rig = Rig::new();
    let temp = ChatTemp::make(&rig.data).unwrap();
    let find = python_only(&rig);
    let script =
        "echo \"PermissionError: [Errno 1] Operation not permitted: '/tmp/lus-cost'\" >&2; exit 1";
    let seatbelt = Recording {
        named: "sandbox-exec",
        ..Default::default()
    };
    let r = run(
        &rig.context(&seatbelt, &find, Settings::default()),
        &in_chat(&temp, script),
    )
    .unwrap();
    assert_eq!(r.hint, Some(super::run::TMP_HINT), "{}", r.render());
    assert!(r.render().contains("$TMPDIR"));
    // under bubblewrap `/tmp` is the chat's folder: no such hint
    let bwrap = Recording {
        named: "bwrap",
        ..Default::default()
    };
    let r = run(
        &rig.context(&bwrap, &find, Settings::default()),
        &in_chat(&temp, script),
    )
    .unwrap();
    assert_ne!(r.hint, Some(super::run::TMP_HINT));
    // the text test: a refusal naming the machine's temp folder, never a word that only contains it
    for (stderr, yes) in [
        (
            "PermissionError: [Errno 1] Operation not permitted: '/tmp/x'",
            true,
        ),
        (
            "PermissionError: [Errno 13] Permission denied: '/private/tmp/a'",
            true,
        ),
        ("mkdir: /var/tmp/a: Operation not permitted", true),
        ("FileNotFoundError: 'data/tmp/x'", false),
        ("PermissionError: '/home/u/tmp/x'", false),
        ("all fine: '/tmp/x'", false),
    ] {
        assert_eq!(super::run::missed_the_machine_tmp(stderr), yes, "{stderr}");
    }
}

/// The real sandbox: the chat's folder is read and written by two runs, a literal `/tmp` is the
/// chat's under bubblewrap and denied with the hint on macOS, and no link planted in the folder
/// reaches out of it (a symlink to a file the run may not read, to the machine's `/tmp`, a hard
/// link made from inside the run).
#[test]
fn real_sandbox_shares_the_chats_temp_folder_and_no_link_in_it_reaches_out() {
    let (Some(sb), Some(py)) = (super::real::sandbox(), super::real::python()) else {
        eprintln!("skipped: no sandbox or no python3 on this machine");
        return;
    };
    let rig = Rig::new();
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
    let temp = ChatTemp::make(&rig.data).unwrap();
    // a file outside every reach of the run, and the machine's /tmp
    let outside_dir = tempfile::tempdir().unwrap();
    let outside = outside_dir
        .path()
        .canonicalize()
        .unwrap()
        .join("secret.txt");
    fs::write(&outside, "OUTSIDE-SECRET").unwrap();
    let id = uuid::Uuid::new_v4().simple().to_string();
    let canary = format!("/tmp/writer-chat-canary-{id}");
    fs::write(&canary, "MACHINE-TMP").unwrap();
    struct Remove(String);
    impl Drop for Remove {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }
    let _canary = Remove(canary.clone());
    // planted by someone outside the sandbox: links in the folder
    std::os::unix::fs::symlink(&outside, temp.path().join("to-secret")).unwrap();
    std::os::unix::fs::symlink(&canary, temp.path().join("to-tmp")).unwrap();
    std::os::unix::fs::symlink(outside_dir.path(), temp.path().join("to-dir")).unwrap();
    let first = run(
        &ctx,
        &in_chat(
            &temp,
            &format!(
                r#"
import os, tempfile
def attempt(label, f):
    try:
        print(label, "ALLOWED", f())
    except Exception:
        print(label, "DENIED")
t = tempfile.gettempdir()
print("tmpdir", t == {tmp:?})
open(os.path.join(t, "shared.txt"), "w").write("from the first run")
attempt("link-secret", lambda: open(os.path.join(t, "to-secret")).read())
attempt("link-tmp", lambda: open(os.path.join(t, "to-tmp")).read())
attempt("link-dir", lambda: os.listdir(os.path.join(t, "to-dir")))
attempt("hard-link", lambda: os.link({outside:?}, os.path.join(t, "hard")))
attempt("hard-read", lambda: open(os.path.join(t, "hard")).read())
attempt("literal-tmp", lambda: open("/tmp/writer-chat-{id}", "w").write("x"))
"#,
                tmp = temp.path().display().to_string(),
                outside = outside.display().to_string(),
            ),
        ),
    )
    .unwrap();
    assert!(first.succeeded(), "{}", first.render());
    let out = &first.stdout;
    assert!(out.contains("tmpdir True"), "{out}");
    assert!(!out.contains("OUTSIDE-SECRET"), "{out}");
    assert!(!out.contains("MACHINE-TMP"), "{out}");
    for label in [
        "link-secret",
        "link-tmp",
        "link-dir",
        "hard-link",
        "hard-read",
    ] {
        assert!(out.contains(&format!("{label} DENIED")), "{label}: {out}");
    }
    // a literal `/tmp`: the chat's folder under bubblewrap, denied elsewhere (never the machine's)
    assert!(!Path::new(&format!("/tmp/writer-chat-{id}")).exists());
    if sb.name() == "bwrap" {
        assert!(out.contains("literal-tmp ALLOWED"), "{out}");
        assert!(temp.path().join(format!("writer-chat-{id}")).exists());
    } else {
        assert!(out.contains("literal-tmp DENIED"), "{out}");
    }
    // the second run reads what the first left
    let second = run(
        &ctx,
        &in_chat(
            &temp,
            r#"
import os, tempfile
print(open(os.path.join(tempfile.gettempdir(), "shared.txt")).read())
"#,
        ),
    )
    .unwrap();
    assert!(
        second.stdout.contains("from the first run"),
        "{}",
        second.render()
    );
    // the machine's /tmp, refused, says where temp files go
    if sb.name() != "bwrap" {
        let refused = run(
            &ctx,
            &in_chat(
                &temp,
                &format!("import os\nos.makedirs('/tmp/writer-chat-{id}-dir/x')\n"),
            ),
        )
        .unwrap();
        assert_eq!(
            refused.hint,
            Some(super::run::TMP_HINT),
            "{}",
            refused.render()
        );
    }
    // deleting the chat's folder removes the links and nothing they lead to
    let dir = temp.path().to_path_buf();
    drop(temp);
    assert!(!dir.exists());
    assert_eq!(fs::read_to_string(&outside).unwrap(), "OUTSIDE-SECRET");
    assert_eq!(fs::read_to_string(&canary).unwrap(), "MACHINE-TMP");
}

/// A chat's folder under a short base: a unix socket's path is bound to about 100 bytes.
fn short_temp() -> (tempfile::TempDir, ChatTemp) {
    let base = tempfile::Builder::new()
        .prefix("w")
        .tempdir_in("/tmp")
        .unwrap();
    let temp = ChatTemp::make(&base.path().canonicalize().unwrap()).unwrap();
    (base, temp)
}

#[test]
fn an_offline_bubblewrap_run_meets_no_socket_of_the_chats_folder_and_says_so() {
    let rig = Rig::new();
    let find = python_only(&rig);
    let (_base, temp) = short_temp();
    let _listener = std::os::unix::net::UnixListener::bind(temp.path().join("s.sock")).unwrap();
    let bwrap = Recording {
        named: "bwrap",
        ..Default::default()
    };
    let r = run(
        &rig.context(&bwrap, &find, Settings::default()),
        &in_chat(&temp, "echo hi"),
    )
    .unwrap();
    assert!(
        r.notes.iter().any(|n| n == super::run::OWN_TMP_NOTE),
        "{:?}",
        r.notes
    );
    assert!(bwrap.policies.lock().unwrap()[0].tmp.is_none());
    // seatbelt keeps the chat's folder: a socket there is never reachable by its path
    let seatbelt = Recording {
        named: "sandbox-exec",
        ..Default::default()
    };
    let r = run(
        &rig.context(&seatbelt, &find, Settings::default()),
        &in_chat(&temp, "echo hi"),
    )
    .unwrap();
    assert!(r.notes.is_empty(), "{:?}", r.notes);
    assert_eq!(
        seatbelt.policies.lock().unwrap()[0].tmp.as_deref(),
        Some(temp.path())
    );
}

/// The real macOS sandbox: a listener someone outside the sandbox placed in the chat's folder is
/// not reachable from a run (seatbelt gives no socket rule to a written folder).
#[cfg(target_os = "macos")]
#[test]
fn real_sandbox_cannot_reach_a_socket_in_the_chats_temp_folder() {
    let (Some(sb), Some(py)) = (super::real::sandbox(), super::real::python()) else {
        eprintln!("skipped: no sandbox or no python3 on this machine");
        return;
    };
    let rig = Rig::new();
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
    let (_base, temp) = short_temp();
    let sock = temp.path().join("l.sock");
    let _listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    let r = run(
        &ctx,
        &in_chat(
            &temp,
            &format!(
                r#"
import socket
s = socket.socket(socket.AF_UNIX)
try:
    s.connect({sock:?})
    print("connect ALLOWED")
except Exception:
    print("connect DENIED")
"#,
                sock = sock.display().to_string()
            ),
        ),
    )
    .unwrap();
    assert!(r.stdout.contains("connect DENIED"), "{}", r.render());
}
