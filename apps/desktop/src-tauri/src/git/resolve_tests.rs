//! Settling conflicts against local bare remotes (the same two-device world as the sync tests):
//! the view's pieces, a result built from hunk choices, an edited result, a property choice, Save
//! committing and resuming the sync, Cancel, binaries and a rename conflict's path choice.

use super::*;
use crate::git::sync::tests::{have_git, pair, remote_file, World};
use crate::git::{self, conflicts};

macro_rules! need_git {
    () => {
        if !have_git() {
            eprintln!("skipped: no git binary");
            return;
        }
    };
}

const NOTE: &str = "---\nstatus: draft\ntags: [a]\n---\n# Title\n\none\ntwo\nthree\nfour\nfive\n";

fn no_markers(text: &str) {
    assert!(
        !text.contains("<<<<<<<") && !text.contains(">>>>>>>") && !text.contains("=======\n"),
        "{text}"
    );
}

/// The body a user gets from taking one side for every overlap.
fn body_of(view: &View, take: impl Fn(&merge::HunkConflict) -> String) -> String {
    view.parts
        .iter()
        .map(|p| match p {
            Part::Text(t) => t.clone(),
            Part::Conflict(c) => take(c),
        })
        .collect()
}

/// B has a note in conflict with A's: the same line edited on both sides.
fn conflicted(
    w: &World,
) -> (
    crate::git::sync::tests::Device,
    crate::git::sync::tests::Device,
) {
    w.start_from("conflicted".into(), |w| {
        let (a, b) = pair(w, &[("Note.md", NOTE), ("Other.md", "other\n")]);
        a.write("Note.md", &NOTE.replace("three", "three from A"));
        a.commit();
        a.ok();
        b.write("Note.md", &NOTE.replace("three", "three from B"));
        b.write("Fresh.md", "fresh\n");
        b.commit();
        let r = b.ok();
        assert_eq!(r.conflicts.len(), 1, "{:?}", r.conflicts);
    });
    (w.device_at("A"), w.device_at("B"))
}

#[test]
fn the_view_lays_out_the_overlap_and_changes_nothing_on_disk() {
    need_git!();
    let w = World::new();
    let (_a, b) = conflicted(&w);
    let before = b.read("Note.md");
    let v = open(&b.root, "Note.md", None, &Stamping::TEST).unwrap();
    assert!(v.markdown && v.properties.is_empty());
    let hunks: Vec<_> = v
        .parts
        .iter()
        .filter_map(|p| match p {
            Part::Conflict(c) => Some(c),
            _ => None,
        })
        .collect();
    assert_eq!(hunks.len(), 1);
    assert_eq!(hunks[0].mine, "three from B\n");
    assert_eq!(hunks[0].theirs, "three from A\n");
    assert_eq!(hunks[0].base, "three\n");
    // never a marker, and the file is untouched until Save
    assert_eq!(b.read("Note.md"), before);
    no_markers(&b.read("Note.md"));
    assert_eq!(v.mine, before);
}

#[test]
fn the_view_shows_the_buffer_the_user_has_not_the_file() {
    need_git!();
    let w = World::new();
    let (_a, b) = conflicted(&w);
    let buffer = NOTE
        .replace("three", "three from B")
        .replace("five", "FIVE typed");
    let v = open(&b.root, "Note.md", Some(&buffer), &Stamping::TEST).unwrap();
    assert_eq!(v.mine, buffer);
    let mine = body_of(&v, |c| c.mine.clone());
    assert!(
        mine.contains("FIVE typed") && mine.contains("three from B"),
        "{mine}"
    );
}

fn saved(
    b: &crate::git::sync::tests::Device,
    body: &str,
    picks: &[(String, Side)],
    final_path: Option<&str>,
) -> Result<()> {
    let v = open(&b.root, "Note.md", None, &Stamping::TEST).unwrap();
    save(
        &b.root,
        "Note.md",
        &Choice {
            mine: &v.mine,
            body,
            picks,
            final_path,
        },
        "B",
        &Stamping::TEST,
        None,
    )
}

