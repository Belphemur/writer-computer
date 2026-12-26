//! The machine's local time zone, the one place it is asked (the Bases engine, the `writer` CLI,
//! the agent manifest's sample days, the note timestamps). Tauri-free.
//!
//! A [`Zone`] answers one question: the offset from UTC in force at a given instant (so a summer
//! instant read in winter gets the summer offset), and its inverse for a local wall-clock time
//! with the daylight-saving rules of the note timestamps ADR: a time that does not exist (the gap
//! of a spring change) takes the offset before the change, a time that exists twice (the overlap
//! of an autumn change) is the earlier instant. The zone comes from the operating system in Rust,
//! never from the webview; a zone that cannot be read is an error, never UTC. Tests give the
//! zone ([`Zone::Fixed`], [`Zone::Table`]) and never depend on the machine's `TZ`.

use std::fmt;

/// The operating system could not tell the local time zone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZoneError(pub String);

impl fmt::Display for ZoneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the local time zone is unknown: {}", self.0)
    }
}

impl std::error::Error for ZoneError {}

/// Seconds since the epoch of 1900-01-01 and 2200-01-01: the system lookups are clamped to this
/// range, where every libc answers.
const SYSTEM_RANGE: (i64, i64) = (-2_208_988_800, 7_258_118_400);

/// A time zone: the offset from UTC at any instant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zone {
    /// The operating system's zone. The payload is the offset in force when the zone was read: the
    /// answer for an instant the libc refuses (none in 1900..2200 on a 64-bit libc), so a failed
    /// lookup is the zone's own offset and never UTC. Build it with [`Zone::system`].
    System(i32),
    /// A constant offset in minutes, east positive (no daylight saving).
    Fixed(i32),
    /// A zone as data: `(from, offset_minutes)` transitions sorted by `from` (UTC epoch seconds);
    /// the first entry also covers every earlier instant. A test's Paris or New York.
    Table(&'static [(i64, i32)]),
}

impl Zone {
    /// UTC.
    pub const UTC: Zone = Zone::Fixed(0);

    /// The operating system's zone, or an error when it cannot be read.
    pub fn system() -> Result<Zone, ZoneError> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        system_offset_at(now).map(Zone::System)
    }

    /// The offset from UTC in minutes in force at the UTC instant `secs` (epoch seconds).
    pub fn offset_at(self, secs: i64) -> i32 {
        match self {
            Zone::Fixed(m) => m,
            Zone::Table(rows) => rows
                .iter()
                .rev()
                .find(|(from, _)| *from <= secs)
                .or_else(|| rows.first())
                .map_or(0, |(_, m)| *m),
            Zone::System(fallback) => {
                system_offset_at(secs.clamp(SYSTEM_RANGE.0, SYSTEM_RANGE.1)).unwrap_or(fallback)
            }
        }
    }

    /// The offset in force at the UTC instant `utc_ms`.
    pub fn offset_at_ms(self, utc_ms: i64) -> i32 {
        self.offset_at(utc_ms.div_euclid(1000))
    }

    /// The local wall-clock milliseconds ("local-naive", the Bases engine's date model) of the UTC
    /// instant `utc_ms`.
    pub fn local_of_utc_ms(self, utc_ms: i64) -> i64 {
        utc_ms.saturating_add(self.offset_at_ms(utc_ms) as i64 * 60_000)
    }

    /// The UTC instant of a local wall-clock time (local-naive milliseconds). A time in a gap
    /// takes the offset before the change; a time that exists twice is the earlier instant.
    pub fn utc_of_local_ms(self, local_ms: i64) -> i64 {
        self.resolve_local_ms(local_ms).0
    }

    /// The offset a local wall-clock time is read with (see [`Zone::utc_of_local_ms`]): for a time
    /// in a gap the offset before the change, which is not the offset in force at the instant it
    /// then names.
    pub fn offset_for_local_ms(self, local_ms: i64) -> i32 {
        self.resolve_local_ms(local_ms).1
    }

    /// `(utc_ms, offset_minutes)` of a local wall-clock time.
    fn resolve_local_ms(self, local_ms: i64) -> (i64, i32) {
        let local_secs = local_ms.div_euclid(1000);
        // the offsets on either side of any change that can touch this time
        let before = self.offset_at(local_secs.saturating_sub(86_400));
        let after = self.offset_at(local_secs.saturating_add(86_400));
        let valid = |off: i32| {
            let utc_secs = local_secs.saturating_sub(off as i64 * 60);
            self.offset_at(utc_secs) == off
        };
        let off = match (valid(before), valid(after)) {
            // one reading (or the same offset twice)
            (true, false) => before,
            (false, true) => after,
            // exists twice: the earlier instant is the one with the larger offset
            (true, true) => before.max(after),
            // does not exist: the offset before the change
            (false, false) => before,
        };
        (local_ms.saturating_sub(off as i64 * 60_000), off)
    }
}

