//! What the migration writes into one note (phase 5 of `SPECs/note-timestamps-spec.md`, ADR
//! 2026-12-18 section 8): the pure part of `writer timestamps:migrate`, the choice of the two
//! values and the text they make. Tauri-free and disk-free: the history, the file times, the
//! clock and the zone are arguments, the one write is `vault_ops::rewrite_checked`.
//!
//! The values come from, in this order, what the note already says, the history, the file's own
//! times; the migration never uses its own time.
//!
//! - A stored value that is an exact instant (a `Z` or an offset) and plausible
//!   ([`plausible`]) is **kept**, text and all: it is what Writer, or a device that has it, wrote.
//! - A stored zone-less datetime is the device's local time ([`parse_stored`]): the same instant is
//!   written in the stored UTC form, so every device reads it alike.
//! - A stored date-only value fixes the *day*. `updated_at`: the last content commit when it falls
//!   on that day in the device's zone, else the file's modified time when it does, else local
//!   midnight of the day. `created_at`: the first commit, then the file's birth time, by the same
//!   test, then local midnight.
//! - No usable stored value: the history (last content commit, first commit), else the file's
//!   modified time (and for `created_at` the birth time, the modified time when the platform has
//!   none).
//! - `created_at` is never later than `updated_at`: when it would be, it is lowered to it.
//! - A derived instant is never later than the clock (a file time or a commit made on a clock that
//!   ran ahead does not put a value in the future).

use super::{
    format_instant, frontmatter, instant_of, parse_stored, patch, plausible, put, stamp_hash,
    Stamping, CREATED_AT, UPDATED_AT,
};
use crate::bases::datetime::{self, DateParts};
use crate::local_time::Zone;

/// Where a value came from, said per note in the dry run so a vault whose file times were reset
/// by a clone shows it before anything is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// The Git history.
    History,
    /// What the note already says (its exact value kept, its day, or the same instant in UTC).
    Stored,
    /// The file's modified time (its birth time for `created_at`).
    FileTime,
    /// `created_at` lowered to `updated_at`, which it would otherwise follow.
    Lowered,
    /// `created_at` of a note whose first commit is beyond a shallow clone's boundary: no value
    /// is written for it (a file time says when a clone wrote the file, not when it was made).
    Beyond,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::History => "history",
            Source::Stored => "stored",
            Source::FileTime => "file time",
            Source::Lowered => "lowered",
            Source::Beyond => "history ends before it",
        }
    }
}

/// What the history says of a note (`git::note_history`), UTC epoch milliseconds, to the second.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HistoryTimes {
    /// The commit that first added the note.
    pub created: Option<i64>,
    /// The newest content commit.
    pub updated: Option<i64>,
    /// The newest content commit that falls on the day of a stored date-only `updated_at`
    /// (asked for per note when the history is read).
    pub updated_on_day: Option<i64>,
    /// The history is a shallow clone and ends before the note's first commit (`created` is not
    /// known, and a file time is no stand-in for it).
    pub created_beyond: bool,
    /// The same for `updated`: the history ends before the note's last content commit, so no
    /// commit it can read dates it, and the file's time is when the clone wrote the file.
    pub updated_beyond: bool,
}

/// The file's own times, UTC epoch milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileTimes {
    pub modified: i64,
    /// The birth time, `None` where the platform has none.
    pub born: Option<i64>,
}

/// One chosen value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chosen {
    pub ms: i64,
    pub source: Source,
    /// The note's own text of this key stays as it is (nothing is written for it).
    pub keep: bool,
}

/// The two chosen values of a note.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decision {
    pub created: Chosen,
    pub updated: Chosen,
}

/// What a stored value is worth.
enum Stored {
    /// An exact instant: a `Z` or an offset.
    Exact(i64),
    /// A datetime with no zone, read in the device's zone.
    ZoneLess(i64),
    /// A date alone: the device's local day `[start, end)`.
    Day(i64, i64),
    /// Absent, not a time, or a time with no zone to read it in.
    Nothing,
}

fn classify(raw: Option<&str>, zone: Option<Zone>, now_ms: i64) -> Stored {
    let Some(raw) = raw else {
        return Stored::Nothing;
    };
    let Some(DateParts {
        wall_ms,
        offset_min,
        has_time,
    }) = datetime::parse_date_parts(raw)
    else {
        return Stored::Nothing;
    };
    match (offset_min, has_time, zone) {
        (Some(_), _, _) => parse_stored(raw, zone).map_or(Stored::Nothing, Stored::Exact),
        (None, _, None) => Stored::Nothing,
        (None, true, Some(z)) => Stored::ZoneLess(z.utc_of_local_ms(wall_ms)),
        // a day that has not started (a broken clock's) is no value
        (None, false, Some(z)) => match z.utc_of_local_ms(wall_ms) {
            // a day that has not started is no day: `plausible` allows a day of clock skew to an
            // exact instant, which a day's midnight must not use to land in the future
            start if start <= now_ms => {
                Stored::Day(start, z.utc_of_local_ms(wall_ms + datetime::MS_PER_DAY))
            }
            _ => Stored::Nothing,
        },
    }
}

/// The local day `[start, end)` a stored date-only value names, `None` for any other value: what
/// the history pass is asked to find the newest content commit on.
pub fn stored_day(raw: Option<&str>, st: &Stamping) -> Option<(i64, i64)> {
    match classify(raw, st.zone, st.now_ms) {
        Stored::Day(start, end) => Some((start, end)),
        _ => None,
    }
}

