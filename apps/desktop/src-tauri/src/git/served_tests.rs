//! What the agent can put in a vault to hold the host up, to hide notes from the history or to fill
//! the host's disk, and that Writer's own look at a vault finds what git's does.

use super::*;
use crate::features::HostGuard;
use crate::git::host_rig::{paths, Rig};
use crate::git::message::DEFAULT_TEMPLATE;
use crate::git::{self, host, location, state, sync, IdentityCache, Lfs};
use std::path::PathBuf;
use std::sync::mpsc;

pub(crate) fn fifo(path: &Path) {
    use std::os::unix::ffi::OsStrExt;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: a name we own
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o666) }, 0);
}

/// What `work` answers on a host's thread of its own; one that hangs fails the test instead.
fn soon<T: Send + 'static>(what: &str, work: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(HostGuard::carried(move || {
        let _ = tx.send(work());
    }));
    rx.recv_timeout(crate::test_script::PATIENCE)
        .unwrap_or_else(|_| panic!("{what} hangs"))
}

fn save(root: &Path) -> git::Result<Option<String>> {
    let ctx = git::template_ctx("Server");
    git::commit_user(root, DEFAULT_TEMPLATE, &ctx, "Server", Lfs::OFF)
}

/// A served vault as `git.setup` leaves it.
fn set_up(files: &[(&str, &str)]) -> Rig {
    let r = Rig::new();
    for (rel, text) in files {
        r.write(rel, text);
    }
    r.init();
    host::first_version(&r.root, "Server").unwrap();
    r
}

fn attention(r: &Rig) -> String {
    host::attention(&r.root, 0).unwrap_or_default()
}

#[test]
fn a_pipe_at_the_name_of_a_rule_file_holds_nothing_up() {
    for rel in [
        ".gitignore",
        ".gitattributes",
        "Notes/.gitignore",
        "Notes/.gitattributes",
        "New/Deep/.gitignore",
        "New/Deep/.gitattributes",
        "Notes/pipe.md",
        // a note that was versioned
        "Notes/B.md",
    ] {
        let r = set_up(&[("Notes/A.md", "a\n"), ("Notes/B.md", "b\n")]);
        r.write("Notes/A.md", "2\n");
        r.write("New/Deep/C.md", "c\n");
        let _ = std::fs::remove_file(r.root.join(rel));
        fifo(&r.root.join(rel));
        let root = r.root.clone();
        soon(rel, move || {
            save(&root).unwrap().unwrap();
            host::kept_out(&root, &["New/Deep/C.md".into()]);
            host::attention(&root, 0);
            // with LFS on, the attribute rules are read too
            let lfs = Lfs::from_settings(true, 100.0, true);
            git::status(&root, &IdentityCache::default(), true, lfs).unwrap();
            let repo = git::Repo::open(&root).unwrap().unwrap();
            repo.baselines_at("HEAD", &["Notes/A.md", "Notes/None.md"], 1024);
        });
        assert_eq!(r.git(&["show", "HEAD:Notes/A.md"]), "2\n", "{rel}");
        assert!(r.tree().contains(&"New/Deep/C.md".into()), "{rel}");
        // and the next version is made too, with the pipe gone
        let _ = std::fs::remove_file(r.root.join(rel));
        r.write("Notes/A.md", "3\n");
        save(&r.root).unwrap().unwrap();
    }
}

#[test]
fn a_look_that_takes_too_long_ends_and_says_so() {
    let r = set_up(&[("Plan.md", "one\n")]);
    r.write("Plan.md", "two\n");
    let before = LIMIT.replace(Duration::ZERO);
    let e = save(&r.root).unwrap_err();
    LIMIT.set(before);
    assert_eq!(
        crate::features::git::runtime::error_line(&e),
        "The vault could not be read in time"
    );
    assert!(save(&r.root).unwrap().is_some());
}

