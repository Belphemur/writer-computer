//! The engine's contract: messages, the ignore block, commits and status in temporary repositories
//! (never the user's git config or vault), the identity against the real `git`, and the source scan.

use super::message::*;
use super::repo::VersionKind;
use super::repo::ISOLATED;
use super::scheduler::AgentTurn;
use super::scheduler::*;
use super::test_child::{self, in_child};
use super::*;
use std::path::Path;
use std::time::{Duration, Instant};

fn ctx() -> TemplateCtx {
    TemplateCtx {
        date: "2026-11-20 14:03".into(),
        hostname: "Studio".into(),
    }
}

fn user(changes: &[Change]) -> String {
    Message::user(changes, DEFAULT_TEMPLATE, &ctx(), "Studio Mac").render()
}

fn add(p: &str) -> Change {
    Change::Add(p.into())
}
fn edit(p: &str) -> Change {
    Change::Edit(p.into())
}
fn del(p: &str) -> Change {
    Change::Delete(p.into())
}

// ---- message builder ----------------------------------------------------------------------------

#[test]
fn every_scope_of_a_single_kind() {
    assert!(user(&[edit("Plan.md")]).starts_with("user(edit): Plan\n"));
    assert!(user(&[add("Ideas.md")]).starts_with("user(add): Ideas\n"));
    assert!(user(&[del("Old draft.md")]).starts_with("user(delete): Old draft\n"));
    let moved = Change::Move {
        from: "Plan.md".into(),
        to: "Archive/Plan.md".into(),
    };
    assert!(user(&[moved]).starts_with("user(move): Plan → Archive/Plan\n"));
    let restore = Message::user_scoped(Scope::Restore, "Plan to 2026-11-19 14:03", "d").render();
    assert!(restore.starts_with("user(restore): Plan to 2026-11-19 14:03\n"));
    let merge = Message::user_scoped(Scope::Merge, "Plan", "d").render();
    assert!(merge.starts_with("user(merge): Plan\n"));
    let setup = Message::chore(Scope::Setup, "start version history", "d").render();
    assert!(setup.starts_with("chore(setup): start version history\n"));
    let ignore = Message::chore(Scope::Ignore, "update ignored files", "d").render();
    assert!(ignore.starts_with("chore(ignore): update ignored files\n"));
}

#[test]
fn mixed_kinds_are_an_edit_and_more_than_two_notes_count() {
    let m = user(&[
        edit("Meeting notes.md"),
        edit("Plan.md"),
        add("A.md"),
        del("B.md"),
    ]);
    assert!(
        m.starts_with("user(edit): Meeting notes, Plan (+2)\n"),
        "{m}"
    );
    let same = user(&[add("a.md"), add("b.md"), add("c.md")]);
    assert!(same.starts_with("user(add): a, b (+1)\n"), "{same}");
}

#[test]
fn titles_drop_md_but_other_files_keep_their_extension() {
    let m = user(&[edit("Notes/Deep/Plan.md"), edit("x/board.canvas")]);
    assert!(m.starts_with("user(edit): Plan, board.canvas\n"), "{m}");
}

#[test]
fn open_tab_lists_are_named_readably_and_once() {
    let m = user(&[edit(".writer/sessions/3f1c9a-device.json")]);
    assert!(m.starts_with("user(edit): Open tabs\n"), "{m}");
    let m = user(&[
        add("Plan.md"),
        edit(".writer/sessions/aaa.json"),
        edit(".writer/sessions/bbb.json"),
    ]);
    assert!(m.starts_with("user(edit): Plan, Open tabs\n"), "{m}");
}

#[test]
fn the_template_shapes_only_the_subject() {
    let m = Message::user(
        &[edit("Plan.md"), add("B.md")],
        "{{numFiles}} on {{hostname}} at {{date}}: {{files}}",
        &ctx(),
        "Studio Mac",
    )
    .render();
    assert!(
        m.starts_with("user(edit): 2 on Studio at 2026-11-20 14:03: Plan.md, B.md\n"),
        "{m}"
    );
}

#[test]
fn trailers_for_user_and_agent_commits() {
    let m = user(&[edit("Plan.md")]);
    assert!(m.ends_with("Writer-Device: Studio Mac\n"));
    assert!(!m.contains("Writer-Chat"));
    let models = vec![
        "claude-opus-5-5".to_string(),
        "claude-haiku-5-5".to_string(),
        "claude-opus-5-5".to_string(),
    ];
    let agent = Message::agent(
        &[edit("Plan.md")],
        "Rewrite the interview guide",
        AgentTurnInfo {
            chat_id: "c1",
            turn_id: None,
            backend: "claude",
            models: &models,
        },
        "Studio Mac",
    )
    .render();
    assert_eq!(
        agent,
        "agent(edit): Rewrite the interview guide\n\nWriter-Device: Studio Mac\nWriter-Chat: c1\nWriter-Agent: claude\nWriter-Model: claude-opus-5-5\nWriter-Model: claude-haiku-5-5\n"
    );
}

#[test]
fn an_unknown_model_leaves_the_trailer_out() {
    let agent = Message::agent(
        &[edit("a.md")],
        "t",
        AgentTurnInfo {
            chat_id: "c",
            turn_id: None,
            backend: "claude",
            models: &[],
        },
        "d",
    )
    .render();
    assert!(!agent.contains("Writer-Model"));
}

#[test]
fn a_subject_stays_on_one_line_and_messages_read_back() {
    let m = Message::agent(
        &[edit("a.md")],
        "two\nlines  here",
        AgentTurnInfo {
            chat_id: "c",
            turn_id: None,
            backend: "claude",
            models: &["m1".to_string()],
        },
        "dev",
    );
    let text = m.render();
    assert!(text.starts_with("agent(edit): two lines here\n"));
    let p = parse(&text);
    assert_eq!(p.ty, Some(Type::Agent));
    assert_eq!(p.scope, Some(Scope::Edit));
    assert_eq!(p.subject, "two lines here");
    assert_eq!(p.device.as_deref(), Some("dev"));
    assert_eq!(p.chat.as_deref(), Some("c"));
    assert_eq!(p.agent.as_deref(), Some("claude"));
    assert_eq!(p.models, vec!["m1"]);
    let foreign = parse("fix stuff");
    assert_eq!(foreign.ty, None);
    assert_eq!(foreign.subject, "fix stuff");
}

// ---- the managed ignore block -------------------------------------------------------------------

#[test]
fn the_ignore_block_is_idempotent_and_keeps_user_lines() {
    let user_lines = "node_modules/\n*.log\n";
    let once = ignore::apply(user_lines);
    assert!(once.starts_with(user_lines));
    assert!(once.contains("# writer:begin\n.obsidian/workspace*.json\n"));
    assert!(once.ends_with("# writer:end\n"));
    assert_eq!(ignore::apply(&once), once);
    // a stale block is replaced in place, the lines around it untouched
    let stale = "top\n# writer:begin\nold\n# writer:end\nbottom\n";
    let fixed = ignore::apply(stale);
    assert!(fixed.starts_with("top\n# writer:begin\n.obsidian"));
    assert!(fixed.ends_with("# writer:end\nbottom\n"));
    assert!(!fixed.contains("old"));
    // no trailing newline in the user's file
    assert!(ignore::apply("a").starts_with("a\n\n# writer:begin"));
}

#[test]
fn device_local_paths() {
    for p in [
        ".obsidian/workspace.json",
        ".obsidian/workspace-mobile.json",
        ".obsidian/cache",
        ".writer/index/x.db",
        ".writer/git/state.json",
        ".writer/trash/1/a.md",
        ".trash/old.md",
        "a/.DS_Store",
        ".git/index",
    ] {
        assert!(ignore::device_local(p), "{p}");
    }
    for p in ["note.md", ".obsidian/app.json", ".writer/graph.json"] {
        assert!(!ignore::device_local(p), "{p}");
    }
}

// ---- repositories -----------------------------------------------------------------------------

/// A vault in a temp dir with a repo-local identity; reads only that repository's config.
fn vault() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repo::init(dir.path()).unwrap();
    drop(repo);
    set_identity(dir.path(), "Ada Writer", "ada@example.test");
    dir
}

fn set_identity(root: &Path, name: &str, email: &str) {
    let cfg = root.join(".git/config");
    let mut text = std::fs::read_to_string(&cfg).unwrap();
    text.push_str(&format!("[user]\n\tname = {name}\n\temail = {email}\n"));
    std::fs::write(cfg, text).unwrap();
}

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn git_cli(root: &Path, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .ok()?;
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[test]
fn setup_commits_the_vault_with_the_block_and_status_is_clean() {
    let dir = vault();
    let root = dir.path();
    write(root, "Plan.md", "# Plan\n");
    write(root, "Archive/Old.md", "old\n");
    write(root, ".obsidian/workspace.json", "{}");
    assert!(!is_set_up(root));
    setup(root, SetupMode::LocalOnly, "Studio").unwrap();
    assert!(is_set_up(root));
    let status = status(root, &IdentityCache::default(), true, crate::git::Lfs::OFF).unwrap();
    assert!(status.changes.is_empty(), "{:?}", status.changes);
    let repo = Repo::open(root).unwrap().unwrap();
    let log = repo.log(None, 10).unwrap();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].message.ty, Some(Type::Chore));
    assert_eq!(log[0].message.scope, Some(Scope::Setup));
    assert_eq!(log[0].message.device.as_deref(), Some("Studio"));
    // the device-local file is not in the repository; the real git agrees with our index
    if let Some(files) = git_cli(root, &["ls-files"]) {
        assert!(files.contains("Plan.md") && files.contains("Archive/Old.md"));
        assert!(files.contains(".gitignore"));
        assert!(!files.contains("workspace.json"), "{files}");
        assert_eq!(git_cli(root, &["status", "--porcelain"]).unwrap(), "");
    }
    // setting up again changes nothing
    setup(root, SetupMode::Existing, "Studio").unwrap();
    assert_eq!(repo.log(None, 10).unwrap().len(), 1);
}

#[test]
fn a_commit_holds_only_the_paths_given() {
    let dir = vault();
    let root = dir.path();
    write(root, "a.md", "a1");
    write(root, "b.md", "b1");
    setup(root, SetupMode::LocalOnly, "d").unwrap();
    write(root, "a.md", "a2");
    write(root, "b.md", "b2");
    write(root, "c.md", "new");
    let repo = Repo::open(root).unwrap().unwrap();
    let changes = repo.changes().unwrap();
    assert_eq!(changes, vec![edit("a.md"), edit("b.md"), add("c.md")]);
    let only_a = [edit("a.md")];
    let msg = Message::user(&only_a, DEFAULT_TEMPLATE, &ctx(), "d");
    repo.commit(&only_a, &msg).unwrap();
    let rest = repo.changes().unwrap();
    assert_eq!(rest, vec![edit("b.md"), add("c.md")]);
    if let Some(s) = git_cli(root, &["status", "--porcelain"]) {
        assert!(
            s.contains(" M b.md") && s.contains("?? c.md") && !s.contains("a.md"),
            "{s}"
        );
        assert_eq!(git_cli(root, &["show", "HEAD:a.md"]).unwrap(), "a2");
    }
}

fn set_mtime(path: &Path, t: std::time::SystemTime) {
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(t)
        .unwrap();
}

/// A vault whose `a.md` and `b.md` were committed with mtime 30 seconds ago, the index as old as
/// they are (their stat is racy against it), then both rewritten at the same size and the same
/// mtime: only a content compare tells them from the committed ones. Times are forced, so none
/// of this depends on timing.
fn racy_pair() -> (tempfile::TempDir, Repo) {
    use std::os::unix::fs::MetadataExt;
    use std::time::{Duration, SystemTime};
    for _ in 0..10 {
        let dir = vault();
        let root = dir.path();
        let t0 = SystemTime::now() - Duration::from_secs(30);
        let ctime = |rel: &str| std::fs::metadata(root.join(rel)).unwrap().ctime();
        write(root, "a.md", "a1");
        write(root, "b.md", "b1");
        set_mtime(&root.join("a.md"), t0);
        set_mtime(&root.join("b.md"), t0);
        let committed = (ctime("a.md"), ctime("b.md"));
        setup(root, SetupMode::LocalOnly, "d").unwrap();
        set_mtime(&root.join(".git/index"), t0);
        write(root, "a.md", "a2");
        write(root, "b.md", "b2");
        set_mtime(&root.join("a.md"), t0);
        set_mtime(&root.join("b.md"), t0);
        // the ctime second is part of the stat match: the case needs it unmoved (retried when
        // the clock ticked between the two writes)
        if committed != (ctime("a.md"), ctime("b.md")) {
            continue;
        }
        let repo = Repo::open(root).unwrap().unwrap();
        assert_eq!(repo.changes().unwrap(), vec![edit("a.md"), edit("b.md")]);
        return (dir, repo);
    }
    panic!("the clock ticked in every attempt");
}

/// A same-size edit made in the same second as the stat an index entry holds must survive a
/// commit of other paths: the commit rewrites the index later, and the entry must not then
/// read as clean by stat alone (racy git).
#[test]
fn a_commit_keeps_a_same_stat_edit_pending() {
    let (_dir, repo) = racy_pair();
    let only_a = [edit("a.md")];
    let msg = Message::user(&only_a, DEFAULT_TEMPLATE, &ctx(), "d");
    repo.commit(&only_a, &msg).unwrap();
    assert_eq!(repo.changes().unwrap(), vec![edit("b.md")]);
}

/// The same for the sync's `refresh_index`, which rewrites the index too.
#[test]
fn a_refresh_keeps_a_same_stat_edit_pending() {
    let (dir, repo) = racy_pair();
    // a sync writes the file HEAD holds, then refreshes its entry
    write(dir.path(), "a.md", "a1");
    repo.refresh_index(&["a.md".to_string()]).unwrap();
    assert_eq!(repo.changes().unwrap(), vec![edit("b.md")]);
}

