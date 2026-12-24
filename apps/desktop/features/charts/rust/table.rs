//! The one table model every source of a chart resolves to (`SPECs/charts-spec.md` "Sources"):
//! named columns, each with a type, and rows of values. A source hands over a [`RawTable`] (its
//! cells as it read them: typed by the Bases engine, or text from a note's table) and
//! [`type_table`] is the one pass that names, types and converts them, so the rules (inference,
//! the `columns:` overrides, the number grammar, the warnings) are the same for every source.
//! Tauri-free.

use crate::bases::datetime;
use crate::bases::value::{cmp_str, format_number, DateValue, Value};
use crate::local_time::Zone;
use serde_json::{json, Value as Json};

/// A word of the file and its enum: `parse`, `name` and the word on the wire from one table, `words`
/// for the messages.
macro_rules! words {
    ($(#[$m:meta])* $name:ident { $($variant:ident $word:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, specta::Type)]
        pub enum $name { $(#[serde(rename = $word)] $variant),+ }

        impl $name {
            pub const ALL: &'static [($name, &'static str)] = &[$(($name::$variant, $word)),+];

            pub fn parse(word: &str) -> Option<$name> {
                Self::ALL.iter().find(|(_, w)| *w == word).map(|(v, _)| *v)
            }

            #[allow(dead_code)] // no message names an axis
            pub fn name(self) -> &'static str {
                Self::ALL.iter().find(|(v, _)| *v == self).map(|(_, w)| *w).unwrap_or_default()
            }

            /// `a, b, c`: what a message offers.
            pub fn words() -> String {
                Self::ALL.iter().map(|(_, w)| *w).collect::<Vec<_>>().join(", ")
            }
        }
    };
}
pub(crate) use words;

words!(
    /// The type of a column.
    ColumnType { Number "number", Date "date", Text "text", Boolean "boolean" }
);

/// One value of a cell.
#[derive(Debug, Clone, PartialEq)]
pub enum Datum {
    Number(f64),
    /// Local wall-clock milliseconds (the Bases engine's model), whether it has a time, and
    /// whether it is the later of the two instants an hour repeated by a clock change has (only a
    /// value written with an offset can say so).
    Date {
        ms: i64,
        has_time: bool,
        later: bool,
    },
    Text(String),
    Bool(bool),
}

/// What two values share when they are one value of an axis or a group: a moment whatever way it
/// was written (`2026-01-01`, `2026-01-01 00:00`), else the text.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Key {
    Moment(i64, bool),
    Text(String),
}

impl Datum {
    /// A date of the Bases engine, in the zone it was read with.
    pub fn date(d: &DateValue, zone: Zone) -> Datum {
        Datum::Date {
            ms: d.ms,
            has_time: d.has_time,
            later: d.utc_ms.is_some_and(|u| u != zone.utc_of_local_ms(d.ms)),
        }
    }

    pub fn key(&self) -> Key {
        match self {
            Datum::Date { ms, later, .. } => Key::Moment(*ms, *later),
            other => Key::Text(other.text()),
        }
    }

    pub fn kind(&self) -> ColumnType {
        match self {
            Datum::Number(_) => ColumnType::Number,
            Datum::Date { .. } => ColumnType::Date,
            Datum::Text(_) => ColumnType::Text,
            Datum::Bool(_) => ColumnType::Boolean,
        }
    }

    /// The value as text: what a label shows.
    pub fn text(&self) -> String {
        match self {
            Datum::Number(n) => format_number(*n),
            Datum::Date { ms, has_time, .. } => datetime::iso_string(*ms, *has_time),
            Datum::Text(s) => s.clone(),
            Datum::Bool(b) => b.to_string(),
        }
    }

    pub fn json(&self) -> Json {
        match self {
            Datum::Number(n) => number_json(*n),
            Datum::Bool(b) => json!(b),
            other => json!(other.text()),
        }
    }

