//! Where a chart's data comes from (`SPECs/charts-spec.md` "Sources"): one registry,
//! [`SOURCES`], each entry a kind of link, how its file is found and how its rows are read into a
//! [`RawTable`]. The chart code never knows which source it reads: every one goes through
//! [`table::type_table`] to the one table model. A new source (a CSV file) is one entry here.
//!
//! - A base's view (`[[Projects.base#Open by month]]`) runs through the core Bases engine
//!   (`index::bases_source::run_base_view`), with the `bases` feature on or off.
//! - A note's table (`[[Budget#^sales-q3]]`) is read from the saved note by the one Rust table
//!   reader (`md_table::read_table_by_block_id`).
//!
//! Tauri-free: the CLI and the app hand it the vault, the index and the clock.

use super::table::{self, ColumnType, Datum, RawCell, RawRow, RawTable, Table};
use crate::bases::context::Clock;
use crate::bases::document::Document;
use crate::bases::value::Value;
use crate::index::bases_source::run_base_view;
use crate::index::Index;
use std::path::Path;
use std::sync::Arc;

/// What a source needs from the outside.
pub struct SourceEnv<'a> {
    pub root: &'a Path,
    pub index: &'a Arc<Index>,
    pub clock: &'a dyn Clock,
    /// The chart's vault-relative path: its link resolves from there.
    pub from: &'a str,
}

/// A chart's `source`, taken apart: the target as written and its `#` part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pointer {
    pub link: String,
    pub target: String,
    pub sub: Option<String>,
}

