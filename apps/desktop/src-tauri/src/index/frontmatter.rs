//! Frontmatter extraction and typed property rows.

use super::markdown::{self, ParsedLink};
use super::yaml::{self, YNode};

pub struct Split<'a> {
    /// Text between the fences, without the fences (None: no frontmatter).
    pub fm: Option<&'a str>,
    /// Byte offset where the body starts.
    pub body_start: usize,
    /// 1-based line number of the first body line.
    pub body_first_line: u32,
}

fn is_fence(line: &str, closing: bool) -> bool {
    let t = line.trim_end_matches(['\r', ' ', '\t']);
    t == "---" || (closing && t == "...")
}

/// The TS twin's frontmatter closing-fence rule (`chat-note.ts` `FM_RE`): the closing line is
/// `---` followed only by spaces or tabs (`...` never closes, and a `---`-prefixed content line
/// is not a fence). `rest` is the text right after the opening `---\n` (already normalized to
/// `\n` line endings): returns the byte offset of the `\n` that ends the frontmatter (so
/// `&rest[..end]` is the block, matching the TS capture), `None` when no such line closes.
pub(crate) fn ts_closing_fence_end(rest: &str) -> Option<usize> {
    let mut line_start = 0;
    loop {
        let rel_nl = rest[line_start..].find('\n');
        let line_end = rel_nl.map_or(rest.len(), |i| line_start + i);
        let line = &rest[line_start..line_end];
        // the fence must itself follow a `\n`: `---\n---` (empty block) is not valid in `FM_RE`
        if line_start > 0 && line.trim_end_matches([' ', '\t']) == "---" {
            return Some(line_start - 1);
        }
        match rel_nl {
            Some(_) => line_start = line_end + 1,
            None => return None,
        }
    }
}

/// Split `content` into frontmatter and body. A leading BOM is skipped and CRLF
/// is tolerated. The block must open with `---` on the first line and close
/// with a `---` (or `...`) line; an unterminated block is not frontmatter
/// (a leading horizontal rule is common).
pub fn split(content: &str) -> Split<'_> {
    let bom = if content.starts_with('\u{feff}') {
        3
    } else {
        0
    };
    let text = &content[bom..];
    let none = Split {
        fm: None,
        body_start: bom,
        body_first_line: 1,
    };
    let first_end = text.find('\n').unwrap_or(text.len());
    if !is_fence(&text[..first_end], false) {
        return none;
    }
    let mut offset = first_end + 1;
    let mut line_no = 2u32;
    while offset <= text.len() {
        let rest = &text[offset.min(text.len())..];
        if rest.is_empty() {
            return none;
        }
        let end = rest.find('\n').unwrap_or(rest.len());
        let line = &rest[..end];
        if is_fence(line, true) {
            let fm = &text[first_end + 1..offset];
            let body_start = bom + (offset + end + 1).min(text.len());
            return Split {
                fm: Some(fm),
                body_start,
                body_first_line: line_no + 1,
            };
        }
        offset += end + 1;
        line_no += 1;
    }
    none
}

/// `text` without the byte order mark some editors write first.
pub fn strip_bom(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

/// `content` opens a `---` block it never closes: [`split`] reads none, but the text is not a
/// plain body either (a caller that rewrites front matter must leave it as it is).
pub fn is_unterminated(content: &str) -> bool {
    let text = strip_bom(content);
    let first = text.split('\n').next().unwrap_or("");
    is_fence(first, false) && split(content).fm.is_none()
}

/// Byte layout of a frontmatter block, for surgical edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FmSpan {
    /// Offset of the opening fence line (after a BOM).
    pub open_start: usize,
    /// First byte of the frontmatter content (after the opening fence line).
    pub fm_start: usize,
    /// First byte of the closing fence line (= end of the content).
    pub fm_end: usize,
}

/// Locate the frontmatter block with the same rules as [`split`].
pub fn fm_span(content: &str) -> Option<FmSpan> {
    let bom = if content.starts_with('\u{feff}') {
        3
    } else {
        0
    };
    let text = &content[bom..];
    let first_end = text.find('\n').unwrap_or(text.len());
    if !is_fence(&text[..first_end], false) {
        return None;
    }
    let mut offset = first_end + 1;
    while offset < text.len() {
        let rest = &text[offset..];
        let end = rest.find('\n').unwrap_or(rest.len());
        if is_fence(&rest[..end], true) {
            return Some(FmSpan {
                open_start: bom,
                fm_start: bom + first_end + 1,
                fm_end: bom + offset,
            });
        }
        offset += end + 1;
    }
    None
}

