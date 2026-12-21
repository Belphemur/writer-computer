use super::*;
use crate::git::testkit::Hist;

const T1: i64 = 1_700_000_000;
const DAY: i64 = 86_400;

fn hash(bytes: &[u8]) -> Option<i64> {
    std::str::from_utf8(bytes)
        .ok()
        .and_then(crate::note_stamp::stamp_hash)
}

fn read_of(h: &Hist, notes: &[&str]) -> History {
    let notes: Vec<String> = notes.iter().map(|n| n.to_string()).collect();
    read(&h.repo(), &notes, &hash).unwrap()
}

fn times(created: i64, updated: i64) -> NoteTimes {
    NoteTimes {
        created: Some(created * 1000),
        updated: Some(updated * 1000),
    }
}

#[test]
fn updated_is_the_last_content_commit_and_created_the_first() {
    let mut h = Hist::new();
    h.commit(&[("a.md", Some("# A\none\n"))], T1);
    h.commit(&[("a.md", Some("# A\none\ntwo\n"))], T1 + DAY);
    h.commit(&[("b.md", Some("# B\n"))], T1 + 2 * DAY);
    let got = read_of(&h, &["a.md", "b.md"]);
    assert_eq!(got.times["a.md"], times(T1, T1 + DAY));
    assert_eq!(got.times["b.md"], times(T1 + 2 * DAY, T1 + 2 * DAY));
}

#[test]
fn a_commit_that_changed_only_the_two_keys_is_no_content_commit() {
    let mut h = Hist::new();
    h.commit(&[("a.md", Some("# A\n"))], T1);
    h.commit(&[("a.md", Some("# A\nedited\n"))], T1 + DAY);
    // Writer stamped the note, then the keys moved: neither is a content change
    h.commit(
        &[(
            "a.md",
            Some("---\ncreated_at: 2024-01-01T00:00:00Z\nupdated_at: 2024-01-02T00:00:00Z\n---\n# A\nedited\n"),
        )],
        T1 + 2 * DAY,
    );
    h.commit(
        &[(
            "a.md",
            Some("---\ncreated_at: 2024-01-01T00:00:00Z\nupdated_at: 2024-06-02T00:00:00Z\n---\n# A\nedited\n"),
        )],
        T1 + 3 * DAY,
    );
    assert_eq!(read_of(&h, &["a.md"]).times["a.md"], times(T1, T1 + DAY));
}

#[test]
fn a_move_is_followed_and_is_no_content_commit() {
    let mut h = Hist::new();
    h.commit(
        &[("old/a.md", Some("# A\nline one\nline two\nline three\n"))],
        T1,
    );
    h.commit(
        &[(
            "old/a.md",
            Some("# A\nline one\nline two\nline three\nfour\n"),
        )],
        T1 + DAY,
    );
    h.mv("old/a.md", "new/a.md", &[], T1 + 2 * DAY);
    let got = read_of(&h, &["new/a.md"]);
    assert_eq!(got.times["new/a.md"], times(T1, T1 + DAY));
}

#[test]
fn a_rename_made_outside_writer_is_followed_and_is_no_content_commit() {
    let mut h = Hist::new();
    let text = "# A\nthe first distinctive line\nthe second distinctive line\nthe third distinctive line\n";
    h.commit(&[("a.md", Some(text))], T1);
    // no `Writer-Move` trailer: the same blob under another name is the rename
    h.commit_as(
        &[("a.md", None), ("sub/b.md", Some(text))],
        T1 + DAY,
        "user(move): b\n\nWriter-Device: Studio\n",
    );
    assert_eq!(read_of(&h, &["sub/b.md"]).times["sub/b.md"], times(T1, T1));
}

#[test]
fn a_rename_that_also_edits_the_note_is_a_content_commit() {
    let mut h = Hist::new();
    let before = "# A\nthe first distinctive line\nthe second distinctive line\nthe third distinctive line\nthe fourth distinctive line\n";
    let after = "# A\nthe first distinctive line\nthe second distinctive line\nthe third distinctive line\nthe fourth distinctive line\nplus one\n";
    h.commit(&[("a.md", Some(before))], T1);
    h.commit_as(
        &[("a.md", None), ("b.md", Some(after))],
        T1 + DAY,
        "user(edit): rename and edit\n\nWriter-Device: Studio\n",
    );
    let got = read_of(&h, &["b.md"]);
    assert_eq!(got.times["b.md"], times(T1, T1 + DAY));
}

