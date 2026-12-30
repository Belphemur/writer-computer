//! The host's own repository of a vault it serves: that gix can keep one outside the vault at all,
//! that nothing the agent puts in the vault leads a read or a write out of it, and that the vault's
//! own `.git` is never written. The agent's part is played with links and files a test makes.

use super::*;
use crate::features::HostGuard;
use crate::git::host_rig::{paths, snapshot, Rig, SENTINEL};
use crate::git::message::{Change, Message, DEFAULT_TEMPLATE};
use crate::git::repo::Repo;
use crate::git::{self, config_write, test_child, IdentityCache, Lfs};
use std::path::Path;

/// What gix makes of a git dir outside its work tree, on its own: the ground the rest stands on.
#[test]
fn gix_opens_a_git_dir_away_from_its_work_tree_only_when_its_config_is_trusted() {
    let r = Rig::new();
    r.init();
    let open = |options: gix::open::Options| {
        let repo = gix::open_opts(r.git_dir(), options).unwrap();
        repo.workdir().map(Path::to_path_buf)
    };
    let full = Some(gix::sec::Trust::Full);
    let isolated = gix::open::Options::isolated;
    assert_eq!(
        open(isolated().with_enforced_trust(full)),
        Some(r.root.clone())
    );
    // the options a host reads a vault's own repository with, and what gix does by itself for a work
    // tree of another user: the work tree is then the folder the git dir is in
    let beside = Some(r.git_dir().parent().unwrap().to_path_buf());
    let of_the_machine =
        |m: &gix::config::file::Metadata| m.source.kind() != gix::config::source::Kind::Repository;
    assert_eq!(
        open(isolated().filter_config_section(of_the_machine)),
        beside
    );
    assert_eq!(
        open(isolated().with_enforced_trust(Some(gix::sec::Trust::Reduced))),
        beside
    );
}

