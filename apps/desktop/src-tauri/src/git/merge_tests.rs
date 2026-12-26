//! The 3-way merge: front matter per property, line merge with adjacent edits, true overlaps,
//! JSON per key, binaries, delete against edit.

use super::*;

fn clean(m: &Merged) -> String {
    match m {
        Merged::Clean { bytes: Some(b), .. } => String::from_utf8(b.clone()).unwrap(),
        other => panic!("not clean: {other:?}"),
    }
}

fn merge(path: &str, b: &str, m: &str, t: &str) -> Merged {
    merge_file(
        path,
        Some(b.as_bytes()),
        Some(m.as_bytes()),
        Some(t.as_bytes()),
        &Stamping::TEST,
    )
}

const NOTE: &str =
    "---\nstatus: draft\ntags: [a]\n# a comment\nowner: me\n---\nl1\nl2\nl3\nl4\nl5\n";

#[test]
fn properties_changed_on_different_sides_merge_and_untouched_bytes_stay() {
    let mine = NOTE.replace("status: draft", "status: done");
    let theirs = NOTE.replace("tags: [a]", "tags: [a, b]");
    let out = clean(&merge("n.md", NOTE, &mine, &theirs));
    assert_eq!(
        out,
        "---\nstatus: done\ntags: [a, b]\n# a comment\nowner: me\n---\nl1\nl2\nl3\nl4\nl5\n"
    );
}

#[test]
fn a_property_added_on_both_sides_with_the_same_value_merges() {
    let both = NOTE.replace("owner: me\n", "owner: me\nrating: 5\n");
    assert_eq!(clean(&merge("n.md", NOTE, &both, &both)), both);
    let theirs = NOTE.replace("owner: me\n", "owner: me\nrating: 5\n");
    let mine = NOTE.replace("owner: me\n", "owner: me\nrating: 5\n");
    assert_eq!(clean(&merge("n.md", NOTE, &mine, &theirs)), mine);
}

#[test]
fn a_property_new_on_their_side_comes_after_mine() {
    let theirs = NOTE.replace("owner: me\n", "owner: me\nrating: 5\n");
    let mine = NOTE.replace("status: draft", "status: done");
    let out = clean(&merge("n.md", NOTE, &mine, &theirs));
    assert!(
        out.contains("status: done\n") && out.ends_with("rating: 5\n---\nl1\nl2\nl3\nl4\nl5\n"),
        "{out}"
    );
}

#[test]
fn a_deleted_property_goes_when_the_other_side_left_it() {
    let mine = NOTE.replace("owner: me\n", "");
    let theirs = NOTE.replace("status: draft", "status: done");
    let out = clean(&merge("n.md", NOTE, &mine, &theirs));
    assert!(
        !out.contains("owner") && out.contains("status: done"),
        "{out}"
    );
}

