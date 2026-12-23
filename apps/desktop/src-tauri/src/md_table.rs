//! The one Rust reader of a GFM pipe table: the lines of a table in, a header, an alignment row
//! and body rows of cells out, plus where the tables of a note that a block id names sit. Tauri-free
//! and ignorant of what the cells are for (charts are one user, the index's block ids another).
//!
//! The TypeScript reader of the `tables` feature (`features/tables/web/markdown-table.ts`:
//! `scanRow`, `parseTable`, `plainCellText`) is its twin: both pass the same vectors
//! (`shared/md-table-vectors.json`), so what the editor draws as a cell is what a chart reads.
//!
//! A cell keeps its source text (trimmed, `\|` escapes intact, inline formatting as written) and a
//! plain-text form (links and paired emphasis unwrapped, `\|` a pipe). Only an unescaped pipe splits
//! cells, also inside inline code or a wiki link (the GFM rule). Leading and trailing pipes are
//! optional. Rows are padded with empty cells to the widest row, as the editor does; a longer row
//! widens the table instead of being cut (a behaviour GFM does not have, reported in
//! `SPECs/charts-spec.md`). Only indentation is stripped from a line: a quoted or listed table is
//! not read.
//!
//! Which table a block id names ([`named_tables`], `SPECs/charts-spec.md` "Block ids on tables"):
//! the table, a blank line, a line holding only `^id`, then a blank line or the end of the note.
//! The id line directly under the last row (no blank line) names the table too and is never one of
//! its rows; the editor's grammar ends the table there the same way
//! (`lib/prosemark-core/markdown/blockIdAfterTable.ts`, pinned by `shared/block-id-vectors.json`).

use regex_lite::Regex;
use std::sync::OnceLock;

/// Column alignment from the delimiter row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    None,
    Left,
    Center,
    Right,
}

impl Align {
    /// The name the shared vectors use (`null` is `None`).
    pub fn name(self) -> Option<&'static str> {
        match self {
            Align::None => None,
            Align::Left => Some("left"),
            Align::Center => Some("center"),
            Align::Right => Some("right"),
        }
    }
}

/// One cell: the source as written (trimmed) and the text a reader sees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cell {
    pub source: String,
    pub text: String,
}

impl Cell {
    fn of(source: String) -> Cell {
        let text = plain_text(&source);
        Cell { source, text }
    }

    fn empty() -> Cell {
        Cell {
            source: String::new(),
            text: String::new(),
        }
    }
}

/// A table: every row has `header.len()` cells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    pub header: Vec<Cell>,
    pub align: Vec<Align>,
    pub rows: Vec<Vec<Cell>>,
}

const SPACE: [char; 2] = [' ', '\t'];

fn is_escaped_at(bytes: &[u8], index: usize) -> bool {
    bytes[..index]
        .iter()
        .rev()
        .take_while(|b| **b == b'\\')
        .count()
        % 2
        == 1
}

/// Splits one row (without indentation) into trimmed cell sources. `""` is one empty cell, like
/// the TypeScript `scanRow`.
pub fn split_row(row: &str) -> Vec<String> {
    let bytes = row.as_bytes();
    let mut start = 0;
    while start < bytes.len() && (bytes[start] == b' ' || bytes[start] == b'\t') {
        start += 1;
    }
    let mut end = bytes.len();
    while end > start && (bytes[end - 1] == b' ' || bytes[end - 1] == b'\t') {
        end -= 1;
    }
    if bytes.get(start) == Some(&b'|') {
        start += 1;
    }
    if end > start && bytes[end - 1] == b'|' && !is_escaped_at(bytes, end - 1) {
        end -= 1;
    }
    let mut cells = Vec::new();
    let mut seg = start;
    for i in start..end {
        if bytes[i] == b'|' && !is_escaped_at(bytes, i) {
            cells.push(row[seg..i].trim_matches(SPACE).to_string());
            seg = i + 1;
        }
    }
    cells.push(row[seg..end].trim_matches(SPACE).to_string());
    cells
}

fn is_delimiter_cell(cell: &str) -> bool {
    let inner = cell.strip_prefix(':').unwrap_or(cell);
    let inner = inner.strip_suffix(':').unwrap_or(inner);
    !inner.is_empty() && inner.chars().all(|c| c == '-')
}

