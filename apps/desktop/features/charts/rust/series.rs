//! From the table model to what a chart draws (`SPECs/charts-spec.md` "The file"): the checks of
//! the spec against the source's columns, then grouping, aggregation, sorting and the limit, in
//! one place for both sources, so `chart:data` prints exactly what the view will draw. Tauri-free.

use super::chart_file::{Aggregate, Axis, ChartSpec, ChartType, Problem, SortBy};
use super::table::{unique_names, Column, ColumnType, Datum, Key, Table};
use serde_json::Value as Json;
use std::collections::{HashMap, HashSet};

/// One series as drawn: a `y` entry, split by a `group` value when there is one.
#[derive(Debug, Clone, PartialEq, serde::Serialize, specta::Type)]
pub struct DrawnSeries {
    pub name: String,
    pub field: String,
    pub group: Option<String>,
    pub aggregate: Option<Aggregate>,
    #[serde(rename = "type")]
    pub kind: ChartType,
    pub axis: Axis,
}

/// One point of the x axis and each series' value there (`None`: no value).
#[derive(Debug, Clone, PartialEq, serde::Serialize, specta::Type)]
pub struct DrawnRow {
    pub x: Datum,
    /// One per series, in their order.
    pub values: Vec<Option<f64>>,
}

/// What a chart draws.
#[derive(Debug, Clone, PartialEq)]
pub struct Drawn {
    pub x: Column,
    pub series: Vec<DrawnSeries>,
    pub rows: Vec<DrawnRow>,
    pub warnings: Vec<String>,
}

impl Drawn {
    /// The names of the drawn table's columns: the x column, then each series.
    pub fn header(&self) -> Vec<String> {
        std::iter::once(self.x.name.clone())
            .chain(self.series.iter().map(|s| s.name.clone()))
            .collect()
    }

    pub fn row_json(row: &DrawnRow) -> Vec<Json> {
        std::iter::once(row.x.json())
            .chain(
                row.values
                    .iter()
                    .map(|v| v.map_or(Json::Null, super::table::number_json)),
            )
            .collect()
    }
}

/// The most rows (points of the x axis) a chart draws, counted after `limit`. More are not told
/// apart on a screen, and it bounds, with [`MAX_SERIES`], what crosses to the web. More is a
/// problem, never a cut: a chart of the first rows only would read as the whole.
pub const MAX_ROWS: usize = 10_000;

/// The problem of a chart with more than [`MAX_ROWS`] points (`points`: how many, as far as known).
fn too_many(spec: &ChartSpec, points: &str) -> Problem {
    Problem::new(
        "limit",
        format!(
            "the chart has {points} points; a chart draws at most {MAX_ROWS}: set a limit, or an aggregate to combine the rows of one {}",
            spec.x
        ),
    )
}

/// The most series a chart draws. Writer's palette repeats after eight colours and a legend of more
/// than a few dozen names is not read; it also bounds the drawn table (rows times series).
pub const MAX_SERIES: usize = 50;