#[test]
fn a_writer_move_commit_does_not_make_the_notes_it_rewrote_updated() {
    let mut h = Hist::new();
    h.commit(
        &[
            ("a.md", Some("# A\nsee [[b]]\n")),
            ("b.md", Some("# B\nbody\n")),
        ],
        T1,
    );
    h.commit(&[("a.md", Some("# A\nsee [[b]]\nedited\n"))], T1 + DAY);
    // b is renamed to c; a's link is rewritten in the same commit
    h.mv(
        "b.md",
        "c.md",
        &[("a.md", "# A\nsee [[c]]\nedited\n")],
        T1 + 2 * DAY,
    );
    let got = read_of(&h, &["a.md", "c.md"]);
    assert_eq!(got.times["a.md"], times(T1, T1 + DAY));
    assert_eq!(got.times["c.md"], times(T1, T1));
}

#[test]
fn a_note_not_in_head_has_no_history() {
    let mut h = Hist::new();
    h.commit(&[("a.md", Some("# A\n"))], T1);
    std::fs::write(h.root().join("new.md"), "# New\n").unwrap();
    let got = read_of(&h, &["a.md", "new.md", "missing.md"]);
    assert!(got.times.contains_key("a.md"));
    assert!(!got.times.contains_key("new.md") && !got.times.contains_key("missing.md"));
}

#[test]
fn a_deleted_and_recreated_note_is_created_when_it_came_back() {
    let mut h = Hist::new();
    h.commit(&[("a.md", Some("# A\nold\n"))], T1);
    h.commit(&[("a.md", None)], T1 + DAY);
    h.commit(&[("a.md", Some("# A\nnew\n"))], T1 + 2 * DAY);
    assert_eq!(
        read_of(&h, &["a.md"]).times["a.md"],
        times(T1 + 2 * DAY, T1 + 2 * DAY)
    );
}

#[test]
fn one_pass_serves_every_note_and_stops_when_all_are_dated() {
    let mut h = Hist::new();
    h.commit(&[("a.md", Some("# A\n"))], T1);
    for i in 0..40 {
        h.commit(&[(&format!("n{i}.md"), Some("# N\n"))], T1 + (i + 1) * DAY);
    }
    let names: Vec<String> = (0..40).map(|i| format!("n{i}.md")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    PASSES.with(|p| p.set(0));
    let got = read_of(&h, &refs);
    assert_eq!(PASSES.with(|p| p.get()), 1);
    assert_eq!(got.times.len(), 40);
    // the walk ended at the oldest of the notes asked for, before the older commits
    assert_eq!(got.commits, 40);
}

#[test]
fn a_history_cut_short_says_so_and_leaves_created_empty() {
    let mut h = Hist::new();
    h.commit(&[("a.md", Some("# A\n"))], T1);
    // a commit whose parent is not in the repository (a shallow clone's boundary)
    let missing = "1111111111111111111111111111111111111111";
    let repo = h.repo();
    let tree = repo
        .write_tree(
            Some(&repo.head_id_string().unwrap()),
            &[crate::git::repo::TreeEdit::Upsert {
                path: "a.md".into(),
                entry: crate::git::repo::Entry {
                    id: repo.write_blob(b"# A\nedited\n").unwrap(),
                    mode: crate::git::repo::Mode::Blob,
                },
            }],
        )
        .unwrap();
    let sig = crate::git::repo::Sig {
        name: "Ada Writer".into(),
        email: "ada@example.test".into(),
        seconds: T1 + DAY,
        offset: 0,
    };
    let orphan = repo
        .write_commit(None, &tree, &[missing.to_string()], b"x", &sig, &sig)
        .unwrap();
    repo.move_head(&orphan, repo.head_id_string().as_deref())
        .unwrap();
    let got = read_of(&h, &["a.md"]);
    assert!(got.incomplete);
    assert_eq!(got.times["a.md"].created, None);
}