    /// The order of `sort`: numbers and dates by value, text in the order of the Bases engine,
    /// `false` before `true`; values of different types by type.
    pub fn compare(&self, other: &Datum) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        match (self, other) {
            (Datum::Number(a), Datum::Number(b)) => a.partial_cmp(b).unwrap_or(Ordering::Equal),
            (
                Datum::Date {
                    ms: a, later: la, ..
                },
                Datum::Date {
                    ms: b, later: lb, ..
                },
            ) => (a, la).cmp(&(b, lb)),
            (Datum::Bool(a), Datum::Bool(b)) => a.cmp(b),
            (Datum::Text(a), Datum::Text(b)) => cmp_str(a, b),
            (a, b) => (a.kind() as u8).cmp(&(b.kind() as u8)),
        }
    }
}

/// A number as JSON, written as its text is (a whole number without a fraction).
pub fn number_json(n: f64) -> Json {
    serde_json::from_str(&format_number(n)).unwrap_or(Json::Null)
}

/// A cell as a source read it, before typing.
#[derive(Debug, Clone, PartialEq)]
pub enum RawCell {
    Empty,
    /// Text whose type is inferred (a note's table).
    Text(String),
    /// A value the source typed itself (the Bases engine).
    Value(Datum),
    /// No value, and why (a formula of a base that failed): a warning like a misfit's.
    Invalid(String),
}

/// One row as a source read it, with what a warning calls it (`row 3`, a note's path).
#[derive(Debug, Clone, PartialEq)]
pub struct RawRow {
    pub label: String,
    pub cells: Vec<RawCell>,
}

/// A source's table before typing: column names as the source gives them (they may repeat or be
/// empty), rows of `columns.len()` cells, and the source's own warnings.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RawTable {
    pub columns: Vec<String>,
    pub rows: Vec<RawRow>,
    pub warnings: Vec<String>,
}

/// What a source's table has to say, and the column it is about (`None`: the whole source).
#[derive(Debug, Clone, PartialEq)]
pub struct Warning {
    pub column: Option<usize>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, specta::Type)]
pub struct Column {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: ColumnType,
}

/// The table model: named, typed columns and rows of values (`None`: no value).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Table {
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Option<Datum>>>,
    pub warnings: Vec<Warning>,
}

impl Table {
    /// Does some row have a value in the column? One without any decided no type.
    pub fn has_values(&self, column: usize) -> bool {
        self.rows.iter().any(|r| r[column].is_some())
    }

    /// The column named exactly `name`.
    pub fn column(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|c| c.name == name)
    }

    /// `month, revenue, cost`: what a message about a missing column lists.
    pub fn names(&self) -> String {
        if self.columns.is_empty() {
            return "none".into();
        }
        self.columns
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// How many cells of one column a warning lists before it says how many more there are.
const WARNINGS_PER_COLUMN: usize = 5;

/// Names, types and converts a source's cells: the one pass every source goes through. A
/// column's type is its override in `overrides` (by final name), else inferred from all its values
/// (all numbers is `number`, all dates `date`, all `true`/`false` `boolean`, otherwise `text`; an
/// empty cell decides nothing). A value that does not fit its column's type is a warning and no
/// value, never a guess. `zone` places a date written with an offset on the local clock.
pub fn type_table(raw: RawTable, overrides: &[(String, ColumnType)], zone: Zone) -> Table {
    let mut warnings: Vec<Warning> = raw
        .warnings
        .into_iter()
        .map(|text| Warning { column: None, text })
        .collect();
    let mut warn = |column: usize, text: String| {
        warnings.push(Warning {
            column: Some(column),
            text,
        });
    };
    let names = column_names(&raw.columns, &mut warn);
    let mut columns = Vec::with_capacity(names.len());
    for (i, name) in names.into_iter().enumerate() {
        let ty = overrides
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, t)| *t)
            .unwrap_or_else(|| infer(raw.rows.iter().map(|r| &r.cells[i]), zone));
        columns.push(Column { name, ty });
    }
    let mut misfits: Vec<(usize, Vec<String>)> = columns.iter().map(|_| (0, Vec::new())).collect();
    let rows = raw
        .rows
        .iter()
        .map(|row| {
            row.cells
                .iter()
                .zip(&columns)
                .enumerate()
                .map(|(i, (cell, col))| {
                    let value = convert(cell, col.ty, zone);
                    if let Err(why) = &value {
                        let (count, listed) = &mut misfits[i];
                        *count += 1;
                        if listed.len() < WARNINGS_PER_COLUMN {
                            listed.push(format!("{}, {}: {why}; left out", row.label, col.name));
                        }
                    }
                    value.ok().flatten()
                })
                .collect()
        })
        .collect();
    for (i, ((count, listed), col)) in misfits.into_iter().zip(&columns).enumerate() {
        let shown = listed.len();
        for text in listed {
            warn(i, text);
        }
        if count > shown {
            let more = count - shown;
            let values = if more == 1 { "value" } else { "values" };
            warn(i, format!("{}: {more} more {values} left out", col.name));
        }
    }
    Table {
        columns,
        rows,
        warnings,
    }
}

