use super::*;
use crate::local_time::Zone;

/// 2026-12-18T12:00:00Z
const NOW: i64 = 1_797_595_200_000;

fn st(zone: Zone) -> Stamping {
    Stamping {
        zone: Some(zone),
        now_ms: NOW,
    }
}

fn at(iso: &str) -> i64 {
    parse_stored(iso, Some(Zone::UTC)).unwrap()
}

fn files(modified: &str, born: Option<&str>) -> FileTimes {
    FileTimes {
        modified: at(modified),
        born: born.map(at),
    }
}

fn hist(created: Option<&str>, updated: Option<&str>) -> Option<HistoryTimes> {
    Some(HistoryTimes {
        created: created.map(at),
        updated: updated.map(at),
        updated_on_day: updated.map(at),
        created_beyond: false,
        updated_beyond: false,
    })
}

const FILE: &str = "2025-06-01T08:00:00Z";

// ---- the choice -------------------------------------------------------------------------

#[test]
fn nothing_stored_takes_the_history() {
    let d = decide(
        None,
        None,
        hist(Some("2023-01-02T09:00:00Z"), Some("2024-05-01T14:03:22Z")),
        files(FILE, Some("2025-01-01T00:00:00Z")),
        &st(Zone::UTC),
    );
    assert_eq!(d.created.ms, at("2023-01-02T09:00:00Z"));
    assert_eq!(d.updated.ms, at("2024-05-01T14:03:22Z"));
    assert_eq!(d.created.source, Source::History);
    assert_eq!(d.updated.source, Source::History);
    assert!(!d.created.keep && !d.updated.keep);
}

#[test]
fn no_history_takes_the_file_times() {
    let d = decide(
        None,
        None,
        None,
        files(FILE, Some("2024-02-02T02:00:00Z")),
        &st(Zone::UTC),
    );
    assert_eq!(
        (d.updated.ms, d.updated.source),
        (at(FILE), Source::FileTime)
    );
    assert_eq!(
        (d.created.ms, d.created.source),
        (at("2024-02-02T02:00:00Z"), Source::FileTime)
    );
}

#[test]
fn no_birth_time_uses_the_modified_time_and_created_is_never_after_updated() {
    let d = decide(None, None, None, files(FILE, None), &st(Zone::UTC));
    assert_eq!(d.created.ms, at(FILE));
    // a birth time later than the modified time (a copy): created is lowered to updated
    let d = decide(
        None,
        None,
        None,
        files(FILE, Some("2026-01-01T00:00:00Z")),
        &st(Zone::UTC),
    );
    assert_eq!((d.created.ms, d.updated.ms), (at(FILE), at(FILE)));
}

#[test]
fn a_stored_exact_instant_is_kept_whatever_the_history_says() {
    let d = decide(
        Some("2020-01-01T00:00:00Z"),
        Some("2024-03-03T03:03:03+02:00"),
        hist(Some("2023-01-02T09:00:00Z"), Some("2025-05-01T14:03:22Z")),
        files(FILE, None),
        &st(Zone::UTC),
    );
    assert!(d.created.keep && d.updated.keep);
    assert_eq!(d.created.ms, at("2020-01-01T00:00:00Z"));
    assert_eq!(d.updated.ms, at("2024-03-03T01:03:03Z"));
    assert_eq!(d.updated.source, Source::Stored);
}

#[test]
fn a_date_only_updated_at_takes_the_history_instant_on_that_day() {
    // the device is two hours east of UTC: the day 2024-05-01 is 04-30T22:00Z to 05-01T22:00Z
    let zone = Zone::Fixed(120);
    let d = decide(
        None,
        Some("2024-05-01"),
        hist(None, Some("2024-05-01T14:03:22Z")),
        files(FILE, None),
        &st(zone),
    );
    assert_eq!(
        (d.updated.ms, d.updated.source, d.updated.keep),
        (at("2024-05-01T14:03:22Z"), Source::History, false)
    );
    // 2024-04-30T23:00Z is already 05-01 on the device: the history instant counts for the day
    let d = decide(
        None,
        Some("2024-05-01"),
        hist(None, Some("2024-04-30T23:00:00Z")),
        files(FILE, None),
        &st(zone),
    );
    assert_eq!(d.updated.ms, at("2024-04-30T23:00:00Z"));
}