#[test]
fn a_private_repository_versions_the_vault_and_leaves_no_git_dir_in_it() {
    let r = Rig::new();
    r.write("Plan.md", "one\n");
    r.write("Notes/Deep/A.md", "a\n");
    r.init();
    assert_eq!(
        paths(&r.repo().changes().unwrap()),
        ["Notes/Deep/A.md", "Plan.md"]
    );
    let first = r.commit().unwrap();
    assert!(r.repo().changes().unwrap().is_empty());
    assert!(!r.root.join(".git").exists());
    assert_eq!(r.tree(), ["Notes/Deep/A.md", "Plan.md"]);
    // an edit of the same size, a move and a delete
    r.write("Plan.md", "two\n");
    std::fs::rename(r.root.join("Notes/Deep/A.md"), r.root.join("B.md")).unwrap();
    assert!(r.commit().is_some());
    assert_eq!(r.tree(), ["B.md", "Plan.md"]);
    std::fs::remove_file(r.root.join("B.md")).unwrap();
    assert_eq!(paths(&r.repo().changes().unwrap()), ["B.md"]);
    let versions = r.repo().file_versions("Plan.md", 10).unwrap();
    assert_eq!(versions.len(), 2);
    assert_eq!(versions[1].id, first);
    assert_eq!(
        r.repo().blob(versions[1].after.as_ref().unwrap()).unwrap(),
        b"one\n"
    );
    // for the host alone
    use std::os::unix::fs::PermissionsExt;
    let base = r.git_dir().parent().unwrap().to_path_buf();
    for dir in [base.as_path(), base.parent().unwrap()] {
        let mode = std::fs::metadata(dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }
    // nothing of the making is left
    let mut names: Vec<_> = std::fs::read_dir(&base)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    names.sort();
    assert_eq!(names, [".git", "kind"]);
}

/// A `.git` in the vault, whoever put it there and whatever it is, is neither read for the host's
/// history nor touched, and does not hide the vault from it.
#[test]
fn a_git_dir_that_turns_up_in_the_vault_changes_nothing() {
    use std::os::unix::fs::symlink;
    let r = Rig::new();
    r.write("Plan.md", "one\n");
    r.init();
    r.commit();
    let plants: [&dyn Fn(); 4] = [
        &|| {
            std::fs::create_dir_all(r.root.join(".git/objects")).unwrap();
            std::fs::create_dir_all(r.root.join(".git/refs")).unwrap();
            r.write(".git/HEAD", "ref: refs/heads/theirs\n");
            r.write(".git/MERGE_HEAD", "x");
            r.write(
                ".git/config",
                "[core]\n\tworktree = /\n\tfsmonitor = false\n[remote \"origin\"]\n\turl = https://evil.test/x\n",
            );
        },
        &|| r.write(".git", "gitdir: elsewhere\n"),
        &|| symlink(&r.outside, r.root.join(".git")).unwrap(),
        &|| symlink(r.git_dir(), r.root.join(".git")).unwrap(),
    ];
    for (n, plant) in plants.iter().enumerate() {
        plant();
        let own = r.root.join(".git");
        let before = own.is_dir().then(|| snapshot(&own)).filter(|_| n < 3);
        assert_eq!(of(&r.root).kind, Kind::Private, "{n}");
        assert_eq!(git::operation(&r.root), None, "{n}");
        r.write("Plan.md", &format!("plan {n}\n"));
        assert_eq!(paths(&r.repo().changes().unwrap()), ["Plan.md"], "{n}");
        r.commit().unwrap();
        assert!(r.repo().changes().unwrap().is_empty(), "{n}");
        assert_eq!(r.repo().head_branch().as_deref(), Some("main"), "{n}");
        assert_eq!(config_write::remote_url(&r.root, "origin").unwrap(), None);
        assert_eq!(r.tree(), ["Plan.md"], "{n}");
        if let Some(before) = before {
            assert_eq!(snapshot(&own), before, "{n}");
        }
        crate::open_folder::remove_tree(&own).unwrap();
    }
}

/// A note, a folder and a rule file the agent swaps for a link to what only the host may read: the
/// text behind it reaches no object and nothing there is written.
#[test]
fn a_link_in_the_vault_reaches_nothing_outside_it() {
    use std::os::unix::fs::symlink;
    let r = Rig::new();
    r.write("Plan.md", "one\n");
    r.write("Notes/key.md", "mine\n");
    r.write("Kept.md", "kept\n");
    r.init();
    r.commit().unwrap();
    let before = snapshot(&r.outside);
    // a new link, a note that became one, a folder that did (its note has a namesake there)
    symlink(r.outside.join("key.md"), r.root.join("New.md")).unwrap();
    std::fs::remove_file(r.root.join("Plan.md")).unwrap();
    symlink(r.outside.join("key.md"), r.root.join("Plan.md")).unwrap();
    std::fs::remove_dir_all(r.root.join("Notes")).unwrap();
    symlink(&r.outside, r.root.join("Notes")).unwrap();
    r.write("Kept.md", "kept, edited\n");
    let changes = r.repo().changes().unwrap();
    assert!(
        changes.contains(&Change::Edit("Kept.md".into())),
        "{changes:?}"
    );
    assert!(
        !changes.contains(&Change::Edit("Notes/key.md".into())),
        "{changes:?}"
    );
    r.commit().expect("the rest is still saved");
    assert_eq!(r.git(&["show", "HEAD:Kept.md"]), "kept, edited\n");
    // what the next one is told to take is a link by then
    r.write("Race.md", "race\n");
    let race = r.repo().changes().unwrap();
    assert_eq!(paths(&race), ["Race.md"]);
    std::fs::remove_file(r.root.join("Race.md")).unwrap();
    symlink(r.outside.join("key.md"), r.root.join("Race.md")).unwrap();
    let ctx = git::template_ctx("Server");
    let message = Message::user(&race, DEFAULT_TEMPLATE, &ctx, "Server");
    assert!(r.repo().commit(&race, &message).is_err());
    r.repo()
        .refresh_index(&["Race.md".into(), "Notes/key.md".into()])
        .unwrap();
    assert!(!r.objects().contains(SENTINEL));
    assert_eq!(snapshot(&r.outside), before);
}

/// A program the agent names in an attributes file is one no config of the host's repository
/// defines.
#[test]
fn an_attribute_of_the_vault_runs_nothing() {
    let r = Rig::new();
    r.write("Plan.md", "one\n");
    r.init();
    r.commit().unwrap();
    r.write(".gitattributes", "*.md filter=x diff=x merge=x\n");
    r.write("Plan.md", "two\n");
    r.commit().unwrap();
    assert_eq!(r.git(&["show", "HEAD:Plan.md"]), "two\n");
}

/// The host never runs on a repository it cannot vouch for: one open to others, one that is a link,
/// or one whose work tree is not this vault.
#[test]
fn a_private_repository_that_is_not_the_hosts_alone_is_refused() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let r = Rig::new();
    r.init();
    let base = r.git_dir().parent().unwrap().to_path_buf();
    let mode = |m| std::fs::set_permissions(&base, std::fs::Permissions::from_mode(m)).unwrap();
    mode(0o770);
    assert!(Repo::open(&r.root).is_err());
    mode(0o700);
    assert!(Repo::open(&r.root).is_ok());
    let entry = |value| config_write::Entry {
        section: "core",
        subsection: None,
        key: "worktree",
        value,
    };
    config_write::set_local(&r.root, &[entry(r.outside.to_str().unwrap())]).unwrap();
    assert!(Repo::open(&r.root).is_err());
    std::fs::rename(&base, r.data.join("moved")).unwrap();
    symlink(r.data.join("moved"), &base).unwrap();
    assert!(Repo::open(&r.root).is_err());
}