/// The alignment of each column when `line` is a delimiter row (`| --- | :-: |`), else `None`.
pub fn delimiter_row(line: &str) -> Option<Vec<Align>> {
    let s = line.trim_start_matches(SPACE);
    if !s.contains('-')
        || !s
            .chars()
            .all(|c| c.is_whitespace() || matches!(c, '|' | ':' | '-'))
    {
        return None;
    }
    let cells = split_row(s);
    if !cells.iter().all(|c| is_delimiter_cell(c)) {
        return None;
    }
    Some(
        cells
            .iter()
            .map(|c| match (c.starts_with(':'), c.ends_with(':')) {
                (true, true) => Align::Center,
                (false, true) => Align::Right,
                (true, false) => Align::Left,
                (false, false) => Align::None,
            })
            .collect(),
    )
}

/// Whether `line` has a pipe that is not escaped (`\|`).
fn has_pipe(line: &str) -> bool {
    let b = line.as_bytes();
    (0..b.len()).any(|i| b[i] == b'|' && !is_escaped_at(b, i))
}

/// Whether `header` and `delimiter` open a table, the rule the editor's parser applies: both
/// have an unescaped pipe, the header line is paragraph text (not a heading, a quote, a list item
/// or a rule: `markdown_mask`'s reading), and the delimiter row has as many cells as the header.
/// So `Title` over `---` is a setext heading and `# H | x` a heading, never tables.
pub fn starts_table(header: &str, delimiter: &str) -> bool {
    let header = strip_indent(header);
    let delimiter = strip_indent(delimiter);
    has_pipe(header)
        && has_pipe(delimiter)
        && crate::markdown_mask::line_classes(header).first()
            == Some(&crate::markdown_mask::LineClass::Text)
        && delimiter_row(delimiter).is_some_and(|d| d.len() == split_row(header).len())
}

fn strip_indent(line: &str) -> &str {
    line.strip_suffix('\r')
        .unwrap_or(line)
        .trim_start_matches(SPACE)
}

/// Reads the lines of one table (header, delimiter, body rows). `None` when they are not a table.
pub fn parse_table(lines: &[&str]) -> Option<Table> {
    if lines.len() < 2 {
        return None;
    }
    if !starts_table(lines[0], lines[1]) {
        return None;
    }
    let delim = delimiter_row(strip_indent(lines[1]))?;
    let header = split_row(strip_indent(lines[0]));
    let body: Vec<Vec<String>> = lines[2..]
        .iter()
        .map(|l| split_row(strip_indent(l)))
        .collect();
    let width = body.iter().map(Vec::len).fold(header.len(), usize::max);
    let pad = |mut cells: Vec<String>| -> Vec<Cell> {
        cells.resize(width, String::new());
        cells
            .into_iter()
            .map(|s| {
                if s.is_empty() {
                    Cell::empty()
                } else {
                    Cell::of(s)
                }
            })
            .collect()
    };
    let mut align = delim;
    align.resize(width, Align::None);
    Some(Table {
        header: pad(header),
        align,
        rows: body.into_iter().map(pad).collect(),
    })
}

fn wiki_link() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^!?\[\[([^\]\n]+?)\]\]").unwrap())
}

fn md_link() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^!?\[([^\]]*)\]\([^)]*\)").unwrap())
}

fn line_break() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^<br\s*/?>").unwrap())
}

/// What a wiki link shows (`parseWikiLink(...).displayText` of the web): the alias, else the target
/// without a leading slash and the `.md`, folders written with `/`, else its `#heading`. Read by the
/// index's one wiki-link reader.
fn wiki_display(inner: &str) -> String {
    let Some(link) = crate::index::markdown::parse_wikilink(inner, false, (0, 0)) else {
        // it names nothing: what is around its first pipe (`[[\|alias]]`) is all it shows
        let inner = inner.replace("\\|", "|");
        let (target, alias) = inner.split_once('|').unwrap_or((&inner, ""));
        let shown = [alias.trim(), target.trim()];
        return shown
            .into_iter()
            .find(|s| !s.is_empty())
            .unwrap_or("")
            .into();
    };
    if let Some(alias) = link.display {
        return alias;
    }
    let mut path = link
        .raw
        .replace('\\', "/")
        .trim_start_matches('/')
        .to_string();
    let lower = path.to_lowercase();
    for ext in [".md", ".markdown"] {
        if lower.ends_with(ext) {
            path.truncate(path.len() - ext.len());
            break;
        }
    }
    match (path.is_empty(), link.subpath) {
        (false, _) => path,
        (true, Some(sub)) => format!("#{sub}"),
        (true, None) => inner.trim().to_string(),
    }
}