#[test]
fn take_mine_take_theirs_and_take_both_make_exact_results() {
    need_git!();
    for (name, pick, expect) in [
        ("mine", 0, "three from B\n"),
        ("theirs", 1, "three from A\n"),
        ("both", 2, "three from B\nthree from A\n"),
    ] {
        let w = World::new();
        let (_a, b) = conflicted(&w);
        let v = open(&b.root, "Note.md", None, &Stamping::TEST).unwrap();
        let body = body_of(&v, |c| match pick {
            0 => c.mine.clone(),
            1 => c.theirs.clone(),
            _ => format!("{}{}", c.mine, c.theirs),
        });
        saved(&b, &body, &[], None).unwrap();
        let want = NOTE.replace("three\n", expect);
        assert_eq!(b.read("Note.md"), want, "take {name}");
        no_markers(&b.read("Note.md"));
    }
}

#[test]
fn an_edited_result_is_saved_as_typed() {
    need_git!();
    let w = World::new();
    let (_a, b) = conflicted(&w);
    saved(&b, "# Title\n\nwritten by hand\n", &[], None).unwrap();
    assert_eq!(
        b.read("Note.md"),
        "---\nstatus: draft\ntags: [a]\n---\n# Title\n\nwritten by hand\n"
    );
}

#[test]
fn save_commits_the_file_forgets_the_conflict_and_the_next_sync_pushes_it() {
    need_git!();
    let w = World::new();
    let (_a, b) = conflicted(&w);
    let v = open(&b.root, "Note.md", None, &Stamping::TEST).unwrap();
    let body = body_of(&v, |c| format!("{}{}", c.mine, c.theirs));
    saved(&b, &body, &[], None).unwrap();
    assert!(conflicts::paths(&b.root).unwrap().is_empty());
    let log = b.log();
    assert!(
        log.last().is_some_and(|l| l.ends_with("Merge Note")),
        "{log:?}"
    );
    let status = git::status(
        &b.root,
        &git::IdentityCache::default(),
        true,
        crate::git::Lfs::OFF,
    )
    .unwrap();
    assert!(status.changes.is_empty() && status.conflicts.is_empty());
    let r = b.ok();
    assert_eq!(r.pushed, 1, "{r:?}");
    assert_eq!(remote_file(&w, "Note.md").unwrap(), b.read("Note.md"));
    // and the other device takes it without a conflict
    let a = &_a;
    let r = a.ok();
    assert!(r.conflicts.is_empty());
    assert_eq!(a.read("Note.md"), b.read("Note.md"));
}

#[test]
fn a_conflicting_property_needs_a_choice_and_takes_that_side() {
    need_git!();
    let w = World::new();
    let (a, b) = pair(&w, &[("Note.md", NOTE)]);
    a.write("Note.md", &NOTE.replace("status: draft", "status: done"));
    a.commit();
    a.ok();
    b.write(
        "Note.md",
        &NOTE
            .replace("status: draft", "status: review")
            .replace("five", "FIVE"),
    );
    b.commit();
    let r = b.ok();
    assert_eq!(r.conflicts[0].properties, vec!["status".to_string()]);
    let v = open(&b.root, "Note.md", None, &Stamping::TEST).unwrap();
    assert_eq!(v.properties.len(), 1);
    assert_eq!(v.properties[0].mine.as_deref(), Some("status: review\n"));
    assert_eq!(v.properties[0].theirs.as_deref(), Some("status: done\n"));
    let body = body_of(&v, |c| c.mine.clone());
    // no choice yet: refused, nothing written
    let err = save(
        &b.root,
        "Note.md",
        &Choice {
            mine: &v.mine,
            body: &body,
            picks: &[],
            final_path: None,
        },
        "B",
        &Stamping::TEST,
        None,
    )
    .unwrap_err();
    assert!(
        matches!(err, Error::Undecided(ref n) if n == "status"),
        "{err}"
    );
    assert!(b.read("Note.md").contains("status: review"));
    assert_eq!(conflicts::paths(&b.root).unwrap().len(), 1);
    // theirs: the property is theirs, the body is what the editor held
    let picks = [("status".to_string(), Side::Theirs)];
    save(
        &b.root,
        "Note.md",
        &Choice {
            mine: &v.mine,
            body: &body,
            picks: &picks,
            final_path: None,
        },
        "B",
        &Stamping::TEST,
        None,
    )
    .unwrap();
    let text = b.read("Note.md");
    assert!(
        text.contains("status: done") && text.contains("FIVE"),
        "{text}"
    );
    assert!(text.contains("tags: [a]"));
}

const STAMPED: &str = "---\nstatus: draft\ncreated_at: 2026-12-01T09:00:00Z\nupdated_at: 2026-12-10T09:00:00Z\n---\n# Title\n\none\ntwo\nthree\nfour\nfive\n";