#[test]
fn a_rule_file_that_is_too_large_stops_the_versions_and_is_said() {
    let huge = "#".repeat(MAX_RULES as usize + 1);
    for rel in [".gitignore", "Notes/.gitignore"] {
        let r = set_up(&[("Notes/A.md", "a\n")]);
        r.write("Notes/A.md", "2\n");
        r.write(rel, &huge);
        let e = save(&r.root).unwrap_err();
        let line = crate::features::git::runtime::error_line(&e);
        assert!(line.contains("too large"), "{line}");
        if rel == ".gitignore" {
            assert_eq!(attention(&r), line);
        }
        assert_eq!(std::fs::read_to_string(r.root.join(rel)).unwrap(), huge);
        std::fs::remove_file(r.root.join(rel)).unwrap();
        assert!(save(&r.root).unwrap().is_some());
        assert_eq!(attention(&r), "");
    }
}

fn mode(r: &Rig, rel: &str, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::Permissions::from_mode(mode);
    std::fs::set_permissions(r.root.join(rel), mode).unwrap();
}

/// A vault can hold what the server may not read (a mount with several owners, a mode the agent took
/// away). The rest has its versions, what is closed is counted, and none of it is taken for deleted.
#[test]
fn what_the_host_may_not_read_is_left_out_and_said() {
    let one = "1 file or folder cannot be read by the server and is left out of versions";
    for (rel, closed) in [
        ("New.md", "New.md"),
        ("Known.md", "Known.md"),
        ("Folder/New.md", "Folder"),
        ("Notes/Known.md", "Notes"),
        ("Rules/.gitignore", "Rules/.gitignore"),
    ] {
        let r = set_up(&[
            ("Plan.md", "p\n"),
            ("Known.md", "k\n"),
            ("Notes/Known.md", "k\n"),
        ]);
        r.write("Plan.md", "edited\n");
        r.write(rel, "closed\n");
        mode(&r, closed, 0o000);
        let made = save(&r.root);
        let (said, again) = (attention(&r), save(&r.root));
        let head = r.repo().head_id_string().unwrap();
        let uncommitted = r.repo().uncommitted_at(&head);
        mode(&r, closed, 0o755);
        assert!(made.is_ok_and(|m| m.is_some()), "{rel}");
        assert!(again.unwrap().is_none(), "{rel}");
        assert_eq!(said, one, "{rel}");
        assert_eq!(r.git(&["show", "HEAD:Plan.md"]), "edited\n");
        for kept in ["Known.md", "Notes/Known.md"] {
            assert_eq!(r.git(&["show", &format!("HEAD:{kept}")]), "k\n", "{rel}");
        }
        if closed == rel && !rel.ends_with("ignore") {
            assert!(uncommitted.unwrap().contains(rel), "{rel}");
        }
        // and once it may be read it is a change like any other
        assert!(save(&r.root).unwrap().is_some(), "{rel}");
        assert_eq!(attention(&r), "", "{rel}");
        assert_eq!(r.git(&["show", &format!("HEAD:{rel}")]), "closed\n");
    }
}

/// A sync does not write over a file it may not read, nor take it for deleted; it is in conflict, and
/// stays so while nobody can tell what is in it.
#[test]
fn a_sync_leaves_a_file_it_may_not_read() {
    let r = set_up(&[("Plan.md", "one\n"), ("Other.md", "o\n")]);
    let old = r.repo().head_id_string();
    r.write("Plan.md", "theirs\n");
    let new = save(&r.root).unwrap().unwrap();
    let record = serde_json::json!({ "old_head": old, "new_head": new, "skip": [] });
    git::write_local(&r.root, "sync-state.json", &record.to_string()).unwrap();
    r.write("Plan.md", "mine\n");
    mode(&r, "Plan.md", 0o000);
    let done = sync::recover(&r.root, None, "Server");
    r.write("Other.md", "edited\n");
    let made = save(&r.root);
    let open = git::conflicts::paths(&r.root).unwrap();
    mode(&r, "Plan.md", 0o644);
    assert!(done.unwrap().is_some());
    assert!(made.unwrap().is_some());
    assert_eq!(open, ["Plan.md"]);
    let text = std::fs::read_to_string(r.root.join("Plan.md")).unwrap();
    assert_eq!(text, "mine\n");
    // readable again it still waits for the user
    assert!(save(&r.root).unwrap().is_none());
    assert_eq!(r.git(&["show", "HEAD:Plan.md"]), "theirs\n");
}