/// The entry a commit has just staged is smudged too: its file may be written again in the
/// second it was stat'ed, with the same size and mtime, and the index is read later.
#[test]
fn a_staged_entry_written_again_in_the_same_second_stays_pending() {
    use std::os::unix::fs::MetadataExt;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    let secs_now = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
    };
    let dir = vault();
    let root = dir.path();
    write(root, "a.md", "a0");
    setup(root, SetupMode::LocalOnly, "d").unwrap();
    let repo = Repo::open(root).unwrap().unwrap();
    let ctime = |rel: &str| std::fs::metadata(root.join(rel)).unwrap().ctime();
    for i in 1..10 {
        let t = secs_now();
        let whole = UNIX_EPOCH + Duration::from_secs(t);
        write(root, "a.md", &format!("a{i}"));
        set_mtime(&root.join("a.md"), whole);
        let staged_ctime = ctime("a.md");
        let one = [edit("a.md")];
        let msg = Message::user(&one, DEFAULT_TEMPLATE, &ctx(), "d");
        repo.commit(&one, &msg).unwrap();
        // a second later than the stat, the index is what status reads
        set_mtime(&root.join(".git/index"), whole + Duration::from_secs(10));
        write(root, "a.md", &format!("b{i}"));
        set_mtime(&root.join("a.md"), whole);
        // the case needs the clock to stay in one second (retried when it ticked)
        if staged_ctime as u64 != t || ctime("a.md") as u64 != t || secs_now() != t {
            continue;
        }
        assert_eq!(repo.changes().unwrap(), vec![edit("a.md")]);
        return;
    }
    panic!("the clock ticked in every attempt");
}

/// A file committed in the second it was saved is smudged; once that second is past, the very
/// next index rewrite gives its stat back, so status (and the LFS freshness check) stops rehashing it.
#[test]
fn a_smudged_entry_heals_once_its_second_has_passed() {
    use std::time::{Duration, SystemTime};
    let dir = vault();
    let root = dir.path();
    let future = SystemTime::now() + Duration::from_secs(5);
    write(root, "x.md", "x1");
    set_mtime(&root.join("x.md"), future);
    setup(root, SetupMode::LocalOnly, "d").unwrap();
    let mtime_of = |rel: &str| {
        let index = gix::open(root).unwrap().index().unwrap();
        let e = index
            .entries()
            .iter()
            .find(|e| e.path(&index) == rel.as_bytes())
            .unwrap();
        e.stat.mtime.secs
    };
    assert_eq!(mtime_of("x.md"), 0, "committed in the second it was saved");
    // that second passes: the file reads as saved earlier, the index as written after it
    set_mtime(
        &root.join("x.md"),
        SystemTime::now() - Duration::from_secs(10),
    );
    set_mtime(
        &root.join(".git/index"),
        SystemTime::now() - Duration::from_secs(5),
    );
    write(root, "y.md", "y1");
    let repo = Repo::open(root).unwrap().unwrap();
    let only_y = [add("y.md")];
    let msg = Message::user(&only_y, DEFAULT_TEMPLATE, &ctx(), "d");
    repo.commit(&only_y, &msg).unwrap();
    assert_ne!(mtime_of("x.md"), 0, "healed");
    assert_eq!(repo.changes().unwrap(), vec![]);
    // an edited file is not healed into a clean one
    write(root, "x.md", "x2");
    assert_eq!(repo.changes().unwrap(), vec![edit("x.md")]);
}

/// A smudged entry whose file was edited (same size, an old mtime) is not healed into a clean one.
#[test]
fn a_smudged_entry_with_an_edited_file_is_not_healed() {
    use std::time::{Duration, SystemTime};
    let dir = vault();
    let root = dir.path();
    write(root, "x.md", "x1");
    set_mtime(
        &root.join("x.md"),
        SystemTime::now() + Duration::from_secs(5),
    );
    setup(root, SetupMode::LocalOnly, "d").unwrap();
    write(root, "x.md", "x2");
    set_mtime(
        &root.join("x.md"),
        SystemTime::now() - Duration::from_secs(10),
    );
    write(root, "y.md", "y1");
    let repo = Repo::open(root).unwrap().unwrap();
    let only_y = [add("y.md")];
    let msg = Message::user(&only_y, DEFAULT_TEMPLATE, &ctx(), "d");
    repo.commit(&only_y, &msg).unwrap();
    let index = gix::open(root).unwrap().index().unwrap();
    let x = index
        .entries()
        .iter()
        .find(|e| e.path(&index) == b"x.md")
        .unwrap();
    assert_eq!(x.stat.mtime.secs, 0);
    assert_eq!(repo.changes().unwrap(), vec![edit("x.md")]);
}

#[test]
fn deletes_and_moves_are_detected_and_committed() {
    let dir = vault();
    let root = dir.path();
    write(root, "Plan.md", "plan body");
    write(root, "Gone.md", "gone body");
    setup(root, SetupMode::LocalOnly, "d").unwrap();
    std::fs::remove_file(root.join("Gone.md")).unwrap();
    std::fs::create_dir_all(root.join("Archive")).unwrap();
    std::fs::rename(root.join("Plan.md"), root.join("Archive/Plan.md")).unwrap();
    let repo = Repo::open(root).unwrap().unwrap();
    let changes = repo.changes().unwrap();
    assert_eq!(
        changes,
        vec![
            Change::Move {
                from: "Plan.md".into(),
                to: "Archive/Plan.md".into()
            },
            del("Gone.md")
        ]
    );
    let id = commit_user(root, DEFAULT_TEMPLATE, &ctx(), "d", crate::git::Lfs::OFF).unwrap();
    assert!(id.is_some());
    let log = repo.log(None, 5).unwrap();
    assert_eq!(log[0].message.scope, Some(Scope::Edit), "mixed kinds");
    assert!(repo.changes().unwrap().is_empty());
    assert_eq!(
        commit_user(root, DEFAULT_TEMPLATE, &ctx(), "d", crate::git::Lfs::OFF).unwrap(),
        None
    );
    if let Some(s) = git_cli(root, &["ls-files"]) {
        assert!(s.contains("Archive/Plan.md") && !s.contains("Gone.md"));
    }
}

#[test]
fn the_log_of_a_path_lists_only_its_commits() {
    let dir = vault();
    let root = dir.path();
    write(root, "a.md", "1");
    write(root, "b.md", "1");
    setup(root, SetupMode::LocalOnly, "d").unwrap();
    write(root, "a.md", "2");
    commit_user(root, "{{notes}}", &ctx(), "d", crate::git::Lfs::OFF).unwrap();
    write(root, "b.md", "2");
    commit_user(root, "{{notes}}", &ctx(), "d", crate::git::Lfs::OFF).unwrap();
    let repo = Repo::open(root).unwrap().unwrap();
    let a = repo.log(Some("a.md"), 10).unwrap();
    assert_eq!(a.len(), 2);
    assert_eq!(a[0].message.subject, "a");
    assert_eq!(repo.log(None, 10).unwrap().len(), 3);
    assert_eq!(repo.log(None, 1).unwrap().len(), 1);
}

#[test]
fn an_agent_commit_takes_only_the_turns_files() {
    let dir = vault();
    let root = dir.path();
    write(root, "mine.md", "1");
    write(root, "theirs.md", "1");
    setup(root, SetupMode::LocalOnly, "d").unwrap();
    write(root, "mine.md", "2");
    write(root, "theirs.md", "2");
    let turn = AgentTurn {
        chat_id: "chat-1".into(),
        turn_id: None,
        backend: "claude".into(),
        title: "Tidy theirs".into(),
        models: vec!["claude-opus-5-5".into()],
        files: vec!["theirs.md".into()],
    };
    assert!(
        commit_agent(root, &turn, "Agent turn", "d", crate::git::Lfs::OFF)
            .unwrap()
            .is_some()
    );
    let repo = Repo::open(root).unwrap().unwrap();
    assert_eq!(repo.changes().unwrap(), vec![edit("mine.md")]);
    let head = &repo.log(None, 1).unwrap()[0];
    assert_eq!(head.message.ty, Some(Type::Agent));
    assert_eq!(head.message.subject, "Tidy theirs");
    assert_eq!(head.message.chat.as_deref(), Some("chat-1"));
    assert_eq!(head.message.models, vec!["claude-opus-5-5"]);
    // a turn whose files did not change commits nothing
    assert!(commit_agent(root, &turn, "x", "d", crate::git::Lfs::OFF)
        .unwrap()
        .is_none());
}

#[test]
fn no_identity_means_no_commit_and_an_explicit_error() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "a.md", "x");
    let err = setup(dir.path(), SetupMode::LocalOnly, "d").unwrap_err();
    assert!(matches!(err, Error::NoIdentity), "{err}");
    assert!(err.to_string().contains("git config --global user.name"));
    // nothing was written into the vault but the repository
    assert!(!dir.path().join(".gitignore").exists());
    let repo = Repo::open(dir.path()).unwrap().unwrap();
    assert!(!repo.has_commits());
    assert!(
        status(
            dir.path(),
            &IdentityCache::default(),
            true,
            crate::git::Lfs::OFF
        )
        .unwrap()
        .identity_error
    );
}

#[test]
fn a_vault_below_a_repository_is_not_that_repository() {
    let outer = tempfile::tempdir().unwrap();
    Repo::init(outer.path()).unwrap();
    let inner = outer.path().join("vault");
    std::fs::create_dir_all(&inner).unwrap();
    assert!(Repo::open(&inner).unwrap().is_none());
    assert!(
        !status(
            &inner,
            &IdentityCache::default(),
            true,
            crate::git::Lfs::OFF
        )
        .unwrap()
        .set_up
    );
}

#[test]
fn pause_is_device_local_state() {
    let dir = tempfile::tempdir().unwrap();
    assert!(!state::paused(dir.path()));
    state::set_paused(dir.path(), true).unwrap();
    assert!(state::paused(dir.path()));
    state::set_paused(dir.path(), false).unwrap();
    assert!(!state::paused(dir.path()));
}

/// Run by [`a_test_repository_reads_no_config_but_its_own`] in a hermetic child whose global
/// config has a `[marker]` section and `init.defaultBranch = trunk`: prints what an init and an
/// open of a repository read in the mode `arg` names (`isolated` or `real`).
#[test]
fn isolation_child() {
    let Some(mode) = test_child::arg().filter(|a| a == "isolated" || a == "real") else {
        return;
    };
    ISOLATED.with(|i| i.set(mode == "isolated"));
    let dir = tempfile::tempdir().unwrap();
    let repo = Repo::init(dir.path()).unwrap();
    let head = std::fs::read_to_string(dir.path().join(".git/HEAD")).unwrap();
    println!("HEAD|{}", head.trim());
    println!("EXEC|{}", repo.git_exec().is_some());
    let gix = repo::open_gix(dir.path()).unwrap();
    let snapshot = gix.config_snapshot();
    for section in snapshot.plumbing().sections() {
        println!(
            "SECTION|{:?}|{}",
            section.meta().source,
            section.header().name()
        );
    }
}

/// A test build never reads the maintainer's git config: in a hermetic child with a marker in its
/// global config, an isolated init and open see only the repository's own sources (and the init
/// names the branch `main`, not the global `trunk`) and the engine asks no installed `git` (so
/// no signing agent); the same child not isolated reads the global file, which proves the check
/// can see it.
#[test]
fn a_test_repository_reads_no_config_but_its_own() {
    if test_child::arg().is_some() {
        return;
    }
    assert!(ISOLATED.with(|i| i.get()), "tests are isolated by default");
    let dir = tempfile::tempdir().unwrap();
    let global = dir.path().join("marker.gitconfig");
    std::fs::write(
        &global,
        "[marker]\n\tseen = yes\n[init]\n\tdefaultBranch = trunk\n",
    )
    .unwrap();
    let run = |mode: &str| {
        in_child(
            "git::tests::isolation_child",
            &[("GIT_CONFIG_GLOBAL", global.display().to_string())],
            mode,
        )
    };
    let isolated = run("isolated");
    assert!(isolated.contains("HEAD|ref: refs/heads/main"), "{isolated}");
    assert!(isolated.contains("EXEC|false"), "{isolated}");
    let sections: Vec<&str> = isolated
        .lines()
        .filter(|l| l.starts_with("SECTION|"))
        .collect();
    assert!(!sections.is_empty(), "{isolated}");
    for line in sections {
        assert!(
            line.starts_with("SECTION|Local|")
                || line.starts_with("SECTION|Worktree|")
                || line.starts_with("SECTION|Api|"),
            "an isolated test repository read config from {line}"
        );
        assert!(!line.ends_with("|marker"), "{line}");
    }
    let real = run("real");
    assert!(real.contains("HEAD|ref: refs/heads/trunk"), "{real}");
    assert!(real.contains("|marker"), "{real}");
}

// ---- the commit identity is git's --------------------------------------------------------------

/// Run by [`identity_matches_git_var`] in a child process with its own `HOME`: prints what the
/// engine resolves. A plain test run does nothing here.
#[test]
fn identity_child() {
    let Some(root) = test_child::arg() else {
        return;
    };
    // a test that wants an installation config names the file
    repo::INSTALL_CONFIG.with(|c| {
        *c.borrow_mut() = std::env::var("WRITER_TEST_INSTALL_CONFIG")
            .ok()
            .and_then(|v| {
                let (kind, path) = v.split_once(':')?;
                let path = std::path::PathBuf::from(path);
                Some(match kind {
                    "system" => repo::InstallConfig::System(path),
                    _ => repo::InstallConfig::Installation(path),
                })
            })
    });
    let repo = Repo::open(Path::new(&root)).unwrap().unwrap();
    let resolved = repo.identities();
    match resolved {
        Ok(ids) => println!(
            "IDENT|{}|{}|{}|{}|",
            ids.author.name, ids.author.email, ids.committer.name, ids.committer.email
        ),
        Err(e) => println!("IDENT-ERR|{e}|"),
    }
}

fn git_var(root: &Path, which: &str, envs: &[(&str, String)]) -> Option<(String, String)> {
    let env: Vec<(String, String)> = envs
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect();
    // `Name <email> 1700000000 +0000`
    let line = test_child::git(&env, root, &["var", which])
        .trim()
        .to_string();
    let (name, rest) = line.split_once(" <")?;
    let (email, _date) = rest.split_once("> ")?;
    Some((name.to_string(), email.to_string()))
}

fn engine_identity(_root: &Path, envs: &[(&str, String)]) -> String {
    let root = _root.display().to_string();
    // an empty `GIT_CONFIG_GLOBAL` leaves git's own `~/.gitconfig` and XDG lookup in the child's
    // temporary HOME: that lookup is what is compared
    let mut over = envs.to_vec();
    over.push(("GIT_CONFIG_GLOBAL", String::new()));
    in_child("git::tests::identity_child", &over, &root)
        .lines()
        .find(|l| l.starts_with("IDENT"))
        .unwrap_or("")
        .to_string()
}