/// Final column names: an empty one is `column <n>` (its position), a repeated one gets a number
/// (`cost`, `cost 2`), and neither takes a name the source wrote; each rename is a warning.
fn column_names(raw: &[String], warn: &mut dyn FnMut(usize, String)) -> Vec<String> {
    let written: Vec<&str> = raw.iter().map(|n| n.trim()).collect();
    let named: Vec<String> = written
        .iter()
        .enumerate()
        .map(|(i, name)| {
            if !name.is_empty() {
                return name.to_string();
            }
            let mut name = format!("column {}", i + 1);
            if written.contains(&name.as_str()) {
                name = numbered(&name, &|n| written.contains(&n));
            }
            warn(
                i,
                format!("column {} has no name; it is named \"{name}\"", i + 1),
            );
            name
        })
        .collect();
    unique_names(named, "columns", warn)
}

/// `names` with a number after each one that repeats an earlier one (`cost`, `cost 2`), never a
/// name another has; each rename is a warning about `what` with its place.
pub fn unique_names(
    names: Vec<String>,
    what: &str,
    warn: &mut dyn FnMut(usize, String),
) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(names.len());
    for (i, base) in names.iter().enumerate() {
        if !out.contains(base) {
            out.push(base.clone());
            continue;
        }
        let name = numbered(base, &|n| out.iter().chain(&names).any(|taken| taken == n));
        warn(
            i,
            format!(
                "two {what} are named \"{base}\"; the one at {} is named \"{name}\"",
                i + 1
            ),
        );
        out.push(name);
    }
    out
}

/// `base 2`, or the first number after it that is not `taken`.
fn numbered(base: &str, taken: &dyn Fn(&str) -> bool) -> String {
    (2..)
        .map(|n| format!("{base} {n}"))
        .find(|name| !taken(name))
        .expect("the numbers do not end")
}

/// The type all the values of a column agree on, else `text`.
fn infer<'a>(cells: impl Iterator<Item = &'a RawCell>, zone: Zone) -> ColumnType {
    let mut seen: Option<ColumnType> = None;
    for cell in cells {
        let ty = match cell {
            RawCell::Empty | RawCell::Invalid(_) => continue,
            RawCell::Value(d) => d.kind(),
            RawCell::Text(s) => text_type(s, zone),
        };
        match seen {
            None => seen = Some(ty),
            Some(t) if t == ty => {}
            Some(_) => return ColumnType::Text,
        }
    }
    seen.unwrap_or(ColumnType::Text)
}

fn text_type(s: &str, zone: Zone) -> ColumnType {
    if parse_number(s).is_some() {
        ColumnType::Number
    } else if parse_date(s, zone).is_some() {
        ColumnType::Date
    } else if parse_bool(s).is_some() {
        ColumnType::Boolean
    } else {
        ColumnType::Text
    }
}