/// One kind of source.
pub struct SourceKind {
    /// What `chart:read` and `chart:data` call it.
    pub id: &'static str,
    /// What a message calls it, and the form of its link.
    pub label: &'static str,
    pub form: &'static str,
    /// Is the link one of this kind's?
    pub claims: fn(&Pointer) -> bool,
    /// The vault-relative path of the file the link names.
    pub locate: fn(&SourceEnv<'_>, &Pointer) -> Result<String, String>,
    /// The rows of that file the link names.
    pub read: fn(&SourceEnv<'_>, &Pointer, &str) -> Result<RawTable, String>,
}

/// Every source, in the order a link is offered to them.
pub static SOURCES: &[SourceKind] = &[
    SourceKind {
        id: "base",
        label: "a base's view",
        form: "[[x.base#View]]",
        claims: |p| p.target.to_lowercase().ends_with(".base"),
        locate: locate_base,
        read: read_base,
    },
    SourceKind {
        id: "table",
        label: "a note's table",
        form: "[[Note#^id]]",
        claims: |p| p.sub.as_deref().is_some_and(|s| s.starts_with('^')),
        locate: locate_note,
        read: read_note_table,
    },
];

/// `a base's view [[x.base#View]] or a note's table [[Note#^id]]`: what a message offers.
pub fn forms() -> String {
    SOURCES
        .iter()
        .map(|s| format!("{} {}", s.label, s.form))
        .collect::<Vec<_>>()
        .join(" or ")
}

/// The link taken apart, when it is one wiki link.
pub fn pointer(link: &str) -> Result<Pointer, String> {
    let parsed = crate::index::markdown::parse_whole_wikilink(link)
        .filter(|p| !p.raw.is_empty())
        .ok_or_else(|| format!("{link} is not one wiki link to a file; give {}", forms()))?;
    Ok(Pointer {
        link: link.trim().to_string(),
        target: parsed.raw,
        sub: parsed.subpath,
    })
}

/// The kind of source that reads the link.
pub fn kind_of(p: &Pointer) -> Option<&'static SourceKind> {
    SOURCES.iter().find(|s| (s.claims)(p))
}

/// Is the link one a source reads? The check of the file's `source` key, without the vault.
pub fn check_link(link: &str) -> Result<(), String> {
    let p = pointer(link)?;
    kind_of(&p).map(|_| ()).ok_or_else(|| {
        format!(
            "{} names neither {}",
            p.link,
            forms().replace(" or ", " nor ")
        )
    })
}

/// The link's kind and the file it names.
pub fn locate(env: &SourceEnv<'_>, link: &str) -> Result<(&'static SourceKind, String), String> {
    let p = pointer(link)?;
    let kind = kind_of(&p).ok_or_else(|| check_link(link).unwrap_err())?;
    Ok((kind, (kind.locate)(env, &p)?))
}

/// What a link resolves to: its kind, the file, and its rows in the table model.
pub struct Resolved {
    pub kind: &'static SourceKind,
    pub path: String,
    pub table: Table,
}

/// Reads the source of `link` into the table model, typed with `overrides`.
pub fn resolve(
    env: &SourceEnv<'_>,
    link: &str,
    overrides: &[(String, ColumnType)],
) -> Result<Resolved, String> {
    let p = pointer(link)?;
    let (kind, path) = locate(env, link)?;
    let raw = (kind.read)(env, &p, &path)?;
    Ok(Resolved {
        kind,
        path,
        table: table::type_table(raw, overrides, env.clock.zone()),
    })
}

fn locate_base(env: &SourceEnv<'_>, p: &Pointer) -> Result<String, String> {
    if let Some(rel) = env
        .index
        .resolve_link(env.from, &p.target)
        .map_err(|e| e.to_string())?
    {
        return Ok(rel);
    }
    // a base the index cannot resolve (it holds no row for it) is read as a path from the vault's
    // root
    match crate::vault_ops::confine(env.root, &p.target) {
        Ok(c) if c.abs.is_file() => Ok(c.rel),
        _ => Err(format!("no base \"{}\" in the vault", p.target)),
    }
}

fn read_base(env: &SourceEnv<'_>, p: &Pointer, path: &str) -> Result<RawTable, String> {
    let abs = crate::vault_ops::confine(env.root, path)
        .map_err(|e| e.to_string())?
        .abs;
    let text = crate::vault_ops::read_text(&abs).map_err(|e| format!("{path}: {e}"))?;
    let doc = Document::parse(&text).map_err(|e| format!("{path}: {e}"))?;
    // `this` is the base, when the index lists it (not while the bases feature is off)
    let this = env
        .index
        .get_file(path)
        .map_err(|e| e.to_string())?
        .map(|_| path);
    let result = run_base_view(env.index, &doc, p.sub.as_deref(), this, env.clock)
        .map_err(|e| format!("{path}: {e}"))?;
    if let Some(e) = &result.error {
        let mut msg = format!("{path}: {}", e.message);
        if let Some(x) = &e.expression {
            msg.push_str(&format!(" (in `{x}`)"));
        }
        return Err(msg);
    }
    let mut warnings: Vec<String> = result
        .warnings
        .iter()
        .map(|w| format!("{path}: {w}"))
        .collect();
    let columns: Vec<String> = result.columns.iter().map(|c| c.key.clone()).collect();
    let rows = result
        .rows
        .iter()
        .map(|row| RawRow {
            label: match row.line {
                Some(l) => format!("{}:{l}", row.path),
                None => row.path.clone(),
            },
            cells: row
                .cells
                .iter()
                .zip(&columns)
                .map(|(cell, col)| match &cell.value {
                    Value::Error(e) => {
                        warnings.push(format!("{}, {col}: {}; left out", row.path, e.message));
                        RawCell::Empty
                    }
                    v => base_cell(v, &cell.display),
                })
                .collect(),
        })
        .collect();
    Ok(RawTable {
        columns,
        rows,
        warnings,
    })
}

/// A value of the Bases engine as a cell: its type kept (a text property stays text); a list, a
/// link or a file is its text.
fn base_cell(v: &Value, display: &str) -> RawCell {
    match v {
        Value::Null => RawCell::Empty,
        Value::Bool(b) => RawCell::Value(Datum::Bool(*b)),
        Value::Number(n) if n.is_finite() => RawCell::Value(Datum::Number(*n)),
        Value::Date(d) => RawCell::Value(Datum::Date {
            ms: d.ms,
            has_time: d.has_time,
        }),
        Value::List(l) if l.is_empty() => RawCell::Empty,
        _ if display.trim().is_empty() => RawCell::Empty,
        _ => RawCell::Value(Datum::Text(display.to_string())),
    }
}

fn locate_note(env: &SourceEnv<'_>, p: &Pointer) -> Result<String, String> {
    env.index
        .resolve_link(env.from, &p.target)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("no note \"{}\" in the vault", p.target))
}

