//! How a rename rewrites a chart's link: the `chart` kind's entry in the file-kind registry
//! (`FileKind::links`, ADR 2026-12-21 "let each file kind say how its links are rewritten on a
//! rename", spec `SPECs/link-rewrite-by-file-kind-spec.md`). A chart's one link is its `source`;
//! renaming or moving the note or base it names rewrites it.
//!
//! The rewrite is byte-minimal: the `source` value is found on its line, read, rewritten by the
//! note rewriter (`linkfix::rewrite_text_many`, so aliases, `#^id` and `#View` and the bare or
//! path-qualified form follow the rules of notes) and written back in the quotes it had. Nothing
//! else of the file changes, comments included. A `source` written in a way this cannot find on
//! its line (a block scalar, a flow mapping) is counted as skipped and left alone.

use super::chart_file::ChartFile;
use crate::index::link_rewrite::{LinkRewrite, LinkSource, Referrers, Rewrite, Unparsable};
use crate::relocate::linkfix::rewrite_text_many;

/// The kind's entry: the index holds a chart's link (`Extracted::links`), so its referrers are the
/// backlinks; with the feature off the registry scans by name instead.
pub const LINKS: LinkRewrite = LinkRewrite {
    rewrite,
    referrers: Referrers::Backlinks,
    #[cfg(test)]
    fixture: Some(("Rev.chart", FIXTURE)),
};

/// A chart over `[[Old]]`: the contract fixture (`relocate::tests`).
#[cfg(test)]
pub const FIXTURE: &str = "type: bar\nsource: \"[[Old]]\"\nx: m\ny:\n  - field: v\n";

fn rewrite(s: &LinkSource<'_>) -> Result<Rewrite, Unparsable> {
    let file = ChartFile::parse(s.text).map_err(|_| Unparsable)?;
    let unchanged = |skipped| Rewrite {
        text: s.text.to_string(),
        changed: 0,
        skipped,
    };
    let Some(link) = file.source_link() else {
        return Ok(unchanged(0));
    };
    let r = rewrite_text_many(&link, s.src, s.src_after, s.moves, s.before, s.after);
    if r.changed == 0 {
        return Ok(unchanged(r.skipped));
    }
    let Some(found) = find_source(s.text).filter(|f| f.value == link) else {
        return Ok(unchanged(r.changed + r.skipped));
    };
    let mut text = s.text.to_string();
    text.replace_range(found.start..found.end, &found.style.write(&r.text));
    // what was written reads back as the new link, or nothing is written
    match ChartFile::parse(&text).ok().and_then(|f| f.source_link()) {
        Some(read) if read == r.text => Ok(Rewrite {
            text,
            changed: r.changed,
            skipped: r.skipped,
        }),
        _ => Ok(unchanged(r.changed + r.skipped)),
    }
}

/// How a scalar was quoted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Style {
    Double,
    Single,
    /// `[[x]]` written bare (YAML reads it as a list in a list).
    Bare,
}

impl Style {
    /// `value` in this style; a bare link is written in double quotes, the form Writer writes.
    fn write(self, value: &str) -> String {
        match self {
            Style::Single => format!("'{}'", value.replace('\'', "''")),
            Style::Double | Style::Bare => {
                serde_json::to_string(value).expect("a string serializes")
            }
        }
    }
}

/// The `source` value on its line: its byte span, its style and what it reads as.
#[derive(Debug, PartialEq)]
struct Found {
    start: usize,
    end: usize,
    style: Style,
    value: String,
}

/// The value of the top-level `source:` line, when it is written on that line.
fn find_source(text: &str) -> Option<Found> {
    let body = crate::index::frontmatter::strip_bom(text);
    let mut offset = text.len() - body.len();
    for line in body.split_inclusive('\n') {
        let at = offset;
        offset += line.len();
        let body = line.trim_end_matches(['\n', '\r']);
        let Some(rest) = body.strip_prefix("source") else {
            continue;
        };
        let Some(after) = rest.trim_start_matches([' ', '\t']).strip_prefix(':') else {
            continue;
        };
        let lead = body.len() - after.len();
        let value = after.trim_start_matches([' ', '\t']);
        let start = at + lead + (after.len() - value.len());
        let (len, style) = match value.as_bytes().first()? {
            b'"' => (quoted_len(value, b'"')?, Style::Double),
            b'\'' => (quoted_len(value, b'\'')?, Style::Single),
            b'[' => (value.find("]]")? + 2, Style::Bare),
            _ => return None,
        };
        let raw = &value[..len];
        // the scalar read the way the file is read: the one YAML reader decodes it
        let read = ChartFile::parse(&format!("source: {raw}\n"))
            .ok()?
            .source_link()?;
        return Some(Found {
            start,
            end: start + len,
            style,
            value: read,
        });
    }
    None
}

