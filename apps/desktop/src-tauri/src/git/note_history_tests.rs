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
    let notes: Vec<Target> = notes
        .iter()
        .map(|n| Target {
            path: n.to_string(),
            day: None,
        })
        .collect();
    read(&h.repo(), &notes, &hash).unwrap()
}

fn times(created: i64, updated: i64) -> NoteTimes {
    NoteTimes {
        created: Some(created * 1000),
        updated: Some(updated * 1000),
        ..NoteTimes::default()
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
    // and it names the note whose creation lies beyond (the migration leaves its created_at)
    assert!(got.created_beyond.contains("a.md"));
}

#[test]
fn a_body_edit_in_a_commit_that_also_moves_a_note_is_a_content_commit() {
    let mut h = Hist::new();
    h.commit(
        &[
            ("x.md", Some("# X\nbody\n")),
            ("b.md", Some("# B\nbody\n")),
            ("y.md", Some("# Y\nsee [[b]]\n")),
        ],
        T1,
    );
    // one version holds a move, a real edit of x, and the link rewrite of y
    h.mv(
        "b.md",
        "c.md",
        &[
            ("x.md", "# X\nbody\nedited by hand\n"),
            ("y.md", "# Y\nsee [[c]]\n"),
        ],
        T1 + DAY,
    );
    let got = read_of(&h, &["x.md", "y.md", "c.md"]);
    assert_eq!(got.times["x.md"], times(T1, T1 + DAY), "the edit counts");
    assert_eq!(
        got.times["y.md"],
        times(T1, T1),
        "the link rewrite does not"
    );
    assert_eq!(got.times["c.md"], times(T1, T1), "the move does not");
}

#[test]
fn a_link_rewrite_that_also_changes_other_text_is_a_content_commit() {
    let mut h = Hist::new();
    h.commit(
        &[
            ("b.md", Some("# B\nbody\n")),
            ("y.md", Some("# Y\nsee [[b]]\n")),
        ],
        T1,
    );
    h.mv(
        "b.md",
        "c.md",
        &[("y.md", "# Y\nsee [[c]]\nand a new sentence\n")],
        T1 + DAY,
    );
    assert_eq!(read_of(&h, &["y.md"]).times["y.md"], times(T1, T1 + DAY));
}

#[test]
fn a_stored_day_also_asks_for_the_newest_content_commit_on_that_day() {
    let mut h = Hist::new();
    h.commit(&[("a.md", Some("# A\n"))], T1);
    h.commit(&[("a.md", Some("# A\none\n"))], T1 + DAY);
    h.commit(&[("a.md", Some("# A\none\ntwo\n"))], T1 + DAY + 600);
    h.commit(&[("a.md", Some("# A\none\ntwo\nthree\n"))], T1 + 3 * DAY);
    let target = |day| Target {
        path: "a.md".into(),
        day,
    };
    let day = Some(((T1 + DAY - 100) * 1000, (T1 + DAY + 2000) * 1000));
    let got = read(&h.repo(), &[target(day)], &hash).unwrap();
    let t = got.times["a.md"];
    assert_eq!(t.updated, Some((T1 + 3 * DAY) * 1000), "the newest overall");
    assert_eq!(
        t.updated_on_day,
        Some((T1 + DAY + 600) * 1000),
        "the newest on that day"
    );
    // no day asked for, none given
    assert_eq!(
        read(&h.repo(), &[target(None)], &hash).unwrap().times["a.md"].updated_on_day,
        None
    );
    // still one pass
    PASSES.with(|p| p.set(0));
    let _ = read(&h.repo(), &[target(day)], &hash).unwrap();
    assert_eq!(PASSES.with(|p| p.get()), 1);
}

#[test]
fn the_commit_that_dated_a_value_is_named() {
    let mut h = Hist::new();
    h.commit(&[("a.md", Some("# A\n"))], T1);
    let got = read_of(&h, &["a.md"]);
    let (id, subject) = got.dated_by[&(T1 * 1000)][0].clone();
    assert_eq!(id.len(), 40);
    assert!(
        !subject.is_empty() && !subject.contains('\n'),
        "{subject:?}"
    );
}

#[test]
fn a_deleted_tool_file_is_no_rename_source_for_a_new_note() {
    let mut h = Hist::new();
    let text = "# Template\nthe first distinctive line\nthe second distinctive line\nthe third distinctive line\n";
    h.commit(&[("tpl.excalidraw.md", Some(text))], T1);
    h.commit(
        &[("tpl.excalidraw.md", Some(&format!("{text}edited\n")))],
        T1 + DAY,
    );
    // the tool file goes and a note with the same bytes appears: the note is new
    h.commit(
        &[
            ("tpl.excalidraw.md", None),
            ("n.md", Some(&format!("{text}edited\n"))),
        ],
        T1 + 2 * DAY,
    );
    assert_eq!(
        read_of(&h, &["n.md"]).times["n.md"],
        times(T1 + 2 * DAY, T1 + 2 * DAY)
    );
}

#[test]
fn another_notes_move_is_not_handed_to_a_followed_note_with_the_same_text() {
    let mut h = Hist::new();
    h.commit(&[("a.md", Some("# A\nsame text\n"))], T1);
    // a is moved to c (a Writer move), and b with the same text is added in the same version
    h.mv("a.md", "c.md", &[("b.md", "# A\nsame text\n")], T1 + DAY);
    // c is deleted later: only b is followed
    h.commit(&[("c.md", None)], T1 + 2 * DAY);
    assert_eq!(
        read_of(&h, &["b.md"]).times["b.md"],
        times(T1 + DAY, T1 + DAY),
        "b was made with the move, not before it"
    );
}

#[test]
fn commits_sharing_a_second_are_all_named() {
    let mut h = Hist::new();
    let first = h.commit(&[("a.md", Some("# A\n"))], T1);
    let second = h.commit(&[("b.md", Some("# B\n"))], T1);
    let got = read_of(&h, &["a.md", "b.md"]);
    let ids: Vec<&str> = got.dated_by[&(T1 * 1000)]
        .iter()
        .map(|(id, _)| id.as_str())
        .collect();
    assert_eq!(ids.len(), 2);
    assert!(ids.contains(&first.as_str()) && ids.contains(&second.as_str()));
}