#[test]
fn identity_matches_git_var() {
    if !test_child::have_git() {
        eprintln!("git is not installed: skipped");
        return;
    }
    // real paths: git matches `gitdir:` against the resolved location (macOS temp dirs are links)
    let home_dir = tempfile::tempdir().unwrap();
    let work_dir = tempfile::tempdir().unwrap();
    let home = home_dir.path().canonicalize().unwrap();
    let work = work_dir.path().canonicalize().unwrap();
    let vault = work.join("vault");
    std::fs::create_dir_all(&vault).unwrap();
    Repo::init(&vault).unwrap();
    let xdg = home.join("xdg");
    std::fs::create_dir_all(xdg.join("git")).unwrap();
    // global config: an `includeIf` on the vault's location pulls in a work identity
    let include = home.join("work.gitconfig");
    std::fs::write(
        &include,
        "[user]\n\tname = Work Ada\n\temail = ada@work.test\n",
    )
    .unwrap();
    std::fs::write(
        home.join(".gitconfig"),
        format!(
            "[user]\n\tname = Home Ada\n\temail = ada@home.test\n[includeIf \"gitdir:{}/\"]\n\tpath = {}\n",
            work.display(),
            include.display()
        ),
    )
    .unwrap();
    let base = vec![
        ("HOME", home.display().to_string()),
        ("XDG_CONFIG_HOME", xdg.display().to_string()),
        ("GIT_CONFIG_NOSYSTEM", "1".to_string()),
    ];
    let check = |envs: &[(&str, String)], label: &str| {
        let a = git_var(&vault, "GIT_AUTHOR_IDENT", envs).expect("git author ident");
        let c = git_var(&vault, "GIT_COMMITTER_IDENT", envs).expect("git committer ident");
        let got = engine_identity(&vault, envs);
        assert_eq!(
            got,
            format!("IDENT|{}|{}|{}|{}|", a.0, a.1, c.0, c.1),
            "{label}"
        );
    };
    // 1. the include wins over the global [user]
    check(&base, "includeIf");
    // 2. the repository's own config wins over the global one
    set_identity(&vault, "Repo Ada", "ada@repo.test");
    check(&base, "repo config");
    // 3. the environment wins over everything, author and committer apart
    let mut envs = base.clone();
    envs.push(("GIT_AUTHOR_NAME", "Env Author".into()));
    envs.push(("GIT_AUTHOR_EMAIL", "author@env.test".into()));
    envs.push(("GIT_COMMITTER_NAME", "Env Committer".into()));
    envs.push(("GIT_COMMITTER_EMAIL", "committer@env.test".into()));
    check(&envs, "env");
    // 4. the XDG config is read when there is no ~/.gitconfig
    std::fs::remove_file(home.join(".gitconfig")).unwrap();
    std::fs::write(
        xdg.join("git/config"),
        "[user]\n\tname = Xdg Ada\n\temail = ada@xdg.test\n",
    )
    .unwrap();
    std::fs::write(
        vault.join(".git/config"),
        "[core]\n\trepositoryformatversion = 0\n",
    )
    .unwrap();
    check(&base, "xdg");
    // 5. nothing configured: the engine refuses where git would guess; never an invented identity
    std::fs::remove_file(xdg.join("git/config")).unwrap();
    let got = engine_identity(&vault, &base);
    assert!(
        got.starts_with("IDENT-ERR|Set your git name and email"),
        "{got}"
    );
}

/// `EMAIL` is an explicit setting of the user, not a guess: with a configured name it supplies
/// the email (and `user.email` beats it), exactly as for `git commit`. Pinned against `git var`.
#[test]
fn the_email_variable_supplies_the_email_and_user_email_beats_it() {
    if !test_child::have_git() {
        eprintln!("git is not installed: skipped");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().canonicalize().unwrap();
    let vault = home.join("vault");
    std::fs::create_dir_all(&vault).unwrap();
    Repo::init(&vault).unwrap();
    let cfg = vault.join(".git/config");
    let mut text = std::fs::read_to_string(&cfg).unwrap();
    text.push_str("[user]\n\tname = Repo Ada\n");
    std::fs::write(&cfg, &text).unwrap();
    let envs = vec![
        ("HOME", home.display().to_string()),
        ("XDG_CONFIG_HOME", home.join("xdg").display().to_string()),
        ("GIT_CONFIG_NOSYSTEM", "1".to_string()),
        ("EMAIL", "env@example.test".to_string()),
    ];
    let want = |root: &Path| {
        let a = git_var(root, "GIT_AUTHOR_IDENT", &envs).expect("git author ident");
        let c = git_var(root, "GIT_COMMITTER_IDENT", &envs).expect("git committer ident");
        format!("IDENT|{}|{}|{}|{}|", a.0, a.1, c.0, c.1)
    };
    assert_eq!(engine_identity(&vault, &envs), want(&vault));
    assert_eq!(
        engine_identity(&vault, &envs),
        "IDENT|Repo Ada|env@example.test|Repo Ada|env@example.test|"
    );
    text.push_str("\temail = config@example.test\n");
    std::fs::write(&cfg, text).unwrap();
    assert_eq!(engine_identity(&vault, &envs), want(&vault));
    assert!(engine_identity(&vault, &envs).contains("config@example.test"));
}

/// The installation config of git (Homebrew's `etc/gitconfig`) is read as git reads it, from the
/// path the engine was given, and a `git` on the process `PATH` is never run to find it.
#[cfg(unix)]
#[test]
fn the_installation_config_of_git_gives_the_identity_and_no_git_runs() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path().canonicalize().unwrap();
    let vault = work.join("vault");
    std::fs::create_dir_all(&vault).unwrap();
    Repo::init(&vault).unwrap();
    let config = work.join("gitconfig");
    std::fs::write(
        &config,
        "[user]\n\tname = Install Ada\n\temail = ada@install.test\n",
    )
    .unwrap();
    // a `git` first on PATH that leaves a mark when run (gix must not run it)
    let bin = work.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let mark = work.join("git-was-run");
    let fake = bin.join("git");
    std::fs::write(&fake, format!("#!/bin/sh\ntouch '{}'\n", mark.display())).unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let over = |on: bool| {
        let mut o = vec![
            ("PATH", path.clone()),
            ("GIT_CONFIG_NOSYSTEM", String::new()),
            ("GIT_CONFIG_SYSTEM", "/dev/null".to_string()),
        ];
        if on {
            o.push((
                "WRITER_TEST_INSTALL_CONFIG",
                format!("install:{}", config.display()),
            ));
        }
        o
    };
    let ident = |on: bool| {
        in_child(
            "git::tests::identity_child",
            &over(on),
            &vault.display().to_string(),
        )
        .lines()
        .find(|l| l.starts_with("IDENT"))
        .unwrap_or("")
        .to_string()
    };
    assert_eq!(
        ident(true),
        "IDENT|Install Ada|ada@install.test|Install Ada|ada@install.test|"
    );
    assert!(
        ident(false).starts_with("IDENT-ERR|"),
        "no path, no installation config"
    );
    assert!(!mark.exists(), "git was run to look for its config");
}

/// The config of an installation is found from the program's path alone.
#[test]
fn the_installation_config_follows_from_the_layout_of_the_program() {
    use repo::InstallConfig::{Installation, System};
    let of = |found: &str, resolved: &str, macos, selected: Option<&str>| {
        repo::installation_config_of(
            Path::new(found),
            Path::new(resolved),
            macos,
            selected.map(Path::new),
        )
    };
    let p = std::path::PathBuf::from;
    // Homebrew, Apple silicon and Intel and Linuxbrew: the symlink resolves into the Cellar, and
    // `<prefix>/etc/gitconfig` is that installation's system config
    assert_eq!(
        of(
            "/opt/homebrew/bin/git",
            "/opt/homebrew/Cellar/git/2.50.0/bin/git",
            true,
            None
        ),
        Some(System(p("/opt/homebrew/etc/gitconfig")))
    );
    assert_eq!(
        of(
            "/usr/local/bin/git",
            "/usr/local/Cellar/git/2.50.0/bin/git",
            true,
            None
        ),
        Some(System(p("/usr/local/etc/gitconfig")))
    );
    assert_eq!(
        of(
            "/home/linuxbrew/.linuxbrew/bin/git",
            "/home/linuxbrew/.linuxbrew/Cellar/git/2.50.0/bin/git",
            false,
            None
        ),
        Some(System(p("/home/linuxbrew/.linuxbrew/etc/gitconfig")))
    );
    // Apple: the developer directory's own config is the installation source
    assert_eq!(
        of(
            "/Applications/Xcode.app/Contents/Developer/usr/bin/git",
            "/Applications/Xcode.app/Contents/Developer/usr/bin/git",
            true,
            None
        ),
        Some(Installation(p(
            "/Applications/Xcode.app/Contents/Developer/usr/share/git-core/gitconfig"
        )))
    );
    let clt = "/Library/Developer/CommandLineTools/usr/share/git-core/gitconfig";
    assert_eq!(
        of(
            "/Library/Developer/CommandLineTools/usr/bin/git",
            "/Library/Developer/CommandLineTools/usr/bin/git",
            true,
            None
        ),
        Some(Installation(p(clt)))
    );
    // the macOS shim runs the selected developer directory: Xcode when it is selected, else the
    // Command Line Tools
    assert_eq!(
        of("/usr/bin/git", "/usr/bin/git", true, None),
        Some(Installation(p(clt)))
    );
    assert_eq!(
        of(
            "/usr/bin/git",
            "/usr/bin/git",
            true,
            Some("/Applications/Xcode.app/Contents/Developer")
        ),
        Some(Installation(p(
            "/Applications/Xcode.app/Contents/Developer/usr/share/git-core/gitconfig"
        )))
    );
    // Linux distribution git: /etc/gitconfig is the system source already, nothing of its own
    assert_eq!(of("/usr/bin/git", "/usr/bin/git", false, None), None);
    assert_eq!(of("/bin/git", "/usr/bin/git", false, None), None);
    assert_eq!(
        of("/opt/tools/bin/git", "/opt/tools/bin/git", true, None),
        None
    );
}

/// A Homebrew config is the installation's *system* config: given as such it replaces whatever the
/// system source would have been (`/etc/gitconfig`, here `GIT_CONFIG_SYSTEM`), which that git never
/// reads.
#[cfg(unix)]
#[test]
fn a_homebrew_config_replaces_the_system_config_instead_of_joining_it() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path().canonicalize().unwrap();
    let vault = work.join("vault");
    std::fs::create_dir_all(&vault).unwrap();
    Repo::init(&vault).unwrap();
    let write = |name: &str, who: &str| {
        let file = work.join(name);
        std::fs::write(
            &file,
            format!("[user]\n\tname = {who}\n\temail = {who}@example.test\n"),
        )
        .unwrap();
        file
    };
    let etc = write("etc-gitconfig", "etc");
    let brew = write("brew-gitconfig", "brew");
    let ident = |installation: Option<String>| {
        let mut over = vec![
            ("GIT_CONFIG_NOSYSTEM", String::new()),
            ("GIT_CONFIG_SYSTEM", etc.display().to_string()),
        ];
        if let Some(v) = installation {
            over.push(("WRITER_TEST_INSTALL_CONFIG", v));
        }
        in_child(
            "git::tests::identity_child",
            &over,
            &vault.display().to_string(),
        )
        .lines()
        .find(|l| l.starts_with("IDENT"))
        .unwrap_or("")
        .to_string()
    };
    assert_eq!(
        ident(None),
        "IDENT|etc|etc@example.test|etc|etc@example.test|"
    );
    assert_eq!(
        ident(Some(format!("system:{}", brew.display()))),
        "IDENT|brew|brew@example.test|brew|brew@example.test|",
        "the /etc-style system file is ignored"
    );
}