/// A cell as a value of `ty`: `Ok(None)` for no value, `Err(why)` when it does not fit.
fn convert(cell: &RawCell, ty: ColumnType, zone: Zone) -> Result<Option<Datum>, String> {
    let text = match cell {
        RawCell::Empty => return Ok(None),
        RawCell::Invalid(why) => return Err(why.clone()),
        RawCell::Value(d) if d.kind() == ty => return Ok(Some(d.clone())),
        RawCell::Value(d) => d.text(),
        RawCell::Text(s) => s.clone(),
    };
    let parsed = match ty {
        ColumnType::Text => Some(Datum::Text(text.clone())),
        ColumnType::Number => parse_number(&text).map(Datum::Number),
        ColumnType::Date => parse_date(&text, zone),
        ColumnType::Boolean => parse_bool(&text).map(Datum::Bool),
    };
    parsed
        .map(Some)
        .ok_or_else(|| format!("{} is not a {}", json!(text), ty.name()))
}

/// Signs a number may lead or trail with (`$12`, `12 €`).
const CURRENCY: &[char] = &[
    '$', '€', '£', '¥', '₹', '₩', '₽', '₺', '₪', '฿', '¢', '₫', '₴', '₦', '₱', '₣',
];

/// A number as people write it in a table: digits with an optional fraction, thousands separated
/// by commas (`1,234.5`), a leading sign, a leading or trailing currency sign (`$12`, `-$12`,
/// `12 €`) and a trailing `%` (kept as the number: `12%` is 12). Nothing else: no exponent, no
/// `1.234,5`, no words.
pub fn parse_number(s: &str) -> Option<f64> {
    let mut t = s.trim();
    if let Some(rest) = t.strip_suffix('%') {
        t = rest.trim_end();
    }
    let mut negative = false;
    let mut signed = false;
    let mut take_sign = |t: &mut &str| {
        if !signed {
            if let Some(rest) = t.strip_prefix(['-', '+']) {
                negative = t.starts_with('-');
                signed = true;
                *t = rest.trim_start();
            }
        }
    };
    take_sign(&mut t);
    if let Some(rest) = t.strip_prefix(CURRENCY) {
        t = rest.trim_start();
        take_sign(&mut t);
    } else if let Some(rest) = t.strip_suffix(CURRENCY) {
        t = rest.trim_end();
    }
    let (int, frac) = match t.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (t, None),
    };
    let digits = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    let groups_ok = if int.contains(',') {
        let mut parts = int.split(',');
        let first = parts.next().unwrap_or_default();
        digits(first) && first.len() <= 3 && parts.all(|g| g.len() == 3 && digits(g))
    } else {
        digits(int)
    };
    if !groups_ok || frac.is_some_and(|f| !digits(f)) {
        return None;
    }
    let plain = match frac {
        Some(f) => format!("{}.{f}", int.replace(',', "")),
        None => int.replace(',', ""),
    };
    let n: f64 = plain.parse().ok()?;
    n.is_finite().then_some(if negative { -n } else { n })
}

/// `YYYY-MM-DD` with an optional time (the Bases engine's grammar), on the local clock.
pub fn parse_date(s: &str, zone: Zone) -> Option<Datum> {
    match Value::placed(datetime::place_date(s, zone)?) {
        Value::Date(d) => Some(Datum::date(&d, zone)),
        _ => None,
    }
}