/// A folder that is made a repository of its own keeps the history it has.
#[test]
fn a_git_dir_made_beside_notes_ends_no_history() {
    let r = set_up(&[("Notes/Deep/A.md", "a\n"), ("Plan.md", "p\n")]);
    std::fs::create_dir(r.root.join("Notes/.git")).unwrap();
    r.write("Notes/Deep/A.md", "edited\n");
    r.write("Notes/New.md", "new\n");
    r.write("Notes/data.json", "{}");
    save(&r.root).unwrap().unwrap();
    assert_eq!(r.git(&["show", "HEAD:Notes/Deep/A.md"]), "edited\n");
    assert!(!r.tree().contains(&"Notes/New.md".into()));
    assert!(attention(&r).starts_with("1 note is in a folder with its own .git"));
    std::fs::remove_dir(r.root.join("Notes/.git")).unwrap();
    save(&r.root).unwrap().unwrap();
    assert!(r.tree().contains(&"Notes/New.md".into()));
    assert_eq!(attention(&r), "");
}

#[test]
fn notes_a_nested_rule_keeps_out_are_said() {
    let r = set_up(&[("Notes/A.md", "a\n")]);
    r.write("Notes/.gitignore", "*\n");
    r.write("Notes/A.md", "edited\n");
    r.write("Notes/B.md", "b\n");
    r.write("Notes/Deep/C.md", "c\n");
    r.write("Notes/.hidden/D.md", "d\n");
    r.write(".writer/trash/1/E.md", "e\n");
    save(&r.root).unwrap().unwrap();
    assert_eq!(r.git(&["show", "HEAD:Notes/A.md"]), "edited\n");
    assert_eq!(
        attention(&r),
        "2 notes are kept out of versions by .gitignore"
    );
}

#[test]
fn a_rule_that_takes_notes_back_in_is_no_rule_against_them() {
    let r = set_up(&[("A.md", "a\n")]);
    r.write("C.md", "c\n");
    let rules = std::fs::read_to_string(r.root.join(".gitignore")).unwrap();
    r.write(".gitignore", &format!("*\n!*.md\n{rules}"));
    save(&r.root).unwrap().unwrap();
    assert!(r.tree().contains(&"C.md".into()));
    assert_eq!(attention(&r), "");
}

/// Writer's look and git's own agree on what is new and what changed.
#[test]
fn a_look_at_the_vault_finds_what_git_finds() {
    let r = set_up(&[
        ("A.md", "a\n"),
        ("Same.md", "s\n"),
        ("Gone.md", "gone\n"),
        ("logs/kept.md", "k\n"),
    ]);
    for (rel, text) in [
        ("A.md", "b\n"),
        ("logs/new.log", "x"),
        ("logs/.gitignore", "*.log\n!keep.log\n/top\n"),
        ("logs/keep.log", "x"),
        ("logs/top", "x"),
        ("logs/in/top", "x"),
        ("logs/kept.md", "edited\n"),
        ("build/out.md", "x"),
        ("in/build/out.md", "x"),
        ("draft.tmp", "x"),
        ("in/Draft [1].md", "x"),
        ("in/a b/ü.md", "x"),
        ("top.only", "x"),
        ("in/top.only", "x"),
        ("x/y/z.md", "x"),
        ("x/y/w.md", "x"),
        ("own/.gitignore", "*\n!.gitignore\n"),
        ("own/hidden.md", "x"),
    ] {
        r.write(rel, text);
    }
    std::fs::remove_file(r.root.join("Gone.md")).unwrap();
    let rules = std::fs::read_to_string(r.root.join(".gitignore")).unwrap();
    let more = "build/\n*.tmp\n/top.only\nx/**/z.md\n";
    r.write(".gitignore", &format!("{rules}{more}"));
    let info = r.git_dir().join("info");
    std::fs::create_dir_all(&info).unwrap();
    std::fs::write(info.join("exclude"), "w.md\n").unwrap();
    let ours = r.repo().changes().unwrap();
    let ours: Vec<String> = paths(&ours).iter().map(|p| p.to_string()).collect();
    let tree = r.root.to_str().unwrap();
    let args = ["--work-tree", tree, "status", "--porcelain", "-uall", "-z"];
    let mut theirs: Vec<String> = r
        .git(&args)
        .split('\0')
        .filter(|l| !l.is_empty())
        .map(|l| l[3..].to_string())
        .collect();
    theirs.sort();
    assert_eq!(ours, theirs);
}