#[test]
fn the_same_property_changed_differently_conflicts_on_it_alone() {
    let mine = NOTE.replace("status: draft", "status: review");
    let theirs = NOTE.replace("status: draft", "status: done");
    match merge("n.md", NOTE, &mine, &theirs) {
        Merged::Conflict(c) => {
            assert_eq!(c.properties.len(), 1);
            assert_eq!(c.properties[0].name, "status");
            assert_eq!(c.properties[0].mine.as_deref(), Some("status: review\n"));
            assert_eq!(c.properties[0].theirs.as_deref(), Some("status: done\n"));
            assert!(c.hunks.is_empty());
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_note_gaining_front_matter_on_one_side_keeps_it() {
    let base = "body\n";
    let mine = "---\nstatus: draft\n---\nbody\n";
    assert_eq!(
        clean(&merge("n.md", base, mine, "body, edited\n")),
        "---\nstatus: draft\n---\nbody, edited\n"
    );
}

#[test]
fn adjacent_but_separate_edits_merge_and_overlaps_do_not() {
    let base = "a\nb\nc\nd\n";
    assert_eq!(
        clean(&merge("x.txt", base, "A\nb\nc\nd\n", "a\nB\nc\nd\n")),
        "A\nB\nc\nd\n"
    );
    // an edit and an insertion next to it
    assert_eq!(
        clean(&merge("x.txt", base, "a\nb\nc\nd\n", "a\nb\nX\nc\nd\n")),
        "a\nb\nX\nc\nd\n"
    );
    // both inserted at the same place, differently: overlap
    match merge("x.txt", base, "a\nM\nb\nc\nd\n", "a\nT\nb\nc\nd\n") {
        Merged::Conflict(c) => {
            assert_eq!(c.hunks.len(), 1);
            assert_eq!(
                (c.hunks[0].mine.as_str(), c.hunks[0].theirs.as_str()),
                ("M\n", "T\n")
            );
        }
        other => panic!("{other:?}"),
    }
    // the same line changed to different text
    assert!(matches!(
        merge("x.txt", base, "a\nM\nc\nd\n", "a\nT\nc\nd\n"),
        Merged::Conflict(_)
    ));
    // the same change on both sides is no conflict
    assert_eq!(
        clean(&merge("x.txt", base, "a\nS\nc\nd\n", "a\nS\nc\nd\n")),
        "a\nS\nc\nd\n"
    );
    // an edit inside a range the other side deleted
    assert!(matches!(
        merge("x.txt", base, "a\nb2\nc\nd\n", "a\nd\n"),
        Merged::Conflict(_)
    ));
}

#[test]
fn several_hunks_in_one_overlap_group_conflict_as_one() {
    let base = "1\n2\n3\n4\n5\n6\n";
    // mine edits lines 1 and 5, theirs rewrites 2..5: one group through the base
    match merge("x.txt", base, "ONE\n2\n3\n4\nFIVE\n6\n", "1\nx\n6\n") {
        Merged::Conflict(c) => assert_eq!(c.hunks.len(), 1),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_missing_final_newline_is_just_another_difference() {
    let base = "a\nb\n";
    assert_eq!(
        clean(&merge("x.txt", base, "A\nb\n", "a\nb\nc\n")),
        "A\nb\nc\n"
    );
}

#[test]
fn json_files_fall_back_to_a_merge_per_top_level_key() {
    let base = r#"{"a":1,"b":2,"c":3}"#;
    let mine = r#"{"a":10,"b":2,"c":3}"#;
    let theirs = r#"{"a":1,"b":2,"c":30,"d":4}"#;
    let out = clean(&merge("data.json", base, mine, theirs));
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v, serde_json::json!({"a":10,"b":2,"c":30,"d":4}));
    // the same key changed differently still conflicts
    assert!(matches!(
        merge(
            "data.json",
            base,
            r#"{"a":5,"b":2,"c":3}"#,
            r#"{"a":6,"b":2,"c":3}"#
        ),
        Merged::Conflict(_)
    ));
    // a pretty file whose edits do not overlap line by line is a plain line merge (formatting kept)
    let pretty = "{\n  \"a\": 1,\n  \"b\": 2,\n  \"c\": 3\n}\n";
    let out = clean(&merge(
        "p.json",
        pretty,
        &pretty.replace("\"a\": 1", "\"a\": 9"),
        &pretty.replace("\"c\": 3", "\"c\": 8"),
    ));
    assert_eq!(out, "{\n  \"a\": 9,\n  \"b\": 2,\n  \"c\": 8\n}\n");
}

#[test]
fn binaries_keep_theirs_at_the_path_and_mine_beside_it() {
    let (b, m, t) = (&[0u8, 1][..], &[0u8, 2][..], &[0u8, 3][..]);
    assert_eq!(
        merge_file("a.png", Some(b), Some(m), Some(t), &Stamping::TEST),
        Merged::BinaryCopy
    );
    // only one side changed: no copy
    assert_eq!(
        merge_file("a.png", Some(b), Some(b), Some(t), &Stamping::TEST),
        Merged::Clean {
            bytes: Some(t.to_vec()),
            note: None
        }
    );
    assert_eq!(
        conflict_copy_name("img/pic.png", "Studio/Mac (2)", "2026-11-20 1403", &|_| {
            false
        }),
        "img/pic (conflict StudioMac 2 2026-11-20 1403).png"
    );
    assert_eq!(
        conflict_copy_name("README", "A", "s", &|_| false),
        "README (conflict A s)"
    );
    // a name already taken gets a counter
    assert_eq!(
        conflict_copy_name("a.png", "A", "s", &|n| n == "a (conflict A s).png"),
        "a (conflict A s 2).png"
    );
}

#[test]
fn a_delete_against_an_edit_keeps_the_edit() {
    let (b, e) = ("one\n", "one edited\n");
    for (mine, theirs) in [(None, Some(e)), (Some(e), None)] {
        let m = merge_file(
            "a.md",
            Some(b.as_bytes()),
            mine.map(str::as_bytes),
            theirs.map(str::as_bytes),
            &Stamping::TEST,
        );
        assert_eq!(
            m,
            Merged::Clean {
                bytes: Some(e.as_bytes().to_vec()),
                note: Some(Note::DeleteEdit)
            }
        );
    }
    // both deleted, or deleted on one side and untouched on the other
    assert_eq!(
        merge_file("a.md", Some(b.as_bytes()), None, None, &Stamping::TEST),
        Merged::Clean {
            bytes: None,
            note: None
        }
    );
    assert_eq!(
        merge_file(
            "a.md",
            Some(b.as_bytes()),
            None,
            Some(b.as_bytes()),
            &Stamping::TEST
        ),
        Merged::Clean {
            bytes: None,
            note: None
        }
    );
}

#[test]
fn two_new_files_with_different_text_conflict_and_equal_ones_do_not() {
    assert!(matches!(
        merge_file(
            "n.md",
            None,
            Some(b"mine\n"),
            Some(b"theirs\n"),
            &Stamping::TEST
        ),
        Merged::Conflict(_)
    ));
    assert_eq!(
        clean(&merge_file(
            "n.md",
            None,
            Some(b"same\n"),
            Some(b"same\n"),
            &Stamping::TEST
        )),
        "same\n"
    );
}

#[test]
fn a_conflict_never_comes_with_text_that_has_markers() {
    for m in [
        merge(
            "n.md",
            NOTE,
            &NOTE.replace("l2", "M"),
            &NOTE.replace("l2", "T"),
        ),
        merge("x.txt", "a\n", "m\n", "t\n"),
    ] {
        assert!(matches!(m, Merged::Conflict(_)), "{m:?}");
    }
}

// ---- the two stamp keys (ADR 2026-12-18, phase 2) -----------------------------------------------

/// This device's clock in the stamp tests: 2026-12-18T12:00:00Z, in UTC.
const NOW: Stamping = Stamping::TEST;

const STAMPED: &str = "---\nstatus: draft\ncreated_at: 2026-12-01T09:00:00Z\nupdated_at: 2026-12-10T09:00:00Z\n---\nl1\nl2\nl3\nl4\nl5\n";

fn stamped(path: &str, b: &str, m: &str, t: &str) -> Merged {
    merge_file(
        path,
        Some(b.as_bytes()),
        Some(m.as_bytes()),
        Some(t.as_bytes()),
        &NOW,
    )
}

fn with(text: &str, from: &str, to: &str) -> String {
    assert!(text.contains(from), "{from} not in {text}");
    text.replace(from, to)
}

#[test]
fn both_sides_changing_updated_at_keep_the_later_and_offer_nothing() {
    let (a, b) = (
        "updated_at: 2026-12-12T09:00:00Z",
        "updated_at: 2026-12-14T09:00:00Z",
    );
    for (mine, theirs) in [(a, b), (b, a)] {
        let m = with(STAMPED, "updated_at: 2026-12-10T09:00:00Z", mine);
        let t = with(STAMPED, "updated_at: 2026-12-10T09:00:00Z", theirs);
        let out = clean(&stamped("n.md", STAMPED, &m, &t));
        assert!(out.contains("updated_at: 2026-12-14T09:00:00Z"), "{out}");
        assert_eq!(out.matches("updated_at").count(), 1, "{out}");
    }
}

#[test]
fn both_sides_changing_created_at_keep_the_earlier() {
    let (a, b) = (
        "created_at: 2026-11-20T09:00:00Z",
        "created_at: 2026-11-25T09:00:00Z",
    );
    for (mine, theirs) in [(a, b), (b, a)] {
        let m = with(STAMPED, "created_at: 2026-12-01T09:00:00Z", mine);
        let t = with(STAMPED, "created_at: 2026-12-01T09:00:00Z", theirs);
        let out = clean(&stamped("n.md", STAMPED, &m, &t));
        assert!(out.contains("created_at: 2026-11-20T09:00:00Z"), "{out}");
        assert_eq!(out.matches("created_at").count(), 1, "{out}");
    }
}

#[test]
fn the_keys_settle_beside_other_changes_that_merge_by_themselves() {
    let m = with(
        &with(STAMPED, "status: draft", "status: done"),
        "2026-12-10T09",
        "2026-12-11T09",
    );
    let t = with(
        &with(STAMPED, "l5", "l5 from theirs"),
        "2026-12-10T09",
        "2026-12-12T09",
    );
    let out = clean(&stamped("n.md", STAMPED, &m, &t));
    assert_eq!(
        out,
        "---\nstatus: done\ncreated_at: 2026-12-01T09:00:00Z\nupdated_at: 2026-12-12T09:00:00Z\n---\nl1\nl2\nl3\nl4\nl5 from theirs\n"
    );
}

#[test]
fn a_real_conflict_offers_only_itself_and_the_keys_are_settled_in_the_view_and_compose() {
    let m = with(&with(STAMPED, "l3", "M"), "2026-12-10T09", "2026-12-11T09");
    let t = with(&with(STAMPED, "l3", "T"), "2026-12-10T09", "2026-12-12T09");
    let t = with(&t, "status: draft", "status: done");
    match stamped("n.md", STAMPED, &m, &t) {
        Merged::Conflict(c) => {
            assert_eq!(c.hunks.len(), 1);
            assert!(c.properties.is_empty(), "{:?}", c.properties);
        }
        other => panic!("{other:?}"),
    }
    // the same two keys beside a property that does conflict: only that property is offered
    let m2 = with(&m, "status: draft", "status: review");
    let spans = |text: &str| {
        let (fb, fm, ft) = (split_note(STAMPED), split_note(&m2), split_note(text));
        merge_front(&fb, &fm, &ft, &undecided, Some(&NOW), false)
    };
    let left = spans(&t).unwrap_err();
    assert_eq!(
        left.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
        ["status"]
    );
    // with that decided, the result carries the settled keys
    let (fb, fm, ft) = (split_note(STAMPED), split_note(&m2), split_note(&t));
    let theirs_status = |k: &str| (k == "status").then_some(Side::Theirs);
    let front = merge_front(&fb, &fm, &ft, &theirs_status, Some(&NOW), false).unwrap();
    assert!(
        front.contains("status: done") && front.contains("updated_at: 2026-12-12T09:00:00Z"),
        "{front}"
    );
}

#[test]
fn a_side_that_removed_a_key_the_other_changed_keeps_the_value_that_reads() {
    let removed = STAMPED.replace("updated_at: 2026-12-10T09:00:00Z\n", "");
    let changed = with(STAMPED, "2026-12-10T09", "2026-12-12T09");
    for (m, t) in [(&removed, &changed), (&changed, &removed)] {
        let out = clean(&stamped("n.md", STAMPED, m, t));
        assert!(out.contains("updated_at: 2026-12-12T09:00:00Z"), "{out}");
    }
    // the other side only left it as it was: the removal stands, the ordinary rule
    let out = clean(&stamped("n.md", STAMPED, &removed, STAMPED));
    assert!(!out.contains("updated_at"), "{out}");
}

#[test]
fn a_key_added_on_both_sides_is_settled_and_on_one_side_is_taken() {
    let base = "---\nstatus: draft\n---\nl1\n";
    let add = |v: &str| format!("---\nstatus: draft\nupdated_at: {v}\n---\nl1\n");
    let out = clean(&stamped(
        "n.md",
        base,
        &add("2026-12-12T09:00:00Z"),
        &add("2026-12-13T09:00:00Z"),
    ));
    assert!(out.contains("updated_at: 2026-12-13T09:00:00Z"), "{out}");
    let out = clean(&stamped("n.md", base, base, &add("2026-12-13T09:00:00Z")));
    assert!(out.contains("updated_at: 2026-12-13T09:00:00Z"), "{out}");
}

#[test]
fn a_value_that_does_not_read_loses_to_one_that_does() {
    let (bad, good) = ("updated_at: soon", "updated_at: 2026-12-11T09:00:00Z");
    for key in ["updated_at", "created_at"] {
        let from = |t: &str| {
            t.replace("updated_at", key)
                .replace("created_at: 2026-12-01T09:00:00Z\n", "")
        };
        let base = from(STAMPED);
        let m = |v: &str| {
            with(
                &base,
                &format!("{key}: 2026-12-10T09:00:00Z"),
                &v.replace("updated_at", key),
            )
        };
        for (mine, theirs) in [(bad, good), (good, bad)] {
            let out = clean(&stamped("n.md", &base, &m(mine), &m(theirs)));
            assert!(
                out.contains(&format!("{key}: 2026-12-11T09:00:00Z")),
                "{out}"
            );
        }
        // neither reads: this device's, and still not a conflict
        let out = clean(&stamped("n.md", &base, &m(bad), &m("updated_at: later")));
        assert!(out.contains(&format!("{key}: soon")), "{out}");
    }
}

#[test]
fn a_value_far_ahead_of_this_clock_loses_to_the_other_side() {
    let future = with(STAMPED, "2026-12-10T09", "2099-01-01T09");
    let past = with(STAMPED, "2026-12-10T09", "2026-12-11T09");
    for (m, t) in [(&future, &past), (&past, &future)] {
        let out = clean(&stamped("n.md", STAMPED, m, t));
        assert!(out.contains("updated_at: 2026-12-11T09:00:00Z"), "{out}");
    }
    // a day and a bit ahead is a clock a little off, not a broken one
    let near = with(
        STAMPED,
        "updated_at: 2026-12-10T09:00:00Z",
        "updated_at: 2026-12-19T11:00:00Z",
    );
    let out = clean(&stamped("n.md", STAMPED, &near, &past));
    assert!(out.contains("updated_at: 2026-12-19T11:00:00Z"), "{out}");
}

#[test]
fn a_date_only_value_is_read_in_the_zone_against_an_instant() {
    let date = with(
        STAMPED,
        "updated_at: 2026-12-10T09:00:00Z",
        "updated_at: 2026-12-11",
    );
    let instant = with(
        STAMPED,
        "updated_at: 2026-12-10T09:00:00Z",
        "updated_at: 2026-12-11T09:00:00Z",
    );
    for (m, t) in [(&date, &instant), (&instant, &date)] {
        let out = clean(&stamped("n.md", STAMPED, m, t));
        assert!(out.contains("updated_at: 2026-12-11T09:00:00Z"), "{out}");
    }
    // a later date beats an earlier instant
    let later_date = with(
        STAMPED,
        "updated_at: 2026-12-10T09:00:00Z",
        "updated_at: 2026-12-12",
    );
    let out = clean(&stamped("n.md", STAMPED, &later_date, &instant));
    assert!(out.contains("updated_at: 2026-12-12"), "{out}");
    // with no zone to read a date in, it has no instant: the instant wins, never a UTC guess
    let no_zone = Stamping { zone: None, ..NOW };
    let out = clean(&merge_file(
        "n.md",
        Some(STAMPED.as_bytes()),
        Some(later_date.as_bytes()),
        Some(instant.as_bytes()),
        &no_zone,
    ));
    assert!(out.contains("updated_at: 2026-12-11T09:00:00Z"), "{out}");
}

#[test]
fn equal_values_and_an_offset_that_names_the_same_instant_stay_mine() {
    let m = with(
        STAMPED,
        "updated_at: 2026-12-10T09:00:00Z",
        "updated_at: 2026-12-11T09:00:00Z",
    );
    let t = with(
        STAMPED,
        "updated_at: 2026-12-10T09:00:00Z",
        "updated_at: 2026-12-11T10:00:00+01:00",
    );
    let out = clean(&stamped("n.md", STAMPED, &m, &t));
    assert!(out.contains("updated_at: 2026-12-11T09:00:00Z"), "{out}");
}

#[test]
fn a_key_written_twice_does_not_read() {
    let twice = |last: &str| {
        with(
            STAMPED,
            "updated_at: 2026-12-10T09:00:00Z\n",
            &format!("updated_at: 2026-12-20T09:00:00Z\nupdated_at: {last}\n"),
        )
    };
    let good = with(STAMPED, "2026-12-10T09", "2026-12-11T09");
    // the doubled side never wins by its value, and the result holds the key once
    let out = clean(&stamped(
        "n.md",
        STAMPED,
        &twice("2026-12-09T09:00:00Z"),
        &good,
    ));
    assert_eq!(out.matches("updated_at").count(), 1, "{out}");
    assert!(out.contains("updated_at: 2026-12-11T09:00:00Z"), "{out}");
    // both doubled: none reads, mine stays as it is and nothing is offered
    let out = clean(&stamped(
        "n.md",
        STAMPED,
        &twice("2026-12-09T09:00:00Z"),
        &twice("2026-12-08T09:00:00Z"),
    ));
    assert_eq!(out.matches("updated_at").count(), 2, "{out}");
    assert!(out.contains("2026-12-20T09:00:00Z"), "{out}");
}

#[test]
fn a_note_that_carries_no_stamp_keeps_today_s_conflict() {
    let m = with(STAMPED, "2026-12-10T09", "2026-12-11T09");
    let t = with(STAMPED, "2026-12-10T09", "2026-12-12T09");
    for path in ["Drawing.excalidraw.md", ".agents/skills/x.md", "n.base"] {
        let merged = merge_file(
            path,
            Some(STAMPED.as_bytes()),
            Some(m.as_bytes()),
            Some(t.as_bytes()),
            &NOW,
        );
        match (path, merged) {
            ("n.base", Merged::Conflict(_)) => {}
            (_, Merged::Conflict(c)) => {
                assert_eq!(
                    c.properties
                        .iter()
                        .map(|p| p.name.as_str())
                        .collect::<Vec<_>>(),
                    ["updated_at"],
                    "{path}"
                );
            }
            (p, other) => panic!("{p}: {other:?}"),
        }
    }
    // the same texts at an eligible path settle cleanly: the path alone makes the difference
    let out = clean(&stamped("n.md", STAMPED, &m, &t));
    assert!(out.contains("updated_at: 2026-12-12T09:00:00Z"), "{out}");
}

#[test]
fn another_property_changed_on_both_sides_is_still_a_conflict() {
    let m = with(
        &with(STAMPED, "2026-12-10T09", "2026-12-11T09"),
        "status: draft",
        "status: a",
    );
    let t = with(
        &with(STAMPED, "2026-12-10T09", "2026-12-12T09"),
        "status: draft",
        "status: b",
    );
    match stamped("n.md", STAMPED, &m, &t) {
        Merged::Conflict(c) => {
            assert_eq!(
                c.properties
                    .iter()
                    .map(|p| p.name.as_str())
                    .collect::<Vec<_>>(),
                ["status"]
            );
        }
        other => panic!("{other:?}"),
    }
}

/// The two keys' lines of a note.
fn key_lines(text: &str) -> Vec<&str> {
    text.lines()
        .filter(|l| l.starts_with("created_at:") || l.starts_with("updated_at:"))
        .collect()
}

#[test]
fn the_keys_settle_the_same_whichever_side_is_mine_except_in_a_tie() {
    let edit = |key: &str, value: &str| {
        let old = if key == "created_at" {
            "2026-12-01T09:00:00Z"
        } else {
            "2026-12-10T09:00:00Z"
        };
        with(STAMPED, old, value)
    };
    let without = |key: &str| {
        STAMPED
            .lines()
            .filter(|l| !l.starts_with(key))
            .collect::<Vec<_>>()
            .join("\n")
            + "\n"
    };
    // (name, side one, side two): both ways round, the keys are the same
    let cases = [
        (
            "both change updated_at",
            edit("updated_at", "2026-12-11T09:00:00Z"),
            edit("updated_at", "2026-12-12T09:00:00Z"),
        ),
        (
            "both change created_at",
            edit("created_at", "2026-11-20T09:00:00Z"),
            edit("created_at", "2026-11-25T09:00:00Z"),
        ),
        (
            "one value does not read",
            edit("updated_at", "later"),
            edit("updated_at", "2026-12-12T09:00:00Z"),
        ),
        (
            "one value is a day ahead",
            edit("updated_at", "2026-12-30T09:00:00Z"),
            edit("updated_at", "2026-12-12T09:00:00Z"),
        ),
        (
            "one side removed it, the other changed it",
            without("updated_at"),
            edit("updated_at", "2026-12-12T09:00:00Z"),
        ),
        (
            "one side moved it back",
            edit("updated_at", "2026-12-05T09:00:00Z"),
            edit("updated_at", "2026-12-12T09:00:00Z"),
        ),
    ];
    for (name, one, two) in &cases {
        let keys = |m: &str, t: &str| key_lines(&clean(&stamped("n.md", STAMPED, m, t))).join("|");
        assert_eq!(keys(one, two), keys(two, one), "{name}");
    }
    // the documented asymmetries keep this device's value: the same instant spelled two ways, and
    // two values that neither read
    let (z, off) = (
        edit("updated_at", "2026-12-12T09:00:00Z"),
        edit("updated_at", "2026-12-12T10:00:00+01:00"),
    );
    let kept = |m: &str, t: &str| key_lines(&clean(&stamped("n.md", STAMPED, m, t))).join("|");
    assert!(kept(&z, &off).contains("2026-12-12T09:00:00Z"));
    assert!(kept(&off, &z).contains("2026-12-12T10:00:00+01:00"));
    let (a, b) = (edit("updated_at", "soon"), edit("updated_at", "later"));
    assert!(kept(&a, &b).contains("soon"));
    assert!(kept(&b, &a).contains("later"));
}

#[test]
fn a_crlf_front_matter_still_parses_and_each_entry_keeps_its_line_endings() {
    let crlf = STAMPED.replace('\n', "\r\n");
    let m = with(STAMPED, "2026-12-10T09", "2026-12-11T09");
    let t = with(&crlf, "2026-12-10T09", "2026-12-12T09");
    // the base is the side that was LF; theirs was rewritten with CRLF and changed the key
    let out = clean(&stamped("n.md", STAMPED, &m, &t));
    let props = patch::read_properties(&out).expect("the merged front matter parses");
    let at = |k: &str| props.iter().find(|p| p.name == k).map(|p| p.value.clone());
    assert_eq!(
        at("updated_at").and_then(|v| v.as_str().map(str::to_string)),
        Some("2026-12-12T09:00:00Z".to_string()),
        "{out:?}"
    );
    assert_eq!(out.matches("updated_at").count(), 1, "{out:?}");
    assert!(
        out.contains("updated_at: 2026-12-12T09:00:00Z\r\n"),
        "{out:?}"
    );
    // and the other way round: mine is the CRLF one
    let out = clean(&stamped("n.md", STAMPED, &t, &m));
    patch::read_properties(&out).expect("the merged front matter parses");
    assert!(
        out.contains("updated_at: 2026-12-12T09:00:00Z\r\n"),
        "{out:?}"
    );
    // a note that is CRLF on all three sides stays CRLF, entry by entry
    let (m, t) = (
        crlf.replace("2026-12-10T09", "2026-12-11T09"),
        crlf.replace("2026-12-10T09", "2026-12-12T09"),
    );
    let out = clean(&stamped("n.md", &crlf, &m, &t));
    patch::read_properties(&out).expect("the merged front matter parses");
    assert_eq!(out, t, "{out:?}");
}

#[test]
fn taking_a_side_keeps_its_text_and_settles_the_two_keys_by_the_rule() {
    let theirs_later = with(
        &with(STAMPED, "2026-12-10T09", "2026-12-14T09"),
        "2026-12-01T09",
        "2026-11-25T09",
    );
    let mine_earlier = with(
        &with(STAMPED, "2026-12-10T09", "2026-12-12T09"),
        "2026-12-01T09",
        "2026-11-20T09",
    );
    let mine = with(&mine_earlier, "l3", "mine");
    let theirs = with(&theirs_later, "l3", "theirs");
    // take theirs: its text, with mine's earlier created_at and its own later updated_at
    let out = take_stamped("n.md", &theirs, &mine, &NOW);
    assert_eq!(
        key_lines(&out),
        [
            "created_at: 2026-11-20T09:00:00Z",
            "updated_at: 2026-12-14T09:00:00Z"
        ]
    );
    assert!(out.contains("theirs") && !out.contains("mine"), "{out}");
    // take mine: its text, with theirs' later updated_at and its own earlier created_at
    let out = take_stamped("n.md", &mine, &theirs, &NOW);
    assert_eq!(
        key_lines(&out),
        [
            "created_at: 2026-11-20T09:00:00Z",
            "updated_at: 2026-12-14T09:00:00Z"
        ]
    );
    assert!(out.contains("mine") && !out.contains("theirs"), "{out}");
    // a tie, or a value that does not read, keeps the taken side's
    assert_eq!(take_stamped("n.md", &mine, &mine, &NOW), mine);
    let unreadable = with(
        &theirs,
        "updated_at: 2026-12-14T09:00:00Z",
        "updated_at: later",
    );
    assert!(
        take_stamped("n.md", &mine, &unreadable, &NOW).contains("updated_at: 2026-12-12T09:00:00Z")
    );
    // a note that carries no stamp is taken byte for byte
    for path in ["Drawing.excalidraw.md", ".agents/skills/x.md"] {
        assert_eq!(take_stamped(path, &theirs, &mine, &NOW), theirs, "{path}");
    }
    // a side without front matter takes the other's keys with the other's fences
    let bare = "just text\n";
    let out = take_stamped("n.md", bare, &theirs, &NOW);
    assert_eq!(
        key_lines(&out),
        [
            "created_at: 2026-11-25T09:00:00Z",
            "updated_at: 2026-12-14T09:00:00Z"
        ]
    );
    assert!(
        out.starts_with("---\n") && out.ends_with("just text\n"),
        "{out}"
    );
    // and one without the other's stamp loses nothing
    assert_eq!(take_stamped("n.md", &theirs, bare, &NOW), theirs);
}

#[test]
fn taking_a_side_never_rewrites_front_matter_it_cannot_read() {
    let theirs = with(
        STAMPED,
        "updated_at: 2026-12-10T09:00:00Z",
        "updated_at: 2026-12-14T09:00:00Z",
    );
    // an opening fence that never closes is not a block to patch: taken byte for byte
    let open = "---\nstatus: draft\njust text\n";
    assert_eq!(take_stamped("n.md", open, &theirs, &NOW), open);
    let bom_open = "\u{feff}---\nstatus: draft\n";
    assert_eq!(take_stamped("n.md", bom_open, &theirs, &NOW), bom_open);
    // a block added to a text with a byte-order mark goes after the mark
    let out = take_stamped("n.md", "\u{feff}just text\n", &theirs, &NOW);
    assert!(
        out.starts_with("\u{feff}---\n") && out.ends_with("just text\n"),
        "{out:?}"
    );
    assert_eq!(out.matches('\u{feff}').count(), 1, "{out:?}");
}

/// A result written under another name than mine's (a rename conflict) is a note, or not, by the
/// name it is written under.
#[test]
fn compose_settles_the_keys_by_the_name_the_result_is_written_under() {
    let m = with(STAMPED, "2026-12-10T09", "2026-12-11T09");
    let t = with(STAMPED, "2026-12-10T09", "2026-12-12T09");
    let compose = |path: &str, at: &str| {
        super::compose(
            path,
            STAMPED,
            &m,
            &t,
            &|_: &str| None,
            "l1\n",
            NOW.for_path(at),
        )
    };
    // written under a note's name: the later updated_at, nothing left to decide
    let out = compose("x.excalidraw.md", "n.md").unwrap();
    assert!(out.contains("updated_at: 2026-12-12T09:00:00Z"), "{out}");
    // written under a name that is no note: both changed it, so it is an ordinary conflict
    let left = compose("n.md", "x.excalidraw.md").unwrap_err();
    assert_eq!(
        left.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
        ["updated_at"]
    );
}

// ---- a chat note's owner (server-mode spec 3.1) ----------------------------------------------

const CHAT: &str = "---\ntitle: Plan\nwriter-chat-id: c1\nwriter-chat-turns: 1\nwriter-chat-updated: 100\n---\n## user\n\nhello\n";

fn claimed(owner: &str, epoch: u32, at: u32, updated: u32) -> String {
    with(
        CHAT,
        "writer-chat-updated: 100\n",
        &format!(
            "writer-chat-updated: {updated}\nwriter-chat-owner: {owner}\nwriter-chat-owner-epoch: {epoch}\nwriter-chat-owner-at: {at}\n"
        ),
    )
}

fn chat_lines(text: &str) -> Vec<&str> {
    text.lines()
        .filter(|l| l.starts_with("writer-chat-owner") || l.starts_with("writer-chat-updated"))
        .collect()
}

#[test]
fn two_claims_that_differ_only_in_the_owner_keys_merge_clean() {
    let (a, b) = (
        claimed("dev-a", 1, 5000, 200),
        claimed("dev-b", 1, 6000, 300),
    );
    // the ids decide a claim made at the same moment
    let (c, d) = (
        claimed("dev-c", 1, 5000, 200),
        claimed("dev-d", 1, 5000, 300),
    );
    for (first, second, owner) in [(&a, &b, "dev-a"), (&c, &d, "dev-c")] {
        for (mine, theirs) in [(first, second), (second, first)] {
            let out = clean(&merge(".writer/chats/x.md", CHAT, mine, theirs));
            assert_eq!(
                chat_lines(&out),
                [
                    "writer-chat-updated: 300".to_string(),
                    format!("writer-chat-owner: {owner}"),
                    "writer-chat-owner-epoch: 1".into(),
                    "writer-chat-owner-at: 5000".into(),
                ]
            );
        }
    }
}

#[test]
fn a_higher_owner_epoch_wins_all_three_keys() {
    // the winner is the later claim here, and one side's text changed: neither matters
    let old = claimed("dev-a", 1, 5000, 200);
    let new = claimed("dev-b", 2, 6000, 150);
    for (mine, theirs) in [(&old, &new), (&new, &old)] {
        for (mine, theirs) in [
            (mine.clone(), theirs.clone()),
            (with(mine, "hello", "mine"), with(theirs, "hello", "theirs")),
        ] {
            let view = view_parts(".writer/chats/x.md", CHAT, &mine, &theirs, &NOW);
            assert_eq!(view.properties, []);
            let out = compose(
                ".writer/chats/x.md",
                CHAT,
                &mine,
                &theirs,
                &undecided,
                "text\n",
                None,
            )
            .unwrap();
            assert_eq!(
                chat_lines(&out),
                [
                    "writer-chat-updated: 200",
                    "writer-chat-owner: dev-b",
                    "writer-chat-owner-epoch: 2",
                    "writer-chat-owner-at: 6000"
                ]
            );
        }
    }
}

#[test]
fn two_claims_with_different_messages_ask_once_who_owns_the_chat() {
    let mine = with(&claimed("dev-a", 1, 5000, 200), "hello", "mine");
    let theirs = with(&claimed("dev-b", 1, 6000, 300), "hello", "theirs");
    let Merged::Conflict(c) = merge(".writer/chats/x.md", CHAT, &mine, &theirs) else {
        panic!("the texts overlap");
    };
    assert_eq!(c.hunks.len(), 1);
    let view = view_parts(".writer/chats/x.md", CHAT, &mine, &theirs, &NOW);
    assert_eq!(view.properties, c.properties);
    assert_eq!(
        c.properties,
        [PropertyConflict {
            name: "writer-chat-owner".into(),
            base: None,
            mine: Some("writer-chat-owner: this device\n".into()),
            theirs: Some("writer-chat-owner: the other device\n".into()),
        }]
    );
    let save = |picks: Picks<'_>| {
        compose(
            ".writer/chats/x.md",
            CHAT,
            &mine,
            &theirs,
            picks,
            "kept\n",
            None,
        )
    };
    assert_eq!(save(&undecided).unwrap_err(), c.properties);
    for (side, owner, at) in [(Side::Mine, "dev-a", 5000), (Side::Theirs, "dev-b", 6000)] {
        let out = save(&|k| (k == "writer-chat-owner").then_some(side)).unwrap();
        assert_eq!(
            chat_lines(&out),
            [
                "writer-chat-updated: 300".to_string(),
                format!("writer-chat-owner: {owner}"),
                "writer-chat-owner-epoch: 1".into(),
                format!("writer-chat-owner-at: {at}"),
            ]
        );
    }
}

#[test]
fn a_release_of_the_owner_on_one_side_takes_all_three_keys_away() {
    let owned = claimed("dev-a", 1, 5000, 100);
    let more = with(&owned, "hello", "hello there");
    for (mine, theirs) in [(CHAT, &*more), (&*more, CHAT)] {
        let out = clean(&merge(".writer/chats/x.md", &owned, mine, theirs));
        assert_eq!(chat_lines(&out), ["writer-chat-updated: 100"]);
        assert!(out.contains("hello there"));
    }
}

#[test]
fn taking_a_side_whole_never_takes_a_handed_over_chat_back() {
    let old = with(&claimed("dev-a", 1, 5000, 300), "hello", "old text");
    let new = with(&claimed("dev-b", 2, 6000, 200), "hello", "new text");
    // also in a project's chats folder, whatever the stamp rule says of the path
    for path in [".writer/chats/x.md", "Clients/.chats/x.md"] {
        let out = take_stamped(path, &old, &new, &NOW);
        assert!(out.contains("old text"), "{out}");
        assert_eq!(
            chat_lines(&out),
            [
                "writer-chat-updated: 300",
                "writer-chat-owner: dev-b",
                "writer-chat-owner-epoch: 2",
                "writer-chat-owner-at: 6000"
            ]
        );
        let out = take_stamped(path, &new, &old, &NOW);
        assert_eq!(out, with(&new, "updated: 200", "updated: 300"));
        // one epoch: the owner goes with the text the user took
        let tie = with(&new, "owner-epoch: 2", "owner-epoch: 1");
        assert_eq!(take_stamped(path, &old, &tie, &NOW), old);
    }
}
