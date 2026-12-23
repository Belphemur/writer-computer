//! From a chart's file to what it draws, in one place: read the file ([`load`]), check it against
//! its source ([`validate`]). The `chart:*` commands and the view's `chart_table` both take this
//! road, so `chart:data` and the view never disagree. Tauri-free.

use super::chart_file::{ChartFile, ChartSpec, Checked, Problem};
use super::series::{self, ChartData};
use super::source::{self, SourceEnv};
use crate::code_files::read_text_guarded;
use std::path::Path;

/// A chart's file and its text, read with the size guard of every opened file. The error says what
/// is wrong with the file, without its path.
pub fn load(abs: &Path) -> Result<(ChartFile, String), String> {
    let text = read_text_guarded(abs).map_err(|e| e.to_string())?;
    Ok((ChartFile::parse(&text)?, text))
}

/// A chart that draws: its spec and its data, with the warnings of both.
#[derive(Debug)]
pub struct Valid {
    pub spec: ChartSpec,
    pub data: ChartData,
    /// The warnings of the file.
    pub of_file: Vec<String>,
}

impl Valid {
    /// The warnings, in the order of the pipeline: the file's, the source's (only those about a
    /// column the spec names, unless `all`; one about the whole source always) and the drawing's.
    pub fn warnings(&self, all: bool) -> Vec<String> {
        let table = &self.data.table;
        let named = |i: usize| self.spec.names_column(&table.columns[i].name);
        let of_source = table
            .warnings
            .iter()
            .filter(|w| all || w.column.is_none_or(named))
            .map(|w| &w.text);
        self.of_file
            .iter()
            .chain(of_source)
            .chain(&self.data.drawn.warnings)
            .cloned()
            .collect()
    }
}

/// Checks `file` against its source: every problem (`problems`, the caller's own, then the file's,
/// then the source's and the columns'), or the chart with its data.
pub fn validate(
    env: &SourceEnv<'_>,
    file: &ChartFile,
    mut problems: Vec<Problem>,
) -> Result<Valid, Vec<Problem>> {
    let Checked {
        spec,
        problems: own,
        warnings: of_file,
    } = file.check();
    let source_ok = !spec.source.is_empty() && !own.iter().any(|p| p.key == "source");
    problems.extend(own);
    if problems.is_empty() {
        return series::chart_data(env, &spec).map(|data| Valid {
            spec,
            data,
            of_file,
        });
    }
    // the file has problems: still list what the source says about its columns
    if source_ok {
        match source::resolve(env, &spec.source, &spec.columns) {
            Ok(r) => problems.extend(series::check_columns(&spec, &r.table)),
            Err(m) => problems.push(Problem::new("source", m)),
        }
    }
    Err(problems)
}