/// A note both devices stamped differently: neither key is a conflict, on any path.
#[test]
fn the_stamp_keys_are_settled_by_the_rule_and_never_offered_in_a_sync_or_the_view() {
    need_git!();
    let w = World::new();
    let (a, b) = pair(&w, &[("Note.md", STAMPED)]);
    let on = |text: &str, line: &str, created: &str, updated: &str| {
        text.replace("three", line)
            .replace("2026-12-01T09", created)
            .replace("2026-12-10T09", updated)
    };
    // the same line on both sides: a body conflict, with both keys changed on both sides
    a.write(
        "Note.md",
        &on(STAMPED, "three from A", "2026-11-25T09", "2026-12-14T09"),
    );
    a.commit();
    a.ok();
    b.write(
        "Note.md",
        &on(STAMPED, "three from B", "2026-11-20T09", "2026-12-12T09"),
    );
    b.commit();
    let r = b.ok();
    assert_eq!(r.conflicts.len(), 1, "{:?}", r.conflicts);
    assert!(r.conflicts[0].properties.is_empty(), "{:?}", r.conflicts);
    let v = open(&b.root, "Note.md", None, &Stamping::TEST).unwrap();
    assert!(v.properties.is_empty(), "{:?}", v.properties);
    let body = body_of(&v, |c| c.mine.clone());
    // no pick for either key: the later updated_at is A's, the earlier created_at is B's
    saved(&b, &body, &[], None).unwrap();
    let text = b.read("Note.md");
    assert!(text.contains("updated_at: 2026-12-14T09:00:00Z"), "{text}");
    assert!(text.contains("created_at: 2026-11-20T09:00:00Z"), "{text}");
    assert!(text.contains("three from B"), "{text}");
    assert_eq!(text.matches("updated_at").count(), 1, "{text}");
}

/// `path` conflicted on the same line, A's note stamped later in `updated_at` and later in
/// `created_at` than B's `created_at` (B's `updated_at` is 12-12, A's 12-14).
fn stamped_conflict(w: &World, path: &str) -> (crate::git::sync::tests::Device, String, String) {
    let on = |line: &str, created: &str, updated: &str| {
        STAMPED
            .replace("three", line)
            .replace("2026-12-01T09", created)
            .replace("2026-12-10T09", updated)
    };
    let (from_a, from_b) = (
        on("three from A", "2026-11-25T09", "2026-12-14T09"),
        on("three from B", "2026-11-20T09", "2026-12-12T09"),
    );
    w.start_from(format!("stamped {path}"), |w| {
        let (a, b) = pair(w, &[(path, STAMPED)]);
        a.write(path, &from_a);
        a.commit();
        a.ok();
        b.write(path, &from_b);
        b.commit();
        let r = b.ok();
        assert_eq!(r.conflicts.len(), 1, "{:?}", r.conflicts);
    });
    (w.device_at("B"), from_a, from_b)
}

fn keys_of(text: &str) -> Vec<&str> {
    text.lines()
        .filter(|l| l.starts_with("created_at:") || l.starts_with("updated_at:"))
        .collect()
}

#[test]
fn taking_a_side_keeps_the_earlier_created_at_and_the_later_updated_at() {
    need_git!();
    // take theirs: A's text, B's earlier created_at, A's own later updated_at
    let w = World::new();
    let (b, from_a, _) = stamped_conflict(&w, "Note.md");
    take(&b.root, "Note.md", Take::Theirs, "B", &Stamping::TEST, None).unwrap();
    let text = b.read("Note.md");
    assert!(text.contains("three from A"), "{text}");
    assert_eq!(
        keys_of(&text),
        [
            "created_at: 2026-11-20T09:00:00Z",
            "updated_at: 2026-12-14T09:00:00Z"
        ],
        "{text}"
    );
    assert_ne!(text, from_a);
    // take mine: B's text, its earlier created_at, A's later updated_at
    let w = World::new();
    let (b, _, _) = stamped_conflict(&w, "Note.md");
    take(&b.root, "Note.md", Take::Mine, "B", &Stamping::TEST, None).unwrap();
    let text = b.read("Note.md");
    assert!(text.contains("three from B"), "{text}");
    assert_eq!(
        keys_of(&text),
        [
            "created_at: 2026-11-20T09:00:00Z",
            "updated_at: 2026-12-14T09:00:00Z"
        ],
        "{text}"
    );
    assert_eq!(b.ok().pushed, 1);
    // a file that carries no stamp is taken byte for byte
    let w = World::new();
    let (b, from_a, _) = stamped_conflict(&w, "Drawing.excalidraw.md");
    take(
        &b.root,
        "Drawing.excalidraw.md",
        Take::Theirs,
        "B",
        &Stamping::TEST,
        None,
    )
    .unwrap();
    assert_eq!(b.read("Drawing.excalidraw.md"), from_a);
}