/// `lost+found`, an empty folder or a note of the agent's: none is the vault that was there.
#[test]
fn a_vault_with_none_of_its_files_is_empty_whatever_else_is_in_it() {
    for other in ["", "lost+found", "Agent", "Agent/New.md"] {
        let notes = ["Notes/A.md", "Notes/B.md", "Notes/C.md", "Plan.md"];
        let r = set_up(&notes.map(|rel| (rel, "text\n")));
        let before = r.tree();
        std::fs::remove_dir_all(r.root.join("Notes")).unwrap();
        std::fs::remove_file(r.root.join("Plan.md")).unwrap();
        match other {
            "" => {}
            note if note.ends_with(".md") => r.write(note, "new\n"),
            dir => std::fs::create_dir(r.root.join(dir)).unwrap(),
        }
        location::opens(&r.root);
        // the first thing done with it is a version, before any look of the cadence
        assert!(save(&r.root).is_err(), "{other}");
        assert!(attention(&r).contains("empty"), "{other}");
        assert_eq!(r.tree(), before);
        // one note of the name of one that was there is not the vault come back
        r.write("Plan.md", "somebody else's\n");
        location::opens(&r.root);
        assert!(save(&r.root).is_err(), "{other}");
        // the volume is there after all
        for rel in notes {
            r.write(rel, "text\n");
        }
        r.write("Plan.md", "edited\n");
        assert!(save(&r.root).unwrap().is_some(), "{other}");
        assert_eq!(attention(&r), "");
    }
}

/// A vault of chats alone is one too, and what Writer writes into an empty folder is not it.
#[test]
fn a_vault_of_chats_that_comes_up_empty_is_empty() {
    let r = set_up(&[
        (".writer/chats/One.md", "chat\n"),
        (".writer/icons.json", "{}"),
    ]);
    let before = r.tree();
    std::fs::remove_dir_all(r.root.join(".writer")).unwrap();
    location::opens(&r.root);
    r.write(".writer/icons.json", "{}");
    assert!(save(&r.root).is_err());
    assert!(attention(&r).contains("empty"));
    assert_eq!(r.tree(), before);
    r.write(".writer/chats/One.md", "chat\n");
    r.write("New.md", "new\n");
    assert!(save(&r.root).unwrap().is_some());
}

/// A sync that was cut short writes nothing into a folder that is not the vault it was for.
#[test]
fn a_sync_cut_short_is_not_finished_in_an_empty_vault() {
    let r = set_up(&[("Notes/A.md", "a\n"), ("Plan.md", "one\n")]);
    let old = r.repo().head_id_string();
    r.write("Plan.md", "two\n");
    let new = save(&r.root).unwrap().unwrap();
    let record = serde_json::json!({ "old_head": old, "new_head": new, "skip": [] });
    git::write_local(&r.root, "sync-state.json", &record.to_string()).unwrap();
    std::fs::remove_dir_all(r.root.join("Notes")).unwrap();
    std::fs::remove_file(r.root.join("Plan.md")).unwrap();
    location::opens(&r.root);
    // as the feature does when the vault opens
    assert!(sync::recover(&r.root, None, "Server").unwrap().is_none());
    assert!(!r.root.join("Plan.md").exists());
    assert!(attention(&r).contains("empty"));
    assert!(save(&r.root).is_err());
    // the volume is back: finished then
    r.write("Notes/A.md", "a\n");
    r.write("Plan.md", "one\n");
    location::opens(&r.root);
    assert!(sync::recover(&r.root, None, "Server").unwrap().is_some());
    let text = std::fs::read_to_string(r.root.join("Plan.md")).unwrap();
    assert_eq!(text, "two\n");
}