/// One key. `derived` is the history's value, `file` the file time to use, `day_files` whether the
/// file time may also settle a day (both keys: the modified time for `updated_at`, the birth time
/// for `created_at`).
/// The second `ms` is in (what a written value keeps).
fn whole(ms: i64) -> i64 {
    ms.div_euclid(datetime::MS_PER_SECOND) * datetime::MS_PER_SECOND
}

fn choose(
    stored: Stored,
    now_ms: i64,
    derived: Option<i64>,
    day_hit: Option<i64>,
    file: i64,
    day_files: bool,
    beyond: bool,
) -> Chosen {
    // a written value is a whole second: the order of the two keys is decided on what is written
    let at = |ms: i64, source| Chosen {
        ms: whole(ms.min(now_ms)),
        source,
        keep: false,
    };
    // what the history cannot date is left as the note has it, whatever form the value is in
    let left = Chosen {
        ms: 0,
        source: Source::Beyond,
        keep: true,
    };
    match stored {
        Stored::Exact(ms) if plausible(ms, now_ms) => Chosen {
            ms,
            source: Source::Stored,
            keep: true,
        },
        Stored::ZoneLess(_) | Stored::Day(..) if beyond => left,
        Stored::ZoneLess(ms) if plausible(ms, now_ms) => Chosen {
            ms: whole(ms),
            source: Source::Stored,
            keep: false,
        },
        Stored::Day(start, end) => {
            let on_day = |ms: i64| (start..end).contains(&ms);
            match day_hit.filter(|&ms| on_day(ms)) {
                Some(ms) => at(ms, Source::History),
                None if day_files && on_day(file) => at(file, Source::FileTime),
                None => Chosen {
                    ms: start,
                    source: Source::Stored,
                    keep: false,
                },
            }
        }
        _ => match derived {
            Some(ms) => at(ms, Source::History),
            // nothing is written, whatever the key says now
            None if beyond => left,
            None => at(file, Source::FileTime),
        },
    }
}

/// The two values for a note whose stored values are `created` and `updated` (the text of the
/// property, `None` when it has none), given what the history and the file say. Pure.
pub fn decide(
    created: Option<&str>,
    updated: Option<&str>,
    history: Option<HistoryTimes>,
    file: FileTimes,
    st: &Stamping,
) -> Decision {
    let history = history.unwrap_or_default();
    let updated_raw = updated;
    let mut updated = choose(
        classify(updated, st.zone, st.now_ms),
        st.now_ms,
        history.updated,
        history.updated_on_day,
        file.modified,
        true,
        history.updated_beyond,
    );
    let mut created = choose(
        classify(created, st.zone, st.now_ms),
        st.now_ms,
        history.created,
        history.created,
        file.born.unwrap_or(file.modified),
        file.born.is_some(),
        history.created_beyond,
    );
    let known = created.source != Source::Beyond && updated.source != Source::Beyond;
    // a date-only `updated_at` that nothing dates falls to its day's midnight: a creation instant
    // the note keeps, later on that same day, is not cut back to it; the day's value moves up to it
    if known && created.keep && created.ms > updated.ms && created.ms <= st.now_ms {
        let (day, up) = (
            stored_day(updated_raw, st),
            whole(created.ms + datetime::MS_PER_SECOND - 1),
        );
        if updated.source == Source::Stored
            && !updated.keep
            && day.is_some_and(|(start, end)| (start..end).contains(&up))
        {
            updated.ms = up;
        }
    }
    // a note is never made after it was last changed (both as they will read, whole seconds
    // for a value that is written)
    if known && created.ms > updated.ms {
        created = Chosen {
            ms: updated.ms,
            source: Source::Lowered,
            keep: false,
        };
    }
    Decision { created, updated }
}

/// The note could not be given the values: its front matter is not one the patcher edits safely
/// (it does not parse, never closes, repeats a key, or lays a key out in a way the patcher does
/// not rewrite).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unpatchable;

/// What `text` becomes with `decision`: each key that is not kept set by the one patcher
/// ([`put`], the way a creation sets them), `None` when nothing changes. The rest of the note is
/// not touched by a byte (CRLF and a byte-order mark stay), and the text is checked before it is
/// returned: the two keys read back as chosen, and nothing but them differs (`stamp_hash`).
pub fn apply(
    text: &str,
    decision: &Decision,
    zone: Option<Zone>,
) -> Result<Option<String>, Unpatchable> {
    if frontmatter::is_unterminated(text) {
        return Err(Unpatchable);
    }
    let props = patch::read_properties(text).map_err(|_| Unpatchable)?;
    let before = stamp_hash(text).ok_or(Unpatchable)?;
    let mut out = text.to_string();
    for (key, chosen) in [
        (CREATED_AT, decision.created),
        (UPDATED_AT, decision.updated),
    ] {
        if !chosen.keep {
            out = put(&out, key, &format_instant(chosen.ms)).ok_or(Unpatchable)?;
        }
    }
    if out == text {
        return Ok(None);
    }
    let after = patch::read_properties(&out).map_err(|_| Unpatchable)?;
    let reads_as = |key: &str, chosen: Chosen| {
        let want = if chosen.keep {
            instant_of(&props, key, zone)
        } else {
            // to the second, as written
            Some(chosen.ms.div_euclid(datetime::MS_PER_SECOND) * datetime::MS_PER_SECOND)
        };
        // a value left as it is need not exist (`Beyond`): it reads back as before
        (want.is_some() || chosen.source == Source::Beyond) && instant_of(&after, key, zone) == want
    };
    if stamp_hash(&out) != Some(before)
        || !reads_as(CREATED_AT, decision.created)
        || !reads_as(UPDATED_AT, decision.updated)
    {
        return Err(Unpatchable);
    }
    Ok(Some(out))
}

#[cfg(test)]
#[path = "migrate_tests.rs"]
mod tests;