#[test]
fn edits_that_landed_after_the_view_opened_are_merged_with_their_stamp() {
    need_git!();
    let w = World::new();
    let (b, _, _) = stamped_conflict(&w, "Note.md");
    let v = open(&b.root, "Note.md", None, &Stamping::TEST).unwrap();
    let body = body_of(&v, |c| c.mine.clone());
    // the editor saved again while the view was open: later body edit, later updated_at than
    // anything the result carries
    b.write(
        "Note.md",
        &v.mine
            .replace("five", "FIVE")
            .replace("2026-12-12T09", "2026-12-16T09"),
    );
    save(
        &b.root,
        "Note.md",
        &Choice {
            mine: &v.mine,
            body: &body,
            picks: &[],
            final_path: None,
        },
        "B",
        &Stamping::TEST,
        None,
    )
    .unwrap();
    let text = b.read("Note.md");
    assert!(
        text.contains("FIVE") && text.contains("three from B"),
        "{text}"
    );
    assert_eq!(
        keys_of(&text),
        [
            "created_at: 2026-11-20T09:00:00Z",
            "updated_at: 2026-12-16T09:00:00Z"
        ],
        "{text}"
    );
}

#[test]
fn a_sync_replay_settles_the_keys_by_the_path_mine_has_after_a_rename() {
    need_git!();
    let from = |base: &str, to: &str| {
        let w = World::new();
        let (a, b) = pair(&w, &[(base, STAMPED)]);
        a.write(
            base,
            &STAMPED
                .replace("five", "FIVE")
                .replace("2026-12-10T09", "2026-12-14T09"),
        );
        a.commit();
        a.ok();
        std::fs::remove_file(b.root.join(base)).unwrap();
        b.write(
            to,
            &STAMPED
                .replace("one", "ONE")
                .replace("2026-12-10T09", "2026-12-12T09"),
        );
        b.commit();
        b.ok()
    };
    // renamed to a name that carries the keys: A's later updated_at settles with no conflict
    let r = from("Drawing.excalidraw.md", "Note.md");
    assert!(r.conflicts.is_empty(), "{:?}", r.conflicts);
    // renamed to a name that does not: the keys are ordinary properties, both changed
    let r = from("Note.md", "Drawing.excalidraw.md");
    let names: Vec<_> = r
        .conflicts
        .iter()
        .flat_map(|c| c.properties.iter().map(|p| p.as_str()))
        .collect();
    assert_eq!(names, ["updated_at"], "{:?}", r.conflicts);
}

/// Both devices renamed the stamped `Note.md`: A (theirs) to `theirs_name`, as it was (a sync follows only a move of the same bytes); B (mine) to
/// `mine_name`, edited, with a later `created_at` and `updated_at`.
fn stamped_rename(
    w: &World,
    mine_name: &str,
    theirs_name: &str,
) -> crate::git::sync::tests::Device {
    // long enough that a one-line edit still reads as the same file moved
    let long = format!("{STAMPED}{}", "filler line of text\n".repeat(20));
    let (a, b) = pair(w, &[("Note.md", &long)]);
    let on = |line: &str, created: &str, updated: &str| {
        long.replace("five", line)
            .replace("2026-12-01T09", created)
            .replace("2026-12-10T09", updated)
    };
    std::fs::remove_file(a.root.join("Note.md")).unwrap();
    a.write(theirs_name, &long);
    a.commit();
    a.ok();
    std::fs::remove_file(b.root.join("Note.md")).unwrap();
    b.write(
        mine_name,
        &on("FIVE from B", "2026-12-05T09", "2026-12-12T09"),
    );
    b.commit();
    let r = b.ok();
    assert_eq!(r.conflicts.len(), 1, "{:?}", r.conflicts);
    assert_eq!(r.conflicts[0].theirs_path.as_deref(), Some(theirs_name));
    b
}

