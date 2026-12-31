//! The parts of a server's setup that a running host cannot be brought to in a test: what a failed
//! clone may take back, and what comes back into a vault that lost its files. The rest is
//! `serve/git_tests.rs`.

use super::*;
use crate::git::host_rig::Rig;

/// What the user or the agent wrote while a clone ran is not the clone's to take.
#[test]
fn a_failed_clone_takes_back_only_what_it_wrote() {
    let r = Rig::new();
    for rel in ["Notes/Deep/A.md", "Notes/B.md", "Edited.md"] {
        r.write(rel, "theirs\n");
    }
    r.init();
    r.commit().unwrap();
    r.write("Edited.md", "mine\n");
    r.write("Notes/Own.md", "mine\n");
    let wrote = ["Edited.md", "Notes/B.md", "Notes/Deep/A.md"].map(String::from);
    undo(&r.root, &wrote).unwrap();
    let names = |dir: &str| {
        let mut names: Vec<String> = std::fs::read_dir(r.root.join(dir))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    };
    assert_eq!(names(""), ["Edited.md", "Notes"]);
    assert_eq!(names("Notes"), ["Own.md"]);
    assert!(!location::of(&r.root).exists());
    assert_eq!(location::decided(&r.root), Some(Decided::Private));
}

/// A save that lands between the look at a file and its removal is the user's: it stays, under its name
/// and with nothing left beside it.
#[test]
fn a_save_during_the_removal_of_a_failed_clone_stays() {
    use crate::commands::fs::before_rename_hook;
    let r = Rig::new();
    r.write("Plan.md", "theirs\n");
    r.write("Other.md", "theirs\n");
    r.init();
    r.commit().unwrap();
    let ours = r.outside.join("save");
    before_rename_hook(Some(Box::new(move |at| {
        // as an atomic save does, with a text of the same size
        if at.ends_with("Plan.md") {
            std::fs::write(&ours, "mine!!\n").unwrap();
            std::fs::rename(&ours, at).unwrap();
        }
    })));
    let done = undo(&r.root, &["Plan.md".into(), "Other.md".into()]);
    before_rename_hook(None);
    done.unwrap();
    let left: Vec<_> = std::fs::read_dir(&r.root)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left, ["Plan.md"]);
    let text = std::fs::read_to_string(r.root.join("Plan.md")).unwrap();
    assert_eq!(text, "mine!!\n");
}

/// Only a served vault takes a clone: on a desktop the word of the vault's own state file is not enough,
/// and nothing there is ever taken back.
#[test]
fn a_vault_no_server_serves_takes_no_clone() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::write(root.join("Plan.md"), "mine\n").unwrap();
    Repo::init(&root).unwrap();
    config_write::set_remote(&root, transport::REMOTE, "https://forge.test/a/b").unwrap();
    state::set_cloning(&root, true).unwrap();
    let before = crate::git::host_rig::snapshot(&root);
    let exec = transport::Exec::new(crate::features::scope::Spawner::detached());
    let opts = Options {
        exec: &exec,
        helper: None,
        secrets: Vec::new(),
        device: "Desk",
        unlocked: None,
        announce: None,
        stamping: crate::note_stamp::Stamping::system(),
    };
    for clone in [clone, clone_again] {
        let refused = clone(&root, &opts).error.unwrap().to_string();
        assert!(
            refused.starts_with("only a vault a server serves"),
            "{refused}"
        );
        assert_eq!(crate::git::host_rig::snapshot(&root), before);
    }
}

/// What a crash left of a removal is nobody's file: the vault can still be cloned into.
#[test]
fn a_file_left_set_aside_does_not_keep_a_clone_away() {
    let r = Rig::new();
    let left = crate::vault_ops::temp_name().into_string().unwrap();
    r.write(&left, "clone's\n");
    assert!(is_blank(&r.root));
    r.write("Plan.md", "mine\n");
    assert!(!is_blank(&r.root));
}

/// A folder of the vault that is a link by now is not followed, to read or to remove.
#[test]
fn taking_a_clone_back_follows_no_link() {
    let r = Rig::new();
    r.write("Notes/key.md", crate::git::host_rig::SENTINEL);
    r.init();
    r.commit().unwrap();
    std::fs::remove_dir_all(r.root.join("Notes")).unwrap();
    std::os::unix::fs::symlink(&r.outside, r.root.join("Notes")).unwrap();
    undo(&r.root, &["Notes/key.md".into()]).unwrap();
    assert!(r.outside.join("key.md").exists());
}

/// A file with the bytes of the remote's was there before the clone: not its to take.
#[test]
fn a_failed_clone_leaves_a_file_that_was_there() {
    let r = Rig::new();
    r.write(".writer/chats/One.md", "same\n");
    r.write("Plan.md", "p\n");
    r.init();
    r.commit().unwrap();
    undo(&r.root, &["Plan.md".into()]).unwrap();
    assert!(r.root.join(".writer/chats/One.md").exists());
    assert!(!r.root.join("Plan.md").exists());
}

/// A large file is told by its size before a byte of it is read, and by its hash, not by its text.
#[test]
fn a_failed_clone_takes_a_large_file_back_without_reading_it_whole() {
    let r = Rig::new();
    let content = b"layers";
    let pointer = crate::git::lfs::pointer_of_bytes(content);
    r.write("cover.psd", &pointer.text());
    r.init();
    r.commit().unwrap();
    let repo = r.repo();
    let head = repo.head_id_string();
    let added = repo.tree_changes(None, head.as_deref()).unwrap();
    let added = added.iter().find(|c| c.path == "cover.psd").unwrap();
    let file = std::fs::File::create(r.root.join("cover.psd")).unwrap();
    file.set_len(1 << 40).unwrap();
    assert!(!sync::take_back(&repo, &r.root, added), "another size");
    std::fs::write(r.root.join("cover.psd"), "LAYERS").unwrap();
    assert!(!sync::take_back(&repo, &r.root, added), "other bytes");
    std::fs::write(r.root.join("cover.psd"), content).unwrap();
    assert!(sync::take_back(&repo, &r.root, added));
    assert!(!r.root.join("cover.psd").exists());
}