#[test]
fn a_date_only_updated_at_falls_back_to_the_file_then_local_midnight() {
    let zone = Zone::Fixed(120);
    // the history is another day: the file's time, when it is on the stored day
    let d = decide(
        None,
        Some("2024-05-01"),
        hist(None, Some("2024-06-01T00:00:00Z")),
        files("2024-05-01T09:30:00Z", None),
        &st(zone),
    );
    assert_eq!(
        (d.updated.ms, d.updated.source),
        (at("2024-05-01T09:30:00Z"), Source::FileTime)
    );
    // nothing on that day: local midnight of the stored date
    let d = decide(
        None,
        Some("2024-05-01"),
        hist(None, Some("2024-06-01T00:00:00Z")),
        files(FILE, None),
        &st(zone),
    );
    assert_eq!(
        (d.updated.ms, d.updated.source),
        (at("2024-04-30T22:00:00Z"), Source::Stored)
    );
}

#[test]
fn a_date_only_created_at_uses_the_first_commit_then_the_birth_time_on_that_day() {
    let d = decide(
        Some("2023-01-02"),
        None,
        hist(Some("2023-01-02T09:00:00Z"), Some("2024-05-01T14:03:22Z")),
        files(FILE, Some("2023-01-02T01:00:00Z")),
        &st(Zone::UTC),
    );
    assert_eq!(
        (d.created.ms, d.created.source),
        (at("2023-01-02T09:00:00Z"), Source::History)
    );
    let d = decide(
        Some("2023-01-02"),
        None,
        hist(Some("2023-02-02T09:00:00Z"), None),
        files(FILE, Some("2023-01-02T01:00:00Z")),
        &st(Zone::UTC),
    );
    assert_eq!(
        (d.created.ms, d.created.source),
        (at("2023-01-02T01:00:00Z"), Source::FileTime)
    );
    // the modified time is not a birth time: with none, the day's midnight
    let d = decide(
        Some("2023-01-02"),
        None,
        None,
        files("2023-01-02T05:00:00Z", None),
        &st(Zone::UTC),
    );
    assert_eq!(
        (d.created.ms, d.created.source),
        (at("2023-01-02T00:00:00Z"), Source::Stored)
    );
}

#[test]
fn a_zone_less_datetime_is_the_same_instant_in_utc_form() {
    let d = decide(
        None,
        Some("2024-05-01T10:00:00"),
        None,
        files(FILE, None),
        &st(Zone::Fixed(120)),
    );
    assert_eq!(d.updated.ms, at("2024-05-01T08:00:00Z"));
    assert_eq!(d.updated.source, Source::Stored);
    assert!(!d.updated.keep);
}

#[test]
fn an_implausible_stored_value_is_replaced() {
    // more than a day ahead of the clock: a broken clock's
    let d = decide(
        Some("2030-01-01T00:00:00Z"),
        Some("2031-01-01T00:00:00Z"),
        hist(Some("2023-01-02T09:00:00Z"), Some("2024-05-01T14:03:22Z")),
        files(FILE, None),
        &st(Zone::UTC),
    );
    assert_eq!(d.created.ms, at("2023-01-02T09:00:00Z"));
    assert_eq!(d.updated.ms, at("2024-05-01T14:03:22Z"));
    assert!(!d.created.keep && !d.updated.keep);
}

#[test]
fn a_garbled_stored_value_is_no_value() {
    let d = decide(
        Some("yesterday"),
        Some("soon"),
        None,
        files(FILE, None),
        &st(Zone::UTC),
    );
    assert_eq!(d.updated.source, Source::FileTime);
    assert!(!d.updated.keep);
}

#[test]
fn created_is_never_after_updated_even_when_both_are_stored() {
    let d = decide(
        Some("2025-01-01T00:00:00Z"),
        Some("2024-01-01T00:00:00Z"),
        None,
        files(FILE, None),
        &st(Zone::UTC),
    );
    assert_eq!(d.created.ms, at("2024-01-01T00:00:00Z"));
    assert!(!d.created.keep, "the lowered value is written");
    assert!(d.updated.keep);
}

#[test]
fn a_derived_instant_is_never_after_the_clock() {
    let d = decide(
        None,
        None,
        hist(None, Some("2031-01-01T00:00:00Z")),
        files("2032-01-01T00:00:00Z", None),
        &st(Zone::UTC),
    );
    assert_eq!(d.updated.ms, NOW);
    let d = decide(
        None,
        None,
        None,
        files("2032-01-01T00:00:00Z", None),
        &st(Zone::UTC),
    );
    assert_eq!(d.updated.ms, NOW);
}

// ---- the text -----------------------------------------------------------------------------

fn both(created: &str, updated: &str) -> Decision {
    let chosen = |iso: &str| Chosen {
        ms: at(iso),
        source: Source::History,
        keep: false,
    };
    Decision {
        created: chosen(created),
        updated: chosen(updated),
    }
}