const SETTLED: [&str; 2] = [
    "created_at: 2026-12-01T09:00:00Z",
    "updated_at: 2026-12-12T09:00:00Z",
];
const UNTOUCHED_THEIRS: [&str; 2] = [
    "created_at: 2026-12-01T09:00:00Z",
    "updated_at: 2026-12-10T09:00:00Z",
];

/// Taking a side and saving the merge view write one file: the name it is written under says
/// whether it is a note with the two keys, whichever side's name that is.
#[test]
fn a_resolution_settles_the_keys_by_the_name_it_writes() {
    need_git!();
    let take_theirs = |mine: &str, theirs: &str| {
        let w = World::new();
        let b = stamped_rename(&w, mine, theirs);
        take(&b.root, mine, Take::Theirs, "B", &Stamping::TEST, None).unwrap();
        b.read(theirs)
    };
    // a note over a file that is no note, taking the file: byte for byte
    let text = take_theirs("FromB.md", "Drawing.excalidraw.md");
    assert_eq!(keys_of(&text), UNTOUCHED_THEIRS, "{text}");
    // a file that is no note over a note, taking the note: settled
    let text = take_theirs("Drawing.excalidraw.md", "FromA.md");
    assert_eq!(keys_of(&text), SETTLED, "{text}");
    // taking mine writes under mine's name: no note, byte for byte
    let w = World::new();
    let b = stamped_rename(&w, "Drawing.excalidraw.md", "FromA.md");
    let mine = b.read("Drawing.excalidraw.md");
    take(
        &b.root,
        "Drawing.excalidraw.md",
        Take::Mine,
        "B",
        &Stamping::TEST,
        None,
    )
    .unwrap();
    assert_eq!(b.read("Drawing.excalidraw.md"), mine);
}

#[test]
fn separate_edits_with_different_stamps_sync_without_a_conflict() {
    need_git!();
    let w = World::new();
    let (a, b) = pair(&w, &[("Note.md", STAMPED)]);
    a.write(
        "Note.md",
        &STAMPED
            .replace("five", "FIVE")
            .replace("2026-12-10T09", "2026-12-14T09"),
    );
    a.commit();
    a.ok();
    b.write(
        "Note.md",
        &STAMPED
            .replace("one", "ONE")
            .replace("2026-12-10T09", "2026-12-12T09"),
    );
    b.commit();
    let r = b.ok();
    assert!(r.conflicts.is_empty(), "{:?}", r.conflicts);
    let text = b.read("Note.md");
    assert!(text.contains("updated_at: 2026-12-14T09:00:00Z"), "{text}");
    assert!(text.contains("ONE") && text.contains("FIVE"), "{text}");
}

#[test]
fn cancel_is_nothing_the_file_stays_mine_conflicted_and_unpushed() {
    need_git!();
    let w = World::new();
    let (_a, b) = conflicted(&w);
    let mine = b.read("Note.md");
    // the view was opened and closed: nothing was called that writes
    open(&b.root, "Note.md", None, &Stamping::TEST).unwrap();
    for _ in 0..2 {
        let r = b.ok();
        assert_eq!(r.pushed, 0, "{r:?}");
    }
    assert_eq!(b.read("Note.md"), mine);
    assert_eq!(
        conflicts::paths(&b.root).unwrap(),
        vec!["Note.md".to_string()]
    );
    assert!(b.commit().is_none());
    assert!(remote_file(&w, "Note.md").unwrap().contains("three from A"));
}

#[test]
fn a_conflict_stays_while_the_remote_moves_on_and_the_view_shows_the_latest_theirs() {
    need_git!();
    let w = World::new();
    let (a, b) = conflicted(&w);
    let mine = b.read("Note.md");
    a.write(
        "Note.md",
        &NOTE
            .replace("three", "three from A")
            .replace("five", "FIVE from A"),
    );
    a.commit();
    a.ok();
    b.ok();
    assert_eq!(b.read("Note.md"), mine, "the user's file is not touched");
    let v = open(&b.root, "Note.md", None, &Stamping::TEST).unwrap();
    let theirs = body_of(&v, |c| c.theirs.clone());
    assert!(theirs.contains("FIVE from A"), "{theirs}");
}

