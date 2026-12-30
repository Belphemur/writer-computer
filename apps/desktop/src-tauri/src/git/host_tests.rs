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
    undo(&r.root).unwrap();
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

/// A folder of the vault that is a link by now is not followed, to read or to remove.
#[test]
fn taking_a_clone_back_follows_no_link() {
    let r = Rig::new();
    r.write("Notes/key.md", crate::git::host_rig::SENTINEL);
    r.init();
    r.commit().unwrap();
    std::fs::remove_dir_all(r.root.join("Notes")).unwrap();
    std::os::unix::fs::symlink(&r.outside, r.root.join("Notes")).unwrap();
    undo(&r.root).unwrap();
    assert!(r.outside.join("key.md").exists());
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
