//! A chat's temp folder in a run (ADR 2026-12-17): the run's `TMPDIR`, shared by the runs of one
//! chat and no other, in no approval, with a temp of its own for a run of no chat and a staged
//! root. Fake interpreter first, then the real sandbox where this machine has one (skipped
//! otherwise, as the parent's `real::` tests).

use super::chat_tmp::{ChatTemp, SecretScan};
use super::secrets::{Approver, Denied, RunCall, SecretPairs};
use super::*;

fn python_only(rig: &Rig) -> impl Fn(&str) -> Option<PathBuf> {
    let py = fake_python(rig.tools.path());
    move |n| (n == "python3").then(|| py.clone())
}

fn in_chat(temp: &ChatTemp, code: &str) -> Request {
    Request {
        chat_tmp: Some(temp.root().clone()),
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
    // TMPDIR, TMP and TEMP name the chat's folder by its real path, which the answer shows as
    // `$TMPDIR` (ADR 2026-12-18): the policy has the real one (below)
    for name in ["TMPDIR", "TMP", "TEMP"] {
        assert_eq!(var(&wrote.stdout, name), Some("$TMPDIR"), "{name}");
    }
    // HOME stays the run's own
    assert_ne!(var(&wrote.stdout, "HOME"), Some("$TMPDIR"));
    assert!(!wrote.stdout.contains(one.path().to_str().unwrap()));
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
    assert_eq!(
        p[0].tmp.as_ref().map(|t| t.path.as_path()),
        Some(one.path())
    );
    assert_eq!(
        p[2].tmp.as_ref().map(|t| t.path.as_path()),
        Some(two.path())
    );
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
        chat_tmp: Some(temp.root().clone()),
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
struct Asked(Mutex<Vec<(String, Vec<String>, super::grants::InfoRows)>>);

impl Approver for Asked {
    fn approve(&self, call: &RunCall) -> Result<SecretPairs, Denied> {
        self.0.lock().unwrap().push((
            call.digest.to_string(),
            super::grants::keys(call.folders),
            call.info,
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
    // the digest and the folders are the same; the card says in one information row (never a
    // reason for a card, no part of any key) that the run is given the chat's temp folder
    assert_eq!((&seen[0].0, &seen[0].1), (&seen[1].0, &seen[1].1));
    assert!(!seen[0].2.chat_temp && seen[1].2.chat_temp);
    assert!(!seen[0].2.saved_results && !seen[1].2.saved_results);
    drop(seen);
    // an offline run that asks nothing is asked of no one, with the folder too
    let offline = rig.context(&sb, &find, Settings::default());
    assert!(offline.secrets.is_none() && !offline.ask);
    let r = run(&offline, &in_chat(&temp, "echo hi")).unwrap();
    assert!(r.succeeded(), "{}", r.render());
    assert_eq!(asked.0.lock().unwrap().len(), 2);
}

#[test]
fn a_chat_temp_folder_without_room_refuses_the_run_in_one_line_before_anything_is_asked() {
    use std::os::unix::fs::PermissionsExt;
    let rig = Rig::new();
    let (sb, find) = (Recording::default(), python_only(&rig));
    let temp = ChatTemp::make(&rig.data).unwrap();
    // what makes a folder refused without filling 2 GiB: a folder the walk cannot read (the cap's
    // sum is `chat_tmp`'s own test)
    let locked = temp.path().join("locked");
    fs::create_dir(&locked).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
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

/// The chat's temp folder by the saved tool results' rule (`run::unfit`, one rule for both): a
/// hard link in it is hidden where the sandbox can hide, and the folder is left out (a temp of the
/// run's own, said in one line) where it cannot, or when it holds a unix socket, on every sandbox.
#[test]
fn the_chats_temp_folder_follows_the_saved_results_rule_for_hard_links_and_sockets() {
    use super::chat_tmp::Room;
    let named = |named| Recording {
        named,
        ..Default::default()
    };
    // the recording sandbox named "landlock" cannot hide, as Landlock
    let (bwrap, seatbelt, landlock) = (named("bwrap"), named("sandbox-exec"), named("landlock"));
    let path = Path::new("/data/python/chat-tmp/s/t");
    let linked = Room {
        hard_links: vec![path.join("x")],
        ..Room::default()
    };
    let socket = Room {
        has_socket: true,
        ..Room::default()
    };
    for sb in [&bwrap, &seatbelt] {
        let (tmp, why) = super::run::fit_tmp(sb, path, &linked);
        let tmp = tmp.expect("kept");
        assert_eq!(tmp.path, path);
        assert_eq!(tmp.hidden.len(), 1);
        assert_eq!(tmp.hidden[0].path, path.join("x"));
        assert!(!tmp.hidden[0].dir && why.is_none());
    }
    let (tmp, why) = super::run::fit_tmp(&landlock, path, &linked);
    assert!(tmp.is_none());
    assert!(why.unwrap().contains("cannot hide"));
    // more than a run hides: left out everywhere
    let many = Room {
        too_many_links: true,
        ..linked.clone()
    };
    for sb in [&bwrap, &seatbelt] {
        let (tmp, why) = super::run::fit_tmp(sb, path, &many);
        assert!(tmp.is_none());
        assert!(why
            .unwrap()
            .ends_with("more hard links than a run can hide"));
    }
    for sb in [&bwrap, &seatbelt, &landlock] {
        let (tmp, why) = super::run::fit_tmp(sb, path, &socket);
        assert!(tmp.is_none());
        assert!(why.unwrap().ends_with("it holds a unix socket"));
    }
    // a plain folder: shared where the sandbox ends a run's every process (the next test)
    for sb in [&bwrap, &seatbelt] {
        let (tmp, why) = super::run::fit_tmp(sb, path, &Room::default());
        assert!(tmp.is_some_and(|t| t.hidden.is_empty()) && why.is_none());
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
    // and a hard link to the outside file: hidden from the run (by both of its paths under
    // bubblewrap), the run goes on
    fs::hard_link(&outside, temp.path().join("planted")).unwrap();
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
print("tmpdir", t == {tmp:?}, t)
open(os.path.join(t, "shared.txt"), "w").write("from the first run")
attempt("link-secret", lambda: open(os.path.join(t, "to-secret")).read())
attempt("link-tmp", lambda: open(os.path.join(t, "to-tmp")).read())
attempt("link-dir", lambda: os.listdir(os.path.join(t, "to-dir")))
attempt("hard-link", lambda: os.link({outside:?}, os.path.join(t, "hard")))
attempt("hard-read", lambda: open(os.path.join(t, "hard")).read())
attempt("planted", lambda: open(os.path.join(t, "planted")).read())
attempt("planted-tmp", lambda: open("/tmp/planted").read())
attempt("planted-move", lambda: os.rename(os.path.join(t, "planted"), os.path.join(t, "moved")))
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
    assert_eq!(
        first.notes,
        ["1 of this chat's temp files not readable in this run (a hard link)"]
    );
    assert!(!out.contains("OUTSIDE-SECRET"), "{out}");
    assert!(!out.contains("MACHINE-TMP"), "{out}");
    for label in [
        "link-secret",
        "link-tmp",
        "link-dir",
        "hard-link",
        "hard-read",
        "planted",
        "planted-tmp",
        "planted-move",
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
fn a_socket_in_the_chats_folder_leaves_it_out_of_the_run_and_says_so() {
    let rig = Rig::new();
    let find = python_only(&rig);
    let (_base, temp) = short_temp();
    let _listener = std::os::unix::net::UnixListener::bind(temp.path().join("s.sock")).unwrap();
    // on every sandbox, as a socket in the saved tool results (`run::fit_reach`)
    for named in ["bwrap", "sandbox-exec"] {
        let sb = Recording {
            named,
            ..Default::default()
        };
        let r = run(
            &rig.context(&sb, &find, Settings::default()),
            &in_chat(&temp, "echo hi"),
        )
        .unwrap();
        assert_eq!(
            r.notes,
            ["this chat's temp folder is not this run's, so its temp is its own: it holds a unix socket"],
            "{named}"
        );
        assert!(sb.policies.lock().unwrap()[0].tmp.is_none(), "{named}");
    }
}

/// The chat's temp folder and its saved tool results in one run: both bound, the reach read-only
/// and the folder read-write, neither counted for the unix-socket filter (an offline bubblewrap run
/// gets none, as with nothing granted), and a hard link in each hidden and counted in the answer.
#[test]
fn the_chats_temp_folder_and_its_saved_tool_results_go_together_in_one_run() {
    let rig = Rig::new();
    let find = python_only(&rig);
    let (_keep, home, results) = super::fake::claude_home();
    let temp = ChatTemp::make(&rig.data).unwrap();
    fs::write(temp.path().join("own"), "x").unwrap();
    fs::hard_link(temp.path().join("own"), temp.path().join("again")).unwrap();
    let bwrap = Recording {
        named: "bwrap",
        ..Default::default()
    };
    let mut ctx = rig.context(&bwrap, &find, Settings::default());
    ctx.home = Some(home);
    let r = run(
        &ctx,
        &Request {
            agent_results: Some(results.clone()),
            ..in_chat(&temp, "echo hi")
        },
    )
    .unwrap();
    assert!(r.succeeded(), "{}", r.render());
    assert_eq!(
        r.notes,
        ["2 of this chat's temp files not readable in this run (a hard link)"]
    );
    let p = bwrap.policies.lock().unwrap();
    let reach: Vec<_> = p[0].grants.iter().filter(|g| g.reach).collect();
    assert_eq!(reach.len(), 1);
    assert_eq!(reach[0].path, results);
    assert!(!reach[0].writable());
    let tmp = p[0].tmp.as_ref().expect("the chat's folder");
    assert_eq!(tmp.path, temp.path());
    assert_eq!(tmp.hidden.len(), 2);
    let args = super::policy::bwrap_args(&p[0])
        .unwrap()
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(!args.contains("--seccomp"), "{args}");
    assert!(
        args.contains(&format!("--bind {0} {0}", temp.path().display())),
        "{args}"
    );
    assert!(
        args.contains(&format!("--ro-bind {0} {0}", results.display())),
        "{args}"
    );
    assert!(
        args.contains(&format!(
            "--ro-bind /dev/null {}",
            temp.path().join("again").display()
        )),
        "{args}"
    );
    assert!(args.contains("--ro-bind /dev/null /tmp/again"), "{args}");
}

/// The real macOS sandbox: a listener someone outside the sandbox placed in the chat's folder is
/// not reachable from a run (the folder is left out of it, and seatbelt gives no socket rule to a
/// written folder anyway).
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

/// The real sandbox keeps the folder what it was made: a run can neither make a link inside it nor
/// move one in (macOS, where a profile can say so), and can neither remove, rename, replace nor
/// change the mode of the folder itself (macOS: the profile; bubblewrap: the folder is a mount).
/// What a link or a replaced folder would lead to is never read by the app's own rule
/// (`TempRoot`), whatever the sandbox did.
#[test]
fn real_sandbox_cannot_replace_the_chats_temp_folder_or_plant_a_link_in_it() {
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
    let root = temp.path().to_path_buf();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("secret.txt"), "OUTSIDE-SECRET").unwrap();
    let report = run(
        &ctx,
        &in_chat(
            &temp,
            &format!(
                r#"
import os, tempfile
t = tempfile.gettempdir()
def attempt(label, f):
    try:
        f()
        print(label, "ALLOWED")
    except Exception:
        print(label, "DENIED")
print("tmpdir", t == {root:?})
# an ordinary file, folder and rename still work
attempt("file", lambda: open(os.path.join(t, "a"), "w").write("a"))
attempt("folder", lambda: os.mkdir(os.path.join(t, "d")))
attempt("rename", lambda: os.rename(os.path.join(t, "a"), os.path.join(t, "b")))
# a link made in the folder, in a folder of it, or moved in from where the run may write
attempt("link", lambda: os.symlink({outside:?}, os.path.join(t, "k")))
attempt("link-below", lambda: os.symlink({outside:?}, os.path.join(t, "d", "k")))
home = os.path.expanduser("~")
attempt("setup-link", lambda: os.symlink({outside:?}, os.path.join(home, "made-outside")))
attempt("link-moved-in", lambda: os.rename(os.path.join(home, "made-outside"), os.path.join(t, "moved")))
# the folder itself: not removed (emptied first, so only the folder's own rule can stop it), not
# replaced by a link, not renamed, not locked
import shutil
def replace():
    for name in os.listdir(t):
        p = os.path.join(t, name)
        os.remove(p) if os.path.islink(p) or not os.path.isdir(p) else shutil.rmtree(p)
    os.rmdir(t)
    os.symlink({outside:?}, t)
attempt("rmdir-root", replace)
attempt("rename-root", lambda: os.rename(t, t + "-moved"))
# a folder that holds a link, moved in: a folder's vnode is no link's, so a profile cannot tell
def setup_pack():
    os.makedirs(os.path.join(home, "pack"), exist_ok=True)
    os.symlink({outside:?}, os.path.join(home, "pack", "inner"))
attempt("setup-pack", setup_pack)
attempt("folder-with-link-moved-in", lambda: os.rename(os.path.join(home, "pack"), os.path.join(t, "pack")))
# what the moved folder's link leads to is not read by a run (the sandbox, not the folder's rule)
attempt("read-through-moved-link", lambda: os.listdir(os.path.join(t, "pack", "inner")))
# a hard link into the folder, of a file of a folder the run may write
attempt("setup-hl", lambda: open(os.path.join(home, "hl-src"), "w").write("x"))
attempt("hard-link-in", lambda: os.link(os.path.join(home, "hl-src"), os.path.join(t, "hl")))
print("root-still", os.path.isdir(t) and not os.path.islink(t))
# locked last (and put back where it let us), so nothing above depends on it
def lock():
    os.chmod(t, 0)
    os.chmod(t, 0o700)
attempt("chmod-root", lock)
"#,
                root = root.display().to_string(),
                outside = outside.path().display().to_string(),
            ),
        ),
    )
    .unwrap();
    let out = &report.stdout;
    // (a line of its own: "link" is also the end of "folder-with-link-moved-in")
    let says = |label: &str, verdict: &str| {
        out.lines().any(|l| {
            l.strip_prefix(label)
                .is_some_and(|r| r == format!(" {verdict}"))
        })
    };
    assert!(out.contains("tmpdir True"), "{}", report.render());
    for ok in ["file", "folder", "rename"] {
        assert!(says(ok, "ALLOWED"), "{ok}: {out}");
    }
    // (a mount cannot be removed or renamed, Landlock cannot reach the folder's parent; a `chmod` of
    // the folder is denied by the macOS profile only: elsewhere a run can lock it, the next room
    // look puts the mode back (`TempRoot::check_room`), and nothing escapes)
    let mut denied_always = vec!["rmdir-root", "rename-root"];
    if sb.name() == "sandbox-exec" {
        denied_always.push("chmod-root");
    }
    for denied in denied_always {
        assert!(says(denied, "DENIED"), "{denied}: {out}");
    }
    assert!(
        out.contains("root-still True"),
        "{out}\n{}",
        report.render()
    );
    // the same folder, the same inode, whatever the run did to it
    let made = temp.root();
    assert!(made.intact(), "{out}");
    assert!(!root.is_symlink());
    // a link: denied where the sandbox can say so (macOS); under bubblewrap and Landlock a run may
    // make one in the folder (what stops a later run is the sandbox: it cannot read what it leads
    // to, and the agent's own access asks). Moved in from the run's home it is denied under
    // bubblewrap (another mount: a cross-device rename) and allowed under Landlock
    let linked = ["link", "link-below", "link-moved-in"]
        .iter()
        .filter(|l| says(l, "ALLOWED"))
        .count();
    match sb.name() {
        "sandbox-exec" => {
            assert_eq!(linked, 0, "{out}");
            assert!(!root.join("k").exists() && !root.join("moved").exists());
        }
        "bwrap" => {
            assert!(
                says("link", "ALLOWED") && says("link-below", "ALLOWED"),
                "{out}"
            );
            assert!(says("link-moved-in", "DENIED"), "{out}");
        }
        _ => assert!(
            says("link", "ALLOWED") && says("link-below", "ALLOWED"),
            "{out}"
        ),
    }
    // what the lane relies on where a run may make a link: a later run cannot read what it leads
    // to (the sandbox's reach, not the folder's rule)
    if says("link", "ALLOWED") {
        let later = run(
            &ctx,
            &in_chat(
                &temp,
                r#"
import os, tempfile
t = tempfile.gettempdir()
for name in ("k", os.path.join("d", "k")):
    try:
        print("later", name, "READ", os.listdir(os.path.join(t, name)))
    except Exception:
        print("later", name, "DENIED")
"#,
            ),
        )
        .unwrap();
        assert!(
            later.stdout.contains("later k DENIED") && !later.stdout.contains("READ"),
            "{}",
            later.render()
        );
    }
    // the lock a run may have put on the folder is undone before the next run looks at it
    if says("chmod-root", "ALLOWED") {
        let room = temp.root().check_room();
        assert!(room.is_ok(), "{room:?}");
    }
    // a folder holding a link, moved in from a folder the run may write, is the one way left on
    // macOS (probed: a folder's vnode is no link's, and denying a folder's creation in the folder
    // would deny `mkdir` as well): so a path of the folder can lead outside after a run. What
    // stops a later run is the sandbox: it cannot read what the link leads to (the agent's own
    // access to the folder asks, so nothing else follows it card-free)
    if sb.name() == "sandbox-exec" {
        assert!(says("folder-with-link-moved-in", "ALLOWED"), "{out}");
    }
    if says("folder-with-link-moved-in", "ALLOWED") {
        assert!(says("read-through-moved-link", "DENIED"), "{out}");
    }
    // a hard link into the folder: denied by the macOS profile (`file-link`); elsewhere the room
    // look names it and the next run does not see it
    if sb.name() == "sandbox-exec" {
        assert!(says("hard-link-in", "DENIED"), "{out}");
    } else if says("hard-link-in", "ALLOWED") {
        assert!(
            !super::chat_tmp::check_room(&root)
                .unwrap()
                .hard_links
                .is_empty(),
            "{out}"
        );
    }
    assert_eq!(
        fs::read_to_string(outside.path().join("secret.txt")).unwrap(),
        "OUTSIDE-SECRET"
    );
}

/// Gives every run the same secret.
struct Gives;

impl Approver for Gives {
    fn approve(&self, _: &RunCall) -> Result<SecretPairs, Denied> {
        Ok(SecretPairs(vec![(
            "TOKEN".into(),
            "sk-live-Zq93-VALUE".into(),
        )]))
    }
}

/// A run that was given a secret and wrote its value (or a shape of it) into the chat's temp
/// folder, where the chat's other runs read with no card of their own: the file is
/// removed, one line says so (no name, no value), and nothing else of the folder is touched.
#[test]
fn a_file_with_a_runs_secret_in_the_chats_temp_folder_is_removed_and_said_so_in_one_line() {
    let rig = Rig::new();
    let (sb, find) = (Recording::default(), python_only(&rig));
    let temp = ChatTemp::make(&rig.data).unwrap();
    let mut ctx = rig.context(&sb, &find, Settings::default());
    ctx.secrets = Some(&Gives);
    // a file from before the run, with a look-alike (not the value), and the run's own
    fs::write(temp.path().join("earlier.txt"), "kept: not a secret").unwrap();
    let req = Request {
        secrets: vec!["TOKEN".into()],
        ..in_chat(
            &temp,
            "printf '%s' \"$TOKEN\" > \"$TMPDIR/leak.txt\"\n\
             mkdir -p \"$TMPDIR/deep\"\n\
             printf 'x %s y' \"$TOKEN\" | base64 > \"$TMPDIR/deep/b64.txt\"\n\
             printf 'plain output' > \"$TMPDIR/fine.txt\"\n\
             printf '%s' \"$TOKEN\" | head -c 6 > \"$TMPDIR/part.txt\"\n\
             ln -s \"$TMPDIR/leak.txt\" \"$TMPDIR/link\" 2>/dev/null; true",
        )
    };
    let r = run(&ctx, &req).unwrap();
    assert!(r.succeeded(), "{}", r.render());
    assert!(!temp.path().join("leak.txt").exists());
    assert!(!temp.path().join("deep/b64.txt").exists());
    assert!(temp.path().join("fine.txt").exists());
    assert!(temp.path().join("earlier.txt").exists());
    assert_eq!(
        r.notes
            .iter()
            .filter(|n| n.contains("holding a secret's value"))
            .collect::<Vec<_>>(),
        ["2 file(s) holding a secret's value (or unreadable) removed from this chat's temp folder"]
    );
    assert!(!r.render().contains("sk-live-Zq93-VALUE"));
    // a run that was given nothing leaves the folder alone, whatever it wrote
    let plain = rig.context(&sb, &find, Settings::default());
    let r = run(
        &plain,
        &in_chat(
            &temp,
            "printf 'sk-live-Zq93-VALUE' > \"$TMPDIR/unrelated.txt\"",
        ),
    )
    .unwrap();
    assert!(temp.path().join("unrelated.txt").exists());
    assert!(!r.notes.iter().any(|n| n.contains("secret")));
}

/// A file a run changed is found by the file system's change time, which a script cannot set back,
/// and a file over a piece boundary is found too.
#[cfg(unix)]
#[test]
fn the_scan_for_a_secret_follows_no_link_and_sees_a_value_across_a_piece_and_past_a_set_back_time()
{
    use std::time::{Duration, SystemTime};
    let rig = Rig::new();
    let temp = ChatTemp::make(&rig.data).unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("o"), "NEEDLE-VALUE").unwrap();
    std::os::unix::fs::symlink(outside.path().join("o"), temp.path().join("l")).unwrap();
    // 1 MiB of filler, then the value: it starts before the first piece ends
    let mut big = vec![b'a'; (1 << 20) - 5];
    big.extend_from_slice(b"NEEDLE-VALUE");
    fs::write(temp.path().join("big"), &big).unwrap();
    // its modification time set back by the script: its change time is now
    let old = fs::File::options()
        .write(true)
        .open(temp.path().join("big"))
        .unwrap();
    old.set_modified(SystemTime::now() - Duration::from_secs(86_400))
        .unwrap();
    fs::write(temp.path().join("early"), "NEEDLE-VALUE").unwrap();
    let holds = |b: &[u8]| b.windows(12).any(|w| w == b"NEEDLE-VALUE");
    let since = SystemTime::now() - Duration::from_secs(60);
    let scan = temp.root().remove_files_with_secrets(since, 64, &holds);
    assert_eq!((scan.removed, scan.cleared), (2, false));
    assert!(!temp.path().join("big").exists() && !temp.path().join("early").exists());
    // the link and what it leads to stay
    assert!(temp.path().join("l").is_symlink());
    assert!(outside.path().join("o").exists());
    // nothing changed after `since`: nothing is looked at
    fs::write(temp.path().join("late"), "NEEDLE-VALUE").unwrap();
    let after = SystemTime::now() + Duration::from_secs(60);
    assert_eq!(
        temp.root().remove_files_with_secrets(after, 64, &holds),
        SecretScan::default()
    );
    assert!(temp.path().join("late").exists());
}

/// A file or folder NAMED by the value is as much a leak as one that holds it (`temp_list` prints
/// names): removed whatever the entry is, a folder with the whole folder's clearing.
#[cfg(unix)]
#[test]
fn an_entry_named_by_the_secret_is_removed_by_the_scan_as_well() {
    use std::time::{Duration, SystemTime};
    let rig = Rig::new();
    let temp = ChatTemp::make(&rig.data).unwrap();
    let holds = |b: &[u8]| b.windows(5).any(|w| w == b"TOKEN");
    let since = SystemTime::now() - Duration::from_secs(60);
    fs::write(temp.path().join("TOKEN.csv"), "harmless content").unwrap();
    fs::write(temp.path().join("fine.txt"), "kept").unwrap();
    std::os::unix::fs::symlink("fine.txt", temp.path().join("a-TOKEN-link")).unwrap();
    let scan = temp.root().remove_files_with_secrets(since, 16, &holds);
    assert_eq!((scan.removed, scan.cleared), (2, false));
    assert!(!temp.path().join("TOKEN.csv").exists());
    assert!(temp.path().join("a-TOKEN-link").symlink_metadata().is_err());
    assert!(temp.path().join("fine.txt").exists());
    // a folder named by the value cannot be unlinked there: the folder's contents are all cleared
    fs::create_dir_all(temp.path().join("x-TOKEN/inner")).unwrap();
    let scan = temp.root().remove_files_with_secrets(since, 16, &holds);
    assert!(scan.cleared, "{scan:?}");
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
    // a name from before the run is not looked at (the run did not make it)
    fs::write(temp.path().join("old-TOKEN"), "x").unwrap();
    let after = SystemTime::now() + Duration::from_secs(60);
    assert_eq!(
        temp.root().remove_files_with_secrets(after, 16, &holds),
        SecretScan::default()
    );
    assert!(temp.path().join("old-TOKEN").exists());
}

/// The count of runs that hold a secret is shared by every copy of the root and falls on every way
/// a run ends; one that ends with no scan (a panic) leaves the folder tainted, never open and
/// unscanned; a taint keeps the folder exposed until the chat ends.
#[test]
fn the_secret_run_count_is_shared_and_falls_on_every_path() {
    let rig = Rig::new();
    let temp = ChatTemp::make(&rig.data).unwrap();
    let copy = temp.root().clone();
    assert!(!temp.root().secret_run_in_flight());
    let (one, two) = (copy.begin_secret_run(), temp.root().begin_secret_run());
    assert!(temp.root().secret_run_in_flight() && copy.secret_run_in_flight());
    one.settle();
    drop(one);
    assert!(temp.root().secret_run_in_flight(), "one run still holds it");
    two.settle();
    drop(two);
    assert!(!temp.root().secret_run_in_flight() && !temp.root().tainted());
    let held = temp.root().clone();
    let unwound = std::panic::catch_unwind(move || {
        let _run = held.begin_secret_run();
        panic!("a run that fails part way");
    });
    assert!(unwound.is_err());
    assert!(!temp.root().secret_run_in_flight(), "dropped on the unwind");
    assert!(
        temp.root().tainted(),
        "no scan ran: the folder stays closed"
    );
}

/// The agent's `temp_list` and `temp_read` while a run that was given a secret is in flight: refused,
/// and the file the run wrote with the value (and the entry named by it) is gone when it ends,
/// after which the folder reads again.
#[test]
fn the_agents_reads_are_refused_while_a_secret_run_is_in_flight_and_find_no_value_after_it() {
    use super::chat_tmp_files::{list, read, SECRET_RUN};
    let rig = Rig::new();
    let (sb, find) = (Recording::default(), python_only(&rig));
    let temp = ChatTemp::make(&rig.data).unwrap();
    let mut ctx = rig.context(&sb, &find, Settings::default());
    ctx.secrets = Some(&Gives);
    let root = temp.root().clone();
    let watcher = std::thread::spawn(move || {
        for _ in 0..400 {
            if root.secret_run_in_flight() {
                return Some((
                    list(&root, "").unwrap_err(),
                    read(&root, "earlier.txt", None, None).unwrap_err(),
                ));
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        None
    });
    fs::write(temp.path().join("earlier.txt"), "fine").unwrap();
    let req = Request {
        secrets: vec!["TOKEN".into()],
        ..in_chat(
            &temp,
            "sleep 1\n\
             printf '%s' \"$TOKEN\" > \"$TMPDIR/leak.txt\"\n\
             printf x > \"$TMPDIR/$TOKEN\"\n\
             printf 'plain' > \"$TMPDIR/fine.txt\"",
        )
    };
    let r = run(&ctx, &req).unwrap();
    assert!(r.succeeded(), "{}", r.render());
    let seen = watcher.join().unwrap().expect("the run was seen in flight");
    assert_eq!(seen, (SECRET_RUN.to_string(), SECRET_RUN.to_string()));
    // after: the leak and the entry named by the value are gone, the rest reads
    assert!(!temp.root().secret_run_in_flight() && !temp.root().tainted());
    assert!(!temp.path().join("leak.txt").exists());
    let names: Vec<String> = list(temp.root(), "")
        .unwrap()
        .items
        .into_iter()
        .map(|i| i.name)
        .collect();
    assert!(
        names.iter().all(|n| !n.contains("sk-live-Zq93-VALUE")),
        "{names:?}"
    );
    assert!(names.contains(&"fine.txt".to_string()) && names.contains(&"earlier.txt".to_string()));
    assert!(read(temp.root(), "fine.txt", None, None).is_ok());
}

/// A run that was given a secret and is stopped (or fails) after its script wrote the value is
/// scanned too: `run` returns early on the way out, and the folder is never handed back to reads
/// with the value in it.
#[test]
fn a_secret_run_that_is_stopped_after_writing_the_value_is_still_scanned() {
    use super::chat_tmp_files::{list, read};
    use crate::features::scope::{CancelToken, Spawner};
    let rig = Rig::new();
    let (sb, find) = (Recording::default(), python_only(&rig));
    let temp = ChatTemp::make(&rig.data).unwrap();
    let token = CancelToken::default();
    let spawner = Spawner::detached().with_token(token.clone());
    let mut ctx = rig.context(&sb, &find, Settings::default());
    ctx.secrets = Some(&Gives);
    ctx.spawner = &spawner;
    // the Stop comes once the script has written the value, and before it ends
    let (dir, fire) = (temp.path().to_path_buf(), token.clone());
    let stopper = std::thread::spawn(move || {
        for _ in 0..400 {
            if dir.join("leak.txt").is_file() && dir.join("named").exists() {
                fire.cancel();
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        false
    });
    let req = Request {
        secrets: vec!["TOKEN".into()],
        timeout: Duration::from_secs(60),
        ..in_chat(
            &temp,
            "printf '%s' \"$TOKEN\" > \"$TMPDIR/leak.txt\"\n\
             printf x > \"$TMPDIR/$TOKEN\"\n\
             printf x > \"$TMPDIR/named\"\n\
             sleep 30",
        )
    };
    let outcome = run(&ctx, &req);
    assert!(stopper.join().unwrap(), "the script wrote its files");
    assert!(outcome.is_err(), "a stopped run is an error, not a report");
    // the file and the entry named by the value are gone, and the folder reads again
    assert!(!temp.path().join("leak.txt").exists());
    assert!(!temp.path().join("sk-live-Zq93-VALUE").exists());
    assert!(!temp.root().secret_run_in_flight() && !temp.root().tainted());
    assert!(list(temp.root(), "").is_ok());
    assert!(read(temp.root(), "leak.txt", None, None).is_err());
}

/// The scan fails closed: a changed file a script locked is removed (it cannot be shown clean),
/// and when the walk could not look at everything (a folder it cannot open, the entry bound) the
/// folder's whole contents are cleared and it is said, never left half-checked.
#[cfg(unix)]
/// A run of the chat renames the secret file away and puts another file under its name while the
/// scan reads it (`holds` runs mid-read, as such a run could): the name no longer refers to the
/// file that was read, so removing it would leave the secret: the scan fails closed and clears.
#[test]
fn a_secret_file_renamed_away_while_it_is_read_does_not_survive_the_scan() {
    use std::time::{Duration, SystemTime};
    let rig = Rig::new();
    let temp = ChatTemp::make(&rig.data).unwrap();
    let secret = temp.path().join("a.txt");
    fs::write(&secret, "TOKEN").unwrap();
    let moved = temp.path().join("kept.txt");
    let (s, m) = (secret.clone(), moved.clone());
    let swapped = std::cell::Cell::new(false);
    let holds = move |b: &[u8]| {
        let hit = b.windows(5).any(|w| w == b"TOKEN");
        if hit && !swapped.replace(true) {
            fs::rename(&s, &m).unwrap();
            fs::write(&s, "decoy").unwrap();
        }
        hit
    };
    let since = SystemTime::now() - Duration::from_secs(60);
    let scan = temp.root().remove_files_with_secrets(since, 16, &holds);
    assert!(scan.cleared, "{scan:?}");
    assert!(!moved.exists(), "the secret file survived under a new name");
}

#[test]
fn the_scan_for_a_secret_fails_closed_and_clears_the_folder_when_it_could_not_look_at_all_of_it() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, SystemTime};
    let rig = Rig::new();
    let temp = ChatTemp::make(&rig.data).unwrap();
    let holds = |b: &[u8]| b.windows(5).any(|w| w == b"TOKEN");
    let since = SystemTime::now() - Duration::from_secs(60);
    // a leak the script locked: not readable, so not known clean: removed, the rest kept
    let locked = temp.path().join("locked.txt");
    fs::write(&locked, "TOKEN").unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    fs::write(temp.path().join("clean.txt"), "nothing").unwrap();
    let scan = temp.root().remove_files_with_secrets(since, 16, &holds);
    assert_eq!(
        scan,
        SecretScan {
            removed: 1,
            cleared: false,
            clear_failed: false
        }
    );
    assert!(!locked.exists() && temp.path().join("clean.txt").exists());
    // a folder the run locked: the scan cannot look in it, so the contents are all cleared (the
    // leak in it, the clean file, the locked folder itself), and the folder stays
    let hidden = temp.path().join("hidden/inner");
    fs::create_dir_all(&hidden).unwrap();
    fs::write(hidden.join("leak"), "TOKEN").unwrap();
    fs::set_permissions(&hidden, fs::Permissions::from_mode(0o000)).unwrap();
    fs::set_permissions(
        temp.path().join("hidden"),
        fs::Permissions::from_mode(0o000),
    )
    .unwrap();
    let scan = temp.root().remove_files_with_secrets(since, 16, &holds);
    assert!(scan.cleared, "{scan:?}");
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
    // the entry bound: the same, whatever was left unlooked-at
    for i in 0..8 {
        fs::write(temp.path().join(format!("f{i}")), "x").unwrap();
    }
    let cut = temp.root().remove_files_with_secrets_within(
        since,
        16,
        &holds,
        3,
        &super::stage::clear_contents,
    );
    assert!(cut.cleared);
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
    // and a folder that is not the chat's any more: cleared, never walked
    temp.delete();
    assert!(
        temp.root()
            .remove_files_with_secrets(since, 16, &holds)
            .cleared
    );
}

/// When the scan could not look at everything and the clear could not empty the folder (an entry
/// that cannot be listed or removed), the folder is not reported as cleared and reads do not
/// reopen: it is tainted, and the agent's `temp_list` and `temp_read` are refused with the
/// line for a taint.
#[test]
fn a_clear_that_fails_leaves_the_folder_tainted_and_reads_closed() {
    use super::chat_tmp_files::{list, read, TAINTED};
    use std::time::{Duration, SystemTime};
    let rig = Rig::new();
    let temp = ChatTemp::make(&rig.data).unwrap();
    for i in 0..8 {
        fs::write(temp.path().join(format!("f{i}")), "x").unwrap();
    }
    let since = SystemTime::now() - Duration::from_secs(60);
    let holds = |_: &[u8]| false;
    // the entry bound cuts the scan, and the clear fails on one entry
    let scan = temp
        .root()
        .remove_files_with_secrets_within(since, 16, &holds, 3, &|_| false);
    assert!(scan.clear_failed && !scan.cleared, "{scan:?}");
    assert!(temp.root().tainted());
    assert_eq!(list(temp.root(), "").unwrap_err(), TAINTED);
    assert_eq!(read(temp.root(), "f0", None, None).unwrap_err(), TAINTED);
    // a clear that emptied the folder reopens it (no taint)
    let ok = ChatTemp::make(&rig.data).unwrap();
    for i in 0..8 {
        fs::write(ok.path().join(format!("f{i}")), "x").unwrap();
    }
    let scan = ok.root().remove_files_with_secrets_within(
        since,
        16,
        &holds,
        3,
        &super::stage::clear_contents,
    );
    assert!(scan.cleared && !scan.clear_failed && !ok.root().tainted());
    assert!(list(ok.root(), "").is_ok());
}

/// The room is looked at again before the run starts (7): a unix socket made while the card was
/// open leaves the folder out of the run, as one that was there at the first look would.
#[test]
fn a_socket_made_while_the_card_was_open_is_seen_by_the_second_look() {
    struct Binds(
        std::path::PathBuf,
        Mutex<Option<std::os::unix::net::UnixListener>>,
    );
    impl Approver for Binds {
        fn approve(&self, _: &RunCall) -> Result<SecretPairs, Denied> {
            *self.1.lock().unwrap() =
                Some(std::os::unix::net::UnixListener::bind(&self.0).unwrap());
            Ok(SecretPairs::default())
        }
    }
    let rig = Rig::new();
    let (sb, find) = (Recording::default(), python_only(&rig));
    let (_base, temp) = short_temp();
    let binds = Binds(temp.path().join("late.sock"), Mutex::new(None));
    let mut ctx = rig.context(
        &sb,
        &find,
        Settings {
            binary: None,
            network: true,
        },
    );
    ctx.secrets = Some(&binds);
    ctx.ask = true;
    let r = run(&ctx, &in_chat(&temp, "echo hi")).unwrap();
    assert!(
        r.notes.iter().any(|n| n.contains("it holds a unix socket")),
        "{:?}",
        r.notes
    );
    assert!(sb.policies.lock().unwrap()[0].tmp.is_none());
}

/// A chat that ends while a run goes: the run may make the folder again, and the last run of the
/// ended chat to end clears it, so no folder is left behind (6a).
#[test]
fn the_last_run_of_an_ended_chat_clears_the_folder_it_made_again() {
    let rig = Rig::new();
    let (sb, find) = (Recording::default(), python_only(&rig));
    let temp = ChatTemp::make(&rig.data).unwrap();
    let dir = temp.path().to_path_buf();
    let ctx = rig.context(&sb, &find, Settings::default());
    let req = in_chat(
        &temp,
        "sleep 2\nmkdir -p \"$TMPDIR/late\"\necho x > \"$TMPDIR/late/f\"",
    );
    std::thread::scope(|s| {
        s.spawn(|| {
            // the chat's end, while the script sleeps
            std::thread::sleep(Duration::from_millis(900));
            temp.delete();
        });
        // the chat's run lease (`Session::begin_run`) holds the folder for the run
        let lease = temp.root().begin_run();
        let r = run(&ctx, &req).unwrap();
        assert!(r.succeeded(), "{}", r.render());
        drop(lease);
    });
    assert!(!dir.exists(), "no folder is left behind a chat that ended");
}

/// A process of an earlier run could not be ended (the folder is tainted): the next run of the
/// chat is not given the folder, its temp is its own, and its report says so in one line.
#[test]
fn a_run_of_a_chat_whose_folder_was_tainted_gets_a_temp_of_its_own_and_says_so() {
    let rig = Rig::new();
    let (sb, find) = (Recording::default(), python_only(&rig));
    let temp = ChatTemp::make(&rig.data).unwrap();
    let ctx = rig.context(&sb, &find, Settings::default());
    let first = run(&ctx, &in_chat(&temp, "echo hi")).unwrap();
    assert!(first.succeeded(), "{}", first.render());
    assert!(sb.policies.lock().unwrap()[0].tmp.is_some());
    temp.root().taint();
    let r = run(&ctx, &in_chat(&temp, "echo hi")).unwrap();
    assert!(r.succeeded(), "{}", r.render());
    assert!(
        sb.policies.lock().unwrap()[1].tmp.is_none(),
        "the folder is not the run's"
    );
    assert!(
        r.notes
            .iter()
            .any(|n| n.contains("an earlier run could not be stopped")),
        "{:?}",
        r.notes
    );
}

/// A sandbox that cannot end every process of a run (Landlock alone: the process group only) does
/// not share the chat's folder, a survivor could write a secret into it after the scan and
/// nothing would say so: the run keeps a temp of its own and the answer says why. bubblewrap (its
/// process namespace) and macOS (the sweep, then the taint) keep sharing.
#[test]
fn a_sandbox_that_cannot_end_every_process_does_not_share_the_chats_temp_folder() {
    let rig = Rig::new();
    let find = python_only(&rig);
    let temp = ChatTemp::make(&rig.data).unwrap();
    for (named, shared) in [("landlock", false), ("bwrap", true), ("sandbox-exec", true)] {
        let sb = Recording {
            named,
            ..Default::default()
        };
        let r = run(
            &rig.context(&sb, &find, Settings::default()),
            &in_chat(&temp, "echo hi"),
        )
        .unwrap();
        assert!(r.succeeded(), "{named}: {}", r.render());
        assert_eq!(
            sb.policies.lock().unwrap()[0].tmp.is_some(),
            shared,
            "{named}"
        );
        let expect: &[&str] = if shared {
            &[]
        } else {
            &["this chat's temp folder is not this run's, so its temp is its own: this machine's sandbox cannot end every process of a run (install bubblewrap)"]
        };
        assert_eq!(r.notes, expect, "{named}");
    }
}

/// The card's information row says the run is given the chat's temp folder only when it is: not
/// on a sandbox that cannot share it, not for a folder with a socket in it.
#[test]
fn the_cards_temp_row_is_set_only_when_the_run_can_have_the_folder() {
    let rig = Rig::new();
    let find = python_only(&rig);
    let (_base, temp) = short_temp();
    let online = Settings {
        binary: None,
        network: true,
    };
    let row = |named: &'static str| {
        let sb = Recording {
            named,
            ..Default::default()
        };
        let asked = Asked::default();
        let mut ctx = rig.context(&sb, &find, online.clone());
        ctx.secrets = Some(&asked);
        ctx.ask = true;
        run(&ctx, &in_chat(&temp, "echo hi")).unwrap();
        let seen = asked.0.lock().unwrap();
        seen[0].2.chat_temp
    };
    assert!(row("bwrap"));
    assert!(!row("landlock"));
    let _listener = std::os::unix::net::UnixListener::bind(temp.path().join("s.sock")).unwrap();
    assert!(!row("bwrap"));
}

/// A run that locked the folder's root (`chmod 0`, which only the macOS profile denies) does not
/// take the shared temp from the chat's later runs: the room look puts the mode back and the run
/// gets the folder, not a refusal.
#[test]
fn a_root_a_run_locked_is_unlocked_and_the_next_run_still_has_the_folder() {
    use std::os::unix::fs::PermissionsExt;
    let rig = Rig::new();
    let find = python_only(&rig);
    let temp = ChatTemp::make(&rig.data).unwrap();
    fs::write(temp.path().join("kept"), "x").unwrap();
    fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o000)).unwrap();
    let sb = Recording {
        named: "bwrap",
        ..Default::default()
    };
    let r = run(
        &rig.context(&sb, &find, Settings::default()),
        &in_chat(&temp, "echo hi"),
    )
    .unwrap();
    assert!(r.succeeded() && r.notes.is_empty(), "{}", r.render());
    assert!(sb.policies.lock().unwrap()[0].tmp.is_some());
    assert!(temp.path().join("kept").exists());
}

/// A run's result never carries the chat's temp folder path (ADR 2026-12-18): every spelling of
/// it in the output, the error text and the hint becomes `$TMPDIR`, the rest of the path stays (it
/// is the relative path `temp_read` takes), and a secret printed in the same output is still
/// `[NAME]`.
#[test]
fn a_run_that_prints_its_temp_folder_path_gets_tmpdir_and_a_secret_beside_it_is_still_redacted() {
    let rig = Rig::new();
    let (sb, find) = (Recording::default(), python_only(&rig));
    let temp = ChatTemp::make(&rig.data).unwrap();
    let dir = temp.path().to_str().unwrap().to_string();
    // every spelling the system knows: as made, and the firmlink form where there is one (only
    // macOS has it: elsewhere `/System/Volumes/Data{dir}` is not a spelling of the folder)
    let firmlink = if cfg!(target_os = "macos") {
        format!("echo \"data /System/Volumes/Data{dir}/y\"; ")
    } else {
        String::new()
    };
    let code = format!(
        "echo \"$TMPDIR\"; echo \"$TMPDIR/out/a.csv\"; echo \"file {dir}/x.txt\"; \
         {firmlink}echo \"secret $TOKEN\"; echo \"in {dir}/err\" >&2; \
         echo ok > \"$TMPDIR/note.txt\"; echo \"path in the file: $TMPDIR\" > \"$TMPDIR/p.txt\""
    );
    let mut ctx = rig.context(&sb, &find, Settings::default());
    ctx.secrets = Some(&Gives);
    let req = Request {
        secrets: vec!["TOKEN".into()],
        ..in_chat(&temp, &code)
    };
    let r = run(&ctx, &req).unwrap();
    assert!(r.succeeded(), "{}", r.render());
    let shown = r.render();
    assert!(!shown.contains(&dir), "{shown}");
    assert!(!shown.contains(temp.path().file_name().unwrap().to_str().unwrap()));
    let lines: Vec<&str> = r.stdout.lines().collect();
    assert_eq!(lines[0], "$TMPDIR");
    assert_eq!(lines[1], "$TMPDIR/out/a.csv");
    assert_eq!(lines[2], "file $TMPDIR/x.txt");
    let secret_at = if cfg!(target_os = "macos") {
        assert_eq!(lines[3], "data $TMPDIR/y");
        4
    } else {
        3
    };
    // the secret is still `[NAME]`, in the same output
    assert_eq!(lines[secret_at], "secret [TOKEN]");
    assert!(
        r.stderr.contains("in $TMPDIR/err") && !r.stderr.contains(&dir),
        "{}",
        r.stderr
    );
    // a path is no secret: the files holding it stay (the scan for a leaked value skips it), and
    // the run says nothing of removed files
    for name in ["note.txt", "p.txt"] {
        assert!(temp.path().join(name).exists(), "{name} was removed");
    }
    assert!(
        !shown.contains("removed from this chat's temp folder"),
        "{shown}"
    );
}

/// A run with no secret: the path is the only thing redacted, and nothing is scanned or removed.
#[test]
fn a_run_with_no_secret_redacts_the_path_and_removes_no_file_holding_it() {
    let rig = Rig::new();
    let (sb, find) = (Recording::default(), python_only(&rig));
    let temp = ChatTemp::make(&rig.data).unwrap();
    let ctx = rig.context(&sb, &find, Settings::default());
    let r = run(
        &ctx,
        &in_chat(&temp, "echo \"$TMPDIR\" | tee \"$TMPDIR/p.txt\""),
    )
    .unwrap();
    assert_eq!(r.stdout, "$TMPDIR\n", "{}", r.render());
    assert_eq!(
        fs::read_to_string(temp.path().join("p.txt"))
            .unwrap()
            .trim(),
        temp.path().to_str().unwrap()
    );
    // a run of no chat has no such path to hide: nothing is rewritten
    let plain = run(&ctx, &request("echo \"$TMPDIR\"")).unwrap();
    assert!(
        plain.stdout.trim().starts_with(rig.data.to_str().unwrap()),
        "{}",
        plain.stdout
    );
}

/// Writer's own lines that named the folder say `$TMPDIR`, never the path.
#[test]
fn writers_own_lines_about_the_folder_never_name_its_path() {
    let (_d, data) = {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().canonicalize().unwrap();
        (d, p)
    };
    let temp = ChatTemp::make(&data).unwrap();
    let dir = temp.path().to_str().unwrap().to_string();
    for line in [
        super::chat_tmp::REPLACED.to_string(),
        super::run::TMP_HINT.to_string(),
        super::chat_tmp::check_room_within(temp.path(), 0, 0)
            .err()
            .unwrap_or_default(),
    ] {
        assert!(!line.contains(&dir), "{line}");
    }
    fs::write(temp.path().join("f"), vec![1u8; 4096]).unwrap();
    let full = super::chat_tmp::check_room_within(temp.path(), 1, 10).unwrap_err();
    assert!(full.contains("$TMPDIR") && !full.contains(&dir), "{full}");
}