const D: fn() -> Decision = || both("2023-01-02T09:00:00Z", "2024-05-01T14:03:22Z");

#[test]
fn the_two_keys_are_set_and_nothing_else_changes() {
    let text = "---\ntitle: A\ntags: [x]\n---\nBody [[link]]\n";
    let out = apply(text, &D(), Some(Zone::UTC)).unwrap().unwrap();
    assert!(out.contains("created_at: 2023-01-02T09:00:00Z"), "{out}");
    assert!(out.contains("updated_at: 2024-05-01T14:03:22Z"), "{out}");
    assert!(out.starts_with("---\ntitle: A\ntags: [x]\n"), "{out}");
    assert!(out.ends_with("---\nBody [[link]]\n"), "{out}");
    assert_eq!(stamp_hash(&out), stamp_hash(text));
}

#[test]
fn a_note_with_no_front_matter_gets_a_block_of_only_the_two_keys() {
    let text = "# Title\n\nBody\n";
    let out = apply(text, &D(), Some(Zone::UTC)).unwrap().unwrap();
    assert_eq!(
        out,
        "---\ncreated_at: 2023-01-02T09:00:00Z\nupdated_at: 2024-05-01T14:03:22Z\n---\n# Title\n\nBody\n"
    );
    // the block hashes the same as the note without it (the existing pin)
    assert_eq!(stamp_hash(&out), stamp_hash(text));
}

#[test]
fn an_empty_note_gets_a_block_too() {
    let out = apply("", &D(), Some(Zone::UTC)).unwrap().unwrap();
    assert!(out.starts_with("---\ncreated_at:"), "{out}");
    assert_eq!(stamp_hash(&out), stamp_hash(""));
}

#[test]
fn crlf_and_a_byte_order_mark_stay() {
    let crlf = "---\r\ntitle: A\r\n---\r\nBody\r\nMore\r\n";
    let out = apply(crlf, &D(), Some(Zone::UTC)).unwrap().unwrap();
    assert!(!out.replace("\r\n", "").contains('\n'), "{out:?}");
    assert!(
        out.contains("updated_at: 2024-05-01T14:03:22Z\r\n"),
        "{out:?}"
    );
    assert!(out.ends_with("---\r\nBody\r\nMore\r\n"), "{out:?}");
    assert_eq!(stamp_hash(&out), stamp_hash(crlf));

    let bom = "\u{feff}---\ntitle: A\n---\nBody\n";
    let out = apply(bom, &D(), Some(Zone::UTC)).unwrap().unwrap();
    assert!(out.starts_with("\u{feff}---\n"), "{out:?}");
    assert_eq!(stamp_hash(&out), stamp_hash(bom));
    let plain_bom = "\u{feff}# Title\n";
    let out = apply(plain_bom, &D(), Some(Zone::UTC)).unwrap().unwrap();
    assert!(out.starts_with("\u{feff}---\ncreated_at:"), "{out:?}");
    assert_eq!(stamp_hash(&out), stamp_hash(plain_bom));
}

#[test]
fn a_kept_key_is_not_touched_by_a_byte() {
    let text = "---\nupdated_at:   2024-03-03T03:03:03+02:00  # mine\ntitle: A\n---\nBody\n";
    let mut d = D();
    d.updated = Chosen {
        ms: at("2024-03-03T01:03:03Z"),
        source: Source::Stored,
        keep: true,
    };
    let out = apply(text, &d, Some(Zone::UTC)).unwrap().unwrap();
    assert!(
        out.contains("updated_at:   2024-03-03T03:03:03+02:00  # mine\n"),
        "{out}"
    );
    assert!(out.contains("created_at: 2023-01-02T09:00:00Z"), "{out}");
    // both kept: nothing to write
    d.created = Chosen {
        ms: at("2023-01-02T09:00:00Z"),
        source: Source::Stored,
        keep: true,
    };
    let kept =
        "---\ncreated_at: 2023-01-02T09:00:00Z\nupdated_at: 2024-03-03T03:03:03+02:00\n---\n";
    assert_eq!(apply(kept, &d, Some(Zone::UTC)), Ok(None));
}

#[test]
fn a_date_only_value_is_replaced_in_place() {
    let text = "---\nupdated_at: 2024-05-01\ntitle: A\n---\nBody\n";
    let out = apply(text, &D(), Some(Zone::UTC)).unwrap().unwrap();
    assert!(
        out.starts_with("---\nupdated_at: 2024-05-01T14:03:22Z\ntitle: A\n"),
        "{out}"
    );
    assert_eq!(out.matches("updated_at").count(), 1);
}