/// Every key of the spec that names a column the source does not have, or one of the wrong type,
/// but for the series that are not drawn (a pie's after its first: a warning says so). A
/// column with no value at all has no wrong type: a source with no rows (yet) is a chart with no
/// data, not a broken one.
pub fn check_columns(spec: &ChartSpec, table: &Table) -> Vec<Problem> {
    let mut out = Vec::new();
    let missing = |name: &str| {
        format!(
            "no column \"{name}\" in the source; columns: {}",
            table.names()
        )
    };
    let column = |name: &str| table.column(name).map(|i| (i, &table.columns[i]));
    if !spec.x.is_empty() {
        match column(&spec.x) {
            None => out.push(Problem::new("x", missing(&spec.x))),
            Some((i, c))
                if spec.kind == ChartType::Scatter
                    && table.has_values(i)
                    && !matches!(c.ty, ColumnType::Number | ColumnType::Date) =>
            {
                out.push(Problem::new(
                    "x",
                    format!(
                        "a scatter needs a number or date column; \"{}\" is {}",
                        c.name,
                        c.ty.name()
                    ),
                ));
            }
            Some(_) => {}
        }
    }
    for s in spec.drawn() {
        let key = format!("y[{}].field", s.at);
        match column(&s.field) {
            None => out.push(Problem::new(key, missing(&s.field))),
            Some((i, c))
                if c.ty != ColumnType::Number
                    && s.aggregate != Some(Aggregate::Count)
                    && table.has_values(i) =>
            {
                out.push(Problem::new(
                    key,
                    format!(
                        "\"{0}\" is {1}; a series needs a number column: use aggregate: count, or set columns: {{{0}: number}} to leave out the values that are not numbers",
                        c.name,
                        c.ty.name()
                    ),
                ));
            }
            Some(_) => {}
        }
    }
    let series = spec.drawn().len();
    match spec.group.as_deref().map(|g| (g, column(g))) {
        Some((g, None)) => out.push(Problem::new("group", missing(g))),
        Some((g, Some((gi, _)))) => {
            // counted before anything is drawn: the drawn table is rows times series
            let xi = table.column(&spec.x);
            let drawn = table
                .rows
                .iter()
                .filter(|r| xi.is_none_or(|x| r[x].is_some()));
            let values = drawn
                .map(|r| group_key(r, gi))
                .collect::<HashSet<_>>()
                .len();
            if values * series > MAX_SERIES {
                out.push(Problem::new(
                    "group",
                    format!(
                        "\"{g}\" has {values} values, so {} series; a chart draws at most {MAX_SERIES}",
                        values * series
                    ),
                ));
            }
        }
        None if series > MAX_SERIES => out.push(Problem::new(
            "y",
            format!("has {series} series; a chart draws at most {MAX_SERIES}"),
        )),
        None => {}
    }
    for (name, _) in &spec.columns {
        if column(name).is_none() {
            out.push(Problem::new(format!("columns.{name}"), missing(name)));
        }
    }
    out
}

/// What a row without a `group` value is grouped as.
const NO_GROUP: &str = "(none)";

/// The group of a row by the column `gi`.
fn group_key(row: &[Option<Datum>], gi: usize) -> Option<Key> {
    row[gi].as_ref().map(Datum::key)
}