#[derive(Debug, Clone, PartialEq)]
pub struct PropRow {
    pub key: String,
    pub vtype: &'static str,
    pub v_text: Option<String>,
    pub v_num: Option<f64>,
    pub v_date: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ItemRow {
    pub key: String,
    pub idx: u32,
    pub vtype: &'static str,
    pub v_text: Option<String>,
    pub link_target: Option<String>,
}

/// A link found in a frontmatter value, with the property it sits in.
#[derive(Debug, Clone, PartialEq)]
pub struct FmLink {
    pub link: ParsedLink,
    /// The property key (nested keys joined with `.`). In a block that does not parse it is the
    /// top-level key of the line holding the link, when one can be told.
    pub label: Option<String>,
    /// 1-based line inside the frontmatter text (the first line after the opening fence is 1);
    /// the line of the top-level key for parsed values. `None` when unknown.
    pub line: Option<u32>,
}

/// Top-level `key:` lines of a frontmatter text: `(1-based line, key)`. A heuristic that reads
/// only the line shape (column 0, not a comment or a list item); it is used for the line of a
/// link and for the label when the YAML does not parse.
fn key_lines(text: &str) -> Vec<(u32, String)> {
    let mut out = Vec::new();
    for (i, line) in text.split('\n').enumerate() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.starts_with([' ', '\t', '#', '-']) {
            continue;
        }
        let Some((key, _)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim().trim_matches(['"', '\'']);
        if !key.is_empty() {
            out.push((i as u32 + 1, key.to_string()));
        }
    }
    out
}

/// Links of one value, labelled and located; walks the value in document order.
fn collect_links(
    node: &YNode,
    path: &mut Vec<String>,
    keys: &[(u32, String)],
    out: &mut Vec<FmLink>,
) {
    match node {
        YNode::Str { s, .. } => {
            let label = (!path.is_empty()).then(|| path.join("."));
            let line = path
                .first()
                .and_then(|top| keys.iter().find(|(_, k)| k == top).map(|(line, _)| *line));
            out.extend(markdown::scan_links(s).into_iter().map(|link| FmLink {
                link,
                label: label.clone(),
                line,
            }));
        }
        YNode::Seq(items) => items.iter().for_each(|n| collect_links(n, path, keys, out)),
        YNode::Map(pairs) => {
            for (key, value) in pairs {
                path.push(key.clone());
                collect_links(value, path, keys, out);
                path.pop();
            }
        }
        _ => {}
    }
}

/// Links of a frontmatter text that does not parse: every link in the text, labelled by the
/// nearest top-level key above it.
fn scan_unparsed_links(text: &str, keys: &[(u32, String)]) -> Vec<FmLink> {
    markdown::scan_links(text)
        .into_iter()
        .map(|link| {
            let line = 1 + text[..link.span.0].matches('\n').count() as u32;
            let key = keys.iter().rev().find(|(l, _)| *l <= line);
            FmLink {
                link,
                label: key.map(|(_, k)| k.clone()),
                line: Some(line),
            }
        })
        .collect()
}

#[derive(Debug, Default)]
pub struct FrontmatterData {
    pub json: Option<String>,
    pub error: Option<String>,
    pub props: Vec<PropRow>,
    pub items: Vec<ItemRow>,
    /// Raw `tags` strings (before normalisation).
    pub tags: Vec<String>,
    pub links: Vec<FmLink>,
}

pub fn vtype(node: &YNode) -> &'static str {
    match node {
        YNode::Null => "null",
        YNode::Bool(_) => "bool",
        YNode::Int(_) | YNode::Float(_) => "number",
        YNode::Date { .. } => "date",
        YNode::DateTime { .. } => "datetime",
        YNode::Seq(_) => "list",
        YNode::Map(_) => "object",
        YNode::Str { s, .. } => {
            if markdown::parse_whole_wikilink(s).is_some() {
                "link"
            } else {
                "text"
            }
        }
    }
}

fn scalar_text(node: &YNode) -> Option<String> {
    match node {
        YNode::Null | YNode::Seq(_) | YNode::Map(_) => None,
        YNode::Bool(b) => Some(b.to_string()),
        YNode::Int(i) => Some(i.to_string()),
        YNode::Float(f) => Some(f.to_string()),
        YNode::Str { s, .. } | YNode::Date { raw: s, .. } | YNode::DateTime { raw: s, .. } => {
            Some(s.clone())
        }
    }
}