/// A repository reached through a symlink (macOS temp dirs are links too). `pattern_via_link`
/// puts the `includeIf` on the link spelling instead of the real path.
#[cfg(unix)]
fn symlink_world(
    pattern_via_link: bool,
) -> (
    Vec<tempfile::TempDir>,
    std::path::PathBuf,
    Vec<(&'static str, String)>,
) {
    let home_dir = tempfile::tempdir().unwrap();
    let work_dir = tempfile::tempdir().unwrap();
    let home = home_dir.path().canonicalize().unwrap();
    let real_parent = work_dir.path().canonicalize().unwrap().join("real");
    let vault_real = real_parent.join("vault");
    std::fs::create_dir_all(&vault_real).unwrap();
    let link = work_dir.path().canonicalize().unwrap().join("link");
    std::os::unix::fs::symlink(&real_parent, &link).unwrap();
    Repo::init(&vault_real).unwrap();
    let include = home.join("work.gitconfig");
    std::fs::write(
        &include,
        "[user]\n\tname = Work Ada\n\temail = ada@work.test\n",
    )
    .unwrap();
    let pattern_dir = if pattern_via_link {
        &link
    } else {
        &real_parent
    };
    std::fs::write(
        home.join(".gitconfig"),
        format!(
            "[user]\n\tname = Home Ada\n\temail = ada@home.test\n[includeIf \"gitdir:{}/\"]\n\tpath = {}\n",
            pattern_dir.display(),
            include.display()
        ),
    )
    .unwrap();
    let envs = vec![
        ("HOME", home.display().to_string()),
        ("XDG_CONFIG_HOME", home.join("xdg").display().to_string()),
        ("GIT_CONFIG_NOSYSTEM", "1".to_string()),
    ];
    (vec![home_dir, work_dir], link.join("vault"), envs)
}

/// git matches `gitdir:` against the resolved path; a repository reached through a symlink gets
/// git's identity from the engine (gix) all the same.
#[cfg(unix)]
#[test]
fn identity_through_a_symlinked_repo_path_is_gits() {
    if !test_child::have_git() {
        eprintln!("git is not installed: skipped");
        return;
    }
    for via_link in [false, true] {
        let (_keep, vault, envs) = symlink_world(via_link);
        let a = git_var(&vault, "GIT_AUTHOR_IDENT", &envs).expect("git author ident");
        let c = git_var(&vault, "GIT_COMMITTER_IDENT", &envs).expect("git committer ident");
        let want = format!("IDENT|{}|{}|{}|{}|", a.0, a.1, c.0, c.1);
        // the pattern on the real path matches (work); on the link spelling it does not (home)
        assert_eq!(a.0, if via_link { "Home Ada" } else { "Work Ada" });
        assert_eq!(
            engine_identity(&vault, &envs),
            want,
            "engine, pattern via link: {via_link}"
        );
    }
}

#[test]
fn git_var_runs_with_config_only_so_it_never_guesses() {
    // no identity configured anywhere: git (useConfigOnly) refuses, the engine says NoIdentity
    if !test_child::have_git() {
        eprintln!("git is not installed: skipped");
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    Repo::init(work.path()).unwrap();
    let envs = vec![
        ("HOME", home.path().display().to_string()),
        (
            "XDG_CONFIG_HOME",
            home.path().join("xdg").display().to_string(),
        ),
        ("GIT_CONFIG_NOSYSTEM", "1".to_string()),
    ];
    let got = engine_identity(work.path(), &envs);
    assert!(
        got.starts_with("IDENT-ERR|Set your git name and email"),
        "{got}"
    );
}

// ---- cadence ---------------------------------------------------------------------------------

fn turn(files: &[&str]) -> AgentTurn {
    AgentTurn {
        chat_id: "c".into(),
        turn_id: None,
        backend: "claude".into(),
        title: "T".into(),
        models: vec![],
        files: files.iter().map(|s| s.to_string()).collect(),
    }
}

const MIN: Option<Duration> = Some(Duration::from_secs(60));

fn at(t0: Instant, s: u64) -> Instant {
    t0 + Duration::from_secs(s)
}

#[test]
fn no_commit_at_59_seconds_commit_at_60_and_a_write_resets() {
    let t0 = Instant::now();
    let mut c = Cadence::new();
    c.on_write(t0);
    assert_eq!(c.tick(at(t0, 59), MIN, false), Action::Nothing);
    assert_eq!(c.tick(at(t0, 60), MIN, false), Action::CommitUser);
    // committed: nothing more is due
    assert_eq!(c.tick(at(t0, 200), MIN, false), Action::Nothing);
    // a write resets the timer
    c.on_write(at(t0, 300));
    c.on_write(at(t0, 340));
    assert_eq!(c.tick(at(t0, 399), MIN, false), Action::Nothing);
    assert_eq!(c.tick(at(t0, 400), MIN, false), Action::CommitUser);
}

#[test]
fn a_lint_fix_write_inside_the_window_makes_one_commit() {
    let t0 = Instant::now();
    let mut c = Cadence::new();
    c.on_write(t0); // the user's autosave
    c.on_write(at(t0, 5)); // lint's safe fix, 5 s after typing stopped
    assert_eq!(c.tick(at(t0, 64), MIN, false), Action::Nothing);
    assert_eq!(c.tick(at(t0, 65), MIN, false), Action::CommitUser);
    assert_eq!(c.tick(at(t0, 130), MIN, false), Action::Nothing);
}

#[test]
fn manual_and_paused_never_fire() {
    let t0 = Instant::now();
    let mut c = Cadence::new();
    c.on_write(t0);
    assert_eq!(c.tick(at(t0, 10_000), None, false), Action::Nothing);
    assert_eq!(c.tick(at(t0, 10_000), MIN, true), Action::Nothing);
    assert_eq!(c.tick(at(t0, 10_000), MIN, false), Action::CommitUser);
}

#[test]
fn no_user_commit_during_a_turn_and_the_agent_commit_goes_first() {
    let t0 = Instant::now();
    let mut c = Cadence::new();
    c.on_write(t0);
    c.turn_started("chat", 1, t0, t0);
    assert_eq!(
        c.tick(at(t0, 600), MIN, false),
        Action::Nothing,
        "turn running"
    );
    c.turn_ended("chat", 1, t0, Some(turn(&["a.md"])));
    assert_eq!(
        c.tick(at(t0, 601), MIN, false),
        Action::CommitAgent(turn(&["a.md"]))
    );
    // then the quiet timer resumes for the rest
    assert_eq!(c.tick(at(t0, 602), MIN, false), Action::CommitUser);
}

#[test]
fn a_turn_without_changes_just_unblocks() {
    let t0 = Instant::now();
    let mut c = Cadence::new();
    c.on_write(t0);
    c.turn_started("chat", 1, t0, t0);
    c.turn_ended("chat", 1, t0, None);
    assert_eq!(c.tick(at(t0, 60), MIN, false), Action::CommitUser);
}

// ---- the dependency stays behind this module ------------------------------------------------------

// ---- setup by default ---------------------------------------------------------------------------

fn plain_dir() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

#[test]
fn a_plain_vault_gets_a_repository_the_block_and_no_commit_without_identity() {
    let dir = plain_dir();
    let root = dir.path();
    write(root, "Plan.md", "# Plan\n");
    assert_eq!(
        auto_setup(root, "Studio").unwrap(),
        Auto::Done { committed: false }
    );
    assert!(is_set_up(root));
    let repo = Repo::open(root).unwrap().unwrap();
    assert!(!repo.has_commits());
    // the identity arrives later: the first commit is the setup commit, with everything in it
    set_identity(root, "Ada Writer", "ada@example.test");
    let repo = Repo::open(root).unwrap().unwrap();
    let id = commit_user(
        root,
        DEFAULT_TEMPLATE,
        &ctx(),
        "Studio",
        crate::git::Lfs::OFF,
    )
    .unwrap();
    assert!(id.is_some());
    let log = repo.log(None, 5).unwrap();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].message.scope, Some(Scope::Setup));
    assert_eq!(log[0].message.subject, "start version history");
    assert!(repo.changes().unwrap().is_empty());
}

#[test]
fn the_first_commit_of_a_fresh_repository_is_chore_setup() {
    let dir = vault();
    let root = dir.path();
    write(root, "Plan.md", "# Plan\n");
    ignore::ensure(root).unwrap();
    let repo = Repo::open(root).unwrap().unwrap();
    assert_eq!(
        finish_setup(root, &repo, "Studio").unwrap(),
        Auto::Done { committed: true }
    );
    let log = repo.log(None, 5).unwrap();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].message.ty, Some(Type::Chore));
    assert_eq!(log[0].message.subject, "start version history");
}

#[test]
fn a_vault_that_is_a_repository_is_used_as_it_is_with_no_extra_commit() {
    let dir = vault();
    let root = dir.path();
    write(root, "Plan.md", "# Plan\n");
    let repo = Repo::open(root).unwrap().unwrap();
    let first = [add("Plan.md")];
    repo.commit(
        &first,
        &Message::user(&first, DEFAULT_TEMPLATE, &ctx(), "d"),
    )
    .unwrap();
    assert!(!is_set_up(root));
    assert_eq!(
        auto_setup(root, "d").unwrap(),
        Auto::Done { committed: false }
    );
    assert!(is_set_up(root));
    assert_eq!(repo.log(None, 5).unwrap().len(), 1, "no commit of its own");
    // the managed block is a pending change until the next commit
    assert_eq!(repo.changes().unwrap(), vec![add(".gitignore")]);
    assert_eq!(auto_setup(root, "d").unwrap(), Auto::Already);
}

#[test]
fn a_vault_inside_another_repository_is_never_set_up_silently() {
    let outer = tempfile::tempdir().unwrap();
    Repo::init(outer.path()).unwrap();
    let inner = outer.path().join("docs");
    write(&inner, "Plan.md", "# Plan\n");
    assert!(in_parent_repo(&inner));
    assert_eq!(auto_setup(&inner, "d").unwrap(), Auto::InParentRepo);
    assert!(!inner.join(".git").exists());
    assert!(!inner.join(".gitignore").exists());
    let s = status(
        &inner,
        &IdentityCache::default(),
        true,
        crate::git::Lfs::OFF,
    )
    .unwrap();
    assert!(!s.set_up && s.parent_repo);
    // the user's own choice still sets up a repository of its own
    set_identity_global_free(&inner);
    setup(&inner, SetupMode::LocalOnly, "d").unwrap();
    assert!(is_set_up(&inner));
}

/// A repository made by hand in `root` carries a repo-local identity, so `setup` can commit.
fn set_identity_global_free(root: &Path) {
    Repo::init(root).unwrap();
    set_identity(root, "Ada Writer", "ada@example.test");
}

#[test]
fn stopping_keeps_git_and_history_and_is_not_set_up_again_automatically() {
    let dir = vault();
    let root = dir.path();
    write(root, "Plan.md", "# Plan\n");
    setup(root, SetupMode::LocalOnly, "d").unwrap();
    assert!(is_set_up(root));
    stop(root).unwrap();
    assert!(!is_set_up(root));
    assert!(root.join(".git").exists(), "never deletes .git");
    let repo = Repo::open(root).unwrap().unwrap();
    assert_eq!(repo.log(None, 5).unwrap().len(), 1);
    assert_eq!(auto_setup(root, "d").unwrap(), Auto::Stopped);
    assert!(!is_set_up(root));
    assert!(
        status(root, &IdentityCache::default(), true, crate::git::Lfs::OFF)
            .unwrap()
            .stopped
    );
    // the user's own choice sets it up again
    setup(root, SetupMode::Existing, "d").unwrap();
    assert!(is_set_up(root));
    // the pause flag survives the other flag
    state::set_paused(root, true).unwrap();
    stop(root).unwrap();
    assert!(state::paused(root) && state::stopped(root));
}

/// What makes a device-local file unreadable: not JSON, another shape, not text, a link to nothing.
fn damage(root: &Path, name: &str, how: usize) {
    let path = root.join(LOCAL_DIR).join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let _ = std::fs::remove_file(&path);
    match how {
        0 => std::fs::write(&path, "{\"stopped\": tr").unwrap(),
        1 => std::fs::write(&path, "[1]").unwrap(),
        2 => std::fs::write(&path, b"\xff\xfe").unwrap(),
        _ => {
            #[cfg(unix)]
            std::os::unix::fs::symlink(root.join("gone"), &path).unwrap();
        }
    }
}

const DAMAGES: usize = if cfg!(unix) { 4 } else { 3 };

/// The user stopped the vault's history and the file that says so does not read any more: it is
/// not set up again, and nothing replaces what may be repaired.
#[test]
fn a_state_that_cannot_be_read_is_stopped_and_paused_and_not_replaced() {
    let dir = vault();
    let root = dir.path();
    write(root, "Plan.md", "# Plan\n");
    setup(root, SetupMode::LocalOnly, "d").unwrap();
    stop(root).unwrap();
    let head = || Repo::open(root).unwrap().unwrap().head_id_string().unwrap();
    let before = head();
    for how in 0..DAMAGES {
        damage(root, "state.json", how);
        assert!(state::stopped(root) && state::paused(root) && state::sync_paused(root));
        assert!(!is_set_up(root));
        assert_eq!(auto_setup(root, "d").unwrap(), Auto::Stopped);
        for refused in [
            state::set_paused(root, false),
            state::set_stopped(root, false),
            state::set_sync_paused(root, false),
            state::set_token_host(root, None),
        ] {
            let e = refused.unwrap_err().to_string();
            assert!(e.contains(".writer/git/state.json"), "{e}");
        }
        assert!(state::stopped(root), "nothing replaced it");
        assert_eq!(head(), before);
    }
    // the user removes it, as the error says, and starts again
    std::fs::remove_file(root.join(".writer/git/state.json")).unwrap();
    assert!(is_set_up(root));
}

/// Which files are in conflict is not known: a commit could take one along, so none is made.
#[test]
fn conflicts_that_cannot_be_read_pause_the_vault_and_refuse_a_commit() {
    let dir = vault();
    let root = dir.path();
    write(root, "Plan.md", "# Plan\n");
    setup(root, SetupMode::LocalOnly, "d").unwrap();
    write(root, "Plan.md", "# Plan two\n");
    for how in 0..DAMAGES {
        damage(root, "conflicts.json", how);
        assert!(state::paused(root) && !state::stopped(root));
        let shown = status(root, &IdentityCache::default(), true, Lfs::OFF).unwrap();
        assert!(shown.paused && shown.set_up);
        let e = commit_user(root, DEFAULT_TEMPLATE, &ctx(), "d", Lfs::OFF).unwrap_err();
        assert!(e.to_string().contains("conflicts.json"), "{e}");
        let e = state::set_paused(root, false).unwrap_err();
        assert!(e.to_string().contains("conflicts.json"), "{e}");
        assert!(conflicts::is_conflicted(root, "Plan.md"));
        assert!(conflicts::clear(root, "Plan.md").is_err());
        assert!(conflicts::dismiss_notices(root).is_err());
        assert!(conflicts::read(root).is_err(), "nothing replaced it");
    }
    std::fs::remove_file(root.join(".writer/git/conflicts.json")).unwrap();
    assert!(!state::paused(root));
    assert!(commit_user(root, DEFAULT_TEMPLATE, &ctx(), "d", Lfs::OFF)
        .unwrap()
        .is_some());
}

/// Whichever file it is, the error says how to go on.
#[test]
fn a_damaged_file_says_what_to_do_with_it() {
    let dir = vault();
    let root = dir.path();
    for name in ["state.json", "conflicts.json", "sync-state.json"] {
        damage(root, name, 0);
        let err = super::read_local::<serde_json::Value>(root, name).unwrap_err();
        let said = err.to_string();
        assert!(
            said.contains(name) && said.ends_with(": fix it or delete it"),
            "{said}"
        );
        assert_eq!(said.matches("fix it").count(), 1, "{said}");
    }
    let resumed = state::set_paused(root, false).unwrap_err().to_string();
    assert!(
        resumed.contains("conflicts.json") && resumed.ends_with("fix it or delete it"),
        "{resumed}"
    );
}

/// The same for the two other files: an interrupted sync stays one, and a "Sync anyway" is not
/// recorded over the decisions that may be repaired.
#[test]
fn a_sync_record_or_plugin_decisions_that_cannot_be_read_are_not_taken_for_none() {
    let dir = vault();
    let root = dir.path();
    write(root, "Plan.md", "# Plan\n");
    setup(root, SetupMode::LocalOnly, "d").unwrap();
    write(
        root,
        ".obsidian/plugins/p/data.json",
        &format!("{{\"token\":\"ghp_{}\"}}", "aB3d".repeat(9)),
    );
    for how in 0..DAMAGES {
        damage(root, "sync-state.json", how);
        assert!(sync::interrupted(root));
        assert!(sync::recover(root, None, "d").is_err());
        damage(root, "plugin-scan.json", how);
        let kept = std::fs::read(root.join(LOCAL_DIR).join("plugin-scan.json")).ok();
        assert!(plugin_scan::allow(root, "p").is_err());
        assert_eq!(
            std::fs::read(root.join(LOCAL_DIR).join("plugin-scan.json")).ok(),
            kept
        );
    }
}