/// Draws a spec that [`check_columns`] passed over `table`. Rows without an `x` value are left out
/// (a warning counts them). With an aggregate every series combines the rows that share an `x`
/// and a `group` value, in the order they first appear. Without one each row is a point; with a
/// `group` a row goes into the first drawn row of its `x` that holds no row of its group yet, so
/// the groups of an `x` share a row and a value that repeats still has its own. A pie draws its
/// first series only.
///
/// More than [`MAX_ROWS`] points is a problem, told before they are drawn: counted first when each
/// row is a point, else at the first point past the bound.
pub fn draw(spec: &ChartSpec, table: &Table) -> Result<Drawn, Problem> {
    let col = |name: &str| table.column(name).expect("checked by check_columns");
    let xi = col(&spec.x);
    let gi = spec.group.as_deref().map(col);
    let y = spec.drawn();
    let yi: Vec<usize> = y.iter().map(|s| col(&s.field)).collect();
    let rows: Vec<&Vec<Option<Datum>>> = table.rows.iter().filter(|r| r[xi].is_some()).collect();
    let kept = |points: usize| spec.limit.map_or(points, |most| points.min(most));
    let past_bound = |points: usize| kept(points) > MAX_ROWS;
    let more = || too_many(spec, &format!("more than {MAX_ROWS}"));
    if gi.is_none() && !spec.aggregates() && past_bound(rows.len()) {
        return Err(too_many(spec, &kept(rows.len()).to_string()));
    }
    let mut warnings = Vec::new();
    let skipped = table.rows.len() - rows.len();
    if skipped > 0 {
        warnings.push(format!(
            "{skipped} {} no {} value; left out",
            if skipped == 1 { "row has" } else { "rows have" },
            spec.x
        ));
    }
    // the groups, in the order they first appear
    let mut groups: Vec<Option<String>> = Vec::new();
    let mut group_at: HashMap<Option<Key>, usize> = HashMap::new();
    if let Some(gi) = gi {
        for r in &rows {
            group_at.entry(group_key(r, gi)).or_insert_with(|| {
                let name = r[gi].as_ref().map(Datum::text);
                groups.push(Some(name.unwrap_or_else(|| NO_GROUP.to_string())));
                groups.len() - 1
            });
        }
    }
    if groups.is_empty() {
        groups.push(None);
    }
    // the group of a row, as its place in `groups`
    let group_of = |row: &[Option<Datum>]| gi.map_or(0, |gi| group_at[&group_key(row, gi)]);
    let mut series: Vec<DrawnSeries> = y
        .iter()
        .flat_map(|s| {
            groups.iter().map(move |g| DrawnSeries {
                name: match g {
                    None => s.name(y),
                    Some(g) if y.len() == 1 => g.clone(),
                    Some(g) => format!("{}: {g}", s.name(y)),
                },
                field: s.field.clone(),
                group: g.clone(),
                aggregate: s.aggregate,
                kind: s.kind.unwrap_or(spec.kind),
                axis: s.axis,
            })
        })
        .collect();
    let names = series.iter().map(|s| s.name.clone()).collect();
    let names = unique_names(names, "series", &mut |_, w| warnings.push(w));
    for (s, name) in series.iter_mut().zip(names) {
        s.name = name;
    }
    // the series a row's values go to: each y in its row's group
    let slot = |yk: usize, g: usize| yk * groups.len() + g;
    let mut out: Vec<DrawnRow> = Vec::new();
    if spec.aggregates() {
        let mut bucket_at: HashMap<Key, usize> = HashMap::new();
        let mut acc: Vec<(Datum, Vec<Acc>)> = Vec::new();
        for r in &rows {
            let x = r[xi].clone().expect("rows have an x value");
            let at = *bucket_at.entry(x.key()).or_insert_with(|| {
                acc.push((x, vec![Acc::default(); series.len()]));
                acc.len() - 1
            });
            if past_bound(acc.len()) {
                return Err(more());
            }
            let g = group_of(r);
            for (yk, &c) in yi.iter().enumerate() {
                acc[at].1[slot(yk, g)].add(r[c].as_ref());
            }
        }
        out.extend(acc.into_iter().map(|(x, accs)| {
            DrawnRow {
                x,
                values: accs
                    .iter()
                    .zip(&series)
                    .map(|(a, s)| a.result(s.aggregate.expect("every series aggregates")))
                    .collect(),
            }
        }));
    } else {
        // with a group: the drawn rows of an x, and how many of them hold a row of each group
        let mut rows_of: HashMap<Key, Vec<usize>> = HashMap::new();
        let mut held: HashMap<(Key, usize), usize> = HashMap::new();
        for r in &rows {
            let g = group_of(r);
            let x = r[xi].clone().expect("rows have an x value");
            let shared = gi.and_then(|_| {
                let of_x = rows_of.entry(x.key()).or_default();
                let nth = held.entry((x.key(), g)).or_default();
                *nth += 1;
                let at = of_x.get(*nth - 1).copied();
                if at.is_none() {
                    of_x.push(out.len());
                }
                at
            });
            let at = shared.unwrap_or_else(|| {
                out.push(DrawnRow {
                    x,
                    values: vec![None; series.len()],
                });
                out.len() - 1
            });
            if past_bound(out.len()) {
                return Err(more());
            }
            for (yk, &c) in yi.iter().enumerate() {
                out[at].values[slot(yk, g)] = number(r[c].as_ref());
            }
        }
    }
    if let Some(sort) = &spec.sort {
        let by = match &sort.by {
            SortBy::X => None,
            SortBy::Field(f) => series.iter().position(|s| s.field == *f),
        };
        out.sort_by(|a, b| {
            let o = match by {
                None => a.x.compare(&b.x),
                Some(i) => match (a.values[i], b.values[i]) {
                    (Some(p), Some(q)) => p.partial_cmp(&q).unwrap_or(std::cmp::Ordering::Equal),
                    // no value goes last, whichever way
                    (None, Some(_)) => return std::cmp::Ordering::Greater,
                    (Some(_), None) => return std::cmp::Ordering::Less,
                    (None, None) => std::cmp::Ordering::Equal,
                },
            };
            if sort.descending {
                o.reverse()
            } else {
                o
            }
        });
    }
    if let Some(limit) = spec.limit {
        out.truncate(limit);
    }
    Ok(Drawn {
        x: table.columns[xi].clone(),
        series,
        rows: out,
        warnings,
    })
}

fn number(d: Option<&Datum>) -> Option<f64> {
    match d {
        Some(Datum::Number(n)) => Some(*n),
        _ => None,
    }
}

/// The running combination of one series' values in one bucket.
#[derive(Debug, Clone, Copy, Default)]
struct Acc {
    /// Values present (of any type: what `count` counts).
    present: usize,
    numbers: usize,
    sum: f64,
    min: Option<f64>,
    max: Option<f64>,
}

