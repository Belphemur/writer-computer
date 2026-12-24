//! The `chart` file kind (ADR 2026-11-18 "let features contribute file kinds and text extractors
//! to search"): a `.chart` file is found by its title, and its `source` is reported as its link
//! (`Extracted::links`), so a chart is in the backlinks of its note or base and in the graph.

use super::chart_file::{ChartFile, SUFFIX};
use super::link_rewrite;
use crate::code_files as cf;
use crate::index::kinds::{Extract, ExtractError, Extracted, FileKind, Gate, IndexAs, TextSource};
use std::path::Path;

/// The kinds of this feature, for `Feature::file_kinds`.
pub static KINDS: [FileKind; 1] = [FileKind {
    id: "chart",
    label: "Charts",
    icon: "ChartBarLineIcon",
    matches: &[SUFFIX],
    names: None,
    listed_by: Gate::Feature("charts"),
    content_by: Gate::Feature("charts"),
    scoped: false,
    path_rule: None,
    index_as: IndexAs::Full,
    text: TextSource::Stored,
    extract: Some(Extract {
        run: extract,
        max_bytes,
    }),
    links: Some(link_rewrite::LINKS),
}];

/// Charts above this are named only (the read guard of code files).
fn max_bytes() -> u64 {
    cf::max_read_bytes()
}

/// A chart is found by its title, and links its `source`. A file that is not a YAML mapping is
/// named only; a chart with other problems still reports its source.
fn extract(_path: &Path, bytes: &[u8]) -> Result<Extracted, ExtractError> {
    let text = std::str::from_utf8(bytes).map_err(|_| ExtractError::NotText)?;
    let file = ChartFile::parse(text).map_err(|_| ExtractError::Malformed)?;
    Ok(Extracted {
        title: None,
        body: file.title().unwrap_or_default(),
        links: file.source_link().into_iter().collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_extractor_reports_the_source_and_the_title() {
        let out = extract(
            Path::new("R.chart"),
            b"type: nope\ntitle: Revenue\nsource: \"[[Budget#^q]]\"\n",
        )
        .unwrap();
        assert_eq!(
            out.links,
            ["[[Budget#^q]]"],
            "a chart with problems still links"
        );
        assert_eq!(out.body, "Revenue");
        assert_eq!(
            extract(Path::new("R.chart"), b"- a list"),
            Err(ExtractError::Malformed)
        );
        assert_eq!(
            extract(Path::new("R.chart"), &[0xff, 0xfe]),
            Err(ExtractError::NotText)
        );
    }
}