/// `true` or `false`, in any case.
pub fn parse_bool(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UTC: Zone = Zone::Fixed(0);

    fn texts(t: &Table) -> Vec<&str> {
        t.warnings.iter().map(|w| w.text.as_str()).collect()
    }

    fn text_row(label: &str, cells: &[&str]) -> RawRow {
        RawRow {
            label: label.into(),
            cells: cells
                .iter()
                .map(|c| {
                    if c.is_empty() {
                        RawCell::Empty
                    } else {
                        RawCell::Text(c.to_string())
                    }
                })
                .collect(),
        }
    }

    fn raw(columns: &[&str], rows: &[&[&str]]) -> RawTable {
        RawTable {
            columns: columns.iter().map(|c| c.to_string()).collect(),
            rows: rows
                .iter()
                .enumerate()
                .map(|(i, r)| text_row(&format!("row {}", i + 1), r))
                .collect(),
            warnings: Vec::new(),
        }
    }

    #[test]
    fn numbers_take_separators_currency_signs_and_a_percent() {
        for (s, n) in [
            ("12", 12.0),
            ("-3.5", -3.5),
            ("+4", 4.0),
            ("1,234", 1234.0),
            ("1,234,567.25", 1_234_567.25),
            ("$12", 12.0),
            ("-$12", -12.0),
            ("$-12", -12.0),
            ("12 €", 12.0),
            ("€ 1,000", 1000.0),
            ("12%", 12.0),
            (" 7.5 % ", 7.5),
            ("0.25", 0.25),
        ] {
            assert_eq!(parse_number(s), Some(n), "{s}");
        }
        for s in [
            "",
            "abc",
            "1,23",
            "12,3456",
            "1.234,5",
            "1e3",
            "inf",
            "NaN",
            "$",
            "--1",
            "1.",
            ".5",
            "12 apples",
            "1 234",
        ] {
            assert_eq!(parse_number(s), None, "{s}");
        }
    }

    #[test]
    fn types_are_inferred_from_every_value_and_empty_cells_decide_nothing() {
        let t = type_table(
            raw(
                &["month", "revenue", "open", "note", "blank"],
                &[
                    &["2026-01-01", "1,200", "true", "x", ""],
                    &["2026-02-01", "", "FALSE", "12", ""],
                    &["2026-03-01 10:30", "$900", "", "2026-01-01", ""],
                ],
            ),
            &[],
            UTC,
        );
        let types: Vec<ColumnType> = t.columns.iter().map(|c| c.ty).collect();
        assert_eq!(
            types,
            [
                ColumnType::Date,
                ColumnType::Number,
                ColumnType::Boolean,
                ColumnType::Text,
                ColumnType::Text
            ]
        );
        assert_eq!(t.rows[0][1], Some(Datum::Number(1200.0)));
        assert_eq!(t.rows[1][1], None);
        assert_eq!(t.rows[2][0].as_ref().unwrap().text(), "2026-03-01T10:30:00");
        assert_eq!(t.rows[1][3], Some(Datum::Text("12".into())));
        assert!(t.warnings.is_empty(), "{:?}", t.warnings);
    }

    #[test]
    fn an_override_types_a_column_and_a_misfit_is_a_warning_never_a_guess() {
        let t = type_table(
            raw(&["m", "v"], &[&["a", "10"], &["b", "n/a"], &["c", "12%"]]),
            &[("v".into(), ColumnType::Number)],
            UTC,
        );
        assert_eq!(t.columns[1].ty, ColumnType::Number);
        assert_eq!(
            t.rows.iter().map(|r| r[1].clone()).collect::<Vec<_>>(),
            [Some(Datum::Number(10.0)), None, Some(Datum::Number(12.0))]
        );
        assert_eq!(texts(&t), ["row 2, v: \"n/a\" is not a number; left out"]);
        // without the override the column is text: one value is not a number
        let t = type_table(raw(&["v"], &[&["10"], &["n/a"]]), &[], UTC);
        assert_eq!(t.columns[0].ty, ColumnType::Text);
    }

    #[test]
    fn misfit_warnings_are_capped_per_column() {
        let rows: Vec<Vec<&str>> = (0..9).map(|_| vec!["x"]).collect();
        let rows: Vec<&[&str]> = rows.iter().map(|r| r.as_slice()).collect();
        let t = type_table(raw(&["v"], &rows), &[("v".into(), ColumnType::Number)], UTC);
        assert_eq!(t.warnings.len(), WARNINGS_PER_COLUMN + 1);
        assert_eq!(t.warnings.last().unwrap().text, "v: 4 more values left out");
    }

    #[test]
    fn a_value_its_source_could_not_give_is_a_capped_warning_and_decides_no_type() {
        let t = type_table(
            RawTable {
                columns: vec!["f".into()],
                rows: (0..7)
                    .map(|i| RawRow {
                        label: format!("N{i}.md"),
                        cells: vec![match i {
                            0 => RawCell::Value(Datum::Number(1.0)),
                            _ => RawCell::Invalid("division by zero".into()),
                        }],
                    })
                    .collect(),
                warnings: vec![],
            },
            &[],
            UTC,
        );
        assert_eq!(t.columns[0].ty, ColumnType::Number);
        assert_eq!(t.warnings.len(), WARNINGS_PER_COLUMN + 1);
        assert_eq!(t.warnings[0].text, "N1.md, f: division by zero; left out");
        assert_eq!(t.warnings[5].text, "f: 1 more value left out");
    }

    #[test]
    fn empty_and_repeated_names_are_renamed_with_a_warning() {
        let t = type_table(
            raw(&["cost", "", "cost", "cost"], &[&["1", "2", "3", "4"]]),
            &[],
            UTC,
        );
        let names: Vec<&str> = t.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["cost", "column 2", "cost 2", "cost 3"]);
        assert_eq!(t.warnings.len(), 3, "{:?}", t.warnings);
        assert_eq!(t.names(), "cost, column 2, cost 2, cost 3");
    }

    #[test]
    fn a_warning_names_the_column_it_is_about() {
        let t = type_table(
            RawTable {
                warnings: vec!["the source".into()],
                ..raw(&["a", "", "v"], &[&["1", "2", "x"]])
            },
            &[("v".into(), ColumnType::Number)],
            UTC,
        );
        let columns: Vec<Option<usize>> = t.warnings.iter().map(|w| w.column).collect();
        assert_eq!(columns, [None, Some(1), Some(2)]);
    }

    #[test]
    fn numbers_and_text_follow_the_bases_engine() {
        assert_eq!(Datum::Number(5e15).text(), "5000000000000000");
        for (n, want) in [(12.0, "12"), (-0.5, "-0.5"), (1e15, "1000000000000000")] {
            assert_eq!(number_json(n).to_string(), want);
            assert_eq!(Datum::Number(n).text(), want);
        }
        let mut words: Vec<Datum> = ["b", "Zoe", "a", "B"]
            .map(|s| Datum::Text(s.into()))
            .to_vec();
        words.sort_by(Datum::compare);
        let words: Vec<String> = words.iter().map(Datum::text).collect();
        assert_eq!(words, ["a", "B", "b", "Zoe"]);
        assert!(Datum::Bool(false).compare(&Datum::Bool(true)).is_lt());
    }

    /// Paris repeats 02:00 to 03:00 on 2026-10-25: 00:30Z and 01:30Z both read 02:30 there.
    #[test]
    fn the_two_instants_of_a_repeated_hour_are_two_moments_and_two_spellings_are_one() {
        let paris = crate::local_time::fixtures::PARIS;
        let at = |s: &str| parse_date(s, paris).unwrap();
        let (first, second) = (at("2026-10-25T00:30:00Z"), at("2026-10-25T01:30:00Z"));
        assert_eq!(first.text(), second.text());
        assert_ne!(first.key(), second.key());
        assert!(first.compare(&second).is_lt());
        assert_eq!(at("2026-10-25 02:30").key(), first.key());
        assert_eq!(at("2026-10-25T03:30:00+02:00").key(), second.key());
        assert_eq!(at("2026-01-01").key(), at("2026-01-01 00:00").key());
        // a time the spring change skips is still its own moment
        assert_ne!(at("2026-03-29 02:30").key(), at("2026-03-29 03:30").key());
    }

    #[test]
    fn typed_values_keep_their_type_and_text_is_not_reinferred() {
        let t = type_table(
            RawTable {
                columns: vec!["n".into(), "s".into()],
                rows: vec![RawRow {
                    label: "a.md".into(),
                    cells: vec![
                        RawCell::Value(Datum::Number(3.0)),
                        RawCell::Value(Datum::Text("12".into())),
                    ],
                }],
                warnings: vec![],
            },
            &[],
            UTC,
        );
        assert_eq!(t.columns[0].ty, ColumnType::Number);
        assert_eq!(
            t.columns[1].ty,
            ColumnType::Text,
            "a text property stays text"
        );
    }

    #[test]
    fn a_date_with_an_offset_is_placed_on_the_local_clock() {
        let t = type_table(
            raw(&["d"], &[&["2026-01-01T10:00:00Z"]]),
            &[],
            Zone::Fixed(60),
        );
        assert_eq!(t.rows[0][0].as_ref().unwrap().text(), "2026-01-01T11:00:00");
    }
}