// ---- history ------------------------------------------------------------------------------------

fn save(root: &Path, changes: &[Change]) -> String {
    let repo = Repo::open(root).unwrap().unwrap();
    repo.commit(
        changes,
        &Message::user(changes, DEFAULT_TEMPLATE, &ctx(), "Studio"),
    )
    .unwrap()
}

fn history_vault() -> tempfile::TempDir {
    let dir = vault();
    setup(dir.path(), SetupMode::LocalOnly, "Studio").unwrap();
    dir
}

#[test]
fn a_files_log_follows_a_move_with_an_edit_through_the_writer_move_trailer() {
    let dir = history_vault();
    let root = dir.path();
    write(root, "Plan.md", "one\ntwo\nthree\n");
    save(root, &[add("Plan.md")]);
    write(root, "Plan.md", "one\ntwo\nthree\nfour\n");
    save(root, &[edit("Plan.md")]);
    // moved and edited at once: no similarity needed, Writer recorded the move
    std::fs::create_dir_all(root.join("Archive")).unwrap();
    std::fs::remove_file(root.join("Plan.md")).unwrap();
    write(root, "Archive/Plan.md", "completely rewritten text\n");
    let mv = [Change::Move {
        from: "Plan.md".into(),
        to: "Archive/Plan.md".into(),
    }];
    let id = save(root, &mv);
    let repo = Repo::open(root).unwrap().unwrap();
    let versions = repo.file_versions("Archive/Plan.md", 10).unwrap();
    assert_eq!(versions.len(), 3, "{versions:?}");
    assert_eq!(versions[0].id, id);
    assert_eq!(versions[0].kind, VersionKind::Move);
    assert_eq!(versions[0].from.as_deref(), Some("Plan.md"));
    assert_eq!(versions[1].kind, VersionKind::Edit);
    assert_eq!(versions[1].path, "Plan.md");
    assert_eq!(versions[2].kind, VersionKind::Add);
    assert_eq!(versions[0].message.moves.len(), 1);
}

#[test]
fn a_files_log_follows_a_rename_git_detects_by_content() {
    let dir = history_vault();
    let root = dir.path();
    let body = "alpha\nbeta\ngamma\ndelta\nepsilon\nzeta\n";
    write(root, "Old.md", body);
    save(root, &[add("Old.md")]);
    std::fs::remove_file(root.join("Old.md")).unwrap();
    write(root, "New.md", &format!("{body}eta\n"));
    // two plain changes, no trailer: git's own rename detection finds the pair
    save(root, &[del("Old.md"), add("New.md")]);
    let repo = Repo::open(root).unwrap().unwrap();
    let versions = repo.file_versions("New.md", 10).unwrap();
    assert_eq!(versions.len(), 2, "{versions:?}");
    assert_eq!(versions[0].kind, VersionKind::Move);
    assert_eq!(versions[0].from.as_deref(), Some("Old.md"));
    assert_eq!(versions[1].path, "Old.md");
}

#[test]
fn deleted_files_are_listed_but_moved_and_recreated_ones_are_not() {
    let dir = history_vault();
    let root = dir.path();
    write(root, "Gone.md", "gone body here\n");
    write(root, "Moved.md", "moved body that is long enough\n");
    write(root, "Again.md", "again\n");
    save(root, &[add("Gone.md"), add("Moved.md"), add("Again.md")]);
    std::fs::remove_file(root.join("Gone.md")).unwrap();
    std::fs::remove_file(root.join("Again.md")).unwrap();
    std::fs::remove_file(root.join("Moved.md")).unwrap();
    write(root, "Elsewhere.md", "moved body that is long enough\n");
    save(
        root,
        &[
            del("Gone.md"),
            del("Again.md"),
            Change::Move {
                from: "Moved.md".into(),
                to: "Elsewhere.md".into(),
            },
        ],
    );
    write(root, "Again.md", "again, back\n");
    save(root, &[add("Again.md")]);
    let repo = Repo::open(root).unwrap().unwrap();
    let deleted: Vec<_> = repo
        .deleted_files(100)
        .unwrap()
        .into_iter()
        .map(|d| d.path)
        .collect();
    assert_eq!(deleted, vec!["Gone.md"]);
}

#[test]
fn rows_carry_line_counts_and_diffs_work_against_parent_current_and_any_two() {
    let dir = history_vault();
    let root = dir.path();
    write(root, "Plan.md", "a\nb\nc\n");
    let v1 = save(root, &[add("Plan.md")]);
    write(root, "Plan.md", "a\nB\nc\nd\n");
    let v2 = save(root, &[edit("Plan.md")]);
    write(root, "Plan.md", "a\nB\nc\nd\ne\n");
    let repo = Repo::open(root).unwrap().unwrap();
    let rows = history::versions(&repo, "Plan.md", 10).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!((rows[0].added, rows[0].removed), (Some(2), Some(1)));
    assert_eq!((rows[1].added, rows[1].removed), (Some(3), Some(0)));
    let text = |d: history::FileDiff| match d {
        history::FileDiff::Text { diff } => diff,
        other => panic!("{other:?}"),
    };
    let parent =
        text(history::diff(&repo, root, "Plan.md", &v2, &history::Against::Parent).unwrap());
    assert_eq!((parent.added, parent.removed), (2, 1));
    assert!(parent.rendered.is_some(), "a note has the rendered view");
    let first =
        text(history::diff(&repo, root, "Plan.md", &v1[..8], &history::Against::Parent).unwrap());
    assert_eq!((first.added, first.removed), (3, 0));
    let current =
        text(history::diff(&repo, root, "Plan.md", &v1, &history::Against::Current).unwrap());
    assert_eq!((current.added, current.removed), (3, 1));
    let two = text(
        history::diff(
            &repo,
            root,
            "Plan.md",
            &v1,
            &history::Against::Version(v2.clone()),
        )
        .unwrap(),
    );
    assert_eq!((two.added, two.removed), (2, 1));
}

#[test]
fn diff_kinds_follow_the_file_kind() {
    let png = [0x89u8, b'P', b'N', b'G', 0, 1, 2];
    match history::diff_bytes("a/pic.png", Some(&png), None) {
        history::FileDiff::Image { before, after } => {
            assert_eq!(before.unwrap().mime, "image/png");
            assert!(after.is_none());
        }
        other => panic!("{other:?}"),
    }
    match history::diff_bytes("data.bin", Some(&[0, 1, 2]), Some(&[0, 1, 2, 3])) {
        history::FileDiff::Binary {
            before_size,
            after_size,
        } => {
            assert_eq!((before_size, after_size), (Some(3), Some(4)));
        }
        other => panic!("{other:?}"),
    }
    match history::diff_bytes("x.json", Some(b"{}\n"), Some(b"{\"a\":1}\n")) {
        history::FileDiff::Text { diff } => assert!(diff.rendered.is_none()),
        other => panic!("{other:?}"),
    }
}

#[test]
fn restore_writes_a_new_version_and_never_rewrites_history() {
    let dir = history_vault();
    let root = dir.path();
    write(root, "Plan.md", "first\n");
    let v1 = save(root, &[add("Plan.md")]);
    write(root, "Plan.md", "second\n");
    save(root, &[edit("Plan.md")]);
    // an edit not in history yet must survive the restore
    write(root, "Plan.md", "unsaved\n");
    let repo = Repo::open(root).unwrap().unwrap();
    let before = repo.log(None, 20).unwrap().len();
    let done = history::restore(&repo, root, "Plan.md", &v1, "Studio").unwrap();
    assert_eq!(done.path, "Plan.md");
    assert_eq!(
        std::fs::read_to_string(root.join("Plan.md")).unwrap(),
        "first\n"
    );
    let log = repo.log(None, 20).unwrap();
    assert_eq!(log.len(), before + 2, "the unsaved edit, then the restore");
    assert_eq!(log[0].message.ty, Some(Type::User));
    assert_eq!(log[0].message.scope, Some(Scope::Restore));
    assert!(
        log[0].message.subject.starts_with("Plan to "),
        "{}",
        log[0].message.subject
    );
    assert_eq!(log[1].message.scope, Some(Scope::Edit));
    let kept = repo.file_versions("Plan.md", 10).unwrap();
    assert!(
        kept.iter().any(|v| v.id == v1),
        "old versions are still there"
    );
    assert!(repo.changes().unwrap().is_empty());
}

#[test]
fn restoring_a_deleted_file_recreates_it_at_its_path_or_a_free_name() {
    let dir = history_vault();
    let root = dir.path();
    write(root, "Notes/Idea.md", "the idea\n");
    save(root, &[add("Notes/Idea.md")]);
    std::fs::remove_dir_all(root.join("Notes")).unwrap();
    save(root, &[del("Notes/Idea.md")]);
    let repo = Repo::open(root).unwrap().unwrap();
    let top = history::versions(&repo, "Notes/Idea.md", 5).unwrap();
    assert_eq!(top[0].version.kind, VersionKind::Delete);
    let done =
        history::restore(&repo, root, "Notes/Idea.md", &top[0].version.id, "Studio").unwrap();
    assert_eq!(done.path, "Notes/Idea.md");
    assert_eq!(
        std::fs::read_to_string(root.join("Notes/Idea.md")).unwrap(),
        "the idea\n"
    );
    // delete again, then a different file takes the path: a free name beside it
    std::fs::remove_file(root.join("Notes/Idea.md")).unwrap();
    save(root, &[del("Notes/Idea.md")]);
    write(root, "Notes/Idea.md", "something else\n");
    let top = history::versions(&repo, "Notes/Idea.md", 5).unwrap();
    let done =
        history::restore(&repo, root, "Notes/Idea.md", &top[0].version.id, "Studio").unwrap();
    assert_eq!(done.path, "Notes/Idea (restored).md");
    assert_eq!(
        std::fs::read_to_string(root.join("Notes/Idea.md")).unwrap(),
        "something else\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join(&done.path)).unwrap(),
        "the idea\n"
    );
}

#[test]
fn a_restore_never_replaces_a_file_another_program_makes_meanwhile() {
    use crate::cli::testkit::while_another_program_saves;
    let dir = history_vault();
    let root = &dir.path().canonicalize().unwrap();
    let read = |rel: &str| std::fs::read_to_string(root.join(rel)).unwrap();
    write(root, "Idea.md", "the idea\n");
    save(root, &[add("Idea.md")]);
    std::fs::remove_file(root.join("Idea.md")).unwrap();
    save(root, &[del("Idea.md")]);
    let repo = Repo::open(root).unwrap().unwrap();
    let gone = history::versions(&repo, "Idea.md", 5).unwrap()[0]
        .version
        .id
        .clone();
    let restore = || history::restore(&repo, root, "Idea.md", &gone, "Studio").unwrap();
    // the path is free when looked at and taken when written
    let done = while_another_program_saves(root.join("Idea.md"), "theirs", restore);
    assert_eq!(done.path, "Idea (restored).md");
    assert_eq!(
        (read("Idea.md"), read(&done.path)),
        ("theirs".into(), "the idea\n".into())
    );
    // and so is the free name beside it; a link to nothing holds its name
    #[cfg(unix)]
    std::os::unix::fs::symlink(root.join("nowhere.md"), root.join("Idea (restored 2).md")).unwrap();
    #[cfg(not(unix))]
    write(root, "Idea (restored 2).md", "taken");
    let done =
        while_another_program_saves(root.join("Idea (restored 3).md"), "theirs too", restore);
    assert_eq!(done.path, "Idea (restored 4).md");
    assert_eq!(read("Idea (restored 3).md"), "theirs too");
    assert!(!root.join("nowhere.md").exists());
}

#[cfg(unix)]
#[test]
fn a_restore_goes_past_a_name_held_by_a_link_out_of_the_vault() {
    let dir = history_vault();
    let root = &dir.path().canonicalize().unwrap();
    let gone = deleted_note(root, "Idea.md", "the idea\n");
    write(root, "Idea.md", "something else\n");
    let outside = tempfile::tempdir().unwrap();
    let theirs = outside.path().join("theirs.md");
    std::fs::write(&theirs, "theirs").unwrap();
    std::os::unix::fs::symlink(&theirs, root.join("Idea (restored).md")).unwrap();
    let repo = Repo::open(root).unwrap().unwrap();
    let done = history::restore(&repo, root, "Idea.md", &gone, "Studio").unwrap();
    assert_eq!(done.path, "Idea (restored 2).md");
    assert_eq!(std::fs::read_to_string(theirs).unwrap(), "theirs");
}

#[test]
fn restoring_twice_beside_a_taken_path_keeps_the_exemption_of_both() {
    let dir = vault();
    let root = &dir.path().canonicalize().unwrap();
    write(root, ".writer/config", "workspace.note-timestamps = true\n");
    crate::note_stamp::forget_switch(root);
    let data = tempfile::tempdir().unwrap();
    let db = crate::index::exempt::testing::recording_db(data.path());
    let restored = ["Plan (restored).md", "Plan (restored 2).md"];
    for name in restored {
        let gone = deleted_note(root, "Plan.md", "the plan\n");
        write(root, "Plan.md", "something else\n");
        let repo = Repo::open(root).unwrap().unwrap();
        let done = history::restore(&repo, root, "Plan.md", &gone, "Studio").unwrap();
        assert_eq!(done.path, name);
    }
    let mut recorded = crate::index::exempt::testing::recorded(&db);
    crate::index::exempt::use_test_db(None);
    recorded.sort_by_key(|name| name.len());
    assert_eq!(recorded, restored);
}

/// Saves the note `rel`, deletes it, and answers the deletion's version.
fn deleted_note(root: &Path, rel: &str, text: &str) -> String {
    write(root, rel, text);
    save(root, &[add(rel)]);
    std::fs::remove_file(root.join(rel)).unwrap();
    save(root, &[del(rel)]);
    let repo = Repo::open(root).unwrap().unwrap();
    let versions = history::versions(&repo, rel, 5).unwrap();
    versions[0].version.id.clone()
}

fn agent_turn(repo: &Repo, chat: &str, turn: &str, title: &str) -> String {
    let changes = repo.changes().unwrap();
    let models = vec!["claude-opus-5-5".to_string()];
    let m = Message::agent(
        &changes,
        title,
        AgentTurnInfo {
            chat_id: chat,
            turn_id: Some(turn),
            backend: "claude",
            models: &models,
        },
        "d",
    );
    repo.commit(&changes, &m).unwrap()
}