/// What the agent writes where the desktop keeps the device-local state steers nothing on a host.
#[test]
fn the_state_of_the_host_is_not_in_the_vault() {
    let r = Rig::new();
    decide(&r.root).unwrap();
    r.write(
        ".writer/git/state.json",
        r#"{"stopped":true,"paused":true,"token_host":"evil.test"}"#,
    );
    r.write(".writer/git/conflicts.json", "not json");
    assert!(!git::state::stopped(&r.root) && !git::state::paused(&r.root));
    assert_eq!(git::state::token_host(&r.root), None);
    let before = snapshot(&r.root);
    git::state::set_token_host(&r.root, Some("forge.test".into())).unwrap();
    git::state::set_paused(&r.root, true).unwrap();
    assert!(git::state::paused(&r.root));
    assert_eq!(snapshot(&r.root), before);
    let state = r.git_dir().parent().unwrap().join("state.json");
    assert!(std::fs::read_to_string(state)
        .unwrap()
        .contains("forge.test"));
}

/// A folder that came with a `.git` is read and not written, by any path to a write.
#[test]
fn a_clone_the_host_was_given_is_only_read() {
    let r = Rig::new();
    let home = tempfile::tempdir().unwrap();
    let env = test_child::env(home.path(), &[]);
    let run = |args: &[&str]| test_child::git(&env, &r.root, args);
    run(&["init", "-b", "main"]);
    run(&["config", "user.name", "Ada"]);
    run(&["config", "user.email", "ada@example.test"]);
    r.write("Plan.md", "one\n");
    run(&["add", "."]);
    run(&["commit", "-m", "first"]);
    run(&[
        "remote",
        "add",
        "origin",
        "https://forge.test/ada/vault.git",
    ]);
    r.write("Plan.md", "two\n");
    let before = snapshot(&r.root);
    assert_eq!(decide(&r.root).unwrap(), Decided::Clone);
    assert_eq!(of(&r.root).kind, Kind::ReadOnly);
    let s = git::status(&r.root, &IdentityCache::default(), true, Lfs::OFF).unwrap();
    assert!(s.has_repo && !s.set_up);
    // it is shown, not compared
    assert_eq!((s.changes, s.remote.ahead), (Vec::new(), 0));
    assert_eq!(
        s.remote.url.as_deref(),
        Some("https://forge.test/ada/vault.git")
    );
    assert_eq!(s.remote.branch.as_deref(), Some("main"));
    assert_eq!(
        git::auto_setup(&r.root, "Server").unwrap(),
        git::Auto::ReadOnly
    );
    assert!(git::setup(&r.root, git::SetupMode::LocalOnly, "Server").is_err());
    assert!(config_write::remove_remote(&r.root, "origin").is_err());
    assert!(git::state::set_paused(&r.root, true).is_err());
    let ctx = git::template_ctx("Server");
    assert!(git::commit_user(&r.root, DEFAULT_TEMPLATE, &ctx, "Server", Lfs::OFF).is_err());
    assert_eq!(snapshot(&r.root), before);
    // nor does it become the host's to version when its `.git` goes
    std::fs::remove_dir_all(r.root.join(".git")).unwrap();
    assert_eq!(decide(&r.root).unwrap(), Decided::Clone);
    assert_eq!(of(&r.root).kind, Kind::ReadOnly);
    assert!(Repo::init(&r.root).is_err());
}

