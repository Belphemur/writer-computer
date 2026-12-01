//! `config_write` against the real `git`: the same sequence of operations on two repositories, one
//! driven by git and one by gix (in a hermetic child, `test_child`), must leave the same
//! `git config --local --list` and the same refs, and git must still read what gix wrote.

use super::test_child::{arg, env, git, have_git, in_child};
use std::path::{Path, PathBuf};

const CHILD: &str = "git::config_write_tests::config_child";

/// The child: `op|root|args…`, run by gix in the parent's hermetic environment.
#[test]
fn config_child() {
    let Some(arg) = arg() else {
        return;
    };
    let mut parts = arg.split('|');
    let (op, root) = (parts.next().unwrap(), PathBuf::from(parts.next().unwrap()));
    let rest: Vec<&str> = parts.collect();
    let done = match op {
        "url" => {
            match super::config_write::remote_url(&root, rest[0]) {
                Ok(url) => println!("URL|{}", url.unwrap_or_else(|| "none".into())),
                Err(e) => println!("ERR|{e}"),
            }
            return;
        }
        "set_remote" => super::config_write::set_remote(&root, "origin", rest[0]),
        "tracking" => super::config_write::set_tracking(&root, rest[0], "origin"),
        "remove" => super::config_write::remove_remote(&root, "origin"),
        other => panic!("unknown op {other}"),
    };
    match done {
        Ok(()) => println!("OK"),
        Err(e) => println!("ERR|{e}"),
    }
}

fn gix_op(env_extra: &[(&str, String)], op: &str, root: &Path, rest: &str) {
    let got = in_child(CHILD, env_extra, &format!("{op}|{}|{rest}", root.display()));
    assert!(got.lines().any(|l| l == "OK"), "{op}: {got}");
}

/// A repository with one commit on `main`, and two tracking refs of `origin` and one of `upstream`.
fn repo(base: &Path, name: &str, env: &[(String, String)]) -> PathBuf {
    let root = base.join(name);
    std::fs::create_dir_all(&root).unwrap();
    git(env, &root, &["init", "-q", "-b", "main"]);
    git(
        env,
        &root,
        &[
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@example.test",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "x",
        ],
    );
    git(
        env,
        &root,
        &["config", "--local", "branch.main.rebase", "true"],
    );
    git(
        env,
        &root,
        &["config", "--local", "branch.other.remote", "upstream"],
    );
    root
}

fn snapshot(env: &[(String, String)], root: &Path) -> (String, String) {
    (
        git(env, root, &["config", "--local", "--list"]),
        git(env, root, &["for-each-ref", "--format=%(refname)"]),
    )
}

fn same(env: &[(String, String)], a: &Path, b: &Path, step: &str) {
    assert_eq!(snapshot(env, a), snapshot(env, b), "{step}");
}

#[test]
fn remote_edits_leave_the_config_and_refs_git_leaves() {
    if !have_git() {
        eprintln!("skipped: no git binary");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let genv = env(&home, &[]);
    let a = repo(tmp.path(), "by-git", &genv);
    let b = repo(tmp.path(), "by-gix", &genv);
    // each gix call runs in its own hermetic child over the same HOME
    let over = [("HOME", home.display().to_string())];
    let child = |op: &str, rest: &str| gix_op(&over, op, &b, rest);

    for url in ["git@example.test:me/v.git", "https://example.test/me/v.git"] {
        let verb = if url.starts_with("git@") {
            "add"
        } else {
            "set-url"
        };
        git(&genv, &a, &["remote", verb, "origin", url]);
        child("set_remote", url);
        same(&genv, &a, &b, url);
    }
    for root in [&a, &b] {
        let cfg = root.join(".git/config");
        let mut t = std::fs::read_to_string(&cfg).unwrap();
        t.push_str("[branch \"y\"]\n\t# keep me\n\tremote = origin\n\tmerge = refs/heads/y\n");
        t.push_str("[branch \"x\"]\n\tremote = origin\n\tmerge = refs/heads/x\n");
        std::fs::write(&cfg, t).unwrap();
        for (key, value) in [
            ("branch.main.pushRemote", "origin"),
            ("branch.other.pushRemote", "upstream"),
            ("remote.pushDefault", "origin"),
        ] {
            git(&genv, root, &["config", "--local", key, value]);
        }
    }
    git(
        &genv,
        &a,
        &["config", "--local", "branch.main.remote", "origin"],
    );
    git(
        &genv,
        &a,
        &["config", "--local", "branch.main.merge", "refs/heads/main"],
    );
    child("tracking", "main");
    same(&genv, &a, &b, "tracking");

    for root in [&a, &b] {
        let head = git(&genv, root, &["rev-parse", "HEAD"]);
        let head = head.trim();
        for r in ["origin/main", "origin/feature", "upstream/main"] {
            git(
                &genv,
                root,
                &["update-ref", &format!("refs/remotes/{r}"), head],
            );
        }
        git(&genv, root, &["pack-refs", "--all"]);
        git(
            &genv,
            root,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ],
        );
        git(
            &genv,
            root,
            &["update-ref", "refs/remotes/origin/loose", head],
        );
    }
    same(&genv, &a, &b, "refs");

    git(&genv, &a, &["remote", "remove", "origin"]);
    child("remove", "");
    same(&genv, &a, &b, "remove");
    let (config, refs) = snapshot(&genv, &b);
    assert!(!config.contains("remote.origin") && !config.contains("branch.main.remote"));
    assert!(!config.contains("branch.main.pushremote") && !config.contains("remote.pushdefault"));
    assert!(
        config.contains("branch.other.pushremote=upstream"),
        "{config}"
    );
    // a header the unset empties goes (`branch "x"`), one with a comment stays (`branch "y"`);
    // git's own choice for an empty `[remote]` at the end of the file depends on its position,
    // which is why the lists and refs are compared, not the file text
    let text = std::fs::read_to_string(b.join(".git/config")).unwrap();
    assert!(
        text.contains(
            "[branch \"y\"]
	# keep me"
        ) && !text.contains("branch \"x\"")
    );
    assert!(
        config.contains("branch.main.rebase=true")
            && config.contains("branch.other.remote=upstream")
    );
    assert_eq!(refs.trim(), "refs/heads/main\nrefs/remotes/upstream/main");
    // git still reads the file gix wrote, and the lock is gone
    git(&genv, &b, &["remote", "-v"]);
    assert!(!b.join(".git/config.lock").exists());
}

