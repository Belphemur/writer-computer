//! The machine's local time zone, the one place it is asked (the `writer` CLI's `now`, the agent
//! manifest's sample days). Tauri-free.

/// The local time zone's offset from UTC now, in minutes.
pub fn utc_offset_minutes() -> i32 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    utc_offset_minutes_at(now)
}

/// The local time zone's offset from UTC at `epoch_secs`, in minutes (the daylight saving of that
/// moment included).
#[cfg(unix)]
pub fn utc_offset_minutes_at(epoch_secs: i64) -> i32 {
    // SAFETY: `localtime_r` writes into the zeroed `tm` we own; `t` is valid.
    unsafe {
        let t = epoch_secs as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            return 0;
        }
        (tm.tm_gmtoff / 60) as i32
    }
}

#[cfg(not(unix))]
pub fn utc_offset_minutes_at(_epoch_secs: i64) -> i32 {
    0
}

/// The `YYYY-MM-DD` of the epoch-milliseconds time `utc_ms` at `offset_minutes` from UTC.
pub fn day_at(utc_ms: i64, offset_minutes: i32) -> String {
    crate::tasks::date::Day::from_local_ms(utc_ms + offset_minutes as i64 * 60_000).to_string()
}

/// The local `YYYY-MM-DD` of `utc_ms`, in the offset in force at that moment.
pub fn local_day(utc_ms: i64) -> String {
    local_day_with(utc_ms, utc_offset_minutes_at)
}

/// [`local_day`] with the time zone given as `offset_at` (epoch seconds to minutes from UTC).
fn local_day_with(utc_ms: i64, offset_at: impl Fn(i64) -> i32) -> String {
    day_at(utc_ms, offset_at(utc_ms.div_euclid(1000)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: i64 = 3_600_000;

    /// Midnight UTC of a day, epoch ms.
    fn midnight(y: i64, m: u32, d: u32) -> i64 {
        crate::tasks::date::Day::ymd(y, m, d).unwrap().0 * 24 * HOUR
    }

    #[test]
    fn a_day_starts_at_local_midnight() {
        // 2026-12-14 00:00 in UTC+1 is 2026-12-13 23:00 UTC
        let local_midnight = midnight(2026, 12, 14) - HOUR;
        assert_eq!(day_at(local_midnight, 60), "2026-12-14");
        assert_eq!(day_at(local_midnight - 1, 60), "2026-12-13");
        // west of UTC the day ends later
        assert_eq!(
            day_at(midnight(2026, 12, 14) + 4 * HOUR, -300),
            "2026-12-13"
        );
        assert_eq!(
            day_at(midnight(2026, 12, 14) + 5 * HOUR, -300),
            "2026-12-14"
        );
    }

    #[test]
    fn each_moment_takes_its_own_offset_across_a_daylight_saving_change() {
        // Paris on 2026-03-29: UTC+1 until 01:00 UTC, UTC+2 after
        let change = (midnight(2026, 3, 29) + HOUR) / 1000;
        let paris = |secs: i64| if secs < change { 60 } else { 120 };
        // 22:30 UTC on the 28th is 23:30 local in winter time: still the 28th
        assert_eq!(
            local_day_with(midnight(2026, 3, 28) + 22 * HOUR + HOUR / 2, paris),
            "2026-03-28"
        );
        // 22:30 UTC on the 29th is 00:30 local in summer time: the 30th, not the 29th the
        // winter offset would give
        assert_eq!(
            local_day_with(midnight(2026, 3, 29) + 22 * HOUR + HOUR / 2, paris),
            "2026-03-30"
        );
    }
}
