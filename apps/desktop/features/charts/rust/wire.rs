//! What `chart_table` answers, written once for the generated TypeScript. The parts are the model's
//! own types (`Column`, `DrawnSeries`, `DrawnRow`, `Problem`), which serialize themselves, and
//! `chart:data format=json` prints its `source`, `columns`, `x` and `series` from the same ones.
//! Tauri-free.

use super::chart_file::{ChartSpec, ChartType, Problem};
use super::pipeline::{Sourced, Valid};
use super::series::{DrawnRow, DrawnSeries};
use super::table::{Column, Datum};
use serde::{Deserialize, Serialize, Serializer};

/// A chart as the view draws it, or why it cannot be drawn.
#[derive(Debug, Serialize, specta::Type)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum ChartTable {
    Ready(Box<ChartReady>),
    /// Every problem, each with the key of the file it is about (`y[1].field`; `file`: the file
    /// itself does not read).
    Problems {
        problems: Vec<Problem>,
    },
}

#[derive(Debug, Serialize, specta::Type)]
pub struct ChartReady {
    pub look: ChartLook,
    pub source: ChartSource,
    /// The source's columns.
    pub columns: Vec<Column>,
    /// The column of the x axis.
    pub x: Column,
    pub series: Vec<DrawnSeries>,
    /// At most `series::MAX_ROWS`, each with a value (or none) per series.
    pub rows: Vec<DrawnRow>,
    /// What was left out or renamed, of what the chart names.
    pub warnings: Vec<String>,
}

/// The keys of the file that say how it looks: the web never reads the file.
#[derive(Debug, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ChartLook {
    #[serde(rename = "type")]
    pub kind: ChartType,
    pub stack: bool,
    pub title: Option<String>,
    pub x_label: Option<String>,
    pub y_label: Option<String>,
    pub legend: bool,
}

impl From<&ChartSpec> for ChartLook {
    fn from(s: &ChartSpec) -> ChartLook {
        ChartLook {
            kind: s.kind,
            stack: s.stack,
            title: s.title.clone(),
            x_label: s.x_label.clone(),
            y_label: s.y_label.clone(),
            legend: s.legend,
        }
    }
}

/// Where the data came from.
#[derive(Debug, Serialize, specta::Type)]
pub struct ChartSource {
    /// The link as written in the file.
    pub link: String,
    /// The id of its kind in `source::SOURCES`.
    pub kind: String,
    /// The vault-relative path of the base or the note.
    pub path: String,
}

impl From<&Sourced> for ChartSource {
    fn from(c: &Sourced) -> ChartSource {
        ChartSource {
            link: c.spec.source.clone(),
            kind: c.source.kind.id.to_string(),
            path: c.source.path.clone(),
        }
    }
}

impl From<Result<Valid, Vec<Problem>>> for ChartTable {
    fn from(checked: Result<Valid, Vec<Problem>>) -> ChartTable {
        match checked {
            Err(problems) => ChartTable::Problems { problems },
            Ok(v) => ChartTable::Ready(Box::new(ChartReady {
                look: (&v.chart.spec).into(),
                source: (&v.chart).into(),
                warnings: v.warnings(),
                columns: v.chart.source.table.columns,
                x: v.drawn.x,
                series: v.drawn.series,
                rows: v.drawn.rows,
            })),
        }
    }
}

/// A value as `Datum::json` writes it: a number, a boolean, or text; a date is its ISO text on the
/// local clock (`2026-01-31`, `2026-01-31T10:00:00`), told from text by its column's type.
// Describes `Datum`'s `Serialize`: only the test below, which holds them equal, makes one.
#[derive(Debug, Serialize, Deserialize, specta::Type)]
#[serde(untagged)]
enum DatumWire {
    Number(f64),
    Boolean(bool),
    Text(String),
}

impl Serialize for Datum {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.json().serialize(s)
    }
}

impl specta::Type for Datum {
    fn definition(types: &mut specta::Types) -> specta::datatype::DataType {
        <DatumWire as specta::Type>::definition(types)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_value_is_a_datum_wire_of_its_type_and_round_trips() {
        let date = |ms, has_time| Datum::Date {
            ms,
            has_time,
            later: false,
        };
        for (value, json) in [
            (Datum::Number(5.0), "5"),
            (Datum::Number(1.5), "1.5"),
            (Datum::Bool(true), "true"),
            (Datum::Text("5".into()), "\"5\""),
            (date(86_400_000, false), "\"1970-01-02\""),
            (date(86_400_000, true), "\"1970-01-02T00:00:00\""),
        ] {
            assert_eq!(serde_json::to_string(&value).unwrap(), json);
            let wire: DatumWire = serde_json::from_str(json).unwrap();
            let same = match (&value, &wire) {
                (Datum::Number(a), DatumWire::Number(b)) => a == b,
                (Datum::Bool(a), DatumWire::Boolean(b)) => a == b,
                (Datum::Text(_) | Datum::Date { .. }, DatumWire::Text(b)) => value.text() == *b,
                _ => false,
            };
            assert!(same, "{value:?} is not {wire:?}");
        }
    }
}