/// A host whose vault is empty now and was not always.
fn emptied_by_its_user(rel: &str) -> Rig {
    let r = Rig::new();
    r.write(rel, "text\n");
    r.init();
    first_version(&r.root, "Server").unwrap();
    std::fs::remove_file(r.root.join(rel)).unwrap();
    for folder in Path::new(rel).ancestors().skip(1) {
        if folder != Path::new("") {
            std::fs::remove_dir(r.root.join(folder)).unwrap();
        }
    }
    r.commit().unwrap();
    r
}

#[test]
fn a_remote_never_replaces_a_history_that_held_something() {
    for rel in ["Old.md", ".writer/chats/One.md", ".obsidian/app.json"] {
        let r = emptied_by_its_user(rel);
        let want = Setup {
            url: Some("https://forge.test/ada/vault.git"),
            ..Setup::default()
        };
        assert_eq!(setup(&r.root, &want).unwrap(), Next::Version, "{rel}");
        assert_eq!(r.git(&["show", &format!("HEAD~1:{rel}")]), "text\n");
    }
    // a history of nothing makes way
    let r = Rig::new();
    r.write(".writer/icons.json", "{}");
    r.init();
    first_version(&r.root, "Server").unwrap();
    let want = Setup {
        url: Some("https://forge.test/ada/vault.git"),
        ..Setup::default()
    };
    assert_eq!(setup(&r.root, &want).unwrap(), Next::Clone);
    assert!(!r.repo().has_commits());
}

/// What the block keeps on the device is in no first version, whatever a line after it says.
#[test]
fn the_first_version_holds_nothing_of_the_devices() {
    let r = Rig::new();
    r.write("Plan.md", "p\n");
    r.write(".writer/trash/Old.md", "secret\n");
    let rules = format!("{}!.writer/trash/\n", ignore::apply(""));
    r.write(".gitignore", &rules);
    r.init();
    first_version(&r.root, "Server").unwrap();
    assert_eq!(r.tree(), [".gitignore", "Plan.md"]);
}

/// The rules a clone made way with are back also when its repository could not be taken away.
#[test]
fn a_clone_that_cannot_be_taken_back_gives_the_rules_back() {
    use std::os::unix::fs::PermissionsExt;
    let r = Rig::new();
    ignore::ensure(&r.root).unwrap();
    let rules = std::fs::read_to_string(r.root.join(ignore::FILE)).unwrap();
    r.init();
    state::set_cloning(&r.root, true).unwrap();
    let private = r.git_dir().parent().unwrap().to_path_buf();
    let mode = |m| std::fs::set_permissions(&private, std::fs::Permissions::from_mode(m)).unwrap();
    // git that has no branch to answer with, and a remote that then refuses
    let bin = r.outside.join("bin");
    std::fs::create_dir(&bin).unwrap();
    let script = "#!/bin/sh\nfor a in \"$@\"; do case \"$a\" in ls-remote) exit 0;; fetch) echo \"fatal: Authentication failed for 'x'\" >&2; exit 128;; esac; done\nexit 0\n";
    crate::test_script::write_program(&bin.join("git"), script);
    config_write::set_remote(&r.root, transport::REMOTE, "https://forge.test/a/b").unwrap();
    mode(0o500);
    let exec = transport::Exec::new(crate::features::scope::Spawner::detached())
        .on(crate::features::HostKind::Host)
        .with_path_prefix(vec![bin]);
    let opts = Options {
        exec: &exec,
        helper: None,
        secrets: Vec::new(),
        device: "Server",
        unlocked: None,
        announce: None,
        stamping: crate::note_stamp::Stamping::system(),
    };
    let done = clone(&r.root, &opts);
    mode(0o700);
    assert!(done.error.is_some());
    assert!(location::of(&r.root).exists(), "it could not go");
    let back = std::fs::read_to_string(r.root.join(ignore::FILE)).unwrap();
    assert_eq!(back, rules);
}

#[test]
fn notes_that_come_back_replace_nothing() {
    let r = Rig::new();
    r.write("A.md", "a\n");
    r.write("B.md", "b\n");
    r.init();
    r.commit().unwrap();
    std::fs::remove_file(r.root.join("A.md")).unwrap();
    r.write("B.md", "newer\n");
    sync::bring_back(&r.root, "Server").unwrap();
    let read = |rel: &str| std::fs::read_to_string(r.root.join(rel)).unwrap();
    assert_eq!(
        (read("A.md"), read("B.md")),
        ("a\n".into(), "newer\n".into())
    );
}

#[test]
fn a_vault_is_empty_with_nothing_of_a_users_in_it() {
    let r = Rig::new();
    assert!(is_blank(&r.root));
    r.write(".writer/icons.json", "{}");
    ignore::ensure(&r.root).unwrap();
    assert!(is_blank(&r.root));
    r.write(".gitignore", "*.tmp\n");
    assert!(!is_blank(&r.root));
    std::fs::remove_file(r.root.join(".gitignore")).unwrap();
    std::fs::create_dir(r.root.join("Notes")).unwrap();
    assert!(!is_blank(&r.root));
}