impl From<i32> for Zone {
    /// A constant offset in minutes.
    fn from(minutes: i32) -> Zone {
        Zone::Fixed(minutes)
    }
}

/// The system zone's offset at `epoch_secs`, in minutes.
#[cfg(unix)]
fn system_offset_at(epoch_secs: i64) -> Result<i32, ZoneError> {
    // SAFETY: `localtime_r` writes into the zeroed `tm` we own; `t` is valid.
    unsafe {
        let t = epoch_secs as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            return Err(ZoneError("localtime_r failed".to_string()));
        }
        Ok((tm.tm_gmtoff / 60) as i32)
    }
}

#[cfg(not(unix))]
fn system_offset_at(_epoch_secs: i64) -> Result<i32, ZoneError> {
    Err(ZoneError("not supported on this platform".to_string()))
}

/// The IANA name of the operating system's zone (`America/Montreal`), for a machine that must keep
/// the same days (the server container's `TZ`). An error when the system does not name it.
pub fn system_name() -> Result<String, ZoneError> {
    let tz = std::env::var("TZ").ok();
    let link = std::fs::read_link("/etc/localtime").ok();
    let file = std::fs::read_to_string("/etc/timezone").ok();
    let link = link.as_deref().and_then(std::path::Path::to_str);
    name_from(tz.as_deref(), link, file.as_deref())
        .ok_or_else(|| ZoneError("the system does not name it".to_string()))
}

/// The zone's name from `TZ`, else the target of `/etc/localtime`, else `/etc/timezone`. A `TZ` that
/// names no zone is what the system uses all the same: the others would say something else.
fn name_from(tz: Option<&str>, localtime: Option<&str>, timezone: Option<&str>) -> Option<String> {
    match tz {
        Some("") => Some("UTC".to_string()),
        Some(tz) => zone_name(tz.strip_prefix(':').unwrap_or(tz)),
        None => localtime
            .filter(|target| target.contains(ZONE_DIR))
            .and_then(zone_name)
            .or_else(|| zone_name(timezone?.trim())),
    }
}

/// What to tell the user when `TZ` names a zone this machine has no file for: the libc then reads
/// UTC and says nothing.
pub fn zone_warning() -> Option<String> {
    let zones = std::env::var_os("TZDIR").unwrap_or_else(|| "/usr/share/zoneinfo".into());
    let zone = missing_zone(std::env::var("TZ").ok()?.as_str(), zones.as_ref())?;
    Some(format!(
        "Time zone {zone} is unknown here: times are in UTC."
    ))
}

/// The zone `tz` names, when the folder `zones` has no file for it. A rule such as `EST5EDT` needs
/// none.
fn missing_zone(tz: &str, zones: &std::path::Path) -> Option<String> {
    let name = zone_name(tz.strip_prefix(':').unwrap_or(tz))?;
    let rule = !name.contains('/') && name.contains(|c: char| c.is_ascii_digit());
    (!rule && name != "UTC" && !zones.join(&name).is_file()).then_some(name)
}

/// The folder every system keeps the zone files in; what follows is the name.
const ZONE_DIR: &str = "zoneinfo/";

/// `text` as a zone name, without the zone folder in front.
fn zone_name(text: &str) -> Option<String> {
    let name = text.rsplit_once(ZONE_DIR).map_or(text, |(_, name)| name);
    let name = ["posix/", "right/"]
        .iter()
        .find_map(|part| name.strip_prefix(part))
        .unwrap_or(name);
    let word = |part: &str| {
        !part.is_empty()
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+'))
    };
    (name != "localtime" && name.len() <= 64 && name.split('/').all(word)).then(|| name.to_string())
}

/// Paris and New York for 2026 as [`Zone::Table`]s, for tests that need a daylight-saving change.
#[cfg(test)]
pub mod fixtures {
    use super::Zone;