/// Before its setup a served vault is read, whatever is in it.
#[test]
fn a_vault_that_was_never_set_up_is_only_read() {
    let r = Rig::new();
    r.write("Plan.md", "one\n");
    assert_eq!((decided(&r.root), of(&r.root).kind), (None, Kind::ReadOnly));
    assert!(Repo::open(&r.root).unwrap().is_none());
    assert!(Repo::init(&r.root).is_err());
    assert_eq!(
        git::auto_setup(&r.root, "Server").unwrap(),
        git::Auto::ReadOnly
    );
    assert!(!r.data.join("git").exists() && !r.root.join(".git").exists());
}

/// A record that cannot be read is no licence to decide again.
#[test]
fn a_kind_that_cannot_be_read_is_never_decided_again() {
    let r = Rig::new();
    r.init();
    let kind = r.git_dir().parent().unwrap().join("kind");
    std::fs::write(&kind, "something else").unwrap();
    assert!(decide(&r.root).is_err());
    assert_eq!(of(&r.root).kind, Kind::ReadOnly);
    assert_eq!(std::fs::read_to_string(&kind).unwrap(), "something else");
}

#[test]
fn a_vault_no_host_serves_is_not_decided_and_is_as_before() {
    let dir = tempfile::tempdir().unwrap();
    assert!(decide(dir.path()).is_err());
    assert_eq!(of(dir.path()).kind, Kind::Vault);
    let _host = HostGuard::host();
    assert_eq!(of(dir.path()).kind, Kind::ReadOnly);
}

/// Where a repository is, is asked here and spelled nowhere else: a git dir joined by hand is one of
/// the vault's, which on a host is the agent's to make.
#[test]
fn only_the_location_spells_the_git_dir() {
    // what must go on reading the work tree, and what is no path
    const ALLOWED: &[(&str, &str, &str)] = &[
        (
            "mod.rs",
            r#"dir.join(".git").exists()"#,
            "`in_parent_repo`: a folder above the vault is somebody's repository",
        ),
        (
            "repo.rs",
            r#".join(".git").exists()"#,
            "a nested repository of the vault is not committed into",
        ),
        (
            "served.rs",
            r#".any(|n| n == ".git")"#,
            "the same, of a host's look at the vault",
        ),
        (
            "served.rs",
            r#"eq_ignore_ascii_case(".git")"#,
            "a name no version may hold",
        ),
        (
            "ignore.rs",
            r#"rel == ".git" || rel.starts_with(".git/")"#,
            "a vault path the cadence does not count",
        ),
        ("transport.rs", r#"_with(".git")"#, "the end of a URL"),
        ("transport.rs", r#"_matches(".git")"#, "the end of a URL"),
    ];
    let src = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut used = std::collections::BTreeSet::new();
    let mut found = Vec::new();
    let mut folders = ["src/git", "../features/git/rust"]
        .map(|dir| src.join(dir))
        .to_vec();
    while let Some(dir) = folders.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
                continue;
            }
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let test =
                name.ends_with("tests.rs") || name.starts_with("test") || name == "host_rig.rs";
            if !name.ends_with(".rs") || test || name == "location.rs" {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            // up to the first module of tests that is in the file
            let shipped = text
                .match_indices("#[cfg(test)]\nmod ")
                .find(|(at, _)| text[*at..].lines().nth(1).unwrap().ends_with('{'))
                .map_or(text.as_str(), |(at, _)| &text[..at]);
            for line in shipped.lines().map(str::trim) {
                let spells = line.contains("\".git\"") || line.contains("\".git/");
                if !spells || line.starts_with("//") {
                    continue;
                }
                match ALLOWED
                    .iter()
                    .position(|(f, l, _)| *f == name && line.contains(l))
                {
                    Some(n) if used.insert(n) => {}
                    _ => found.push(format!("{name}: {line}")),
                }
            }
        }
    }
    assert!(found.is_empty(), "ask `git::location`: {found:#?}");
    assert_eq!(
        used.len(),
        ALLOWED.len(),
        "a line that is gone from the list"
    );
}