/// Everything deleted while the vault is open is what the user did.
#[test]
fn a_vault_that_was_there_may_be_emptied() {
    let r = set_up(&[("Plan.md", "p\n")]);
    std::fs::remove_file(r.root.join("Plan.md")).unwrap();
    save(&r.root).unwrap().unwrap();
    assert_eq!(r.tree(), [".gitignore"]);
}

#[test]
fn the_rules_of_a_vault_send_nothing_to_the_hosts_store_while_lfs_is_off() {
    let r = Rig::new();
    r.write("Plan.md", "p\n");
    r.write(".gitattributes", "* filter=lfs\n");
    let big = std::fs::File::create(r.root.join("big.bin")).unwrap();
    big.set_len(Lfs::OFF.threshold + 1).unwrap();
    r.init();
    // the first version of a setup too, which is given no settings
    host::first_version(&r.root, "Server").unwrap();
    r.write("Later.md", "later\n");
    save(&r.root).unwrap().unwrap();
    assert_eq!(r.git(&["show", "HEAD:Plan.md"]), "p\n");
    assert_eq!(r.git(&["show", "HEAD:Later.md"]), "later\n");
    assert!(!r.tree().contains(&"big.bin".into()));
    assert!(!r.git_dir().join("lfs").exists());
}

/// With LFS on a rule counts, and a file in LFS stays there when it is turned off again.
#[test]
fn a_file_in_lfs_stays_in_lfs() {
    let r = set_up(&[("Plan.md", "p\n")]);
    r.write(".gitattributes", "*.psd filter=lfs\n");
    r.write("Art/cover.psd", "layers");
    r.write("Art/deep/.gitattributes", "*.psd -filter\n");
    r.write("Art/deep/plain.psd", "plain");
    r.write("Raw/.gitattributes", "*.wav filter=lfs\n");
    r.write("Raw/take.wav", "sound");
    let ctx = git::template_ctx("Server");
    let on = Lfs::from_settings(true, 100.0, true);
    // the rules count in the very version that brings them
    git::commit_user(&r.root, DEFAULT_TEMPLATE, &ctx, "Server", on).unwrap();
    assert!(git::lfs::is_pointer(
        r.git(&["show", "HEAD:Art/cover.psd"]).as_bytes()
    ));
    assert_eq!(r.git(&["show", "HEAD:Art/deep/plain.psd"]), "plain");
    assert!(git::lfs::is_pointer(
        r.git(&["show", "HEAD:Raw/take.wav"]).as_bytes()
    ));
    r.write("Art/cover.psd", "more layers");
    save(&r.root).unwrap().unwrap();
    let text = r.git(&["show", "HEAD:Art/cover.psd"]);
    assert_eq!(git::lfs::Pointer::parse(text.as_bytes()).unwrap().size, 11);
    // but not past the limit
    let big = std::fs::File::create(r.root.join("Art/cover.psd")).unwrap();
    big.set_len(Lfs::OFF.threshold + 1).unwrap();
    assert!(save(&r.root).unwrap().is_none());
    assert_eq!(r.git(&["show", "HEAD:Art/cover.psd"]), text);
}

/// A nested rule file alone names the filter, and nothing else does.
#[test]
fn a_rule_only_a_new_folder_has_counts_in_its_first_version() {
    let r = set_up(&[("Plan.md", "p\n")]);
    r.write("Raw/.gitattributes", "*.wav filter=lfs\n");
    r.write("Raw/take.wav", "sound");
    let ctx = git::template_ctx("Server");
    let on = Lfs::from_settings(true, 100.0, true);
    git::commit_user(&r.root, DEFAULT_TEMPLATE, &ctx, "Server", on).unwrap();
    assert!(git::lfs::is_pointer(
        r.git(&["show", "HEAD:Raw/take.wav"]).as_bytes()
    ));
}