#[test]
fn a_front_matter_the_patcher_cannot_edit_is_left_alone() {
    for text in [
        "---\ntitle: A\nBody never closes\n",
        "---\ncreated_at: 2023-01-01T00:00:00Z\ncreated_at: 2023-02-01T00:00:00Z\n---\nBody\n",
        "---\ntitle: [unclosed\n---\nBody\n",
    ] {
        assert_eq!(
            apply(text, &D(), Some(Zone::UTC)),
            Err(Unpatchable),
            "{text}"
        );
    }
}

// ---- the review's points ----------------------------------------------------------------

#[test]
fn a_created_at_lowered_to_updated_at_is_labelled_lowered_not_stored() {
    let d = decide(
        Some("2025-01-01T00:00:00Z"),
        Some("2024-01-01T00:00:00Z"),
        None,
        files(FILE, None),
        &st(Zone::UTC),
    );
    assert_eq!(d.created.source, Source::Lowered);
    assert_eq!(Source::Lowered.as_str(), "lowered");
    // a file time past the birth time is lowered the same way
    let d = decide(
        None,
        None,
        None,
        files(FILE, Some("2026-01-01T00:00:00Z")),
        &st(Zone::UTC),
    );
    assert_eq!(d.created.source, Source::Lowered);
}

#[test]
fn a_date_only_value_in_the_future_is_no_value() {
    // a day that has not started (a broken clock's) is not a day to settle: it is replaced like
    // any implausible value, never written as a future midnight
    let d = decide(
        Some("2030-05-01"),
        Some("2031-05-01"),
        hist(Some("2023-01-02T09:00:00Z"), Some("2024-05-01T14:03:22Z")),
        files(FILE, None),
        &st(Zone::UTC),
    );
    assert_eq!(d.created.ms, at("2023-01-02T09:00:00Z"));
    assert_eq!(d.updated.ms, at("2024-05-01T14:03:22Z"));
    assert_eq!(
        (d.created.source, d.updated.source),
        (Source::History, Source::History)
    );
    // and the day itself is not asked of the history
    assert_eq!(stored_day(Some("2031-05-01"), &st(Zone::UTC)), None);
    assert!(stored_day(Some("2024-05-01"), &st(Zone::UTC)).is_some());
}

#[test]
fn a_date_only_updated_at_takes_the_newest_commit_on_its_day_not_the_newest_overall() {
    let d = decide(
        None,
        Some("2024-05-01"),
        Some(HistoryTimes {
            created: Some(at("2023-01-02T09:00:00Z")),
            // the newest content commit is on a later day: it does not settle the stored day
            updated: Some(at("2025-02-02T10:00:00Z")),
            updated_on_day: Some(at("2024-05-01T16:30:00Z")),
            created_beyond: false,
            updated_beyond: false,
        }),
        files(FILE, None),
        &st(Zone::UTC),
    );
    assert_eq!(d.updated.ms, at("2024-05-01T16:30:00Z"));
    assert_eq!(d.updated.source, Source::History);
}

#[test]
fn where_the_history_ends_before_a_note_created_at_is_left_as_it_is() {
    let beyond = Some(HistoryTimes {
        updated: Some(at("2024-05-01T14:03:22Z")),
        created_beyond: true,
        ..HistoryTimes::default()
    });
    let d = decide(
        None,
        None,
        beyond,
        files(FILE, Some("2025-01-01T00:00:00Z")),
        &st(Zone::UTC),
    );
    assert_eq!(d.created.source, Source::Beyond);
    assert!(d.created.keep, "nothing is written for it");
    assert_eq!(d.updated.ms, at("2024-05-01T14:03:22Z"));
    let out = apply("---\ntitle: A\n---\nBody\n", &d, Some(Zone::UTC))
        .unwrap()
        .unwrap();
    assert!(!out.contains("created_at"), "{out}");
    assert!(out.contains("updated_at: 2024-05-01T14:03:22Z"), "{out}");
    // a created_at the note has is kept, as it was
    let d = decide(
        Some("2020-01-01T00:00:00Z"),
        None,
        beyond,
        files(FILE, None),
        &st(Zone::UTC),
    );
    assert_eq!(d.created.source, Source::Stored);
    // a note whose first commit is known is not affected
    let d = decide(
        None,
        None,
        hist(Some("2023-01-02T09:00:00Z"), None),
        files(FILE, None),
        &st(Zone::UTC),
    );
    assert_eq!(d.created.source, Source::History);
}

