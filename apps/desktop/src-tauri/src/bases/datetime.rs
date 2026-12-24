//! Calendar and duration arithmetic on top of `std` only.
//!
//! A date is stored as "local-naive" milliseconds since 1970-01-01T00:00:00
//! (i.e. the wall-clock fields of the device's local time interpreted as if they were UTC). A
//! zone-less string is already local. The zone matters at every conversion between an instant and
//! the wall clock: parsing a string that carries an explicit offset (`Z`, `+02:00`), the
//! `X`/`x`/`Z`/`ZZ` format tokens, `number(date)`, a file's times and the printed offset of a value
//! with a time. Each takes the injected [`Zone`], which gives the offset **in force at that
//! instant** (a summer instant read in winter is an hour off with one offset), with the
//! note-timestamps rules for a local time that does not exist or exists twice.

use crate::local_time::Zone;

use std::cmp::Ordering;

pub const MS_PER_SECOND: i64 = 1_000;
pub const MS_PER_MINUTE: i64 = 60_000;
pub const MS_PER_HOUR: i64 = 3_600_000;
pub const MS_PER_DAY: i64 = 86_400_000;
pub const MS_PER_WEEK: i64 = 7 * MS_PER_DAY;
/// Average Gregorian month, used only to compare/convert durations that carry
/// calendar months (never to add them to a date).
pub const MS_PER_MONTH_AVG: i64 = 2_629_800_000;

/// Days since 1970-01-01 for a proleptic Gregorian civil date.
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Inverse of [`days_from_civil`].
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

pub fn is_leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

pub fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ => {
            if is_leap(y) {
                29
            } else {
                28
            }
        }
    }
}

/// Broken-down wall-clock fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Civil {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    pub milli: u32,
}

/// Dates beyond about +-250,000 years are rejected by arithmetic and clamped
/// by the calendar functions, so no intermediate value can overflow `i64`.
pub const MAX_ABS_MS: i64 = 8_000_000_000_000_000;

pub fn civil_from_ms(ms: i64) -> Civil {
    let ms = ms.clamp(-MAX_ABS_MS, MAX_ABS_MS);
    let days = ms.div_euclid(MS_PER_DAY);
    let rem = ms.rem_euclid(MS_PER_DAY);
    let (year, month, day) = civil_from_days(days);
    Civil {
        year,
        month,
        day,
        hour: (rem / MS_PER_HOUR) as u32,
        minute: ((rem % MS_PER_HOUR) / MS_PER_MINUTE) as u32,
        second: ((rem % MS_PER_MINUTE) / MS_PER_SECOND) as u32,
        milli: (rem % MS_PER_SECOND) as u32,
    }
}

pub fn ms_from_civil(c: &Civil) -> i64 {
    days_from_civil(c.year, c.month, c.day) * MS_PER_DAY
        + c.hour as i64 * MS_PER_HOUR
        + c.minute as i64 * MS_PER_MINUTE
        + c.second as i64 * MS_PER_SECOND
        + c.milli as i64
}

/// 0 = Sunday .. 6 = Saturday.
pub fn weekday(ms: i64) -> u32 {
    // 1970-01-01 was a Thursday (4).
    (ms.div_euclid(MS_PER_DAY) + 4).rem_euclid(7) as u32
}

pub fn day_of_year(c: &Civil) -> u32 {
    (days_from_civil(c.year, c.month, c.day) - days_from_civil(c.year, 1, 1)) as u32 + 1
}

/// ISO-8601 week number and week-year.
pub fn iso_week(ms: i64) -> (i64, u32) {
    let c = civil_from_ms(ms);
    let wd = (weekday(ms) + 6) % 7; // Monday = 0
    let doy = day_of_year(&c) as i64;
    let mut week = (doy - 1 - wd as i64 + 10) / 7;
    let mut year = c.year;
    if week < 1 {
        year -= 1;
        let dec31 = days_from_civil(year, 12, 31) * MS_PER_DAY;
        return (year, iso_week(dec31).1);
    }
    if week == 53 {
        // A year has 53 ISO weeks only if Jan 1 is a Thursday, or a leap year
        // starting on Wednesday.
        let jan1_wd = (weekday(days_from_civil(c.year, 1, 1) * MS_PER_DAY) + 6) % 7;
        let has53 = jan1_wd == 3 || (is_leap(c.year) && jan1_wd == 2);
        if !has53 {
            week = 1;
            year += 1;
        }
    }
    (year, week as u32)
}

/// Add calendar months, clamping the day to the end of the target month
/// (Moment semantics: Jan 31 + 1 month = Feb 28/29).
pub fn add_months(ms: i64, months: i64) -> Option<i64> {
    if months == 0 {
        return Some(ms);
    }
    let c = civil_from_ms(ms);
    let idx = (c.year * 12 + (c.month as i64 - 1)).checked_add(months)?;
    let year = idx.div_euclid(12);
    if year.abs() > 250_000 {
        return None;
    }
    let month = idx.rem_euclid(12) as u32 + 1;
    let day = c.day.min(days_in_month(year, month));
    Some(ms_from_civil(&Civil {
        year,
        month,
        day,
        ..c
    }))
}