/// A note the index has no stat of (it was saved in the second of its version) and the agent then
/// made larger than any limit is not read, whatever else goes into a version.
#[test]
fn a_file_that_grew_past_the_limit_is_not_read_for_another_files_version() {
    let r = set_up(&[("Plan.md", "p\n")]);
    let now = std::time::SystemTime::now();
    let grown = r.root.join("Grown.md");
    r.write("Grown.md", "small\n");
    let file = std::fs::File::options().write(true).open(&grown).unwrap();
    file.set_modified(now + Duration::from_secs(60)).unwrap();
    save(&r.root).unwrap().unwrap();
    file.set_len(Lfs::OFF.threshold + 1).unwrap();
    file.set_modified(now - Duration::from_secs(60)).unwrap();
    r.write("Plan.md", "another\n");
    let hashed = || git::repo::HASHED.take().contains(&grown);
    hashed();
    save(&r.root).unwrap().unwrap();
    assert!(!hashed(), "another size is another file");
    // of the size it had it is compared, and is the same
    std::fs::write(&grown, "small\n").unwrap();
    file.set_modified(now - Duration::from_secs(60)).unwrap();
    r.write("Plan.md", "a third\n");
    save(&r.root).unwrap().unwrap();
    assert!(hashed());
    assert_eq!(r.git(&["show", "HEAD:Grown.md"]), "small\n");
}

/// A clone in the vault, or a `.git` in one nobody set up: its files are the agent's.
#[test]
fn a_pipe_in_a_clone_holds_nothing_up() {
    for (decided, rel) in [
        (true, ".git/HEAD"),
        (true, ".git/refs/heads/main"),
        (true, ".git/config"),
        (false, ".git/HEAD"),
        (false, ".git/refs/heads/main"),
    ] {
        let r = Rig::new();
        for dir in [".git/objects", ".git/refs/heads"] {
            std::fs::create_dir_all(r.root.join(dir)).unwrap();
        }
        r.write(".git/HEAD", "ref: refs/heads/main\n");
        let config =
            "[include]\n\tpath = /dev/zero\n[remote \"origin\"]\n\turl = https://forge.test/a/b\n";
        r.write(".git/config", config);
        if decided {
            assert_eq!(location::decide(&r.root).unwrap(), location::Decided::Clone);
        }
        let seen = sync::remote_info(&r.root);
        assert_eq!(seen.url.as_deref(), Some("https://forge.test/a/b"));
        assert_eq!(seen.branch.as_deref(), Some("main"));
        let _ = std::fs::remove_file(r.root.join(rel));
        fifo(&r.root.join(rel));
        let root: PathBuf = r.root.clone();
        let started = Instant::now();
        soon(rel, move || {
            sync::remote_info(&root);
            assert_eq!(git::operation(&root), None);
            git::status(&root, &IdentityCache::default(), true, Lfs::OFF).unwrap();
            host::attention(&root, 0);
        });
        assert!(started.elapsed() < Duration::from_secs(1), "{rel}");
    }
}

#[test]
fn a_name_no_version_can_carry_is_refused_before_anything_is_written() {
    for (name, email) in [
        ("Ada\nX", "a@b.test"),
        ("Ada <x>", "a@b.test"),
        ("Ada", "a@b.test>"),
        ("Ada", "a@\u{0}b.test"),
    ] {
        let r = Rig::new();
        r.write("Plan.md", "p\n");
        let want = host::Setup {
            name: Some(name),
            email: Some(email),
            ..Default::default()
        };
        assert!(host::setup(&r.root, &want).is_err(), "{name:?} {email:?}");
        assert_eq!(location::decided(&r.root), None);
        assert_eq!(std::fs::read_dir(&r.data).unwrap().count(), 0);
    }
}

#[test]
fn what_a_crash_left_of_a_repository_is_swept_when_the_vault_opens() {
    let r = set_up(&[("Plan.md", "p\n")]);
    let left = r.git_dir().with_file_name(location::Location::fresh_name());
    std::fs::create_dir_all(left.join("objects")).unwrap();
    location::opens(&r.root);
    git::auto_setup(&r.root, "Server").unwrap();
    assert!(!left.exists() && r.git_dir().exists());
    assert!(!state::emptied(&r.root));
}