/// A run of one delimiter character in a cell: a mark that may open or close emphasis.
struct Run {
    /// Its characters' place in the text being built.
    at: usize,
    len: usize,
    mark: char,
    opens: bool,
    closes: bool,
    /// Its characters not used by a pair yet. An opener's are used from its end, a closer's from
    /// its start.
    left: usize,
}

/// Is `c` punctuation or a symbol (`[\p{P}\p{S}]`, what the editor's parser and the TypeScript twin
/// ask for the flanking rule)? The standard library has no general category, so it is what is left
/// without letters, digits, blanks, combining marks, controls, format characters and private use;
/// an unassigned code point is taken for a symbol.
fn is_mark_punctuation(c: char) -> bool {
    is_letter_symbol(c)
        || !(c.is_alphanumeric()
            || c.is_whitespace()
            || c.is_control()
            || unicode_normalization::char::is_combining_mark(c)
            || is_format_or_private(c))
}

/// The symbols that are alphabetic too (circled, squared letters).
fn is_letter_symbol(c: char) -> bool {
    matches!(
        c as u32,
        0x24B6..=0x24E9 | 0x1F130..=0x1F149 | 0x1F150..=0x1F169 | 0x1F170..=0x1F189
    )
}

/// `\p{Cf}` (joiners, direction marks, the soft hyphen) and `\p{Co}`.
fn is_format_or_private(c: char) -> bool {
    matches!(
        c as u32,
        0xAD | 0x600..=0x605 | 0x61C | 0x6DD | 0x70F | 0x890..=0x891 | 0x8E2 | 0x180E
            | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x2064 | 0x2066..=0x206F | 0xFEFF
            | 0xFFF9..=0xFFFB | 0x110BD | 0x110CD | 0x13430..=0x1343F | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A | 0xE0001 | 0xE0020..=0xE007F
            | 0xE000..=0xF8FF | 0xF0000..=0xFFFFD | 0x100000..=0x10FFFD
    )
}

impl Run {
    /// The run of `mark` between `before` and `after`, with CommonMark's flanking rules: a mark
    /// opens before text and closes after it, and an underscore never does either inside a word.
    fn of(mark: char, len: usize, at: usize, before: char, after: char) -> Run {
        let (blank_b, blank_a) = (before.is_whitespace(), after.is_whitespace());
        let (punct_b, punct_a) = (is_mark_punctuation(before), is_mark_punctuation(after));
        let left = !blank_a && (!punct_a || blank_b || punct_b);
        let right = !blank_b && (!punct_b || blank_a || punct_a);
        let word = mark == '_';
        // strikethrough is two tildes; one, or three, is text (as the editor draws it)
        let known = mark != '~' || len == 2;
        Run {
            at,
            len,
            mark,
            opens: known && left && (!word || !right || punct_b),
            closes: known && right && (!word || !left || punct_a),
            left: len,
        }
    }

    /// CommonMark's rule of three: `2**3*4` is no emphasis.
    fn pairs_with(&self, closer: &Run) -> bool {
        self.mark == '~'
            || !(self.closes || closer.opens)
            || !(self.len + closer.len).is_multiple_of(3)
            || (self.len.is_multiple_of(3) && closer.len.is_multiple_of(3))
    }
}

/// Clears from `out` the characters of the runs that pair up as emphasis or strikethrough.
fn drop_paired_marks(out: &mut [Option<char>], runs: &mut [Run]) {
    // the runs that may still open, one stack per mark
    let mut open: [Vec<usize>; 3] = Default::default();
    let stack = |mark: char| match mark {
        '*' => 0,
        '_' => 1,
        _ => 2,
    };
    for c in 0..runs.len() {
        let of = stack(runs[c].mark);
        while runs[c].closes && runs[c].left > 0 {
            let Some(found) = open[of].iter().rposition(|&o| runs[o].pairs_with(&runs[c])) else {
                break;
            };
            let o = open[of][found];
            // emphasis does not cross: what opened after this opener stays text
            for s in &mut open {
                while s.last().is_some_and(|&later| later > o) {
                    s.pop();
                }
            }
            let n = runs[o].left.min(runs[c].left);
            let from = runs[o].at + runs[o].left - n;
            out[from..from + n].fill(None);
            let from = runs[c].at + runs[c].len - runs[c].left;
            out[from..from + n].fill(None);
            runs[o].left -= n;
            runs[c].left -= n;
            if runs[o].left == 0 {
                open[of].pop();
            }
        }
        if runs[c].opens && runs[c].left > 0 {
            open[of].push(c);
        }
    }
}