pub fn start_of_day(ms: i64) -> i64 {
    ms.div_euclid(MS_PER_DAY) * MS_PER_DAY
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

/// Parse `YYYY-MM-DD`, optionally followed by `T` or a space and
/// `HH:mm[:ss[.SSS]]`, optionally followed by `Z` or `±HH[:mm]`.
/// Returns local-naive milliseconds and whether a time part was present.
/// An explicit offset is converted to the local time of `zone` (a bare `i32` is a constant offset in
/// minutes), with the offset in force at that instant.
pub fn parse_date(s: &str, zone: impl Into<Zone>) -> Option<(i64, bool)> {
    place_date(s, zone).map(|p| (p.ms, p.has_time))
}

/// A date string placed on the wall clock of a zone: see [`place_date`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placed {
    /// Local-naive milliseconds.
    pub ms: i64,
    pub has_time: bool,
    /// The exact UTC instant, kept when the string wrote an offset. The wall clock alone cannot
    /// say which of the two instants of the hour a daylight-saving change repeats it names.
    pub utc_ms: Option<i64>,
}

/// [`parse_date`] that also keeps the instant of a string written with an offset.
pub fn place_date(s: &str, zone: impl Into<Zone>) -> Option<Placed> {
    let zone = zone.into();
    let p = parse_date_parts(s)?;
    Some(match p.offset_min {
        // wall-clock at the source offset -> UTC -> wall-clock in the zone, at that instant
        Some(src) => {
            let utc_ms = p.wall_ms - src as i64 * MS_PER_MINUTE;
            Placed {
                ms: zone.local_of_utc_ms(utc_ms),
                has_time: true,
                utc_ms: Some(utc_ms),
            }
        }
        None => Placed {
            ms: p.wall_ms,
            has_time: p.has_time,
            utc_ms: None,
        },
    })
}

/// The offset (minutes east of UTC) a local time is shown with: the exact one when the instant is
/// known (`utc_ms`), else the one [`Zone::offset_for_local_ms`] reads it with.
pub fn offset_of(ms: i64, utc_ms: Option<i64>, zone: Zone) -> i32 {
    match utc_ms {
        Some(u) => ((ms - u) / MS_PER_MINUTE) as i32,
        None => zone.offset_for_local_ms(ms),
    }
}

/// The largest offset a written time may carry (`+14:00`, the farthest zone).
pub const MAX_OFFSET_MIN: i32 = 14 * 60;

/// A date string taken apart: the wall-clock fields as milliseconds (as if UTC), whether a time
/// was written, and the offset it was written with, if any. The one grammar of a Bases date: the
/// note timestamps ([`crate::note_stamp`]) read a stored value through it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DateParts {
    pub wall_ms: i64,
    pub has_time: bool,
    /// Minutes east of UTC written with the time (`Z` is 0); `None` for a zone-less value.
    pub offset_min: Option<i32>,
}

/// See [`parse_date`]; no zone is applied.
pub fn parse_date_parts(s: &str) -> Option<DateParts> {
    let b = s.trim().as_bytes();
    let mut i = 0;
    let year = num(b, &mut i, 4, 4)? as i64;
    expect(b, &mut i, b'-')?;
    let month = num(b, &mut i, 2, 2)?;
    expect(b, &mut i, b'-')?;
    let day = num(b, &mut i, 2, 2)?;
    if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) {
        return None;
    }
    let mut ms = days_from_civil(year, month, day) * MS_PER_DAY;
    if i == b.len() {
        return Some(DateParts {
            wall_ms: ms,
            has_time: false,
            offset_min: None,
        });
    }
    if b[i] != b'T' && b[i] != b' ' && b[i] != b't' {
        return None;
    }
    i += 1;
    let hour = num(b, &mut i, 2, 2)?;
    expect(b, &mut i, b':')?;
    let minute = num(b, &mut i, 2, 2)?;
    let mut second = 0;
    let mut milli = 0;
    if i < b.len() && b[i] == b':' {
        i += 1;
        second = num(b, &mut i, 2, 2)?;
        if i < b.len() && (b[i] == b'.' || b[i] == b',') {
            i += 1;
            let start = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            if i == start {
                return None;
            }
            let frac = &b[start..i.min(start + 3)];
            let mut v = 0u32;
            for d in frac {
                v = v * 10 + (d - b'0') as u32;
            }
            for _ in frac.len()..3 {
                v *= 10;
            }
            milli = v;
        }
    }
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    ms += hour as i64 * MS_PER_HOUR
        + minute as i64 * MS_PER_MINUTE
        + second as i64 * MS_PER_SECOND
        + milli as i64;
    let mut offset_min = None;
    // One optional space before the zone (git's `--date=iso`, moment's `YYYY-MM-DD HH:mm Z`).
    if i + 1 < b.len() && b[i] == b' ' && matches!(b[i + 1], b'Z' | b'z' | b'+' | b'-') {
        i += 1;
    }
    if i < b.len() {
        let src_offset = match b[i] {
            b'Z' | b'z' => {
                i += 1;
                0
            }
            sign @ (b'+' | b'-') => {
                i += 1;
                let h = num(b, &mut i, 2, 2)? as i32;
                let colon = i < b.len() && b[i] == b':';
                if colon {
                    i += 1;
                }
                let m = if colon || i < b.len() {
                    num(b, &mut i, 2, 2)? as i32
                } else {
                    0
                };
                let total = h * 60 + m;
                if m > 59 || total > MAX_OFFSET_MIN {
                    return None;
                }
                if sign == b'-' {
                    -total
                } else {
                    total
                }
            }
            _ => return None,
        };
        if i != b.len() {
            return None;
        }
        offset_min = Some(src_offset);
    }
    Some(DateParts {
        wall_ms: ms,
        has_time: true,
        offset_min,
    })
}

fn num(b: &[u8], i: &mut usize, min: usize, max: usize) -> Option<u32> {
    let start = *i;
    let mut v: u32 = 0;
    while *i < b.len() && *i - start < max && b[*i].is_ascii_digit() {
        v = v * 10 + (b[*i] - b'0') as u32;
        *i += 1;
    }
    if *i - start < min {
        None
    } else {
        Some(v)
    }
}