#[test]
fn a_whole_side_can_be_taken_for_agents() {
    need_git!();
    let w = World::new();
    let (_a, b) = conflicted(&w);
    take(&b.root, "Note.md", Take::Theirs, "B", &Stamping::TEST, None).unwrap();
    assert_eq!(b.read("Note.md"), NOTE.replace("three", "three from A"));
    assert!(conflicts::paths(&b.root).unwrap().is_empty());
    assert!(matches!(
        take(&b.root, "Note.md", Take::Mine, "B", &Stamping::TEST, None),
        Err(Error::NotConflicted)
    ));
    let w = World::new();
    let (_a, b) = conflicted(&w);
    let mine = b.read("Note.md");
    take(&b.root, "Note.md", Take::Mine, "B", &Stamping::TEST, None).unwrap();
    assert_eq!(b.read("Note.md"), mine);
    assert!(conflicts::paths(&b.root).unwrap().is_empty());
    assert_eq!(b.ok().pushed, 1);
    assert_eq!(remote_file(&w, "Note.md").unwrap(), mine);
}

fn binary_conflict(w: &World) -> (crate::git::sync::tests::Device, String) {
    w.start_from("binary".into(), |w| {
        let (a, b) = pair(w, &[]);
        a.write_bytes("img/pic.png", &[0, 1, 2, 3]);
        a.commit();
        a.ok();
        b.ok();
        a.write_bytes("img/pic.png", &[0, 9, 9, 9]);
        a.commit();
        a.ok();
        b.write_bytes("img/pic.png", &[0, 5, 5, 5]);
        b.commit();
        assert_eq!(b.ok().copies.len(), 1);
    });
    let b = w.device_at("B");
    let copy = conflicts::read(&b.root).unwrap().copies[0].1.clone();
    (b, copy)
}

#[test]
fn a_binary_keeps_mine_theirs_or_both() {
    need_git!();
    let read = |b: &crate::git::sync::tests::Device, p: &str| std::fs::read(b.root.join(p)).ok();
    // mine: the copy goes over the file and is gone
    let w = World::new();
    let (b, copy) = binary_conflict(&w);
    take(
        &b.root,
        "img/pic.png",
        Take::Mine,
        "B",
        &Stamping::TEST,
        None,
    )
    .unwrap();
    assert_eq!(read(&b, "img/pic.png"), Some(vec![0, 5, 5, 5]));
    assert_eq!(read(&b, &copy), None);
    assert!(conflicts::read(&b.root).unwrap().copies.is_empty());
    assert_eq!(b.ok().pushed, 1);
    // theirs: the copy is dropped
    let w = World::new();
    let (b, copy) = binary_conflict(&w);
    take(
        &b.root,
        "img/pic.png",
        Take::Theirs,
        "B",
        &Stamping::TEST,
        None,
    )
    .unwrap();
    assert_eq!(read(&b, "img/pic.png"), Some(vec![0, 9, 9, 9]));
    assert_eq!(read(&b, &copy), None);
    // both: nothing moves, the notice goes
    let w = World::new();
    let (b, copy) = binary_conflict(&w);
    take(
        &b.root,
        "img/pic.png",
        Take::Both,
        "B",
        &Stamping::TEST,
        None,
    )
    .unwrap();
    assert_eq!(read(&b, "img/pic.png"), Some(vec![0, 9, 9, 9]));
    assert_eq!(read(&b, &copy), Some(vec![0, 5, 5, 5]));
    assert!(conflicts::read(&b.root).unwrap().copies.is_empty());
}

fn rename_conflict(w: &World) -> crate::git::sync::tests::Device {
    let body = "one\ntwo\nthree\nfour\nfive\nsix\n";
    w.start_from("renamed".into(), |w| {
        let (a, b) = pair(w, &[("Note.md", body)]);
        std::fs::remove_file(a.root.join("Note.md")).unwrap();
        a.write("FromA.md", body);
        a.commit();
        a.ok();
        std::fs::remove_file(b.root.join("Note.md")).unwrap();
        b.write("FromB.md", &body.replace("six", "SIX from B"));
        b.commit();
        let r = b.ok();
        assert_eq!(r.conflicts[0].theirs_path.as_deref(), Some("FromA.md"));
    });
    w.device_at("B")
}