/// A cell's source reduced to what a reader sees (`plainCellText` of the web): links show their
/// label, emphasis, strikethrough and code marks go, `<br>` is a space, an escaped punctuation
/// character is that character. Only marks that pair go (`2*3`, `10~20`, `5*` and `snake_case` are
/// text), and what code holds is as written.
pub fn plain_text(source: &str) -> String {
    let mut out: Vec<Option<char>> = Vec::with_capacity(source.len());
    let mut runs: Vec<Run> = Vec::new();
    let mut i = 0;
    while let Some(c) = source[i..].chars().next() {
        let rest = &source[i..];
        let put = |out: &mut Vec<Option<char>>, s: &str| out.extend(s.chars().map(Some));
        match c {
            '\\' => {
                let next = rest[1..].chars().next();
                let escaped = next.filter(char::is_ascii_punctuation);
                out.push(Some(escaped.unwrap_or('\\')));
                i += 1 + usize::from(escaped.is_some());
                continue;
            }
            '`' => {
                let (code, len) = code_span(rest);
                put(&mut out, &code);
                i += len;
                continue;
            }
            '*' | '_' | '~' => {
                let len = rest.chars().take_while(|x| *x == c).count();
                let before = source[..i].chars().next_back().unwrap_or(' ');
                let after = rest[len..].chars().next().unwrap_or(' ');
                runs.push(Run::of(c, len, out.len(), before, after));
                put(&mut out, &rest[..len]);
                i += len;
                continue;
            }
            '[' | '!' => {
                if let Some(m) = wiki_link().captures(rest) {
                    put(&mut out, &wiki_display(&m[1]));
                    i += m[0].len();
                    continue;
                }
                if let Some(m) = md_link().captures(rest) {
                    put(&mut out, &plain_text(&m[1]));
                    i += m[0].len();
                    continue;
                }
            }
            '<' => {
                if let Some(m) = line_break().find(rest) {
                    out.push(Some(' '));
                    i += m.end();
                    continue;
                }
            }
            _ => {}
        }
        out.push(Some(c));
        i += c.len_utf8();
    }
    drop_paired_marks(&mut out, &mut runs);
    let text: String = out.into_iter().flatten().collect();
    text.trim().to_string()
}

/// The code span at the start of `rest` (a backtick) as its text and its length, or the run of
/// backticks itself when nothing closes it. `\|` in code is a pipe: the table reads it first.
fn code_span(rest: &str) -> (String, usize) {
    let ticks = |s: &str| s.bytes().take_while(|b| *b == b'`').count();
    let n = ticks(rest);
    let mut at = n;
    while let Some(p) = rest[at..].find('`') {
        let run = ticks(&rest[at + p..]);
        if run == n {
            let code = rest[n..at + p].replace("\\|", "|");
            return (code.trim().to_string(), at + p + n);
        }
        at += p + run;
    }
    (rest[..n].to_string(), n)
}

/// A table of a note that a block id names. Lines are 1-based lines of the file, `start_line` the
/// header, `end_line` the last row (inclusive), `id_line` the line holding `^id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedTable {
    /// The id as written, without its caret.
    pub id: String,
    /// What the id names, as the index stores it (`blocks.kind`): `table`.
    pub kind: &'static str,
    pub start_line: u32,
    pub end_line: u32,
    pub id_line: u32,
}

