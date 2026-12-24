//! From a chart's file to what it draws, in one place: read the file ([`load`]), check it against
//! its source ([`read`]), draw it ([`validate`] does both). The `chart:*` commands and the view's
//! `chart_table` both take this road, so `chart:data` and the view never disagree. Tauri-free.

use super::chart_file::{ChartFile, ChartSpec, Checked, Problem};
use super::series::{self, Drawn};
use super::source::{self, Resolved, SourceEnv};
use crate::code_files::read_text_guarded;
use std::path::Path;

/// A chart's file and its text, read with the size guard of every opened file. The error says what
/// is wrong with the file, without its path.
pub fn load(abs: &Path) -> Result<(ChartFile, String), String> {
    let text = read_text_guarded(abs).map_err(|e| e.to_string())?;
    Ok((ChartFile::parse(&text)?, text))
}

/// A chart whose file and columns are right, with its source's rows: not drawn yet.
#[derive(Debug)]
pub struct Sourced {
    pub spec: ChartSpec,
    pub source: Resolved,
    /// The warnings of the file.
    pub of_file: Vec<String>,
}

impl Sourced {
    /// The warnings, in the order of the pipeline: the file's, the source's (only those about a
    /// column the spec names, unless `all`; one about the whole source always) and the drawing's.
    pub fn warnings(&self, all: bool, drawn: Option<&Drawn>) -> Vec<String> {
        let table = &self.source.table;
        let named = |i: usize| self.spec.names_column(&table.columns[i].name);
        let of_source = table
            .warnings
            .iter()
            .filter(|w| all || w.column.is_none_or(named))
            .map(|w| &w.text);
        self.of_file
            .iter()
            .chain(of_source)
            .chain(drawn.iter().flat_map(|d| &d.warnings))
            .cloned()
            .collect()
    }
}

/// A chart that draws.
#[derive(Debug)]
pub struct Valid {
    pub chart: Sourced,
    pub drawn: Drawn,
}

impl Valid {
    /// [`Sourced::warnings`] about what the chart names.
    pub fn warnings(&self) -> Vec<String> {
        self.chart.warnings(false, Some(&self.drawn))
    }
}

/// Checks `file` against its source: every problem (`problems`, the caller's own, then the file's,
/// then the source's and the columns'), or the chart with its source's rows.
pub fn read(
    env: &SourceEnv<'_>,
    file: &ChartFile,
    mut problems: Vec<Problem>,
) -> Result<Sourced, Vec<Problem>> {
    let Checked {
        spec,
        problems: own,
        warnings: of_file,
    } = file.check();
    // a wrong source is told once; with any other problem the source is still asked about columns
    let source_ok = !own.iter().any(|p| p.key == "source");
    problems.extend(own);
    if !source_ok {
        return Err(problems);
    }
    match source::resolve(env, &spec.source, &spec.columns) {
        Err(m) => problems.push(Problem::new("source", m)),
        Ok(source) => {
            problems.extend(series::check_columns(&spec, &source.table));
            if problems.is_empty() {
                return Ok(Sourced {
                    spec,
                    source,
                    of_file,
                });
            }
        }
    }
    Err(problems)
}

/// [`read`], then drawn: a chart with more points than one draws is a problem too.
pub fn validate(
    env: &SourceEnv<'_>,
    file: &ChartFile,
    problems: Vec<Problem>,
) -> Result<Valid, Vec<Problem>> {
    let chart = read(env, file, problems)?;
    let drawn = series::draw(&chart.spec, &chart.source.table).map_err(|p| vec![p])?;
    Ok(Valid { chart, drawn })
}