fn expect(b: &[u8], i: &mut usize, c: u8) -> Option<()> {
    if *i < b.len() && b[*i] == c {
        *i += 1;
        Some(())
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Durations
// ---------------------------------------------------------------------------

/// A duration. Calendar units (years, months) are kept apart from the fixed
/// part so that `date + "1M"` adds a calendar month.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DurationValue {
    pub months: i64,
    pub millis: i64,
}

impl DurationValue {
    pub const ZERO: DurationValue = DurationValue {
        months: 0,
        millis: 0,
    };

    pub fn from_millis(millis: i64) -> Self {
        DurationValue { months: 0, millis }
    }

    /// Approximate total length in milliseconds (months at their average).
    pub fn total_millis(&self) -> f64 {
        self.months as f64 * MS_PER_MONTH_AVG as f64 + self.millis as f64
    }

    pub fn neg(&self) -> Self {
        DurationValue {
            months: self.months.saturating_neg(),
            millis: self.millis.saturating_neg(),
        }
    }

    pub fn add(&self, o: &Self) -> Self {
        DurationValue {
            months: self.months.saturating_add(o.months),
            millis: self.millis.saturating_add(o.millis),
        }
    }

    pub fn scale(&self, k: f64) -> Self {
        DurationValue {
            months: (self.months as f64 * k).round() as i64,
            millis: (self.millis as f64 * k).round() as i64,
        }
    }

    pub fn cmp_total(&self, o: &Self) -> Ordering {
        self.total_millis()
            .partial_cmp(&o.total_millis())
            .unwrap_or(Ordering::Equal)
    }

    /// Apply to a local-naive timestamp; `None` when the result is out of range.
    pub fn add_to(&self, ms: i64) -> Option<i64> {
        let r = add_months(ms, self.months)?.checked_add(self.millis)?;
        (r.abs() <= MAX_ABS_MS).then_some(r)
    }
}

/// Parse `"1d"`, `"2 weeks"`, `"1h 30m"`, `"-3 days"`, `"1.5h"`.
///
/// Units: `y`/`year(s)`, `M`/`month(s)`, `w`/`week(s)`, `d`/`day(s)`,
/// `h`/`hr(s)`/`hour(s)`, `m`/`min(s)`/`minute(s)`, `s`/`sec(s)`/`second(s)`.
/// The one-letter forms are case-sensitive (`M` months, `m` minutes); long
/// names are not.
pub fn parse_duration(s: &str) -> Option<DurationValue> {
    let b: Vec<char> = s.trim().chars().collect();
    if b.is_empty() {
        return None;
    }
    let mut i = 0;
    let mut total = DurationValue::ZERO;
    let mut any = false;
    while i < b.len() {
        while i < b.len() && (b[i].is_whitespace() || b[i] == ',') {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        let mut sign = 1.0;
        if b[i] == '-' || b[i] == '+' {
            if b[i] == '-' {
                sign = -1.0;
            }
            i += 1;
        }
        let start = i;
        while i < b.len() && (b[i].is_ascii_digit() || b[i] == '.') {
            i += 1;
        }
        if start == i {
            return None;
        }
        let n: f64 = b[start..i].iter().collect::<String>().parse().ok()?;
        while i < b.len() && b[i].is_whitespace() {
            i += 1;
        }
        let ustart = i;
        while i < b.len() && b[i].is_alphabetic() {
            i += 1;
        }
        let unit: String = b[ustart..i].iter().collect();
        let n = n * sign;
        let d = match unit.as_str() {
            "y" => DurationValue {
                months: (n * 12.0).round() as i64,
                millis: 0,
            },
            "M" => DurationValue {
                months: n.round() as i64,
                millis: 0,
            },
            "m" => DurationValue::from_millis((n * MS_PER_MINUTE as f64).round() as i64),
            _ => {
                let u = unit.to_ascii_lowercase();
                match u.as_str() {
                    "year" | "years" => DurationValue {
                        months: (n * 12.0).round() as i64,
                        millis: 0,
                    },
                    "month" | "months" => DurationValue {
                        months: n.round() as i64,
                        millis: 0,
                    },
                    "w" | "week" | "weeks" => {
                        DurationValue::from_millis((n * MS_PER_WEEK as f64).round() as i64)
                    }
                    "d" | "day" | "days" => {
                        DurationValue::from_millis((n * MS_PER_DAY as f64).round() as i64)
                    }
                    "h" | "hr" | "hrs" | "hour" | "hours" => {
                        DurationValue::from_millis((n * MS_PER_HOUR as f64).round() as i64)
                    }
                    "min" | "mins" | "minute" | "minutes" => {
                        DurationValue::from_millis((n * MS_PER_MINUTE as f64).round() as i64)
                    }
                    "s" | "sec" | "secs" | "second" | "seconds" => {
                        DurationValue::from_millis((n * MS_PER_SECOND as f64).round() as i64)
                    }
                    _ => return None,
                }
            }
        };
        total = total.add(&d);
        any = true;
    }
    any.then_some(total)
}

/// Compact display such as `1d 2h`, `3M`, `0s`.
pub fn format_duration(d: &DurationValue) -> String {
    let mut parts: Vec<String> = Vec::new();
    let sign = if d.months < 0 || (d.months == 0 && d.millis < 0) {
        "-"
    } else {
        ""
    };
    let months = d.months.unsigned_abs();
    let mut ms = d.millis.unsigned_abs();
    if months >= 12 {
        parts.push(format!("{}y", months / 12));
    }
    if !months.is_multiple_of(12) {
        parts.push(format!("{}M", months % 12));
    }
    for (unit, size) in [
        ("d", MS_PER_DAY as u64),
        ("h", MS_PER_HOUR as u64),
        ("m", MS_PER_MINUTE as u64),
        ("s", MS_PER_SECOND as u64),
    ] {
        if ms >= size {
            parts.push(format!("{}{}", ms / size, unit));
            ms %= size;
        }
    }
    if ms > 0 {
        parts.push(format!("{ms}ms"));
    }
    if parts.is_empty() {
        return "0s".to_string();
    }
    format!("{sign}{}", parts.join(" "))
}

// ---------------------------------------------------------------------------
// Formatting
// ---------------------------------------------------------------------------

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const WEEKDAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

fn ordinal(n: u32) -> String {
    let suffix = match (n % 100, n % 10) {
        (11..=13, _) => "th",
        (_, 1) => "st",
        (_, 2) => "nd",
        (_, 3) => "rd",
        _ => "th",
    };
    format!("{n}{suffix}")
}

/// Tokens in match-priority order (longest first within a family).
const TOKENS: &[&str] = &[
    "YYYY", "YY", "MMMM", "MMM", "MM", "Mo", "M", "DDDD", "DDD", "Do", "DD", "D", "dddd", "ddd",
    "dd", "d", "E", "Qo", "Q", "WW", "Wo", "W", "GGGG", "HH", "H", "hh", "h", "kk", "k", "mm", "m",
    "ss", "s", "SSS", "SS", "S", "A", "a", "ZZ", "Z", "X", "x",
];

/// A pattern taken apart: the tokens of [`TOKENS`] and the literal text between them (`[...]`
/// text, a `\`-escaped character, any other character).
#[derive(Debug, Clone, PartialEq, Eq)]
enum PatternItem {
    Token(&'static str),
    Literal(String),
}

fn parse_pattern(fmt: &str) -> Vec<PatternItem> {
    let chars: Vec<char> = fmt.chars().collect();
    let mut items = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '[' {
            if let Some(end) = chars[i + 1..].iter().position(|&ch| ch == ']') {
                items.push(PatternItem::Literal(
                    chars[i + 1..i + 1 + end].iter().collect(),
                ));
                i += end + 2;
                continue;
            }
        }
        if chars[i] == '\\' && i + 1 < chars.len() {
            items.push(PatternItem::Literal(chars[i + 1].to_string()));
            i += 2;
            continue;
        }
        let rest: String = chars[i..chars.len().min(i + 4)].iter().collect();
        match TOKENS.iter().find(|t| rest.starts_with(**t)) {
            Some(t) => {
                items.push(PatternItem::Token(t));
                i += t.chars().count();
            }
            None => {
                items.push(PatternItem::Literal(chars[i].to_string()));
                i += 1;
            }
        }
    }
    items
}

/// The tokens that say something about a time of day, a zone or an instant: a value with no time
/// (a date alone) has none of these ([`date_only_items`]).
#[cfg(test)]
const TIME_TOKENS: &[&str] = &[
    "H", "HH", "h", "hh", "k", "kk", "m", "mm", "s", "ss", "S", "SS", "SSS", "A", "a", "Z", "ZZ",
    "X", "x",
];

#[cfg(test)]
fn is_time_token(item: &PatternItem) -> bool {
    matches!(item, PatternItem::Token(t) if TIME_TOKENS.contains(t))
}

#[cfg(test)]
fn is_date_token(item: &PatternItem) -> bool {
    matches!(item, PatternItem::Token(t) if !TIME_TOKENS.contains(t))
}

/// The pattern of a value with no time: its time part removed (`SPECs/document-date-display-spec.md`
/// "Custom pattern, date alone"; the TypeScript twin is `dateOnlyItems`). The date tokens split the
/// pattern into runs of literal text and time tokens; a run holding a time token is the time part:
/// at the start or the end of the pattern it goes whole (its literal text with it), between two
/// date tokens it keeps the literal text before its first time token, once, as the separator.
/// Runs with no time token stay. `None` when no date token is left to show.
#[cfg(test)]
fn date_only_items(items: &[PatternItem]) -> Option<Vec<PatternItem>> {
    if !items.iter().any(is_date_token) {
        return None;
    }
    let mut out = Vec::new();
    let mut run: Vec<PatternItem> = Vec::new();
    let mut seen_date = false;
    // `separator`: the run sits between two date tokens
    fn flush(run: &mut Vec<PatternItem>, out: &mut Vec<PatternItem>, separator: bool) {
        match run.iter().position(is_time_token) {
            None => out.append(run),
            Some(first_time) if separator => out.extend(run.drain(..first_time)),
            Some(_) => {}
        }
        run.clear();
    }
    for item in items {
        if is_date_token(item) {
            flush(&mut run, &mut out, seen_date);
            out.push(item.clone());
            seen_date = true;
        } else {
            run.push(item.clone());
        }
    }
    flush(&mut run, &mut out, false);
    Some(out)
}

/// Moment-style `format()`. Text inside `[...]` is literal; characters that
/// are not tokens pass through. The offset in force at the date in `zone` feeds `Z`, `ZZ`, `X`, `x`.
pub fn format_date(ms: i64, fmt: &str, zone: impl Into<Zone>) -> String {
    format_date_at(ms, None, fmt, zone)
}

/// [`format_date`] of a date whose exact instant may be known (see [`Placed::utc_ms`]).
pub fn format_date_at(ms: i64, utc_ms: Option<i64>, fmt: &str, zone: impl Into<Zone>) -> String {
    render_items(ms, utc_ms, &parse_pattern(fmt), zone.into())
}

/// A date as the display format setting's custom pattern shows it: [`format_date_at`], except that
/// a date alone (`has_time` false) never prints a time it does not have, its pattern's time part
/// removed ([`date_only_items`]; no date token left, the ISO date). The twin of the web's
/// `formatStoredDate`, pinned by `shared/date-format-vectors.json`. No Rust surface shows the
/// setting's pattern today, so this is the pinned twin only (tests); the first one that does calls
/// it. An explicit `format()` in a Bases formula keeps [`format_date_at`]: what it asks for is what
/// it prints.
#[cfg(test)]
pub fn format_date_shown(
    ms: i64,
    utc_ms: Option<i64>,
    has_time: bool,
    fmt: &str,
    zone: impl Into<Zone>,
) -> String {
    let items = parse_pattern(fmt);
    if has_time {
        return render_items(ms, utc_ms, &items, zone.into());
    }
    match date_only_items(&items) {
        Some(items) => render_items(ms, utc_ms, &items, zone.into()),
        None => iso_string(ms, false),
    }
}

fn render_items(ms: i64, utc_ms: Option<i64>, items: &[PatternItem], zone: Zone) -> String {
    let offset_min = offset_of(ms, utc_ms, zone);
    let ms = ms.clamp(-MAX_ABS_MS, MAX_ABS_MS);
    let c = civil_from_ms(ms);
    items
        .iter()
        .map(|item| match item {
            PatternItem::Token(t) => render_token(t, &c, ms, offset_min),
            PatternItem::Literal(text) => text.clone(),
        })
        .collect()
}

fn render_token(t: &str, c: &Civil, ms: i64, offset_min: i32) -> String {
    let wd = weekday(ms) as usize;
    let h12 = if c.hour.is_multiple_of(12) {
        12
    } else {
        c.hour % 12
    };
    match t {
        "YYYY" => format!("{:04}", c.year),
        "YY" => format!("{:02}", c.year.rem_euclid(100)),
        "MMMM" => MONTHS[c.month as usize - 1].to_string(),
        "MMM" => MONTHS[c.month as usize - 1][..3].to_string(),
        "MM" => format!("{:02}", c.month),
        "Mo" => ordinal(c.month),
        "M" => c.month.to_string(),
        "DDDD" => format!("{:03}", day_of_year(c)),
        "DDD" => day_of_year(c).to_string(),
        "Do" => ordinal(c.day),
        "DD" => format!("{:02}", c.day),
        "D" => c.day.to_string(),
        "dddd" => WEEKDAYS[wd].to_string(),
        "ddd" => WEEKDAYS[wd][..3].to_string(),
        "dd" => WEEKDAYS[wd][..2].to_string(),
        "d" => wd.to_string(),
        "E" => (if wd == 0 { 7 } else { wd }).to_string(),
        "Qo" => ordinal((c.month - 1) / 3 + 1),
        "Q" => ((c.month - 1) / 3 + 1).to_string(),
        "WW" => format!("{:02}", iso_week(ms).1),
        "Wo" => ordinal(iso_week(ms).1),
        "W" => iso_week(ms).1.to_string(),
        "GGGG" => format!("{:04}", iso_week(ms).0),
        "HH" => format!("{:02}", c.hour),
        "H" => c.hour.to_string(),
        "hh" => format!("{:02}", h12),
        "h" => h12.to_string(),
        "kk" => format!("{:02}", if c.hour == 0 { 24 } else { c.hour }),
        "k" => (if c.hour == 0 { 24 } else { c.hour }).to_string(),
        "mm" => format!("{:02}", c.minute),
        "m" => c.minute.to_string(),
        "ss" => format!("{:02}", c.second),
        "s" => c.second.to_string(),
        "SSS" => format!("{:03}", c.milli),
        "SS" => format!("{:02}", c.milli / 10),
        "S" => (c.milli / 100).to_string(),
        "A" => (if c.hour < 12 { "AM" } else { "PM" }).to_string(),
        "a" => (if c.hour < 12 { "am" } else { "pm" }).to_string(),
        "Z" | "ZZ" => {
            let sign = if offset_min < 0 { '-' } else { '+' };
            let a = offset_min.abs();
            if t == "Z" {
                format!("{sign}{:02}:{:02}", a / 60, a % 60)
            } else {
                format!("{sign}{:02}{:02}", a / 60, a % 60)
            }
        }
        "X" => (ms.div_euclid(1000) - offset_min as i64 * 60).to_string(),
        "x" => (ms - offset_min as i64 * MS_PER_MINUTE).to_string(),
        _ => t.to_string(),
    }
}

/// ISO form without zone: `YYYY-MM-DD` or `YYYY-MM-DDTHH:mm:ss[.SSS]`.
pub fn iso_string(ms: i64, has_time: bool) -> String {
    let c = civil_from_ms(ms);
    if !has_time {
        return format!("{:04}-{:02}-{:02}", c.year, c.month, c.day);
    }
    let mut s = format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        c.year, c.month, c.day, c.hour, c.minute, c.second
    );
    if c.milli != 0 {
        s.push_str(&format!(".{:03}", c.milli));
    }
    s
}

/// The form a value is printed in: [`iso_string`], and with a time the offset in force at that
/// local time in `zone` (`2026-12-18T14:42:07-05:00`). A date without a time has no offset.
pub fn iso_string_in(ms: i64, has_time: bool, zone: impl Into<Zone>) -> String {
    iso_string_at(ms, None, has_time, zone)
}

/// [`iso_string_in`] of a date whose exact instant may be known (see [`Placed::utc_ms`]).
pub fn iso_string_at(
    ms: i64,
    utc_ms: Option<i64>,
    has_time: bool,
    zone: impl Into<Zone>,
) -> String {
    let mut s = iso_string(ms, has_time);
    if has_time {
        let off = offset_of(ms, utc_ms, zone.into());
        let a = off.abs();
        s.push_str(&format!(
            "{}{:02}:{:02}",
            if off < 0 { '-' } else { '+' },
            a / 60,
            a % 60
        ));
    }
    s
}

/// Moment's `fromNow()` wording with its rounding thresholds.
pub fn relative(date_ms: i64, now_ms: i64) -> String {
    let diff = date_ms.saturating_sub(now_ms);
    let future = diff > 0;
    let secs = diff.unsigned_abs() as f64 / 1000.0;
    let mins = secs / 60.0;
    let hours = mins / 60.0;
    let days = hours / 24.0;
    let phrase = if secs < 45.0 {
        "a few seconds".to_string()
    } else if secs < 90.0 {
        "a minute".to_string()
    } else if mins < 45.0 {
        format!("{} minutes", mins.round() as i64)
    } else if mins < 90.0 {
        "an hour".to_string()
    } else if hours < 22.0 {
        format!("{} hours", hours.round() as i64)
    } else if hours < 36.0 {
        "a day".to_string()
    } else if days < 26.0 {
        format!("{} days", days.round() as i64)
    } else if days < 45.0 {
        "a month".to_string()
    } else if days < 320.0 {
        format!("{} months", (days / 30.4375).round() as i64)
    } else if days < 548.0 {
        "a year".to_string()
    } else {
        format!("{} years", (days / 365.25).round() as i64)
    };
    if future {
        format!("in {phrase}")
    } else {
        format!("{phrase} ago")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_round_trip() {
        for days in (-800_000..800_000).step_by(997) {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m, d), days);
        }
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(civil_from_days(19_723), (2024, 1, 1));
    }

    #[test]
    fn weekday_known() {
        let ms = days_from_civil(2024, 1, 5) * MS_PER_DAY; // a Friday
        assert_eq!(weekday(ms), 5);
        assert_eq!(weekday(0), 4);
    }

    #[test]
    fn parse_forms() {
        let (ms, t) = parse_date("2024-01-05", 0).unwrap();
        assert!(!t);
        assert_eq!(iso_string(ms, false), "2024-01-05");
        let (ms, t) = parse_date("2024-01-05T14:30:15.250", 0).unwrap();
        assert!(t);
        assert_eq!(iso_string(ms, true), "2024-01-05T14:30:15.250");
        let (ms, _) = parse_date("2024-01-05 09:00", 0).unwrap();
        assert_eq!(format_date(ms, "HH:mm", 0), "09:00");
        // explicit offset converted to the local offset (+60)
        let (ms, _) = parse_date("2024-01-05T12:00:00Z", 60).unwrap();
        assert_eq!(format_date(ms, "HH:mm", 60), "13:00");
        let (ms, _) = parse_date("2024-01-05T12:00:00+02:00", 0).unwrap();
        assert_eq!(format_date(ms, "HH:mm", 0), "10:00");
        assert!(parse_date("2024-02-30", 0).is_none());
        assert!(parse_date("2024-13-01", 0).is_none());
        assert!(parse_date("hello", 0).is_none());
        assert!(parse_date("2024-01-05T25:00", 0).is_none());
        assert!(parse_date("2024-01-05x", 0).is_none());
    }

    /// When two dates are equal, as `shared/date-equality-vectors.json` pins it (the plugin
    /// shim's `DateValue.equals` reads the same).
    #[test]
    fn date_equality_matches_the_shared_vectors() {
        let doc: serde_json::Value =
            serde_json::from_str(include_str!("../../../shared/date-equality-vectors.json"))
                .unwrap();
        let read = |v: &serde_json::Value, zone: Zone| {
            let stored = v.as_str().unwrap();
            let p = place_date(stored, zone).unwrap();
            let date = crate::bases::value::DateValue {
                ms: p.ms,
                has_time: p.has_time,
                utc_ms: p.utc_ms,
            };
            // the form a query sends it in, which the plugin shim reads
            let mut sent = crate::bases::value::Value::Date(date).to_json_in(zone);
            sent.as_object_mut().unwrap().remove("type");
            assert_eq!(sent, doc["wire"][stored], "{stored}");
            date
        };
        let mut wrong = Vec::new();
        for v in doc["vectors"].as_array().unwrap() {
            // a fixed-offset zone would map wall clock and instant one to one
            let zone = match v["zone"].as_str() {
                Some("PARIS") => crate::local_time::fixtures::PARIS,
                Some("NEW_YORK") => crate::local_time::fixtures::NEW_YORK,
                other => panic!("unknown zone {other:?} in {v}"),
            };
            let (a, b) = (read(&v["a"], zone), read(&v["b"], zone));
            let equal = v["equal"].as_bool().unwrap();
            if a.same_as(&b) != equal || b.same_as(&a) != equal {
                wrong.push(v.to_string());
            }
        }
        assert_eq!(wrong, Vec::<String>::new());
    }

    /// The one grammar, as `shared/date-vectors.json` pins it (the TypeScript side reads the same).
    #[test]
    fn the_shared_date_vectors() {
        let file: serde_json::Value =
            serde_json::from_str(include_str!("../../../shared/date-vectors.json")).unwrap();
        let vectors = file["vectors"].as_array().unwrap();
        assert!(vectors.len() > 40);
        for v in vectors {
            let input = v["input"].as_str().unwrap();
            let got = parse_date_parts(input);
            if !v["valid"].as_bool().unwrap() {
                assert_eq!(got, None, "{input:?} is not a date");
                continue;
            }
            let n = |k: &str| v[k].as_i64().unwrap_or(0);
            let has_time = v["hasTime"].as_bool().unwrap();
            let wall = days_from_civil(n("year"), n("month") as u32, n("day") as u32) * MS_PER_DAY
                + n("hour") * MS_PER_HOUR
                + n("minute") * MS_PER_MINUTE
                + n("second") * MS_PER_SECOND
                + n("millis");
            let want = DateParts {
                wall_ms: wall,
                has_time,
                offset_min: v["offsetMinutes"].as_i64().map(|m| m as i32),
            };
            assert_eq!(got, Some(want), "{input:?}");
        }
    }

    /// The one display token grammar, as `shared/date-format-vectors.json` pins it (the
    /// TypeScript side reads the same vectors).
    #[test]
    fn the_shared_date_format_vectors() {
        use crate::local_time::fixtures::PARIS;
        let file: serde_json::Value =
            serde_json::from_str(include_str!("../../../shared/date-format-vectors.json")).unwrap();
        let vectors = file["vectors"].as_array().unwrap();
        assert!(vectors.len() > 20);
        for v in vectors {
            let input = v["input"].as_str().unwrap();
            let format = v["format"].as_str().unwrap();
            let want = v["output"].as_str().unwrap();
            let zone = match v["zone"].as_str() {
                None | Some("UTC") => Zone::Fixed(0),
                Some("Europe/Paris") => PARIS,
                Some(other) => panic!("unknown vector zone {other}"),
            };
            let parts =
                parse_date_parts(input).unwrap_or_else(|| panic!("{input:?} is not a date"));
            let got = format_date_shown(parts.wall_ms, None, parts.has_time, format, zone);
            assert_eq!(got, want, "{input:?} with {format:?}");
        }
    }

    /// The display form drops the time part of a date alone; a Bases formula's `format()` is an
    /// explicit request and prints what it asks for (a date alone is its midnight there).
    #[test]
    fn a_date_alone_loses_its_time_part_in_the_display_but_not_in_a_formula() {
        let day = parse_date_parts("2020-09-15").unwrap();
        let shown = |fmt: &str| format_date_shown(day.wall_ms, None, false, fmt, 0);
        assert_eq!(shown("DD/MM/YYYY HH:mm"), "15/09/2020");
        assert_eq!(shown("HH:mm - DD/MM"), "15/09");
        assert_eq!(shown("DD HH:mm YYYY"), "15 2020");
        assert_eq!(shown("DD [HH] MM"), "15 HH 09");
        assert_eq!(shown("HH:mm"), "2020-09-15");
        assert_eq!(
            format_date(day.wall_ms, "DD/MM/YYYY HH:mm", 0),
            "15/09/2020 00:00"
        );
        // with a time, the display form is the plain one
        let at = parse_date_parts("2020-09-15T08:05:09").unwrap();
        assert_eq!(
            format_date_shown(at.wall_ms, None, true, "DD/MM/YYYY HH:mm", 0),
            "15/09/2020 08:05"
        );
    }

    #[test]
    fn a_written_offset_is_range_checked() {
        for ok in ["+14:00", "-12:00", "+05:30", "+0000"] {
            assert!(
                parse_date(&format!("2026-12-18T10:00:00{ok}"), 0).is_some(),
                "{ok}"
            );
        }
        for bad in ["+14:30", "+15:00", "+99:99", "+05:60", "+05:", "+5:30"] {
            assert!(
                parse_date(&format!("2026-12-18T10:00:00{bad}"), 0).is_none(),
                "{bad}"
            );
        }
    }

    #[test]
    fn months_clamp() {
        let (jan31, _) = parse_date("2024-01-31", 0).unwrap();
        assert_eq!(
            iso_string(add_months(jan31, 1).unwrap(), false),
            "2024-02-29"
        );
        assert_eq!(
            iso_string(add_months(jan31, -2).unwrap(), false),
            "2023-11-30"
        );
        assert_eq!(
            iso_string(add_months(jan31, 12).unwrap(), false),
            "2025-01-31"
        );
        assert_eq!(add_months(jan31, i64::MAX), None);
        assert_eq!(add_months(jan31, 12 * 300_000), None);
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("1d").unwrap().millis, MS_PER_DAY);
        assert_eq!(parse_duration("2 weeks").unwrap().millis, 2 * MS_PER_WEEK);
        assert_eq!(parse_duration("1M").unwrap().months, 1);
        assert_eq!(parse_duration("1m").unwrap().millis, MS_PER_MINUTE);
        assert_eq!(parse_duration("1y").unwrap().months, 12);
        assert_eq!(
            parse_duration("1h 30m").unwrap().millis,
            MS_PER_HOUR + 30 * MS_PER_MINUTE
        );
        assert_eq!(parse_duration("-3 days").unwrap().millis, -3 * MS_PER_DAY);
        assert_eq!(parse_duration("1.5h").unwrap().millis, 90 * MS_PER_MINUTE);
        assert!(parse_duration("").is_none());
        assert!(parse_duration("soon").is_none());
        assert!(parse_duration("3 parsecs").is_none());
        assert_eq!(format_duration(&parse_duration("1d 2h").unwrap()), "1d 2h");
        assert_eq!(format_duration(&DurationValue::ZERO), "0s");
    }

    #[test]
    fn format_tokens() {
        let (ms, _) = parse_date("2024-01-05T14:07:09.042", 0).unwrap();
        assert_eq!(format_date(ms, "YYYY-MM-DD", 0), "2024-01-05");
        assert_eq!(format_date(ms, "ddd, MMM D", 0), "Fri, Jan 5");
        assert_eq!(
            format_date(ms, "dddd Do MMMM YY", 0),
            "Friday 5th January 24"
        );
        assert_eq!(format_date(ms, "h:mm A", 0), "2:07 PM");
        assert_eq!(format_date(ms, "HH:mm:ss.SSS", 0), "14:07:09.042");
        assert_eq!(format_date(ms, "[Week] W, Q", 0), "Week 1, 1");
        assert_eq!(format_date(ms, "DDDD", 0), "005");
        assert_eq!(format_date(ms, "Z ZZ", 120), "+02:00 +0200");
        assert_eq!(format_date(ms, "YYYY年", 0), "2024年");
    }

    #[test]
    fn iso_weeks() {
        let w = |s: &str| iso_week(parse_date(s, 0).unwrap().0);
        assert_eq!(w("2024-01-01"), (2024, 1));
        assert_eq!(w("2021-01-03"), (2020, 53));
        assert_eq!(w("2020-12-31"), (2020, 53));
        assert_eq!(w("2019-12-30"), (2020, 1));
        assert_eq!(w("2024-12-30"), (2025, 1));
    }

    #[test]
    fn relative_phrases() {
        let now = 1_000_000_000_000;
        assert_eq!(relative(now - 10_000, now), "a few seconds ago");
        assert_eq!(relative(now + 2 * MS_PER_DAY, now), "in 2 days");
        assert_eq!(relative(now - 3 * MS_PER_HOUR, now), "3 hours ago");
        assert_eq!(relative(now - 400 * MS_PER_DAY, now), "a year ago");
        assert_eq!(relative(now - 1000 * MS_PER_DAY, now), "3 years ago");
    }

    // ---- the zone: the offset in force at each instant -----------------------------------------

    use crate::local_time::fixtures::{NEW_YORK, PARIS};

    #[test]
    fn a_string_with_an_offset_is_placed_on_the_wall_clock_with_the_offset_in_force_then() {
        // a summer instant and a winter one, in one zone, each with its own offset
        let (summer, _) = parse_date("2026-07-01T10:00:00Z", PARIS).unwrap();
        let (winter, _) = parse_date("2026-01-15T10:00:00Z", PARIS).unwrap();
        assert_eq!(iso_string(summer, true), "2026-07-01T12:00:00");
        assert_eq!(iso_string(winter, true), "2026-01-15T11:00:00");
        let (west, _) = parse_date("2026-07-01T10:00:00+02:00", NEW_YORK).unwrap();
        assert_eq!(iso_string(west, true), "2026-07-01T04:00:00");
        // the change itself: 01:00 UTC on 2026-03-29 is 03:00 local in Paris
        let (at, _) = parse_date("2026-03-29T01:00:00Z", PARIS).unwrap();
        let (before, _) = parse_date("2026-03-29T00:59:59Z", PARIS).unwrap();
        assert_eq!(iso_string(at, true), "2026-03-29T03:00:00");
        assert_eq!(iso_string(before, true), "2026-03-29T01:59:59");
        // a constant offset still works as before
        assert_eq!(
            parse_date("2026-07-01T10:00:00Z", 120),
            parse_date("2026-07-01T10:00:00Z", Zone::Fixed(120))
        );
    }

    #[test]
    fn a_zone_less_string_is_already_local_and_a_date_stays_a_date() {
        let (ms, has_time) = parse_date("2026-07-01T09:30:00", PARIS).unwrap();
        assert!(has_time);
        assert_eq!(iso_string(ms, true), "2026-07-01T09:30:00");
        let (ms, has_time) = parse_date("2026-07-01", NEW_YORK).unwrap();
        assert!(!has_time);
        assert_eq!(iso_string_in(ms, false, NEW_YORK), "2026-07-01");
    }

    #[test]
    fn a_value_with_a_time_prints_with_the_offset_in_force_at_its_local_time() {
        let local = |s: &str| parse_date(s, 0).unwrap().0;
        assert_eq!(
            iso_string_in(local("2026-12-18T14:42:07"), true, NEW_YORK),
            "2026-12-18T14:42:07-05:00"
        );
        assert_eq!(
            iso_string_in(local("2026-07-01T14:42:07"), true, NEW_YORK),
            "2026-07-01T14:42:07-04:00"
        );
        assert_eq!(
            iso_string_in(local("2026-07-01T14:42:07.250"), true, PARIS),
            "2026-07-01T14:42:07.250+02:00"
        );
        // an offset with minutes
        assert_eq!(
            iso_string_in(local("2026-12-18T14:42:07"), true, 330),
            "2026-12-18T14:42:07+05:30"
        );
        // a date without a time has no offset
        assert_eq!(
            iso_string_in(local("2026-12-18"), false, NEW_YORK),
            "2026-12-18"
        );
        // a gap reads with the offset before the change, an overlap with the earlier instant
        assert_eq!(
            iso_string_in(local("2026-03-29T02:30:00"), true, PARIS),
            "2026-03-29T02:30:00+01:00"
        );
        assert_eq!(
            iso_string_in(local("2026-10-25T02:30:00"), true, PARIS),
            "2026-10-25T02:30:00+02:00"
        );
    }

    #[test]
    fn the_format_tokens_for_the_offset_and_the_epoch_follow_the_instant() {
        let local = |s: &str| parse_date(s, 0).unwrap().0;
        let summer = local("2026-07-01T12:00:00");
        let winter = local("2026-01-15T12:00:00");
        assert_eq!(format_date(summer, "Z ZZ", PARIS), "+02:00 +0200");
        assert_eq!(format_date(winter, "Z ZZ", PARIS), "+01:00 +0100");
        // X is the epoch in seconds: 12:00 at +02:00 is 10:00 UTC
        assert_eq!(
            format_date(summer, "X", PARIS),
            (local("2026-07-01T10:00:00") / 1000).to_string()
        );
        assert_eq!(
            format_date(winter, "x", PARIS),
            local("2026-01-15T11:00:00").to_string()
        );
    }
}