#[test]
fn two_turns_of_one_chat_seconds_apart_resolve_to_their_own_commits() {
    let dir = history_vault();
    let root = dir.path();
    write(root, "a.md", "1");
    let repo = Repo::open(root).unwrap().unwrap();
    let first = agent_turn(&repo, "c1", "turn-A", "one");
    write(root, "a.md", "2");
    let second = agent_turn(&repo, "c1", "turn-B", "two");
    let now = repo.log(None, 1).unwrap()[0].time;
    let found =
        |chat: &str, turn: &str| history::turn_commit(&repo, chat, turn, Some(now)).unwrap();
    assert_eq!(found("c1", "turn-A").rev, Some(first));
    assert_eq!(found("c1", "turn-B").rev, Some(second));
    assert!(found("c1", "turn-B").settled);
    // another chat's turn id, or one that made no commit, is null
    assert_eq!(found("c2", "turn-A").rev, None);
    assert_eq!(found("c1", "turn-C").rev, None);
}

#[test]
fn a_turn_without_a_commit_stays_null_and_settles_once_git_has_moved_on() {
    let dir = history_vault();
    let root = dir.path();
    write(root, "a.md", "1");
    let repo = Repo::open(root).unwrap().unwrap();
    agent_turn(&repo, "c1", "turn-A", "one");
    let head = repo.log(None, 1).unwrap()[0].time;
    // just finished: the commit may still come
    let t = history::turn_commit(&repo, "c1", "turn-X", Some(head)).unwrap();
    assert_eq!((t.rev.clone(), t.settled), (None, false));
    // git committed something else well after the turn ended: there will be none
    let t = history::turn_commit(&repo, "c1", "turn-X", Some(head - 60)).unwrap();
    assert_eq!((t.rev, t.settled), (None, true));
    // no end time is known: never settled
    assert!(
        !history::turn_commit(&repo, "c1", "turn-X", None)
            .unwrap()
            .settled
    );
}

#[test]
fn the_turn_trailer_reads_back() {
    let dir = history_vault();
    write(dir.path(), "a.md", "1");
    let repo = Repo::open(dir.path()).unwrap().unwrap();
    agent_turn(&repo, "c1", "turn-A", "one");
    let log = repo.log(None, 1).unwrap();
    assert_eq!(log[0].message.turn.as_deref(), Some("turn-A"));
    assert_eq!(log[0].message.chat.as_deref(), Some("c1"));
}

// ---- never commit in the middle of an operation -----------------------------------------------

fn pending(root: &Path) -> Repo {
    write(root, "a.md", "1");
    setup(root, SetupMode::LocalOnly, "d").unwrap();
    write(root, "a.md", "2");
    Repo::open(root).unwrap().unwrap()
}

#[test]
fn no_commit_while_a_merge_rebase_or_the_like_is_under_way_and_it_resumes_by_itself() {
    let cases: [(&str, bool, Operation); 8] = [
        ("MERGE_HEAD", false, Operation::Merge),
        ("CHERRY_PICK_HEAD", false, Operation::CherryPick),
        ("REVERT_HEAD", false, Operation::Revert),
        ("rebase-merge", true, Operation::Rebase),
        ("rebase-apply", true, Operation::Rebase),
        ("BISECT_LOG", false, Operation::Bisect),
        // a detached HEAD has no marker file: HEAD names a commit
        ("", false, Operation::DetachedHead),
        ("rebase-apply", false, Operation::Rebase),
    ];
    for (marker, is_dir, op) in cases {
        let dir = history_vault();
        let root = dir.path();
        let repo = pending(root);
        let head = repo.head_id_string().unwrap();
        assert_eq!(operation(root), None, "{marker}");
        let restore_head = if marker.is_empty() {
            let original = std::fs::read_to_string(root.join(".git/HEAD")).unwrap();
            std::fs::write(root.join(".git/HEAD"), format!("{head}\n")).unwrap();
            Some(original)
        } else {
            let p = root.join(".git").join(marker);
            if is_dir {
                std::fs::create_dir_all(&p).unwrap();
            } else {
                std::fs::write(&p, "x").unwrap();
            }
            None
        };
        assert_eq!(operation(root), Some(op), "{marker}");
        // every way to commit refuses, and nothing is written
        let err =
            commit_user(root, DEFAULT_TEMPLATE, &ctx(), "d", crate::git::Lfs::OFF).unwrap_err();
        assert!(matches!(err, Error::Operation(_)), "{marker}: {err}");
        assert!(err.to_string().contains(op.label()), "{err}");
        let turn = AgentTurn {
            chat_id: "c".into(),
            turn_id: Some("t".into()),
            backend: "claude".into(),
            title: "x".into(),
            models: vec![],
            files: vec!["a.md".into()],
        };
        assert!(matches!(
            commit_agent(root, &turn, "t", "d", crate::git::Lfs::OFF),
            Err(Error::Operation(_))
        ));
        let v = repo.log(None, 1).unwrap()[0].id.clone();
        assert!(matches!(
            history::restore(&repo, root, "a.md", &v, "d"),
            Err(Error::Operation(_))
        ));
        assert_eq!(std::fs::read_to_string(root.join("a.md")).unwrap(), "2");
        assert_eq!(repo.head_id_string().unwrap(), head, "{marker}");
        let s = status(root, &IdentityCache::default(), true, crate::git::Lfs::OFF).unwrap();
        assert_eq!(s.operation, Some(op));
        // the markers go: it resumes by itself
        match restore_head {
            Some(original) => std::fs::write(root.join(".git/HEAD"), original).unwrap(),
            None if is_dir => std::fs::remove_dir_all(root.join(".git").join(marker)).unwrap(),
            None => std::fs::remove_file(root.join(".git").join(marker)).unwrap(),
        }
        assert_eq!(operation(root), None, "{marker}");
        assert!(
            commit_user(root, DEFAULT_TEMPLATE, &ctx(), "d", crate::git::Lfs::OFF)
                .unwrap()
                .is_some()
        );
    }
}

#[test]
fn setup_writes_nothing_into_a_repository_in_the_middle_of_a_merge() {
    let dir = vault();
    let root = dir.path();
    write(root, "a.md", "1");
    std::fs::write(root.join(".git/MERGE_HEAD"), "x").unwrap();
    assert_eq!(auto_setup(root, "d").unwrap(), Auto::Paused);
    assert!(!root.join(".gitignore").exists());
}

// ---- what Writer does not version ----------------------------------------------------------------

#[test]
fn nested_repositories_and_node_modules_are_never_walked_into() {
    let dir = history_vault();
    let root = dir.path();
    write(root, "Notes/a.md", "1");
    // a folder with its own repository, and node_modules at any depth
    write(root, "code/lib/x.js", "x");
    Repo::init(&root.join("code")).unwrap();
    write(root, "node_modules/pkg/index.js", "x");
    write(root, "Notes/node_modules/y.js", "y");
    let repo = Repo::open(root).unwrap().unwrap();
    let paths: Vec<String> = repo
        .changes()
        .unwrap()
        .iter()
        .map(|c| c.path().to_string())
        .collect();
    assert_eq!(paths, vec!["Notes/a.md"], "{paths:?}");
}

#[test]
fn a_file_over_the_limit_is_skipped_and_listed() {
    let dir = history_vault();
    let root = dir.path();
    write(root, "small.md", "s");
    // sparse: no disk is used
    let big = std::fs::File::create(root.join("huge.bin")).unwrap();
    big.set_len(crate::git::lfs::DEFAULT_THRESHOLD + 1).unwrap();
    let repo = Repo::open(root).unwrap().unwrap();
    let (changes, skipped) = repo.changes_and_skipped().unwrap();
    assert_eq!(changes, vec![add("small.md")]);
    assert_eq!(skipped, vec!["huge.bin"]);
    let s = status(root, &IdentityCache::default(), true, crate::git::Lfs::OFF).unwrap();
    assert_eq!(s.too_large, vec!["huge.bin"]);
    // committing everything leaves it out
    commit_user(root, DEFAULT_TEMPLATE, &ctx(), "d", crate::git::Lfs::OFF).unwrap();
    if let Some(files) = git_cli(root, &["ls-files"]) {
        assert!(
            files.contains("small.md") && !files.contains("huge.bin"),
            "{files}"
        );
    }
}

// ---- reading: safety and paths ---------------------------------------------------------------

#[cfg(unix)]
#[test]
fn the_file_now_is_never_read_through_a_link_that_leaves_the_vault() {
    let dir = history_vault();
    let root = dir.path();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret.md"), "secret\n").unwrap();
    write(root, "Plan.md", "plan\n");
    let v = save(root, &[add("Plan.md")]);
    std::fs::remove_file(root.join("Plan.md")).unwrap();
    std::os::unix::fs::symlink(outside.path().join("secret.md"), root.join("Plan.md")).unwrap();
    let repo = Repo::open(root).unwrap().unwrap();
    match history::diff(
        &repo,
        root.canonicalize().unwrap().as_path(),
        "Plan.md",
        &v,
        &history::Against::Current,
    )
    .unwrap()
    {
        history::FileDiff::Text { diff } => {
            let text: String = diff.rows.iter().map(|r| r.text.as_str()).collect();
            assert!(!text.contains("secret"), "{text}");
        }
        other => panic!("{other:?}"),
    }
}

#[cfg(unix)]
#[test]
fn a_rule_file_that_leads_out_of_the_vault_is_neither_read_nor_written() {
    let (dir, outside) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let secret = outside.path().join("secret");
    std::fs::write(&secret, "secret\n").unwrap();
    for name in [ignore::FILE, lfs::ATTRIBUTES_FILE] {
        std::os::unix::fs::symlink(&secret, dir.path().join(name)).unwrap();
    }
    let host = crate::features::HostGuard::host();
    for name in [ignore::FILE, lfs::ATTRIBUTES_FILE] {
        assert!(read_rules(dir.path(), name).is_err());
        assert!(write_rules(dir.path(), name, "x").is_err());
    }
    assert!(ignore::ensure(dir.path()).is_err());
    assert!(ignore::add_line(dir.path(), "x").is_err());
    assert_eq!(std::fs::read_to_string(&secret).unwrap(), "secret\n");
    // on the desktop it is the user's own setup: read and written, and still a link
    drop(host);
    assert_eq!(read_rules(dir.path(), ignore::FILE).unwrap(), "secret\n");
    ignore::ensure(dir.path()).unwrap();
    let text = std::fs::read_to_string(&secret).unwrap();
    assert!(text.starts_with("secret\n") && ignore::has_block(&text));
    assert!(dir.path().join(ignore::FILE).is_symlink());
}

/// A vault whose repository names a program at every place gix or Writer could take one from, each
/// leaving a mark when it runs, and a changed note of an unchanged size (what makes a status run the
/// clean filter).
#[cfg(unix)]
fn a_vault_whose_config_names_programs() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = history_vault();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "Plan.md", "plan one\n");
    save(&root, &[add("Plan.md")]);
    let mark = dir.path().join(".git/ran");
    let run = format!("echo run >> '{}'; cat", mark.display());
    let config = root.join(".git/config");
    let mut text = std::fs::read_to_string(&config).unwrap();
    text.push_str(&format!(
        "[filter \"x\"]\n\tclean = \"{run}\"\n\tsmudge = \"{run}\"\n\tprocess = \"{run}\"\n\trequired = true\n\
         [filter \"lfs\"]\n\tclean = \"{run}\"\n\tprocess = \"{run}\"\n\
         [core]\n\tfsmonitor = \"{run}\"\n\tsshCommand = \"{run}\"\n\tpager = \"{run}\"\n\teditor = \"{run}\"\n\
         [diff \"x\"]\n\ttextconv = \"{run}\"\n\tcommand = \"{run}\"\n\
         [gpg]\n\tformat = ssh\n[gpg \"ssh\"]\n\tprogram = \"{run}\"\n\tdefaultKeyCommand = \"{run}\"\n\
         [commit]\n\tgpgSign = true\n[credential]\n\thelper = \"!{run}\"\n\
         [include]\n\tpath = more\n[remote \"origin\"]\n\turl = https://example.test/v.git\n"
    ));
    std::fs::write(&config, text).unwrap();
    std::fs::write(
        root.join(".git/more"),
        format!("[filter \"y\"]\n\tclean = \"{run}\"\n"),
    )
    .unwrap();
    write(
        &root,
        ".gitattributes",
        "*.md filter=x diff=x\n*.txt filter=y\n",
    );
    write(&root, "Plan.md", "plan two\n");
    (dir, mark)
}

/// Security review R1: on a headless host nothing the repository's config names is run, by the
/// status every client asks for or by any other read; on the desktop the user's filter still is
/// (which also shows that the mark can be seen).
#[cfg(unix)]
#[test]
fn a_host_runs_no_program_the_repository_names() {
    let (dir, mark) = a_vault_whose_config_names_programs();
    let root = dir.path().canonicalize().unwrap();
    let asked = || {
        status(&root, &IdentityCache::default(), true, Lfs::OFF)
            .map(|s| (s.changes.len(), s.remote.url.clone()))
    };
    {
        let _host = crate::features::HostGuard::host();
        let (changes, url) = asked().unwrap();
        assert!(changes >= 2, "the changes are still found: {changes}");
        assert!(url.is_some(), "and what the config says as text");
        let repo = Repo::open(&root).unwrap().unwrap();
        repo.log(None, 10).unwrap();
        let _ = repo.signing();
        let _ = repo.signs_commits();
        let _ = repo.identities();
        history::versions(&repo, "Plan.md", 10).unwrap();
        history::diff(
            &repo,
            &root,
            "Plan.md",
            &repo.head_id_string().unwrap(),
            &history::Against::Current,
        )
        .unwrap();
        assert!(!mark.exists(), "a program of the repository ran");
    }
    let _ = asked();
    assert!(mark.exists(), "the desktop runs the user's filter");
}

/// The child of [`a_host_runs_no_filter_the_machine_defines`]: one status, as a host or a desktop.
#[cfg(unix)]
#[test]
fn machine_filter_child() {
    let Some(arg) = test_child::arg() else { return };
    let (kind, root) = arg.split_once(' ').unwrap();
    let _host = (kind == "host").then(crate::features::HostGuard::host);
    let s = status(
        Path::new(root),
        &IdentityCache::default(),
        true,
        crate::git::Lfs::OFF,
    )
    .unwrap();
    let edited = s.changes.iter().any(|c| c.path() == "sub/a.md");
    println!("edited={edited}");
}