fn scalar_num(node: &YNode) -> Option<f64> {
    match node {
        YNode::Int(i) => Some(*i as f64),
        YNode::Float(f) => Some(*f),
        _ => None,
    }
}

fn scalar_date(node: &YNode) -> Option<i64> {
    match node {
        YNode::Date { ms, .. } | YNode::DateTime { ms, .. } => Some(*ms),
        _ => None,
    }
}

/// Split a `tags` value into raw tag strings. Accepts a list or a comma/space
/// separated string; leading `#` is stripped by the caller.
fn raw_tags(node: &YNode) -> Vec<String> {
    let mut out = Vec::new();
    match node {
        YNode::Seq(items) => {
            for item in items {
                if let Some(t) = scalar_text(item) {
                    out.extend(split_tag_string(&t));
                }
            }
        }
        other => {
            if let Some(t) = scalar_text(other) {
                out.extend(split_tag_string(&t));
            }
        }
    }
    out
}

fn split_tag_string(s: &str) -> Vec<String> {
    s.split(|c: char| c == ',' || c.is_whitespace())
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect()
}

/// The link `[[x]]` a value is when it was written without quotes: a flow list holding a flow list
/// holding `x`. The one reading of that shape, for front matter and for any other YAML Writer
/// reads links from (a chart's `source`).
pub(crate) fn unquoted_link(node: &YNode) -> Option<String> {
    let YNode::Seq(outer) = node else { return None };
    let [YNode::Seq(inner)] = outer.as_slice() else {
        return None;
    };
    let [YNode::Str { s, .. }] = inner.as_slice() else {
        return None;
    };
    Some(format!("[[{s}]]"))
}

/// `[[Note]]` written without quotes is a flow list holding a flow list holding `Note`. Obsidian
/// reads that shape as the link, so the index does too: such a value, or such a list item (the
/// `- [[x]]` line), becomes the string `[[x]]`. Writer itself always writes the quoted form.
fn fold_unquoted_links(node: YNode) -> YNode {
    fn as_link(node: &YNode) -> Option<YNode> {
        unquoted_link(node).map(|s| YNode::Str { s, quoted: false })
    }
    fn fold_value(value: YNode) -> YNode {
        if let Some(link) = as_link(&value) {
            return link;
        }
        match value {
            YNode::Seq(items) => YNode::Seq(
                items
                    .into_iter()
                    .map(|i| as_link(&i).unwrap_or(i))
                    .collect(),
            ),
            other => other,
        }
    }
    match node {
        YNode::Map(pairs) => {
            YNode::Map(pairs.into_iter().map(|(k, v)| (k, fold_value(v))).collect())
        }
        other => other,
    }
}

pub fn parse_frontmatter(text: &str) -> FrontmatterData {
    parse_frontmatter_with(text, yaml::parse)
}

/// The chat note's frontmatter parse: the TS twin's strict `yaml.parse` semantics (YAML 1.2 core
/// scalars, duplicate keys and multiple documents refused).
pub fn parse_frontmatter_chat(text: &str) -> FrontmatterData {
    parse_frontmatter_with(text, yaml::parse_chat)
}