/// Every table of `text` (a whole note, front matter included) that a block id names, in order.
/// Only a table that is a block of the note itself counts (not one in a quote, a callout or a list
/// item, and not an indented one), as the editor's tree has it. Tables and ids inside front
/// matter, code, math, comments and HTML blocks are not read. A note with no line that is only a
/// block id costs one pass over its lines and no Markdown scan.
pub fn named_tables(text: &str) -> Vec<NamedTable> {
    use crate::markdown_mask::{line_classes, standalone_block_id, LineClass};
    let text = crate::index::frontmatter::strip_bom(text);
    let lines: Vec<&str> = text
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    if !lines.iter().any(|l| standalone_block_id(l).is_some()) {
        return Vec::new();
    }
    let class = line_classes(text);
    // a line that is one more row of a table's paragraph (a lazy `2. x` included)
    let row = |k: usize| {
        matches!(
            class[k],
            LineClass::Text | LineClass::ListItem { interrupts: false }
        )
    };
    let id_at = |k: usize| {
        (k < lines.len() && class[k] == LineClass::Text)
            .then(|| standalone_block_id(lines[k]))
            .flatten()
    };
    // the id stands alone: a blank line, the end of the note or a code fence after it
    // (`standsAlone` in `lib/block-ids.ts`)
    let alone = |k: usize| {
        k + 1 >= lines.len() || matches!(class[k + 1], LineClass::Blank | LineClass::Fence)
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i + 1 < lines.len() {
        let top_level = !lines[i].starts_with([' ', '\t']);
        let opens = class[i] == LineClass::Text
            && row(i + 1)
            && top_level
            && starts_table(lines[i], lines[i + 1]);
        if !opens {
            i += 1;
            continue;
        }
        let mut j = i + 2;
        while j < lines.len() && row(j) && !(id_at(j).is_some() && alone(j)) {
            j += 1;
        }
        let end = j - 1;
        let mut k = j;
        while k < lines.len() && class[k] == LineClass::Blank {
            k += 1;
        }
        if let Some(id) = id_at(k).filter(|_| alone(k)) {
            out.push(NamedTable {
                id: id.to_string(),
                kind: "table",
                start_line: i as u32 + 1,
                end_line: end as u32 + 1,
                id_line: k as u32 + 1,
            });
        }
        i = end + 1;
    }
    out
}

/// The table `^id` names in `text`, read: the first one when the note repeats the id, matched
/// without regard to case (Obsidian's block ids are). `None` when no table has that id.
pub fn table_by_block_id(text: &str, id: &str) -> Option<Table> {
    let id = id.strip_prefix('^').unwrap_or(id);
    let named = named_tables(text)
        .into_iter()
        .find(|t| t.id.eq_ignore_ascii_case(id))?;
    let text = crate::index::frontmatter::strip_bom(text);
    let lines: Vec<&str> = text
        .split('\n')
        .skip(named.start_line as usize - 1)
        .take((named.end_line - named.start_line + 1) as usize)
        .collect();
    parse_table(&lines)
}

/// [`table_by_block_id`] over the saved note `input` (vault-relative, or absolute inside `root`),
/// confined to the vault and read with the size and binary guards every opened file has
/// (`code_files::read_text_guarded`). `Ok(None)` when the note has no table with that id.
pub fn read_table_by_block_id(
    root: &std::path::Path,
    input: &str,
    id: &str,
) -> Result<Option<Table>, crate::vault_ops::VaultOpError> {
    use crate::vault_ops::VaultOpError;
    let note = crate::vault_ops::confine(root, input)?;
    if !crate::vault_ops::is_markdown_rel(&note.rel) {
        return Err(VaultOpError::Invalid(format!(
            "{} is not a markdown note; a table source is a note's table",
            note.rel
        )));
    }
    let text = crate::code_files::read_text_guarded(&note.abs).map_err(|e| match e {
        crate::code_files::GuardError::Io(m) if !note.abs.exists() => VaultOpError::NotFound(m),
        e => VaultOpError::Invalid(format!("{}: {e}", note.rel)),
    })?;
    Ok(table_by_block_id(&text, id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Deserialize)]
    struct Vectors {
        rows: Vec<RowCase>,
        tables: Vec<TableCase>,
        plain: Vec<PlainCase>,
    }
    #[derive(Deserialize)]
    struct RowCase {
        name: String,
        row: String,
        cells: Vec<String>,
    }
    #[derive(Deserialize)]
    struct TableCase {
        name: String,
        lines: Vec<String>,
        expect: Option<Expect>,
    }
    #[derive(Deserialize)]
    struct Expect {
        header: Vec<String>,
        align: Vec<Option<String>>,
        rows: Vec<Vec<String>>,
    }
    #[derive(Deserialize)]
    struct PlainCase {
        source: String,
        text: String,
    }

    fn vectors() -> Vectors {
        serde_json::from_str(include_str!("../../shared/md-table-vectors.json")).unwrap()
    }

    /// The same vectors `features/tables/tests/markdown-table.test.ts` asserts.
    #[test]
    fn shared_vectors_rows() {
        let v = vectors();
        assert!(v.rows.len() >= 10);
        for case in v.rows {
            assert_eq!(split_row(&case.row), case.cells, "{}", case.name);
        }
    }

    #[test]
    fn shared_vectors_tables() {
        let v = vectors();
        assert!(v.tables.len() >= 10);
        for case in v.tables {
            let lines: Vec<&str> = case.lines.iter().map(String::as_str).collect();
            let got = parse_table(&lines);
            match case.expect {
                None => assert!(got.is_none(), "{}", case.name),
                Some(e) => {
                    let t = got.unwrap_or_else(|| panic!("{} is a table", case.name));
                    let src =
                        |cells: &[Cell]| cells.iter().map(|c| c.source.clone()).collect::<Vec<_>>();
                    assert_eq!(src(&t.header), e.header, "{} header", case.name);
                    assert_eq!(
                        t.align
                            .iter()
                            .map(|a| a.name().map(String::from))
                            .collect::<Vec<_>>(),
                        e.align,
                        "{} align",
                        case.name
                    );
                    let rows: Vec<Vec<String>> = t.rows.iter().map(|r| src(r)).collect();
                    assert_eq!(rows, e.rows, "{} rows", case.name);
                }
            }
        }
    }

    #[test]
    fn shared_vectors_plain_text() {
        let v = vectors();
        assert!(v.plain.len() >= 10);
        for case in v.plain {
            assert_eq!(plain_text(&case.source), case.text, "{:?}", case.source);
        }
    }

    #[test]
    fn a_cell_keeps_its_source_and_a_plain_form() {
        let t = parse_table(&["| a | b |", "| - | - |", r"| **12** | [[Note\|Label]] |"]).unwrap();
        assert_eq!(t.rows[0][0].source, "**12**");
        assert_eq!(t.rows[0][0].text, "12");
        assert_eq!(t.rows[0][1].text, "Label");
    }

    #[test]
    fn crlf_and_indentation_are_tolerated() {
        let t = parse_table(&["  | a | b |\r", "  | - | - |\r", "  | 1 | 2 |\r"]).unwrap();
        assert_eq!(t.header[1].source, "b");
        assert_eq!(t.rows[0][1].source, "2");
    }

    #[test]
    fn a_quoted_table_is_not_read() {
        assert!(parse_table(&["> | a |", "> | - |"]).is_none());
    }

    #[test]
    fn the_delimiter_row_decides() {
        assert!(starts_table("| a | b |", "| - | - |"));
        assert!(starts_table("a | b", "--- | ---"));
        assert!(!starts_table("| a | b |", "| - |"));
        assert!(!starts_table("| a |", "| a |"));
        assert!(!starts_table("| a |", "text"));
    }

    #[derive(Deserialize)]
    struct BlockIdVectors {
        lines: Vec<IdLine>,
        trailing: Vec<IdLine>,
        documents: Vec<IdDocument>,
    }
    #[derive(Deserialize)]
    struct IdLine {
        line: String,
        id: Option<String>,
    }
    #[derive(Deserialize)]
    struct IdDocument {
        name: String,
        text: String,
        id: String,
        table: Option<(u32, u32)>,
    }

    fn block_id_vectors() -> BlockIdVectors {
        serde_json::from_str(include_str!("../../shared/block-id-vectors.json")).unwrap()
    }

    /// The same vectors `tests/block-ids.test.ts` asserts on the web's finder.
    #[test]
    fn shared_vectors_block_id_lines() {
        let v = block_id_vectors();
        assert!(v.lines.len() >= 10);
        for case in v.lines {
            assert_eq!(
                crate::markdown_mask::standalone_block_id(&case.line),
                case.id.as_deref(),
                "{:?}",
                case.line
            );
        }
        assert!(v.trailing.len() >= 10);
        for case in v.trailing {
            assert_eq!(
                crate::markdown_mask::trailing_block_id(&case.line),
                case.id.as_deref(),
                "{:?}",
                case.line
            );
        }
    }

    #[test]
    fn shared_vectors_named_tables() {
        let v = block_id_vectors();
        assert!(v.documents.len() >= 10);
        for case in v.documents {
            let id = case.id.as_str();
            let got = named_tables(&case.text)
                .into_iter()
                .find(|t| t.id.eq_ignore_ascii_case(id))
                .map(|t| (t.start_line, t.end_line));
            assert_eq!(got, case.table, "{}", case.name);
            assert_eq!(
                table_by_block_id(&case.text, id).is_some(),
                case.table.is_some(),
                "{}",
                case.name
            );
        }
    }

    #[test]
    fn the_named_table_is_read_without_its_id_line() {
        let text = "Intro\n\n| month | revenue |\n| --- | ---: |\n| Jan | 1,200 |\n| Feb | 900 |\n\n^sales-q3\n";
        let t = table_by_block_id(text, "sales-q3").unwrap();
        let src = |cells: &[Cell]| cells.iter().map(|c| c.source.clone()).collect::<Vec<_>>();
        assert_eq!(src(&t.header), ["month", "revenue"]);
        assert_eq!(t.align, [Align::None, Align::Right]);
        assert_eq!(t.rows.len(), 2);
        assert_eq!(src(&t.rows[1]), ["Feb", "900"]);
        // the caret is optional, and so is the blank line
        let direct = "| a |\n| - |\n| 1 |\n^t\n";
        let t = table_by_block_id(direct, "^t").unwrap();
        assert_eq!(t.rows.len(), 1, "the id line is no row");
        assert_eq!(table_by_block_id(text, "missing"), None);
    }

    #[test]
    fn another_block_ends_the_rows() {
        // a heading under the rows ends the table: the id after it names the heading, not the table
        assert!(named_tables("| a |\n| - |\n# H\n\n^t\n").is_empty());
        // a list item and a quote end it too; the id then names that block
        assert!(named_tables("| a |\n| - |\n- item\n\n^t\n").is_empty());
        assert!(named_tables("| a |\n| - |\n> q\n\n^t\n").is_empty());
        // an id under a paragraph names no table
        assert!(named_tables("Some text\n\n^t\n").is_empty());
        // a quoted table is not read
        assert!(named_tables("> | a |\n> | - |\n\n^t\n").is_empty());
    }

    #[test]
    fn a_bom_does_not_shift_lines() {
        let t = named_tables("\u{feff}| a |\n| - |\n\n^t\n");
        assert_eq!((t[0].start_line, t[0].end_line, t[0].id_line), (1, 2, 4));
    }

    #[test]
    fn the_saved_note_is_read_inside_the_vault() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("Budget.md"), "| a |\n| - |\n| 1 |\n\n^t\n").unwrap();
        let t = read_table_by_block_id(&root, "Budget.md", "t")
            .unwrap()
            .unwrap();
        assert_eq!(t.rows[0][0].text, "1");
        assert_eq!(
            read_table_by_block_id(&root, "Budget.md", "x").unwrap(),
            None
        );
        assert!(read_table_by_block_id(&root, "../Budget.md", "t").is_err());
        assert!(read_table_by_block_id(&root, "Missing.md", "t").is_err());
        // a table source is a note: the refusal says so, not something about properties
        std::fs::write(root.join("data.csv"), "a,b\n").unwrap();
        let err = read_table_by_block_id(&root, "data.csv", "t")
            .unwrap_err()
            .to_string();
        assert!(err.contains("a table source"), "{err}");
        // the size guard every opened file has
        let big = std::fs::File::create(root.join("Big.md")).unwrap();
        big.set_len(crate::code_files::max_read_bytes() + 1)
            .unwrap();
        let err = read_table_by_block_id(&root, "Big.md", "t")
            .unwrap_err()
            .to_string();
        assert!(err.contains("too large"), "{err}");
    }

    #[test]
    fn a_table_starts_only_where_the_editor_starts_one() {
        assert!(!starts_table("Title", "---"), "a setext heading");
        assert!(!starts_table("# H | x", "--- | ---"), "a heading");
        assert!(!starts_table("- a | b", "--- | ---"), "a list item");
        assert!(!starts_table("a | b", "---"), "a delimiter without a pipe");
        assert!(starts_table("a | b", "--- | ---"));
    }

    #[test]
    fn the_kind_is_carried_by_the_located_table() {
        assert_eq!(named_tables("| a |\n| - |\n\n^t\n")[0].kind, "table");
    }
}