    /// UTC+1, UTC+2 from 2026-03-29 01:00 UTC to 2026-10-25 01:00 UTC.
    pub const PARIS: Zone = Zone::Table(&[(0, 60), (1_774_746_000, 120), (1_792_890_000, 60)]);
    /// UTC-5, UTC-4 from 2026-03-08 07:00 UTC to 2026-11-01 06:00 UTC.
    pub const NEW_YORK: Zone =
        Zone::Table(&[(0, -300), (1_772_953_200, -240), (1_793_512_800, -300)]);
    /// UTC+9, no daylight saving.
    pub const TOKYO: Zone = Zone::Fixed(540);
}

/// The `YYYY-MM-DD` of the epoch-milliseconds time `utc_ms` at `offset_minutes` from UTC.
pub fn day_at(utc_ms: i64, offset_minutes: i32) -> String {
    crate::tasks::date::Day::from_local_ms(utc_ms + offset_minutes as i64 * 60_000).to_string()
}

/// The local `YYYY-MM-DD` of `utc_ms`, in the offset in force at that moment. The agent manifest's
/// sample days only: with an unreadable system zone it shows the UTC day (note timestamps and
/// Bases use [`Zone::system`] and fail instead).
pub fn local_day(utc_ms: i64) -> String {
    local_day_in(utc_ms, Zone::system().unwrap_or(Zone::UTC))
}