impl Acc {
    fn add(&mut self, d: Option<&Datum>) {
        if d.is_none() {
            return;
        }
        self.present += 1;
        if let Some(n) = number(d) {
            self.numbers += 1;
            self.sum += n;
            self.min = Some(self.min.map_or(n, |m| m.min(n)));
            self.max = Some(self.max.map_or(n, |m| m.max(n)));
        }
    }

    /// `count` counts the values present (0 for none); the others are no value without a number.
    fn result(&self, a: Aggregate) -> Option<f64> {
        match a {
            Aggregate::Count => Some(self.present as f64),
            Aggregate::Sum => (self.numbers > 0).then_some(self.sum),
            Aggregate::Avg => (self.numbers > 0).then_some(self.sum / self.numbers as f64),
            Aggregate::Min => self.min,
            Aggregate::Max => self.max,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::charts::chart_file::ChartFile;
    use crate::features::charts::table::{type_table, RawCell, RawRow, RawTable};
    use crate::local_time::Zone;

    fn table(columns: &[&str], rows: &[&[&str]]) -> Table {
        type_table(
            RawTable {
                columns: columns.iter().map(|c| c.to_string()).collect(),
                rows: rows
                    .iter()
                    .enumerate()
                    .map(|(i, r)| RawRow {
                        label: format!("row {}", i + 1),
                        cells: r
                            .iter()
                            .map(|c| match *c {
                                "" => RawCell::Empty,
                                c => RawCell::Text(c.into()),
                            })
                            .collect(),
                    })
                    .collect(),
                warnings: vec![],
            },
            &[],
            Zone::Fixed(0),
        )
    }

    fn spec(yaml: &str) -> ChartSpec {
        let c = ChartFile::parse(&format!("source: \"[[B#^t]]\"\n{yaml}"))
            .unwrap()
            .check();
        assert!(c.problems.is_empty(), "{:?}", c.problems);
        c.spec
    }

    fn draw(spec: &ChartSpec, table: &Table) -> Drawn {
        super::draw(spec, table).unwrap()
    }

    /// `n` rows of their own `x` and one group, then one that has no cell for `v`: drawing it panics.
    fn undrawable_after(n: usize) -> Table {
        let mut t = table(&["m", "g", "v"], &[&["0", "a", "1"]]);
        let row = |i: usize| vec![Some(Datum::Number(i as f64)), t.rows[0][1].clone()];
        let last = row(n);
        let rows = (0..n).map(|i| [row(i), vec![Some(Datum::Number(1.0))]].concat());
        t.rows = rows.chain([last]).collect();
        t
    }

    #[test]
    fn more_points_than_the_bound_are_refused_before_they_are_drawn() {
        const ROWS: &str = "type: bar\nx: m\ny:\n  - field: v\n";
        let refused = |yaml: &str, rows: usize| {
            super::draw(&spec(yaml), &undrawable_after(rows))
                .unwrap_err()
                .to_string()
        };
        // each row a point: counted, not one is drawn
        let said = refused(ROWS, MAX_ROWS);
        assert!(
            said.starts_with("limit: the chart has 10001 points; "),
            "{said}"
        );
        // combined or grouped: the first point past the bound ends it
        let more = "limit: the chart has more than 10000 points; ";
        let grouped = format!("{ROWS}group: g\n");
        let combined = format!("{ROWS}    aggregate: sum\n");
        for yaml in [&grouped, &combined] {
            for limit in ["", "limit: 10001\n"] {
                let said = refused(&format!("{yaml}{limit}"), MAX_ROWS + 1);
                assert!(said.starts_with(more), "{said}");
            }
        }
        // a limit within the bound cuts what is drawn
        let mut t = undrawable_after(MAX_ROWS + 1);
        t.rows.pop();
        for yaml in [ROWS, &grouped, &combined] {
            let limited = spec(&format!("{yaml}sort: -x\nlimit: 2\n"));
            let xs: Vec<String> = draw(&limited, &t).rows.iter().map(|r| r.x.text()).collect();
            assert_eq!(xs, ["10000", "9999"], "{yaml}");
        }
    }

    fn sales() -> Table {
        table(
            &["month", "region", "revenue", "cost"],
            &[
                &["2026-01-01", "north", "10", "4"],
                &["2026-01-01", "south", "5", "1"],
                &["2026-02-01", "north", "7", ""],
                &["", "north", "99", "99"],
                &["2026-02-01", "south", "3", "2"],
                &["2026-01-01", "north", "1", "1"],
            ],
        )
    }

    fn values(d: &Drawn) -> Vec<(String, Vec<Option<f64>>)> {
        d.rows
            .iter()
            .map(|r| (r.x.text(), r.values.clone()))
            .collect()
    }

    #[test]
    fn without_an_aggregate_each_row_is_a_point_and_rows_without_x_are_left_out() {
        let s = spec(
            "type: line\nx: month\ny:\n  - field: revenue\n  - field: cost\n    label: Costs\n",
        );
        let d = draw(&s, &sales());
        assert_eq!(d.header(), ["month", "revenue", "Costs"]);
        assert_eq!(d.rows.len(), 5);
        assert_eq!(d.rows[2].values, [Some(7.0), None]);
        assert_eq!(d.warnings, ["1 row has no month value; left out"]);
    }

    #[test]
    fn an_aggregate_combines_rows_by_x_and_group_in_first_seen_order() {
        let s = spec(
            "type: bar\nx: month\ngroup: region\ny:\n  - field: revenue\n    aggregate: sum\n",
        );
        let d = draw(&s, &sales());
        assert_eq!(d.header(), ["month", "north", "south"]);
        assert_eq!(
            values(&d),
            [
                ("2026-01-01".into(), vec![Some(11.0), Some(5.0)]),
                ("2026-02-01".into(), vec![Some(7.0), Some(3.0)]),
            ]
        );
        let s = spec("type: bar\nx: region\ny:\n  - field: cost\n    aggregate: avg\n  - field: cost\n    aggregate: count\n    label: n\n  - field: revenue\n    aggregate: max\n");
        let d = draw(&s, &sales());
        assert_eq!(
            values(&d),
            [
                (
                    "north".into(),
                    vec![Some(104.0 / 3.0), Some(3.0), Some(99.0)]
                ),
                ("south".into(), vec![Some(1.5), Some(2.0), Some(5.0)]),
            ],
            "the row without a month counts by region; an empty cost is not counted"
        );
    }

    #[test]
    fn with_several_series_and_a_group_each_series_is_named_by_both() {
        let s = spec("type: bar\nx: month\ngroup: region\ny:\n  - field: revenue\n    aggregate: sum\n  - field: cost\n    aggregate: min\n");
        let d = draw(&s, &sales());
        assert_eq!(
            d.header(),
            [
                "month",
                "revenue: north",
                "revenue: south",
                "cost: north",
                "cost: south"
            ]
        );
    }

    #[test]
    fn sort_and_limit_apply_last() {
        let s = spec("type: bar\nx: region\ny:\n  - field: revenue\n    aggregate: sum\nsort: -revenue\nlimit: 1\n");
        assert_eq!(
            values(&draw(&s, &sales())),
            [("north".into(), vec![Some(117.0)])]
        );
        let s = spec("type: bar\nx: month\ny:\n  - field: revenue\n    aggregate: sum\nsort: -x\n");
        let d = draw(&s, &sales());
        assert_eq!(d.rows[0].x.text(), "2026-02-01");
    }

    #[test]
    fn a_row_without_a_group_value_is_in_the_group_none() {
        let t = table(&["m", "g", "v"], &[&["a", "", "1"], &["a", "north", "2"]]);
        let s = spec("type: bar\nx: m\ngroup: g\ny:\n  - field: v\n");
        let d = draw(&s, &t);
        assert_eq!(d.header(), ["m", "(none)", "north"]);
        assert_eq!(d.rows.len(), 1, "the groups of an x share a row");
        assert_eq!(d.rows[0].values, [Some(1.0), Some(2.0)]);
    }

    #[test]
    fn without_a_number_only_count_has_a_value() {
        let t = table(&["m", "v", "w"], &[&["a", "", "x"], &["b", "1", "y"]]);
        let s = spec("type: bar\nx: m\ny:\n  - field: v\n    aggregate: count\n  - field: v\n    aggregate: sum\n  - field: v\n    aggregate: avg\n  - field: v\n    aggregate: min\n  - field: v\n    aggregate: max\n  - field: w\n    aggregate: count\n");
        let d = draw(&s, &t);
        assert_eq!(
            d.rows[0].values,
            [Some(0.0), None, None, None, None, Some(1.0)],
            "count counts values of any type"
        );
        assert_eq!(d.rows[1].values, [Some(1.0); 6]);
    }

    #[test]
    fn a_sort_by_a_field_puts_no_value_last_both_ways() {
        let t = table(&["m", "v"], &[&["a", ""], &["b", "2"], &["c", "1"]]);
        for (sort, want) in [("v", ["c", "b", "a"]), ("-v", ["b", "c", "a"])] {
            let s = spec(&format!(
                "type: bar\nx: m\ny:\n  - field: v\nsort: {sort}\n"
            ));
            let xs: Vec<String> = draw(&s, &t).rows.iter().map(|r| r.x.text()).collect();
            assert_eq!(xs, want, "{sort}");
            // so a limit keeps the rows with a value
            let s = ChartSpec {
                limit: Some(2),
                ..s
            };
            let xs: Vec<String> = draw(&s, &t).rows.iter().map(|r| r.x.text()).collect();
            assert_eq!(xs, want[..2], "{sort} limited");
        }
    }

    #[test]
    fn columns_match_with_their_case() {
        let t = table(&["Month", "v"], &[&["a", "1"]]);
        let s = spec("type: bar\nx: month\ny:\n  - field: v\n");
        assert_eq!(
            check_columns(&s, &t)[0].to_string(),
            "x: no column \"month\" in the source; columns: Month, v"
        );
    }

    #[test]
    fn a_column_without_values_has_no_wrong_type() {
        let s = spec("type: scatter\nx: m\ny:\n  - field: v\n");
        let none = table(&["m", "v"], &[]);
        assert!(check_columns(&s, &none).is_empty());
        assert!(draw(&s, &none).rows.is_empty());
        let blank = table(&["m", "v"], &[&["1", ""]]);
        assert!(check_columns(&s, &blank).is_empty());
        let text = table(&["m", "v"], &[&["1", "n/a"]]);
        assert_eq!(check_columns(&s, &text).len(), 1);
    }

    #[test]
    fn a_pie_draws_its_first_series() {
        let s = spec("type: pie\nx: region\ny:\n  - field: revenue\n    aggregate: sum\n  - field: cost\n    aggregate: sum\n");
        assert_eq!(draw(&s, &sales()).header(), ["region", "revenue"]);
    }

    /// The series a pie leaves out break nothing: neither their column nor their missing aggregate.
    #[test]
    fn a_pie_is_not_held_to_the_series_it_leaves_out() {
        let first = "type: pie\nx: region\ny:\n  - field: revenue\n    aggregate: sum\n";
        let alone = draw(&spec(first), &sales());
        for rest in [
            "  - field: nope\n",
            "  - field: month\n",
            "  - field: cost\n",
        ] {
            let s = spec(&format!("{first}{rest}"));
            assert_eq!(check_columns(&s, &sales()), [], "{rest}");
            assert_eq!(draw(&s, &sales()).rows, alone.rows, "{rest}");
        }
        let bar = format!("{first}  - field: nope\n    aggregate: sum\n").replace("pie", "bar");
        assert_eq!(check_columns(&spec(&bar), &sales()).len(), 1);
    }

    #[test]
    fn every_column_problem_is_listed_with_its_key() {
        let s = spec("type: scatter\nx: region\ngroup: zone\ncolumns:\n  revnue: number\ny:\n  - field: cots\n  - field: region\n");
        let got: Vec<String> = check_columns(&s, &sales())
            .iter()
            .map(Problem::to_string)
            .collect();
        assert_eq!(
            got,
            [
                "x: a scatter needs a number or date column; \"region\" is text",
                "y[0].field: no column \"cots\" in the source; columns: month, region, revenue, cost",
                "y[1].field: \"region\" is text; a series needs a number column: use aggregate: count, or set columns: {region: number} to leave out the values that are not numbers",
                "group: no column \"zone\" in the source; columns: month, region, revenue, cost",
                "columns.revnue: no column \"revnue\" in the source; columns: month, region, revenue, cost",
            ]
        );
        let s = spec("type: bar\nx: month\ny:\n  - field: region\n    aggregate: count\n");
        assert!(
            check_columns(&s, &sales()).is_empty(),
            "count takes any column"
        );
    }
}