fn parse_frontmatter_with(
    text: &str,
    parse: fn(&str) -> Result<Option<YNode>, String>,
) -> FrontmatterData {
    let mut data = FrontmatterData::default();
    let node = match parse(text) {
        Ok(None) => YNode::Map(Vec::new()),
        Ok(Some(n)) => n,
        Err(e) => {
            data.error = Some(e);
            // Best effort so links in a broken block still count.
            data.links = scan_unparsed_links(text, &key_lines(text));
            return data;
        }
    };
    let node = fold_unquoted_links(node);
    let YNode::Map(pairs) = &node else {
        data.error = Some("frontmatter is not a mapping".to_string());
        return data;
    };
    data.json = Some(node.to_json().to_string());

    for (key, value) in pairs {
        let vt = vtype(value);
        let mut row = PropRow {
            key: key.clone(),
            vtype: vt,
            v_text: None,
            v_num: scalar_num(value),
            v_date: scalar_date(value),
        };
        match value {
            YNode::Seq(items) => {
                for (idx, item) in items.iter().enumerate() {
                    let item_type = vtype(item);
                    let link_target = match item {
                        YNode::Str { s, .. } => markdown::parse_whole_wikilink(s).map(|l| l.raw),
                        _ => None,
                    };
                    let v_text = match item {
                        YNode::Seq(_) | YNode::Map(_) => Some(item.to_json().to_string()),
                        other => scalar_text(other),
                    };
                    data.items.push(ItemRow {
                        key: key.clone(),
                        idx: idx as u32,
                        vtype: item_type,
                        v_text,
                        link_target,
                    });
                }
            }
            YNode::Map(_) => row.v_text = Some(value.to_json().to_string()),
            other => row.v_text = scalar_text(other),
        }
        data.props.push(row);

        if key.eq_ignore_ascii_case("tags") || key.eq_ignore_ascii_case("tag") {
            data.tags.extend(raw_tags(value));
        }
    }

    collect_links(&node, &mut Vec::new(), &key_lines(text), &mut data.links);
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unquoted_wikilinks_are_read_as_links_like_obsidian() {
        let d = parse_frontmatter(
            "one: [[A]]\nmany:\n  - [[B]]\n  - \"[[C|c]]\"\n  - plain\nreal: [[a, b], x]\n",
        );
        let ty = |k: &str| d.props.iter().find(|p| p.key == k).unwrap().vtype;
        assert_eq!(ty("one"), "link");
        assert_eq!(ty("many"), "list");
        let items: Vec<_> = d.items.iter().filter(|i| i.key == "many").collect();
        assert_eq!(items[0].vtype, "link");
        assert_eq!(items[0].link_target.as_deref(), Some("B"));
        assert_eq!(items[1].vtype, "link");
        assert_eq!(items[2].vtype, "text");
        assert_eq!(ty("real"), "list", "a real nested list stays a list");
        assert!(d.links.iter().any(|l| l.link.raw == "A"));
    }

    #[test]
    fn ts_closing_fence_is_a_dash_line_not_a_prefix_or_dots() {
        assert_eq!(ts_closing_fence_end("a: 1\n---\nbody"), Some(4));
        assert_eq!(ts_closing_fence_end("a: 1\n---  \t\nbody"), Some(4));
        assert_eq!(ts_closing_fence_end("a: 1\n---"), Some(4));
        assert_eq!(ts_closing_fence_end("\n---\nbody"), Some(0));
        let prefixed = "a: 1\n---x: 2\ntags:\n  - k\n---\nbody";
        assert_eq!(ts_closing_fence_end(prefixed), Some(24));
        assert_eq!(&prefixed[..24], "a: 1\n---x: 2\ntags:\n  - k");
        assert_eq!(ts_closing_fence_end("a: 1\n...\nbody"), None);
        assert_eq!(ts_closing_fence_end("---\nbody"), None);
    }

    #[test]
    fn split_handles_bom_crlf_and_missing_close() {
        let s = split("\u{feff}---\r\ntitle: a\r\n---\r\nbody\r\n");
        assert_eq!(s.fm.unwrap().trim(), "title: a");
        assert_eq!(
            &"\u{feff}---\r\ntitle: a\r\n---\r\nbody\r\n"[s.body_start..],
            "body\r\n"
        );
        assert_eq!(s.body_first_line, 4);
        assert!(split("---\ntitle: a\nbody").fm.is_none());
        assert!(split("no fm\n---\na\n---\n").fm.is_none());
        let empty = split("---\n---\ntext");
        assert_eq!(empty.fm, Some(""));
        assert_eq!(empty.body_first_line, 3);
        assert!(split("").fm.is_none());
    }

    #[test]
    fn props_are_typed() {
        let d = parse_frontmatter(
            "status: done\nn: 3\nd: 2024-01-05\nq: \"2024-01-05\"\nlink: \"[[A|x]]\"\nrel:\n  - \"[[B]]\"\n  - plain\n  - 4\nobj:\n  a: 1\nempty:\ntags: a, b/c\n",
        );
        let ty = |k: &str| d.props.iter().find(|p| p.key == k).unwrap().vtype;
        assert_eq!(ty("status"), "text");
        assert_eq!(ty("n"), "number");
        assert_eq!(ty("d"), "date");
        assert_eq!(ty("q"), "text");
        assert_eq!(ty("link"), "link");
        assert_eq!(ty("rel"), "list");
        assert_eq!(ty("obj"), "object");
        assert_eq!(ty("empty"), "null");
        let items: Vec<_> = d.items.iter().filter(|i| i.key == "rel").collect();
        assert_eq!(items[0].link_target.as_deref(), Some("B"));
        assert_eq!(items[0].vtype, "link");
        assert_eq!(items[1].vtype, "text");
        assert_eq!(items[2].vtype, "number");
        assert_eq!(d.tags, vec!["a", "b/c"]);
        assert_eq!(d.links.len(), 2);
    }
}