/// [`local_day`] in a given zone.
pub fn local_day_in(utc_ms: i64, zone: Zone) -> String {
    day_at(utc_ms, zone.offset_at_ms(utc_ms))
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
        let paris = fixtures::PARIS;
        // 22:30 UTC on the 28th is 23:30 local in winter time: still the 28th
        assert_eq!(
            local_day_in(midnight(2026, 3, 28) + 22 * HOUR + HOUR / 2, paris),
            "2026-03-28"
        );
        // 22:30 UTC on the 29th is 00:30 local in summer time: the 30th, not the 29th the
        // winter offset would give
        assert_eq!(
            local_day_in(midnight(2026, 3, 29) + 22 * HOUR + HOUR / 2, paris),
            "2026-03-30"
        );
    }

    fn utc(y: i64, m: u32, d: u32, h: i64, min: i64) -> i64 {
        midnight(y, m, d) + h * HOUR + min * 60_000
    }

    /// A local wall-clock time as local-naive ms.
    fn local(y: i64, m: u32, d: u32, h: i64, min: i64) -> i64 {
        utc(y, m, d, h, min)
    }

    #[test]
    fn a_zone_gives_the_offset_in_force_at_each_instant() {
        assert_eq!(fixtures::PARIS.offset_at_ms(utc(2026, 1, 15, 12, 0)), 60);
        assert_eq!(fixtures::PARIS.offset_at_ms(utc(2026, 7, 15, 12, 0)), 120);
        assert_eq!(
            fixtures::NEW_YORK.offset_at_ms(utc(2026, 1, 15, 12, 0)),
            -300
        );
        assert_eq!(
            fixtures::NEW_YORK.offset_at_ms(utc(2026, 7, 15, 12, 0)),
            -240
        );
        assert_eq!(fixtures::TOKYO.offset_at_ms(utc(2026, 7, 15, 12, 0)), 540);
        // the first entry covers everything before it
        assert_eq!(fixtures::PARIS.offset_at(-5_000_000_000), 60);
    }

    #[test]
    fn a_local_time_in_a_gap_takes_the_offset_before_the_change() {
        // Paris 2026-03-29: 02:00 -> 03:00, so 02:30 does not exist; the offset before is +1
        let gap = local(2026, 3, 29, 2, 30);
        assert_eq!(
            fixtures::PARIS.utc_of_local_ms(gap),
            utc(2026, 3, 29, 1, 30)
        );
        // the offset it is read with, not the one in force at the instant that names
        assert_eq!(fixtures::PARIS.offset_for_local_ms(gap), 60);
        // New York 2026-03-08: 02:00 -> 03:00
        let gap = local(2026, 3, 8, 2, 30);
        assert_eq!(
            fixtures::NEW_YORK.utc_of_local_ms(gap),
            utc(2026, 3, 8, 7, 30)
        );
    }

    #[test]
    fn a_local_time_that_exists_twice_is_the_earlier_instant() {
        // Paris 2026-10-25: 03:00 -> 02:00, so 02:30 is 00:30 UTC (+2) and 01:30 UTC (+1)
        let twice = local(2026, 10, 25, 2, 30);
        assert_eq!(
            fixtures::PARIS.utc_of_local_ms(twice),
            utc(2026, 10, 25, 0, 30)
        );
        // New York 2026-11-01: 02:00 -> 01:00, so 01:30 is 05:30 UTC (-4) and 06:30 UTC (-5)
        let twice = local(2026, 11, 1, 1, 30);
        assert_eq!(
            fixtures::NEW_YORK.utc_of_local_ms(twice),
            utc(2026, 11, 1, 5, 30)
        );
    }

    #[test]
    fn an_ordinary_local_time_round_trips() {
        for zone in [
            fixtures::PARIS,
            fixtures::NEW_YORK,
            fixtures::TOKYO,
            Zone::UTC,
        ] {
            for (m, d) in [(1, 10), (7, 10), (3, 29), (10, 25), (11, 1)] {
                for h in [0, 5, 12, 23] {
                    let at = utc(2026, m, d, h, 7);
                    let local_ms = zone.local_of_utc_ms(at);
                    let back = zone.utc_of_local_ms(local_ms);
                    // the overlap hour reads as the earlier instant: both are the same local time
                    assert_eq!(zone.local_of_utc_ms(back), local_ms);
                    assert!(back <= at);
                }
            }
        }
    }

    #[test]
    fn the_zone_name_is_read_where_the_system_keeps_it() {
        let montreal = Some("America/Montreal".to_string());
        let linux = Some("/usr/share/zoneinfo/America/Montreal");
        assert_eq!(name_from(None, linux, None), montreal);
        for link in [
            "/var/db/timezone/zoneinfo/America/Montreal",
            "../usr/share/zoneinfo/posix/America/Montreal",
        ] {
            assert_eq!(name_from(None, Some(link), None), montreal, "{link}");
        }
        // no link, or one that names no zone: Debian's file
        let file = Some("America/Montreal\n");
        assert_eq!(name_from(None, None, file), montreal);
        assert_eq!(name_from(None, Some("/etc/zone"), file), montreal);
        // `TZ` wins, as it does for the libc, also when it names no zone
        let paris = Some("Europe/Paris".to_string());
        assert_eq!(name_from(Some("Europe/Paris"), linux, None), paris);
        assert_eq!(name_from(Some(":Europe/Paris"), linux, None), paris);
        assert_eq!(name_from(Some(""), linux, None), Some("UTC".to_string()));
        assert_eq!(
            name_from(Some("CET-1CEST,M3.5.0,M10.5.0/3"), linux, None),
            None
        );
        for bad in [
            "",
            "/etc/localtime",
            "a b",
            "../x",
            "A//B",
            "zoneinfo/localtime",
        ] {
            assert_eq!(name_from(None, None, Some(bad)), None, "{bad:?}");
        }
    }

    #[test]
    fn a_zone_without_a_file_is_reported() {
        let zones = tempfile::tempdir().unwrap();
        std::fs::create_dir(zones.path().join("America")).unwrap();
        std::fs::write(zones.path().join("America/Toronto"), b"TZif").unwrap();
        let missing = |tz: &str| missing_zone(tz, zones.path());
        for known in [
            "America/Toronto",
            ":America/Toronto",
            "UTC",
            "",
            "EST5EDT",
            "CET-1CEST,M3.5.0,M10.5.0/3",
        ] {
            assert_eq!(missing(known), None, "{known}");
        }
        for unknown in ["America/Montreal", "America", "Nowhere"] {
            assert_eq!(missing(unknown).as_deref(), Some(unknown));
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_system_zone_is_the_machines_own_offset() {
        // the machine's `TZ` is not fixed, so the zone is checked against what the machine itself
        // answers (`date +%z`), and for the shape a zone must have
        let zone = Zone::system().expect("a unix host has a local time zone");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let offset = zone.offset_at(now);
        assert!((-14 * 60..=14 * 60).contains(&offset), "{offset}");
        assert_eq!(zone, Zone::System(offset));
        if let Ok(out) = std::process::Command::new("date").arg("+%z").output() {
            let text = String::from_utf8_lossy(&out.stdout);
            let text = text.trim();
            if text.len() == 5 {
                let sign = if text.starts_with('-') { -1 } else { 1 };
                let h: i32 = text[1..3].parse().unwrap();
                let m: i32 = text[3..5].parse().unwrap();
                assert_eq!(offset, sign * (h * 60 + m), "date +%z said {text}");
            }
        }
        // a wall clock round-trips through the zone away from any change (a June noon)
        let noon = crate::bases::datetime::days_from_civil(2026, 6, 15)
            * crate::bases::datetime::MS_PER_DAY
            + 12 * 3_600_000;
        assert_eq!(zone.utc_of_local_ms(zone.local_of_utc_ms(noon)), noon);
    }
}