#[test]
fn tomorrows_date_is_no_day_even_within_the_clock_skew_an_exact_instant_gets() {
    // NOW is 2026-12-18T12:00Z: the 19th has not started, though an instant on it is "plausible"
    let d = decide(
        Some("2026-12-19"),
        Some("2026-12-19"),
        hist(Some("2025-01-02T09:00:00Z"), Some("2025-05-01T14:03:22Z")),
        files(FILE, None),
        &st(Zone::UTC),
    );
    assert_eq!(d.created.source, Source::History);
    assert_eq!(d.updated.ms, at("2025-05-01T14:03:22Z"));
    assert_eq!(stored_day(Some("2026-12-19"), &st(Zone::UTC)), None);
    // today has started: it is a day
    assert!(stored_day(Some("2026-12-18"), &st(Zone::UTC)).is_some());
    // and an exact instant a few hours ahead is still kept
    let d = decide(
        Some("2026-12-18T20:00:00Z"),
        Some("2026-12-18T20:30:00Z"),
        None,
        files(FILE, None),
        &st(Zone::UTC),
    );
    assert_eq!(d.created.source, Source::Stored);
    assert!(d.created.keep);
}

#[test]
fn where_the_history_ends_before_the_last_edit_updated_at_is_left_as_it_is_too() {
    let beyond = Some(HistoryTimes {
        created_beyond: true,
        updated_beyond: true,
        ..HistoryTimes::default()
    });
    // the clone wrote the file today: that is not when it was edited
    let d = decide(None, None, beyond, files(FILE, Some(FILE)), &st(Zone::UTC));
    assert_eq!(
        (d.created.source, d.updated.source),
        (Source::Beyond, Source::Beyond)
    );
    assert!(d.created.keep && d.updated.keep);
    assert_eq!(
        apply("# A\n", &d, Some(Zone::UTC)),
        Ok(None),
        "nothing is written"
    );
    // a stored zone-less or date-only value is left in its own form, not converted or dated by
    // a file time that is the clone's
    for stored in ["2024-05-01T08:00:00", "2025-06-01"] {
        let d = decide(
            Some(stored),
            Some(stored),
            beyond,
            files(FILE, Some(FILE)),
            &st(Zone::UTC),
        );
        assert_eq!(
            (d.created.source, d.updated.source),
            (Source::Beyond, Source::Beyond),
            "{stored}"
        );
    }
    // a stored exact instant is kept as always; no lowering against a value that is not known
    let d = decide(
        Some("2020-01-01T00:00:00Z"),
        None,
        beyond,
        files(FILE, None),
        &st(Zone::UTC),
    );
    assert_eq!(
        (d.created.source, d.updated.source),
        (Source::Stored, Source::Beyond)
    );
}

#[test]
fn a_kept_creation_later_on_the_day_a_date_only_update_names_is_not_cut_back_to_midnight() {
    let d = decide(
        Some("2026-05-01T15:00:00Z"),
        Some("2026-05-01"),
        None,
        files(FILE, None),
        &st(Zone::UTC),
    );
    assert!(
        d.created.keep,
        "the creation instant stays as the note has it"
    );
    assert_eq!(d.updated.ms, at("2026-05-01T15:00:00Z"));
    assert!(d.created.ms <= d.updated.ms);
    // a creation on another day is lowered, as before
    let d = decide(
        Some("2026-05-02T15:00:00Z"),
        Some("2026-05-01"),
        None,
        files(FILE, None),
        &st(Zone::UTC),
    );
    assert_eq!(d.created.source, Source::Lowered);
}

#[test]
fn the_order_of_the_keys_is_decided_on_what_is_written() {
    // a kept creation 10:00:00.900, an update from a file time 10:00:00.950, which is written as
    // 10:00:00: the creation would read later than the update it follows
    let ms = |iso: &str| parse_stored(iso, Some(Zone::UTC)).unwrap();
    let file = FileTimes {
        modified: ms("2024-05-01T10:00:00.950Z"),
        born: None,
    };
    let d = decide(
        Some("2024-05-01T10:00:00.900Z"),
        None,
        None,
        file,
        &st(Zone::UTC),
    );
    assert_eq!(d.updated.ms, ms("2024-05-01T10:00:00Z"));
    assert!(d.created.ms <= d.updated.ms, "{d:?}");
    assert_eq!(d.created.source, Source::Lowered);
    // the exact value stays when the order permits it
    let d = decide(
        Some("2024-05-01T10:00:00.900Z"),
        None,
        None,
        FileTimes {
            modified: ms("2024-05-01T10:00:01.100Z"),
            born: None,
        },
        &st(Zone::UTC),
    );
    assert!(d.created.keep);
}