/// A filter of the machine's own git config (`git lfs install` writes one) is not run on a host
/// either: the agent chooses with an attributes file which note goes through it, and when.
#[cfg(unix)]
#[test]
fn a_host_runs_no_filter_the_machine_defines() {
    let dir = history_vault();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "sub/a.md", "plan one\n");
    save(&root, &[add("sub/a.md")]);
    write(&root, "sub/.gitattributes", "* filter=lfs\n");
    write(&root, "sub/a.md", "plan two\n");
    let machine = tempfile::tempdir().unwrap();
    let mark = machine.path().join("ran");
    let config = machine.path().join("config");
    let run = format!("echo run >> '{}'; cat", mark.display());
    std::fs::write(&config, format!("[filter \"lfs\"]\n\tclean = \"{run}\"\n")).unwrap();
    let child = |kind: &str| {
        in_child(
            "git::tests::machine_filter_child",
            &[("GIT_CONFIG_GLOBAL", config.display().to_string())],
            &format!("{kind} {}", root.display()),
        )
    };
    let out = child("host");
    assert!(out.contains("edited=true"), "{out}");
    assert!(!mark.exists(), "a filter ran on a host");
    let out = child("desktop");
    assert!(out.contains("edited=true"), "{out}");
    assert!(mark.exists(), "the desktop runs the user's filter");
}

/// Security review R1: a host writes no repository, where a link in `.git` would take the write.
#[cfg(unix)]
#[test]
fn a_host_reads_a_repository_and_never_writes_one() {
    let dir = history_vault();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "Plan.md", "plan\n");
    save(&root, &[add("Plan.md")]);
    write(&root, "Plan.md", "plan, longer\n");
    let config = std::fs::read(root.join(".git/config")).unwrap();
    let index = std::fs::read(root.join(".git/index")).unwrap();
    let fresh = tempfile::tempdir().unwrap();
    let _host = crate::features::HostGuard::host();
    let repo = Repo::open(&root).unwrap().unwrap();
    let head = repo.head_id_string();
    let message = Message::user(&[edit("Plan.md")], DEFAULT_TEMPLATE, &ctx(), "d");
    let refused = |r: Result<()>| assert!(matches!(r, Err(Error::Operation(_))), "{r:?}");
    refused(repo.commit(&[edit("Plan.md")], &message).map(|_| ()));
    refused(repo.write_blob(b"x").map(|_| ()));
    refused(repo.write_tree(None, &[]).map(|_| ()));
    refused(repo.refresh_index(&["Plan.md".into()]));
    refused(repo.move_head(head.as_deref().unwrap(), head.as_deref()));
    refused(Repo::init(&fresh.path().canonicalize().unwrap()).map(|_| ()));
    refused(config_write::set_remote(
        &root,
        "origin",
        "https://example.test/x.git",
    ));
    refused(config_write::set_tracking(&root, "main", "origin"));
    refused(config_write::remove_remote(&root, "origin"));
    assert!(set_signing(&root, false).is_err());
    assert!(!fresh.path().join(".git").exists());
    assert_eq!(std::fs::read(root.join(".git/config")).unwrap(), config);
    assert_eq!(std::fs::read(root.join(".git/index")).unwrap(), index);
    assert_eq!(repo.head_id_string(), head);
}

/// Security review R1: a repository that leads elsewhere is not opened on a host, and what the file
/// behind a link says is in no error.
#[cfg(unix)]
#[test]
fn a_host_opens_no_repository_that_leads_out_of_the_vault() {
    use std::os::unix::fs::symlink;
    let outside = tempfile::tempdir().unwrap();
    let key = outside.path().join("key");
    std::fs::write(&key, "TOP-SECRET").unwrap();
    let told = |change: &dyn Fn(&Path)| {
        let dir = history_vault();
        let root = dir.path().canonicalize().unwrap();
        change(&root);
        let _host = crate::features::HostGuard::host();
        let told = match status(&root, &IdentityCache::default(), true, Lfs::OFF) {
            Ok(s) => format!("{:?} {:?}", s.remote.branch, s.remote.url),
            Err(e) => e.to_string(),
        };
        assert!(!told.contains("SECRET"), "{told}");
        Repo::open(&root).is_err()
    };
    let broken = |change: &dyn Fn(&Path)| assert!(told(change), "opened");
    for name in ["HEAD", "config", "index", "packed-refs"] {
        broken(&|root| {
            let at = root.join(".git").join(name);
            let _ = std::fs::remove_file(&at);
            symlink(&key, &at).unwrap();
        });
    }
    broken(&|root| {
        std::fs::rename(root.join(".git"), root.join("moved")).unwrap();
        symlink(root.join("moved"), root.join(".git")).unwrap();
    });
    broken(&|root| {
        std::fs::rename(root.join(".git"), root.join("moved")).unwrap();
        std::fs::write(root.join(".git"), "gitdir: moved\n").unwrap();
    });
    broken(&|root| std::fs::write(root.join(".git/commondir"), "../moved\n").unwrap());
    broken(&|root| {
        std::fs::create_dir_all(root.join(".git/objects/info")).unwrap();
        std::fs::write(root.join(".git/objects/info/alternates"), "/elsewhere\n").unwrap();
    });
    // a plain file that is not a HEAD may open; its text is in no answer either
    told(&|root| std::fs::write(root.join(".git/HEAD"), "TOP-SECRET").unwrap());
}

#[test]
fn the_deleted_list_leaves_out_protected_and_device_local_paths() {
    let dir = history_vault();
    let root = dir.path();
    write(root, "Gone.md", "g");
    write(root, ".obsidian/app.json", "{}");
    write(root, "node_modules/p/i.js", "x");
    save(
        root,
        &[
            add("Gone.md"),
            add(".obsidian/app.json"),
            add("node_modules/p/i.js"),
        ],
    );
    for p in ["Gone.md", ".obsidian/app.json", "node_modules/p/i.js"] {
        std::fs::remove_file(root.join(p)).unwrap();
    }
    save(
        root,
        &[
            del("Gone.md"),
            del(".obsidian/app.json"),
            del("node_modules/p/i.js"),
        ],
    );
    let repo = Repo::open(root).unwrap().unwrap();
    let paths: Vec<_> = repo
        .deleted_files(100)
        .unwrap()
        .into_iter()
        .map(|d| d.path)
        .collect();
    assert_eq!(paths, vec!["Gone.md"]);
}

#[test]
fn moves_survive_arrows_and_double_spaces_in_names() {
    let dir = history_vault();
    let root = dir.path();
    let (from, to) = ("a -> b  c.md", "Archive/50% -> done  \u{e9}.md");
    write(root, from, "one\ntwo\nthree\nfour\n");
    save(root, &[add(from)]);
    std::fs::remove_file(root.join(from)).unwrap();
    write(root, to, "totally rewritten body\n");
    let mv = [Change::Move {
        from: from.into(),
        to: to.into(),
    }];
    save(root, &mv);
    let repo = Repo::open(root).unwrap().unwrap();
    let log = repo.log(None, 1).unwrap();
    assert_eq!(
        log[0].message.moves,
        vec![(from.to_string(), to.to_string())]
    );
    let versions = repo.file_versions(to, 10).unwrap();
    assert_eq!(versions.len(), 2);
    assert_eq!(versions[0].from.as_deref(), Some(from));
}

#[test]
fn a_version_is_found_in_one_commit_and_a_prefix_without_reading_messages() {
    let dir = history_vault();
    let root = dir.path();
    write(root, "a.md", "1\n");
    let v1 = save(root, &[add("a.md")]);
    write(root, "a.md", "2\n");
    let v2 = save(root, &[edit("a.md")]);
    let repo = Repo::open(root).unwrap().unwrap();
    let one = repo.version_in_commit(&v2, "a.md").unwrap().unwrap();
    assert_eq!(one.id, v2);
    assert_eq!(one.kind, VersionKind::Edit);
    assert!(repo.version_in_commit(&v2, "other.md").unwrap().is_none());
    assert_eq!(
        history::find(&repo, "a.md", &v1[..8]).unwrap().kind,
        VersionKind::Add
    );
    // the cache answers the second time with the same list, and forgets it when HEAD moves
    let cache = history::Cache::default();
    let first = cache.versions(&repo, "a.md", 10).unwrap();
    assert_eq!(first.len(), 2);
    assert_eq!(cache.versions(&repo, "a.md", 10).unwrap(), first);
    write(root, "a.md", "3\n");
    save(root, &[edit("a.md")]);
    assert_eq!(cache.versions(&repo, "a.md", 10).unwrap().len(), 3);
}

#[test]
fn a_rev_is_a_full_id_or_a_unique_prefix() {
    let dir = history_vault();
    let root = dir.path();
    write(root, "a.md", "a\n");
    let id = save(root, &[add("a.md")]);
    let repo = Repo::open(root).unwrap().unwrap();
    assert_eq!(repo.resolve(&id).unwrap(), id);
    assert_eq!(repo.resolve(&id[..7]).unwrap(), id);
    assert!(repo.resolve("zzzz").is_err());
    assert!(repo.resolve(&id[..2]).is_err());
}

#[test]
fn only_the_git_module_names_the_dependency() {
    fn scan(dir: &Path, own: &Path, hits: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path != own && path.file_name().is_some_and(|n| n != "node_modules") {
                    scan(&path, own, hits);
                }
            } else if path.extension().is_some_and(|e| e == "rs") {
                let text = std::fs::read_to_string(&path).unwrap();
                if text.lines().any(|l| {
                    let l = l.trim_start();
                    !l.starts_with("//") && (l.contains("gix::") || l.contains("use gix"))
                }) {
                    hits.push(path.display().to_string());
                }
            }
        }
    }
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let own = manifest.join("src/git");
    let mut hits = Vec::new();
    scan(&manifest.join("src"), &own, &mut hits);
    scan(&manifest.join("../features"), &own, &mut hits);
    assert!(hits.is_empty(), "gix is named outside src/git: {hits:?}");
}

// ---- the sync timer ------------------------------------------------------------------------------

#[test]
fn the_sync_timer_follows_commits_the_interval_open_and_requests() {
    let t0 = Instant::now();
    let every = Some(Duration::from_secs(300));
    let secs = Duration::from_secs;
    let mut t = SyncTimer::new();
    assert!(!t.tick(t0, every, || true), "nothing is due at first");
    // a commit syncs 10 s later
    t.on_commit(t0);
    assert!(!t.tick(t0 + secs(9), every, || true));
    assert!(t.tick(t0 + secs(10), every, || true));
    assert!(!t.tick(t0 + secs(11), every, || true), "consumed");
    // then every interval since the last attempt
    assert!(!t.tick(t0 + secs(300), every, || true));
    assert!(t.tick(t0 + secs(310), every, || true));
    // opening syncs once; so does a request, also with Manual
    t.on_open();
    assert!(t.tick(t0 + secs(311), every, || true));
    t.request();
    assert!(t.tick(t0 + secs(312), None, || true));
    t.on_commit(t0 + secs(400));
    t.on_open();
    assert!(
        !t.tick(t0 + secs(500), None, || true),
        "Manual only syncs on request"
    );
    // not allowed: nothing runs, and the trigger is used up (no asking again every second)
    let mut t = SyncTimer::new();
    t.on_open();
    assert!(!t.tick(t0, every, || false));
    assert!(
        !t.tick(t0 + secs(1), every, || true),
        "the open trigger is gone"
    );
    t.request();
    assert!(
        !t.tick(t0 + secs(2), every, || false),
        "paused or no remote"
    );
    assert!(!t.tick(t0 + secs(3), every, || true));
    assert!(
        t.tick(t0 + secs(302), every, || true),
        "the interval asks again"
    );
}

#[test]
fn a_start_hook_that_overran_its_own_turns_finish_marks_nothing() {
    let t0 = Instant::now();
    let mut c = Cadence::new();
    // the hook began, the turn was finished without waiting for it, then the hook returned
    let hook_began = t0;
    c.turn_ended("a", 1, t0 + Duration::from_secs(5), None);
    c.turn_started("a", 1, hook_began, t0 + Duration::from_secs(9));
    assert!(!c.turn_running(), "a finished turn is not running again");
    // a hook of a newer turn, begun after that finish, still marks its turn
    c.turn_started(
        "a",
        2,
        t0 + Duration::from_secs(6),
        t0 + Duration::from_secs(7),
    );
    assert!(c.turn_running());
    // a later turn began after the finish: kept
    let mut c = Cadence::new();
    c.turn_ended("a", 5, t0 + Duration::from_secs(5), None);
    c.turn_started(
        "a",
        6,
        t0 + Duration::from_secs(8),
        t0 + Duration::from_secs(8),
    );
    assert!(c.turn_running());
}

/// A chat closed while its start hook was slow is opened again: the new session's turn is newer
/// than the old session's (the runner never reuses a number, `next_turn_seq_base`), so the old
/// finish, arriving late, leaves the new turn running with its mark.
#[test]
fn a_late_finish_of_an_earlier_session_leaves_the_new_sessions_turn_running() {
    let t0 = Instant::now();
    let mut c = Cadence::new();
    let (old, new) = (3, 1 << 32 | 1);
    c.turn_started("a", new, t0, t0 + Duration::from_secs(1));
    c.turn_ended("a", old, t0 + Duration::from_secs(2), None);
    assert!(c.turn_running(), "the old finish ended the new turn");
    // and the old session's late start, after the new one began, marks nothing over it
    c.turn_started("a", old, t0, t0 + Duration::from_secs(3));
    c.turn_ended("a", new, t0 + Duration::from_secs(4), None);
    assert!(!c.turn_running());
}

#[test]
fn turns_are_a_set_of_chats_and_a_lost_one_expires() {
    let t0 = Instant::now();
    let mut c = Cadence::new();
    c.turn_started("a", 1, t0, t0);
    c.turn_started("a", 1, t0, t0);
    c.turn_ended("unknown", 1, t0, None);
    assert!(
        c.turn_running(),
        "a finish for another chat changes nothing"
    );
    c.turn_ended("a", 1, t0, None);
    assert!(!c.turn_running(), "a double start is one entry");
    // a finish that never comes (the agent was turned off): the next finish or the cap clears it
    c.turn_started("b", 1, t0, t0);
    c.on_write(t0);
    let quiet = Some(Duration::from_secs(60));
    assert_eq!(
        c.tick(t0 + Duration::from_secs(120), quiet, false),
        Action::Nothing
    );
    assert_eq!(
        c.tick(t0 + TURN_CAP + Duration::from_secs(1), quiet, false),
        Action::CommitUser
    );
    assert_eq!(c.take_expired(), 1);
}