#[test]
fn the_remote_url_applies_insteadof_and_the_stored_one_stays_as_written() {
    if !have_git() {
        eprintln!("skipped: no git binary");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let global = home.join("rules.gitconfig");
    std::fs::write(
        &global,
        "[url \"ssh://git.example.test/\"]\n\tinsteadOf = gh:\n",
    )
    .unwrap();
    let over = [
        ("HOME", home.display().to_string()),
        ("GIT_CONFIG_GLOBAL", global.display().to_string()),
    ];
    let genv = env(&home, &over);
    let a = repo(tmp.path(), "by-git", &genv);
    let b = repo(tmp.path(), "by-gix", &genv);
    git(&genv, &a, &["remote", "add", "origin", "gh:me/v.git"]);
    gix_op(&over, "set_remote", &b, "gh:me/v.git");
    same(&genv, &a, &b, "stored literally");
    assert!(snapshot(&genv, &b)
        .0
        .contains("remote.origin.url=gh:me/v.git"));
    let want = format!(
        "URL|{}",
        git(&genv, &b, &["remote", "get-url", "origin"]).trim()
    );
    assert_eq!(want, "URL|ssh://git.example.test/me/v.git");
    let got = in_child(CHILD, &over, &format!("url|{}|origin", b.display()));
    assert!(got.lines().any(|l| l == want), "{got}");
    let none = in_child(CHILD, &over, &format!("url|{}|nowhere", b.display()));
    assert!(none.lines().any(|l| l == "URL|none"), "{none}");
}

/// `config --get-all` of the remote's URL in a repository gix wrote: one value, the new one.
fn urls(env: &[(String, String)], root: &Path) -> String {
    git(env, root, &["config", "--get-all", "remote.origin.url"])
        .trim()
        .to_string()
}

#[test]
fn set_url_changes_the_section_that_holds_it_and_never_adds_a_second_value() {
    if !have_git() {
        eprintln!("skipped: no git binary");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let genv = env(&home, &[]);
    let over = [("HOME", home.display().to_string())];
    let root = repo(tmp.path(), "r", &genv);
    git(
        &genv,
        &root,
        &["remote", "add", "origin", "https://example.test/old.git"],
    );
    // a later `[remote "origin"]` section without a url (a hand-edited file)
    let cfg = root.join(".git/config");
    let mut text = std::fs::read_to_string(&cfg).unwrap();
    text.push_str("[remote \"origin\"]\n\tprune = true\n");
    std::fs::write(&cfg, text).unwrap();
    gix_op(&over, "set_remote", &root, "https://example.test/new.git");
    assert_eq!(urls(&genv, &root), "https://example.test/new.git");
    assert_eq!(
        git(&genv, &root, &["remote", "get-url", "origin"]).trim(),
        "https://example.test/new.git"
    );
    assert_eq!(
        git(&genv, &root, &["config", "--get", "remote.origin.prune"]).trim(),
        "true"
    );
}

#[test]
fn a_remote_defined_in_an_included_file_is_refused_not_shadowed() {
    if !have_git() {
        eprintln!("skipped: no git binary");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let genv = env(&home, &[]);
    let over = [("HOME", home.display().to_string())];
    let root = repo(tmp.path(), "r", &genv);
    std::fs::write(
        root.join(".git/shared.cfg"),
        "[remote \"origin\"]\n\turl = https://example.test/included.git\n",
    )
    .unwrap();
    git(
        &genv,
        &root,
        &["config", "--local", "include.path", "shared.cfg"],
    );
    let before = std::fs::read_to_string(root.join(".git/config")).unwrap();
    let got = in_child(
        CHILD,
        &over,
        &format!("set_remote|{}|https://example.test/new.git", root.display()),
    );
    assert!(got.lines().any(|l| l.starts_with("ERR|")), "{got}");
    assert!(got.contains("outside this repository"), "{got}");
    assert_eq!(
        std::fs::read_to_string(root.join(".git/config")).unwrap(),
        before
    );
}

#[test]
fn an_unreadable_url_is_an_error_and_a_remote_with_one_can_still_be_removed() {
    use super::transport::{Exec, Transport};
    let tmp = tempfile::tempdir().unwrap();
    super::repo::ISOLATED.with(|i| i.set(true));
    super::repo::Repo::init(tmp.path()).unwrap();
    let cfg = tmp.path().join(".git/config");
    let mut text = std::fs::read_to_string(&cfg).unwrap();
    text.push_str("[remote \"origin\"]\n\turl = ssh://\n[branch \"main\"]\n\tremote = origin\n\tmerge = refs/heads/main\n");
    std::fs::write(&cfg, text).unwrap();
    let exec = Exec::new(crate::features::scope::Spawner::detached());
    let t = Transport {
        exec: &exec,
        root: tmp.path(),
        helper: None,
        secrets: Vec::new(),
    };
    assert!(t.try_remote_url().is_err(), "not read as no remote");
    assert_eq!(
        t.remote_url(),
        None,
        "the looking-only form logs and reads as none"
    );
    t.remove_remote().unwrap();
    let left = std::fs::read_to_string(&cfg).unwrap();
    assert!(
        !left.contains("ssh://") && !left.contains("remote = origin"),
        "{left}"
    );
    assert_eq!(t.try_remote_url().unwrap(), None);
}

#[test]
fn removing_from_something_that_is_not_a_repository_or_a_readable_config_fails() {
    use super::transport::{Exec, Transport};
    super::repo::ISOLATED.with(|i| i.set(true));
    let exec = Exec::new(crate::features::scope::Spawner::detached());
    let plain = tempfile::tempdir().unwrap();
    let t = Transport {
        exec: &exec,
        root: plain.path(),
        helper: None,
        secrets: Vec::new(),
    };
    assert!(t.remove_remote().is_err(), "no repository");
    let broken = tempfile::tempdir().unwrap();
    super::repo::Repo::init(broken.path()).unwrap();
    let cfg = broken.path().join(".git/config");
    std::fs::write(&cfg, "[remote \"origin\"\n\turl = x\n").unwrap();
    let t = Transport {
        exec: &exec,
        root: broken.path(),
        helper: None,
        secrets: Vec::new(),
    };
    assert!(
        t.remove_remote().is_err(),
        "a config that does not parse is not 'nothing to remove'"
    );
    assert_eq!(
        std::fs::read_to_string(&cfg).unwrap(),
        "[remote \"origin\"\n\turl = x\n"
    );
}

/// A `.git/config` that is a symlink is followed and its target rewritten, as git does.
#[cfg(unix)]
#[test]
fn a_symlinked_config_is_followed_not_replaced() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    super::repo::ISOLATED.with(|i| i.set(true));
    let root = tmp.path().join("r");
    std::fs::create_dir_all(&root).unwrap();
    super::repo::Repo::init(&root).unwrap();
    let real = tmp.path().join("real.config");
    std::fs::rename(root.join(".git/config"), &real).unwrap();
    std::os::unix::fs::symlink(&real, root.join(".git/config")).unwrap();
    super::config_write::set_remote(&root, "origin", "https://example.test/v.git").unwrap();
    assert!(std::fs::symlink_metadata(root.join(".git/config"))
        .unwrap()
        .file_type()
        .is_symlink());
    assert!(std::fs::read_to_string(&real)
        .unwrap()
        .contains("url = https://example.test/v.git"));
}

#[test]
fn several_urls_are_refused_as_git_refuses() {
    if !have_git() {
        eprintln!("skipped: no git binary");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let genv = env(&home, &[]);
    let over = [("HOME", home.display().to_string())];
    let root = repo(tmp.path(), "r", &genv);
    git(
        &genv,
        &root,
        &["remote", "add", "origin", "https://example.test/a.git"],
    );
    git(
        &genv,
        &root,
        &[
            "config",
            "--local",
            "--add",
            "remote.origin.url",
            "https://example.test/b.git",
        ],
    );
    let before = std::fs::read_to_string(root.join(".git/config")).unwrap();
    let got = in_child(
        CHILD,
        &over,
        &format!("set_remote|{}|https://example.test/c.git", root.display()),
    );
    assert!(got.contains("multiple values"), "{got}");
    assert_eq!(
        std::fs::read_to_string(root.join(".git/config")).unwrap(),
        before
    );
    // and so does git
    let out = std::process::Command::new("git")
        .args(["remote", "set-url", "origin", "https://example.test/c.git"])
        .current_dir(&root)
        .env_clear()
        .envs(genv.iter().map(|(k, v)| (k, v)))
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .output()
        .unwrap();
    assert!(!out.status.success());
}