fn read_note_table(env: &SourceEnv<'_>, p: &Pointer, path: &str) -> Result<RawTable, String> {
    let id = p.sub.as_deref().unwrap_or_default().trim_start_matches('^');
    let table = crate::md_table::read_table_by_block_id(env.root, path, id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| match names_a_block(env.root, path, id) {
            true => format!(
                "`^{id}` in {} is not on a table; a chart reads the table an id names (the table, a blank line, then `^{id}`)",
                p.target
            ),
            false => format!("No table `^{id}` in {}", p.target),
        })?;
    Ok(RawTable {
        columns: table.header.iter().map(cell_text).collect(),
        rows: table
            .rows
            .iter()
            .enumerate()
            .map(|(i, row)| RawRow {
                label: format!("row {}", i + 1),
                cells: row
                    .iter()
                    .map(|c| match cell_text(c) {
                        t if t.is_empty() => RawCell::Empty,
                        t => RawCell::Text(t),
                    })
                    .collect(),
            })
            .collect(),
        warnings: Vec::new(),
    })
}

/// Does some line of the note end with `^id` (a paragraph's or a list item's id, or an id line that
/// names no table)? What tells "not on a table" from "no such id".
fn names_a_block(root: &Path, path: &str, id: &str) -> bool {
    let Ok(c) = crate::vault_ops::confine(root, path) else {
        return false;
    };
    let Ok(text) = crate::code_files::read_text_guarded(&c.abs) else {
        return false;
    };
    let want = format!("^{}", id.to_lowercase());
    text.lines().any(|l| {
        let l = l.trim_end().to_lowercase();
        l.strip_suffix(&want)
            .is_some_and(|before| before.is_empty() || before.ends_with([' ', '\t']))
    })
}

/// The text of a note table's cell as a chart reads it, a header's included: the cell's plain text
/// (`md_table::plain_text`: links as their label, emphasis and code marks gone) with its
/// underscores kept. `plain_text` takes an underscore for emphasis, so `unit_price` would read
/// `unitprice` and a chart could not name the column it sees (`SPECs/charts-spec.md`, "Column
/// names"); a chart keeps every underscore, `_emphasis_` included.
pub fn cell_text(cell: &crate::md_table::Cell) -> String {
    const KEEP: char = '\u{E000}';
    if cell.source.contains(KEEP) {
        return cell.text.clone();
    }
    crate::md_table::plain_text(&cell.source.replace('_', &KEEP.to_string())).replace(KEEP, "_")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_is_claimed_by_one_source_or_refused_with_the_forms() {
        let kind = |l: &str| kind_of(&pointer(l).unwrap()).map(|k| k.id);
        assert_eq!(kind("[[Projects.base#Open by month]]"), Some("base"));
        assert_eq!(kind("[[Projects.base]]"), Some("base"));
        assert_eq!(kind("[[Budget#^sales-q3]]"), Some("table"));
        assert_eq!(kind("[[Budget#Heading]]"), None);
        assert_eq!(
            check_link("[[Budget#Heading]]").unwrap_err(),
            "[[Budget#Heading]] names neither a base's view [[x.base#View]] nor a note's table [[Note#^id]]"
        );
        assert!(check_link("[[A]] and [[B]]")
            .unwrap_err()
            .contains("not one wiki link"));
        assert!(check_link("[[#^id]]")
            .unwrap_err()
            .contains("not one wiki link to a file"));
        let p = pointer("[[Projects.base#Open by month|alias]]").unwrap();
        assert_eq!(
            (p.target.as_str(), p.sub.as_deref()),
            ("Projects.base", Some("Open by month"))
        );
    }

    #[test]
    fn a_cell_keeps_its_underscores_and_drops_other_marks() {
        let cell = |s: &str| crate::md_table::Cell {
            source: s.into(),
            text: crate::md_table::plain_text(s),
        };
        for (source, want) in [
            ("unit_price", "unit_price"),
            ("**Revenue**", "Revenue"),
            ("`code`", "code"),
            ("[[my_note|Sales]]", "Sales"),
            ("[[my_note]]", "my_note"),
            ("a \\| b", "a | b"),
        ] {
            assert_eq!(cell_text(&cell(source)), want, "{source}");
        }
        assert_eq!(
            cell(" unit_price").text,
            "unitprice",
            "the shared reader, for the record"
        );
    }
}