#[test]
fn the_stat_is_taken_before_the_bytes_are_read() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.md");
    std::fs::write(&file, "one").unwrap();
    let (bytes, meta) = repo::read_after_stat(&file, || {
        std::fs::write(&file, "one and a write that lands mid-commit").unwrap();
    })
    .unwrap();
    assert_eq!(bytes, b"one and a write that lands mid-commit");
    assert_eq!(
        meta.len(),
        3,
        "the stat is the older one, so the file shows as changed"
    );
}

#[test]
fn homebrew_comes_before_the_usr_bin_stub() {
    let path = transport::Exec::new(crate::features::scope::Spawner::detached()).path();
    let dirs: Vec<_> = std::env::split_paths(&path).collect();
    let at = |d: &str| dirs.iter().position(|p| p == Path::new(d)).unwrap();
    assert!(at("/opt/homebrew/bin") < at("/usr/bin"));
    assert!(at("/usr/local/bin") < at("/usr/bin"));
}

// ---- chat notes ---------------------------------------------------------------------------------

const CHAT_A: &str = "0b1c2d3e-0000-4000-8000-00000000000a";
const CHAT_B: &str = "0b1c2d3e-0000-4000-8000-00000000000b";

/// A chat note as the agent writes it: identity and title in the front matter, never the file name.
fn chat_note(root: &Path, rel: &str, id: &str, title: &str, text: &str) {
    write(
        root,
        rel,
        &format!("---\nwriter-chat-id: {id}\nwriter-chat-title: {title}\n---\n\n{text}\n"),
    );
}

fn head_message(root: &Path) -> Parsed {
    Repo::open(root).unwrap().unwrap().log(None, 1).unwrap()[0]
        .message
        .clone()
}

fn user_commit(root: &Path) -> Option<String> {
    commit_user(root, DEFAULT_TEMPLATE, &ctx(), "Studio", Lfs::OFF).unwrap()
}

#[test]
fn a_chat_note_alone_is_an_agent_chat_commit_titled_from_the_note() {
    let dir = history_vault();
    let root = dir.path();
    chat_note(
        root,
        ".writer/chats/2026-11-23-0900-zzz-file-name-0b1c2d3e.md",
        CHAT_A,
        "Plan the review",
        "hi",
    );
    assert!(user_commit(root).is_some());
    let m = head_message(root);
    assert_eq!((m.ty, m.scope), (Some(Type::Agent), Some(Scope::Chat)));
    // the title is the note's, not the file name's
    assert_eq!(m.subject, "Plan the review");
    assert_eq!(m.chat.as_deref(), Some(CHAT_A));
    assert_eq!(m.device.as_deref(), Some("Studio"));
    // a project's chats live in `.chats`
    chat_note(root, "Clients/.chats/x.md", CHAT_B, "Acme call", "hi");
    user_commit(root);
    assert_eq!(head_message(root).subject, "Acme call");
}

#[test]
fn a_user_commit_never_holds_chat_notes_and_several_chats_are_named_like_notes() {
    let dir = history_vault();
    let root = dir.path();
    write(root, "Plan.md", "# Plan\n");
    chat_note(root, ".writer/chats/a.md", CHAT_A, "First", "x");
    chat_note(root, ".writer/chats/b.md", CHAT_B, "Second", "x");
    chat_note(
        root,
        ".writer/chats/c.md",
        "0b1c2d3e-0000-4000-8000-00000000000c",
        "Third",
        "x",
    );
    assert!(user_commit(root).is_some());
    let repo = Repo::open(root).unwrap().unwrap();
    let log = repo.log(None, 3).unwrap();
    assert_eq!(log.len(), 3, "setup, the user's, the chats'");
    // newest first: the chats' own commit, then the user's with Plan alone
    assert_eq!(log[0].message.subject, "First, Second (+1)");
    assert_eq!(log[0].message.scope, Some(Scope::Chat));
    assert_eq!(log[1].message.ty, Some(Type::User));
    assert_eq!(log[1].message.subject, "Plan");
    let in_user = repo
        .tree_changes(Some(&log[2].id), Some(&log[1].id))
        .unwrap();
    assert_eq!(
        in_user.iter().map(|c| c.path.as_str()).collect::<Vec<_>>(),
        ["Plan.md"]
    );
    let raw = git_cli(root, &["show", "--format=%B", "--no-patch", &log[0].id]);
    if let Some(raw) = raw {
        assert_eq!(raw.matches("Writer-Chat:").count(), 3, "{raw}");
    }
}

#[test]
fn holding_chat_notes_back_leaves_them_for_the_turns_commit() {
    let dir = history_vault();
    let root = dir.path();
    write(root, "Plan.md", "# Plan\n");
    chat_note(root, ".writer/chats/a.md", CHAT_A, "First", "x");
    commit_user_with(
        root,
        DEFAULT_TEMPLATE,
        &ctx(),
        "Studio",
        Lfs::OFF,
        ChatNotes::Hold,
        None,
    )
    .unwrap();
    assert_eq!(head_message(root).ty, Some(Type::User));
    let repo = Repo::open(root).unwrap().unwrap();
    assert_eq!(
        repo.changes().unwrap().len(),
        1,
        "the note is still pending"
    );
}

fn chat_turn(chat: &str, files: &[&str]) -> AgentTurn {
    AgentTurn {
        chat_id: chat.into(),
        turn_id: Some("t1".into()),
        backend: "claude".into(),
        title: "Rewrite the guide".into(),
        models: Vec::new(),
        files: files.iter().map(|f| f.to_string()).collect(),
    }
}

#[test]
fn a_turns_commit_takes_its_own_chats_note_and_leaves_another_chats() {
    let dir = history_vault();
    let root = dir.path();
    write(root, "Guide.md", "v1\n");
    chat_note(
        root,
        ".writer/chats/a.md",
        CHAT_A,
        "Rewrite the guide",
        "turn",
    );
    chat_note(root, ".writer/chats/b.md", CHAT_B, "Other chat", "turn");
    let id = commit_agent(
        root,
        &chat_turn(CHAT_A, &["Guide.md"]),
        "Agent turn",
        "Studio",
        Lfs::OFF,
    )
    .unwrap()
    .unwrap();
    let repo = Repo::open(root).unwrap().unwrap();
    let m = head_message(root);
    assert_eq!((m.ty, m.scope), (Some(Type::Agent), Some(Scope::Add)));
    assert_eq!(m.subject, "Rewrite the guide");
    assert_eq!(m.chat.as_deref(), Some(CHAT_A));
    let log = repo.log(None, 2).unwrap();
    let parent = log[1].id.clone();
    let paths: Vec<String> = repo
        .tree_changes(Some(&parent), Some(&id))
        .unwrap()
        .into_iter()
        .map(|c| c.path)
        .collect();
    assert_eq!(
        paths,
        [".writer/chats/a.md", "Guide.md"],
        "one turn, one commit"
    );
    // the other chat's note waits for its own commit
    assert_eq!(repo.changes().unwrap().len(), 1);
    user_commit(root);
    assert_eq!(head_message(root).subject, "Other chat");
}

#[test]
fn a_turn_whose_files_are_unchanged_still_commits_its_chat_note_as_a_chat_commit() {
    let dir = history_vault();
    let root = dir.path();
    chat_note(root, ".writer/chats/a.md", CHAT_A, "Only talk", "x");
    commit_agent(
        root,
        &chat_turn(CHAT_A, &["Gone.md"]),
        "Agent turn",
        "Studio",
        Lfs::OFF,
    )
    .unwrap()
    .unwrap();
    let m = head_message(root);
    assert_eq!(
        (m.scope, m.subject.as_str()),
        (Some(Scope::Chat), "Only talk")
    );
    assert_eq!(m.turn.as_deref(), Some("t1"));
}

#[test]
fn a_failed_signature_requeues_the_turn_and_holds_commits_for_a_minute() {
    let t0 = Instant::now();
    let mut c = Cadence::new();
    c.on_write(t0);
    c.turn_started("c", 1, t0, t0);
    c.turn_ended("c", 1, t0, Some(chat_turn("c", &["a.md"])));
    let quiet = Some(Duration::from_secs(30));
    let Action::CommitAgent(t) = c.tick(t0, quiet, false) else {
        panic!("the turn's commit is due first")
    };
    c.signing_failed(t0, Some(t.clone()));
    // nothing for a minute, not on the next second
    assert_eq!(
        c.tick(t0 + Duration::from_secs(1), quiet, false),
        Action::Nothing
    );
    assert_eq!(
        c.tick(t0 + Duration::from_secs(59), quiet, false),
        Action::Nothing
    );
    // then the same turn first, and the user's changes after it
    assert_eq!(
        c.tick(t0 + SIGN_RETRY, quiet, false),
        Action::CommitAgent(t)
    );
    assert_eq!(c.tick(t0 + SIGN_RETRY, quiet, false), Action::CommitUser);
}

#[test]
fn a_chat_note_is_a_markdown_file_directly_in_a_chats_folder_of_either_kind() {
    use crate::agent::api::is_chat_note;
    let table = [
        (".writer/chats/a.md", true),
        (".writer/chats/a.txt", false),
        (".writer/chats/assets/a.md", false),
        (".writer/chats/2026/a.md", false),
        (".writer/other/a.md", false),
        (".chats/a.md", true),
        ("Clients/.chats/a.md", true),
        ("Clients/Acme/.chats/a.md", true),
        ("Clients/.chats/assets/a.md", false),
        ("Clients/.chats/sub/a.md", false),
        ("Clients/chats/a.md", false),
        ("a.md", false),
        ("Plan.md", false),
    ];
    for (path, expected) in table {
        assert_eq!(is_chat_note(path), expected, "{path}");
        assert_eq!(message::is_chat_change(&edit(path)), expected, "{path}");
    }
}

#[test]
fn restoring_a_deleted_chat_note_is_an_agent_chat_commit_not_a_user_restore() {
    let dir = history_vault();
    let root = dir.path();
    let rel = ".writer/chats/a.md";
    chat_note(root, rel, CHAT_A, "Plan the review", "hi");
    user_commit(root);
    std::fs::remove_file(root.join(rel)).unwrap();
    user_commit(root);
    let repo = Repo::open(root).unwrap().unwrap();
    let deleted = repo.file_versions(rel, 5).unwrap();
    let before_delete = deleted
        .iter()
        .find(|v| v.kind == VersionKind::Delete)
        .unwrap();
    let done = history::restore(&repo, root, rel, &before_delete.id, "Studio").unwrap();
    assert!(!done.commit.is_empty());
    let m = head_message(root);
    assert_eq!((m.ty, m.scope), (Some(Type::Agent), Some(Scope::Chat)));
    assert_eq!(m.subject, "Plan the review");
    assert_eq!(m.chat.as_deref(), Some(CHAT_A));
}

#[test]
fn a_held_commit_is_reported_until_the_retry_time() {
    let t0 = Instant::now();
    let mut c = Cadence::new();
    assert!(!c.held(t0));
    c.signing_failed(t0, None);
    assert!(c.held(t0 + Duration::from_secs(1)));
    assert!(!c.held(t0 + SIGN_RETRY));
}

#[test]
fn skill_links_are_exactly_the_lines_given_and_everything_else_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let path = root.join(".gitignore");
    // no block: nothing is created, whatever the lines
    assert!(!ignore::set_skill_links(root, &[".claude/skills/a".into()]).unwrap());
    assert!(!path.exists());
    std::fs::write(&path, "mine\n").unwrap();
    assert!(!ignore::set_skill_links(root, &[".claude/skills/a".into()]).unwrap());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "mine\n");
    // git's own setup writes the block
    ignore::ensure(root).unwrap();
    let set_up = std::fs::read_to_string(&path).unwrap();
    // nothing to add and nothing of ours to drop: the file is not touched
    assert!(!ignore::set_skill_links(root, &[]).unwrap());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), set_up);
    let links = vec![
        ".claude/skills/b".to_string(),
        ".claude/skills/a".to_string(),
        "P/.claude/skills/.writer-managed".to_string(),
    ];
    assert!(ignore::set_skill_links(root, &links).unwrap());
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.starts_with("mine\n"));
    let block = ignore::block_lines(&text);
    assert!(
        block.contains(&".claude/skills/a") && block.contains(&"P/.claude/skills/.writer-managed")
    );
    // idempotent, and the normal ensure keeps them
    assert!(!ignore::set_skill_links(root, &links).unwrap());
    assert!(!ignore::ensure(root).unwrap());
    // a plugin line survives; a removed link goes; the user's lines are untouched
    ignore::add_line(root, ".obsidian/plugins/x/data.json").unwrap();
    assert!(ignore::set_skill_links(root, &[".claude/skills/a".into()]).unwrap());
    let text = std::fs::read_to_string(&path).unwrap();
    let block = ignore::block_lines(&text);
    assert!(block.contains(&".obsidian/plugins/x/data.json"));
    assert!(block.contains(&".claude/skills/a") && !block.contains(&".claude/skills/b"));
    assert!(text.starts_with("mine\n"));
    // no links left: the lines go
    assert!(ignore::set_skill_links(root, &[]).unwrap());
    assert!(!std::fs::read_to_string(&path)
        .unwrap()
        .contains(".claude/skills"));
}

#[test]
fn a_restore_from_history_leaves_an_exemption_so_it_is_never_stamped_as_an_outside_edit() {
    let dir = vault();
    let root = dir.path();
    write(root, "Plan.md", "first\n");
    let v1 = save(root, &[add("Plan.md")]);
    write(root, "Plan.md", "second\n");
    save(root, &[edit("Plan.md")]);
    write(root, ".writer/config", "workspace.note-timestamps = true\n");
    crate::note_stamp::forget_switch(&root.canonicalize().unwrap());
    let data = tempfile::tempdir().unwrap();
    let db = crate::index::exempt::testing::recording_db(data.path());
    let repo = Repo::open(root).unwrap().unwrap();
    history::restore(&repo, root, "Plan.md", &v1, "Studio").unwrap();
    assert!(crate::index::exempt::testing::recorded(&db).contains(&"Plan.md".to_string()));
    crate::index::exempt::use_test_db(None);
}