#[test]
fn a_rename_conflict_is_a_path_choice_and_the_other_name_goes() {
    need_git!();
    // mine's name: its edit merges over the other side's unchanged content
    let w = World::new();
    let b = rename_conflict(&w);
    let v = open(&b.root, "FromB.md", None, &Stamping::TEST).unwrap();
    assert_eq!(v.theirs_path.as_deref(), Some("FromA.md"));
    let body = body_of(&v, |c| c.mine.clone());
    assert!(body.contains("SIX from B"), "{body}");
    save(
        &b.root,
        "FromB.md",
        &Choice {
            mine: &v.mine,
            body: &body,
            picks: &[],
            final_path: Some("FromB.md"),
        },
        "B",
        &Stamping::TEST,
        None,
    )
    .unwrap();
    assert!(b.root.join("FromB.md").exists() && !b.root.join("FromA.md").exists());
    assert_eq!(b.ok().pushed, 1);
    assert!(remote_file(&w, "FromB.md").is_some() && remote_file(&w, "FromA.md").is_none());
    // theirs' name
    let w = World::new();
    let b = rename_conflict(&w);
    let v = open(&b.root, "FromB.md", None, &Stamping::TEST).unwrap();
    let body = body_of(&v, |c| c.mine.clone());
    save(
        &b.root,
        "FromB.md",
        &Choice {
            mine: &v.mine,
            body: &body,
            picks: &[],
            final_path: Some("FromA.md"),
        },
        "B",
        &Stamping::TEST,
        None,
    )
    .unwrap();
    assert!(b.root.join("FromA.md").exists() && !b.root.join("FromB.md").exists());
    assert!(b.read("FromA.md").contains("SIX from B"));
    // a path that is neither is refused
    let w = World::new();
    let b = rename_conflict(&w);
    let err = take(&b.root, "FromB.md", Take::Both, "B", &Stamping::TEST, None).unwrap_err();
    assert!(matches!(err, Error::NotText));
    let v = open(&b.root, "FromB.md", None, &Stamping::TEST).unwrap();
    let err = save(
        &b.root,
        "FromB.md",
        &Choice {
            mine: &v.mine,
            body: "x",
            picks: &[],
            final_path: Some("Elsewhere.md"),
        },
        "B",
        &Stamping::TEST,
        None,
    )
    .unwrap_err();
    assert!(matches!(err, Error::BadPath));
}

#[test]
fn the_editors_are_told_before_the_files_are_written() {
    need_git!();
    let w = World::new();
    let (_a, b) = conflicted(&w);
    let told = std::cell::RefCell::new(Vec::<String>::new());
    let announce = |paths: &[String]| told.borrow_mut().extend(paths.iter().cloned());
    let v = open(&b.root, "Note.md", None, &Stamping::TEST).unwrap();
    save(
        &b.root,
        "Note.md",
        &Choice {
            mine: &v.mine,
            body: "# Title\n",
            picks: &[],
            final_path: None,
        },
        "B",
        &Stamping::TEST,
        Some(&announce),
    )
    .unwrap();
    assert_eq!(told.into_inner(), vec!["Note.md".to_string()]);
}

#[test]
fn edits_made_after_the_view_opened_survive_save_or_stop_it() {
    need_git!();
    let w = World::new();
    let (_a, b) = conflicted(&w);
    let v = open(&b.root, "Note.md", None, &Stamping::TEST).unwrap();
    let body = body_of(&v, |c| c.theirs.clone());
    // the editor kept saving while the view was open: a line far from the overlap
    let later = format!("{}typed later\n", v.mine);
    b.write("Note.md", &later);
    let choice = Choice {
        mine: &v.mine,
        body: &body,
        picks: &[],
        final_path: None,
    };
    save(&b.root, "Note.md", &choice, "B", &Stamping::TEST, None).unwrap();
    let text = b.read("Note.md");
    assert!(text.contains("typed later"), "{text}");
    assert!(text.contains("three from A"), "{text}");

    // the same line changed again meanwhile: nothing is written, the conflict stays
    let w = World::new();
    let (_a, b) = conflicted(&w);
    let v = open(&b.root, "Note.md", None, &Stamping::TEST).unwrap();
    let body = body_of(&v, |c| c.theirs.clone());
    let later = v.mine.replace("three from B", "three from B, rewritten");
    b.write("Note.md", &later);
    let err = save(
        &b.root,
        "Note.md",
        &Choice {
            mine: &v.mine,
            body: &body,
            picks: &[],
            final_path: None,
        },
        "B",
        &Stamping::TEST,
        None,
    )
    .unwrap_err();
    assert!(matches!(err, Error::Changed), "{err}");
    assert_eq!(b.read("Note.md"), later);
    assert!(conflicts::find(&b.root, "Note.md").unwrap().is_some());
}