/// The length of the quoted scalar at the start of `value`, its quotes included.
fn quoted_len(value: &str, quote: u8) -> Option<usize> {
    let b = value.as_bytes();
    let mut i = 1;
    while i < b.len() {
        match b[i] {
            b'\\' if quote == b'"' => i += 2,
            c if c == quote => {
                // `''` inside single quotes is a quote
                if quote == b'\'' && b.get(i + 1) == Some(&b'\'') {
                    i += 2;
                    continue;
                }
                return Some(i + 1);
            }
            _ => i += 1,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::link_rewrite::Moves;
    use crate::index::resolve::PathIndex;

    fn run(text: &str, paths: &[&str], old: &str, new: &str) -> Rewrite {
        let before = PathIndex::from_paths(paths.iter().map(|p| p.to_string()));
        let mut after = before.clone();
        after.remove(old);
        after.insert(new.to_string());
        let moves = Moves::from([(old.to_string(), new.to_string())]);
        rewrite(&LinkSource {
            text,
            src: "Rev.chart",
            src_after: "Rev.chart",
            moves: &moves,
            before: &before,
            after: &after,
        })
        .unwrap()
    }

    const PATHS: &[&str] = &["Budget.md", "Rev.chart", "Projects.base"];

    #[test]
    fn only_the_source_value_changes_in_its_own_quotes() {
        let text = "# revenue by month\ntype: bar\nsource: \"[[Budget#^sales-q3]]\"  # the data\ntitle: see [[Budget]]\nx: m\ny:\n  - field: v\n";
        let r = run(text, PATHS, "Budget.md", "Money/Budget 2026.md");
        assert_eq!(r.changed, 1);
        assert_eq!(
            r.text,
            text.replace("[[Budget#^sales-q3]]", "[[Budget 2026#^sales-q3]]"),
            "the title's link is not the chart's, and the comment stays"
        );
        let single = "source: '[[Budget#^q]]'\r\n";
        assert_eq!(
            run(single, PATHS, "Budget.md", "Other.md").text,
            "source: '[[Other#^q]]'\r\n"
        );
        let bare = "source: [[Budget#^q]]\n";
        assert_eq!(
            run(bare, PATHS, "Budget.md", "Other.md").text,
            "source: \"[[Other#^q]]\"\n"
        );
    }

    #[test]
    fn a_base_view_keeps_its_view_name_and_quotes_are_escaped() {
        let text = "source: \"[[Projects.base#Open by month]]\"\n";
        assert_eq!(
            run(text, PATHS, "Projects.base", "Work/Projects.base").text,
            "source: \"[[Projects.base#Open by month]]\"\n",
            "a bare link that still resolves stays bare"
        );
        let r = run(text, PATHS, "Projects.base", "Say \"hi\".base");
        assert_eq!(
            r.text,
            "source: \"[[Say \\\"hi\\\".base#Open by month]]\"\n"
        );
        assert_eq!(
            ChartFile::parse(&r.text).unwrap().source_link().as_deref(),
            Some("[[Say \"hi\".base#Open by month]]")
        );
        let single = "source: '[[Projects.base#V]]'\n";
        assert_eq!(
            run(single, PATHS, "Projects.base", "It's.base").text,
            "source: '[[It''s.base#V]]'\n"
        );
    }

    #[test]
    fn a_source_it_cannot_find_on_its_line_is_skipped_and_left() {
        let text = "{source: \"[[Budget#^q]]\", type: bar}\n";
        let r = run(text, PATHS, "Budget.md", "Other.md");
        assert_eq!((r.changed, r.skipped, r.text.as_str()), (0, 1, text));
        let block = "source: >-\n  [[Budget#^q]]\n";
        let r = run(block, PATHS, "Budget.md", "Other.md");
        assert_eq!((r.changed, r.skipped), (0, 1));
        // a link elsewhere is not a reason to touch the file
        let other = "source: \"[[Elsewhere#^q]]\"\n";
        assert_eq!(run(other, PATHS, "Budget.md", "Other.md").changed, 0);
        assert!(rewrite(&LinkSource {
            text: "- not a chart\n",
            src: "Rev.chart",
            src_after: "Rev.chart",
            moves: &Moves::new(),
            before: &PathIndex::from_paths(Vec::<String>::new()),
            after: &PathIndex::from_paths(Vec::<String>::new()),
        })
        .is_err());
    }
}
