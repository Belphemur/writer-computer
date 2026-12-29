//! Surgical frontmatter edits (Bases spec phase 3, 4.3.3).
//!
//! `set_property` and `remove_property` change only the lines of the target
//! key; every other byte (comments, key order, quoting, flow lists, CRLF, BOM,
//! the body) is preserved. A note whose frontmatter does not parse is never
//! touched: the call fails with [`PatchError::Unparsable`]. Pure text in, text
//! out; file I/O lives in `vault_ops.rs`, shared by the Tauri commands and the
//! `writer` CLI.
//!
//! Rules (spec 7.6 defaults): a missing frontmatter block is created; lists are
//! written as block YAML lists, booleans as `true`/`false`, numbers bare, dates
//! as `YYYY-MM-DD` / ISO datetimes, text is quoted only when YAML needs it (or
//! when the bare form would read back as another type). The only comment kept
//! across an edit is a trailing `# comment` on a single-line value that is
//! replaced by another single-line value; comments inside a replaced block are
//! part of the key's lines and go with it.

use super::frontmatter::{self, fm_span};
use super::yaml::{self, YNode};
use serde_json::Value as Json;
use std::ops::Range;
use yaml_rust2::parser::{Event, MarkedEventReceiver, Parser};
use yaml_rust2::scanner::Marker;

mod nested;
pub use nested::{remove_nested, rename_nested_key, set_nested};

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum PatchError {
    #[error("the frontmatter cannot be parsed ({0}); fix it before editing properties")]
    Unparsable(String),
    #[error("invalid property name: {0}")]
    InvalidName(String),
    #[error("invalid value: {0}")]
    InvalidValue(String),
    #[error("property not found: {0}")]
    NotFound(String),
    #[error("cannot edit property \"{0}\": {1}")]
    Unsupported(String, String),
}

/// Property types a caller can force (Obsidian's `type=` parameter).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueType {
    Text,
    List,
    Number,
    Checkbox,
    Date,
    DateTime,
}

impl ValueType {
    pub const ALL: [ValueType; 6] = [
        ValueType::Text,
        ValueType::List,
        ValueType::Number,
        ValueType::Checkbox,
        ValueType::Date,
        ValueType::DateTime,
    ];

    pub fn parse(s: &str) -> Option<ValueType> {
        let s = s.trim().to_ascii_lowercase();
        ValueType::ALL.into_iter().find(|t| t.name() == s)
    }

    /// The names [`Self::parse`] accepts, for an error: `text, list, ...`.
    pub fn names() -> String {
        ValueType::ALL.map(ValueType::name).join(", ")
    }

    pub fn name(self) -> &'static str {
        match self {
            ValueType::Text => "text",
            ValueType::List => "list",
            ValueType::Number => "number",
            ValueType::Checkbox => "checkbox",
            ValueType::Date => "date",
            ValueType::DateTime => "datetime",
        }
    }

    /// Map an index `vtype` (`text`, `bool`, `link`, ...) to a hint.
    pub fn from_index_type(vtype: &str) -> Option<ValueType> {
        Some(match vtype {
            "text" | "link" => ValueType::Text,
            "number" => ValueType::Number,
            "bool" => ValueType::Checkbox,
            "date" => ValueType::Date,
            "datetime" => ValueType::DateTime,
            "list" => ValueType::List,
            _ => return None,
        })
    }
}

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

/// One frontmatter property as written: name, plain JSON value, index type.
#[derive(Debug, Clone, PartialEq)]
pub struct NoteProperty {
    pub name: String,
    pub value: Json,
    pub vtype: &'static str,
}

/// Properties of one frontmatter block's text (the bytes between the fences), in file order.
/// `read_properties` slices the block with the index fence rule and calls this; the chat store
/// passes its own TS-rule slice so both note kinds share the one YAML parse.
pub fn properties_from_fm(fm: &str) -> Result<Vec<NoteProperty>, PatchError> {
    properties_from_data(frontmatter::parse_frontmatter(fm))
}

/// The chat store's properties: parsed with the TS twin's strict `yaml.parse` semantics.
pub fn chat_properties_from_fm(fm: &str) -> Result<Vec<NoteProperty>, PatchError> {
    properties_from_data(frontmatter::parse_frontmatter_chat(fm))
}

fn properties_from_data(
    data: frontmatter::FrontmatterData,
) -> Result<Vec<NoteProperty>, PatchError> {
    if let Some(e) = data.error {
        return Err(PatchError::Unparsable(e));
    }
    let map = match data.json.as_deref().map(serde_json::from_str::<Json>) {
        Some(Ok(Json::Object(m))) => m,
        _ => return Ok(Vec::new()),
    };
    Ok(data
        .props
        .into_iter()
        .map(|p| NoteProperty {
            value: map.get(&p.key).cloned().unwrap_or(Json::Null),
            name: p.key,
            vtype: p.vtype,
        })
        .collect())
}

/// Frontmatter properties in file order. No frontmatter gives an empty list;
/// unparsable frontmatter is an error.
pub fn read_properties(text: &str) -> Result<Vec<NoteProperty>, PatchError> {
    let Some(span) = fm_span(text) else {
        return Ok(Vec::new());
    };
    properties_from_fm(&text[span.fm_start..span.fm_end])
}

/// The map property a dotted set or remove addresses, if any (`metadata.version` -> `metadata`):
/// the first part of the nested path the patcher resolves. A top-level key of that exact name
/// always wins there, so a literal `created_at.source` key is its own property.
pub fn target_root(text: &str, name: &str) -> String {
    nested::target(text, name)
        .and_then(|path| path.into_iter().next())
        .unwrap_or_else(|| name.to_string())
}

/// The key `name` names in this note: `name` itself when the note holds it (an exact-case match
/// always wins), else the one top-level key that matches it in another case (`Attendees` for
/// `attendees`), so a write changes that key and never adds a look-alike. A dotted name whose
/// first part is a map in another case (`meta.b` for `Meta: {b: 1}`) names that map's key.
/// Several keys that differ only in case, with none exact, are refused, never guessed.
pub fn note_key(text: &str, name: &str) -> Result<String, PatchError> {
    if read_property(text, name)?.is_some() {
        return Ok(name.to_string());
    }
    let props = read_properties(text)?;
    let variants = |want: &str, maps_only: bool| -> Vec<String> {
        let want = crate::property_types::normalize(want);
        props
            .iter()
            .filter(|p| {
                crate::property_types::normalize(&p.name) == want
                    && (!maps_only || p.value.is_object())
            })
            .map(|p| p.name.clone())
            .collect()
    };
    let one = |found: Vec<String>, rest: &str| -> Result<Option<String>, PatchError> {
        match found.as_slice() {
            [] => Ok(None),
            [key] => Ok(Some(format!("{key}{rest}"))),
            many => Err(PatchError::InvalidName(format!(
                "{name}: the note holds {} (names that differ only in case); give one of them exactly",
                many.join(", ")
            ))),
        }
    };
    if let Some(key) = one(variants(name, false), "")? {
        return Ok(key);
    }
    if let Some((head, rest)) = name.split_once('.') {
        if let Some(key) = one(variants(head, true), &format!(".{rest}"))? {
            return Ok(key);
        }
    }
    Ok(name.to_string())
}

/// One property by name, like [`read_properties`] but a dotted nested name (`metadata.version`) is
/// found too (an exact top-level name first). `vtype` of a nested value is derived from the value.
pub fn read_property(text: &str, name: &str) -> Result<Option<NoteProperty>, PatchError> {
    if let Some(p) = read_properties(text)?.into_iter().find(|p| p.name == name) {
        return Ok(Some(p));
    }
    Ok(nested::read(text, name)?.map(|value| NoteProperty {
        name: name.to_string(),
        vtype: json_vtype(&value),
        value,
    }))
}

/// The index value type (`ValueType::from_index_type`) of a plain JSON value.
fn json_vtype(v: &Json) -> &'static str {
    match v {
        Json::Null => "null",
        Json::Bool(_) => "bool",
        Json::Number(_) => "number",
        Json::Array(_) => "list",
        Json::Object(_) => "object",
        Json::String(s) if yaml::parse_datetime(s).is_some() && s.contains(['T', ' ']) => {
            "datetime"
        }
        Json::String(s) if yaml::parse_date(s).is_some() => "date",
        Json::String(_) => "text",
    }
}

// ---------------------------------------------------------------------------
// Locating keys
// ---------------------------------------------------------------------------

/// A key anywhere under the root mapping, reached through mapping keys only (never through a
/// sequence): the key path (`["metadata", "version"]`) and its 0-based line.
#[derive(Debug, Clone)]
pub(crate) struct KeyAt {
    pub path: Vec<String>,
    pub line: usize,
}

enum Frame {
    Seq,
    /// A mapping: whether the next node is a key, and the last key seen (the path of what follows).
    Map {
        next_is_key: bool,
        key: String,
    },
}

#[derive(Default)]
struct KeyScan {
    stack: Vec<Frame>,
    /// Root-mapping keys with their 0-based line in the scanned text.
    keys: Vec<(String, usize)>,
    /// Every addressable key in document order (the root ones included).
    all: Vec<KeyAt>,
}

impl KeyScan {
    fn node(&mut self, scalar: Option<&str>, mark: Marker) {
        let depth = self.stack.len();
        let line = mark.line().saturating_sub(1);
        let Some(Frame::Map { next_is_key, key }) = self.stack.last_mut() else {
            return;
        };
        let is_key = *next_is_key;
        *next_is_key = !is_key;
        if !is_key {
            return;
        }
        let name = scalar.map_or_else(|| "\u{0}complex".to_string(), str::to_string);
        key.clone_from(&name);
        if depth == 1 {
            self.keys.push((name.clone(), line));
        }
        let mut path = Vec::with_capacity(depth);
        for frame in &self.stack[..depth - 1] {
            match frame {
                Frame::Map { key, .. } => path.push(key.clone()),
                Frame::Seq => return,
            }
        }
        path.push(name);
        self.all.push(KeyAt { path, line });
    }
}

impl MarkedEventReceiver for KeyScan {
    fn on_event(&mut self, ev: Event, mark: Marker) {
        match ev {
            Event::Scalar(v, ..) => self.node(Some(&v), mark),
            Event::SequenceStart(..) => {
                self.node(None, mark);
                self.stack.push(Frame::Seq);
            }
            Event::MappingStart(..) => {
                self.node(None, mark);
                self.stack.push(Frame::Map {
                    next_is_key: true,
                    key: String::new(),
                });
            }
            Event::SequenceEnd | Event::MappingEnd => {
                self.stack.pop();
            }
            Event::Alias(_) => self.node(None, mark),
            _ => {}
        }
    }
}

fn scan(fm: &str) -> Result<KeyScan, PatchError> {
    match yaml::parse(fm) {
        Err(e) => return Err(PatchError::Unparsable(e)),
        Ok(Some(YNode::Map(_))) | Ok(None) => {}
        Ok(Some(_)) => {
            return Err(PatchError::Unparsable(
                "frontmatter is not a mapping".to_string(),
            ))
        }
    }
    let mut scan = KeyScan::default();
    Parser::new_from_str(fm)
        .load(&mut scan, false)
        .map_err(|e| PatchError::Unparsable(format!("invalid YAML: {e}")))?;
    Ok(scan)
}

fn scan_keys(fm: &str) -> Result<Vec<(String, usize)>, PatchError> {
    Ok(scan(fm)?.keys)
}

/// The root-mapping entries of a front matter text, in order: each key with the byte range of its
/// own lines (the blank and comment lines between entries belong to neither). The Git merge
/// splices whole entries through it, so a property one side did not touch stays byte for byte.
pub(crate) fn entry_spans(fm: &str) -> Result<Vec<(String, Range<usize>)>, PatchError> {
    let keys = scan_keys(fm)?;
    let starts = line_starts(fm);
    Ok((0..keys.len())
        .map(|i| {
            let r = entry_range(fm, &starts, &keys, i);
            (keys[i].0.clone(), starts[r.start]..starts[r.end])
        })
        .collect())
}

/// Byte offset where each line of `text` starts, plus a final `text.len()`.
fn line_starts(text: &str) -> Vec<usize> {
    let mut v = vec![0];
    for (i, b) in text.bytes().enumerate() {
        if b == b'\n' {
            v.push(i + 1);
        }
    }
    if *v.last().unwrap_or(&0) != text.len() {
        v.push(text.len());
    }
    v
}

fn is_separator(line: &str, indented: bool) -> bool {
    let t = line.trim_end_matches(['\r', '\n']);
    let t = if indented { t.trim_start() } else { t };
    t.trim().is_empty() || t.starts_with('#')
}

fn is_blank_line(line: &str) -> bool {
    line.trim_end_matches(['\r', '\n']).trim().is_empty()
}

/// Whether the entry's first line opens a keep-chomped block scalar (`|+` / `>+`, with an
/// optional indentation indicator and trailing comment): its trailing blank lines are value.
fn opens_keep_chomped_scalar(first: &str, name: &str) -> bool {
    let Some(colon) = key_prefix_len(first, name) else {
        return false;
    };
    let rest = first[colon..].trim_start_matches([' ', '\t']);
    let Some(header) = rest.strip_prefix(['|', '>']) else {
        return false;
    };
    let header = header.split('#').next().unwrap_or("").trim();
    !header.is_empty()
        && header
            .chars()
            .all(|c| c == '+' || c == '-' || c.is_ascii_digit())
        && header.contains('+')
}

/// Line range `[start, end)` of the entry of the key on `key_line`.
fn entry_range(fm: &str, starts: &[usize], keys: &[(String, usize)], idx: usize) -> Range<usize> {
    let next = keys.get(idx + 1).map_or(usize::MAX, |k| k.1);
    trimmed_range(fm, starts, keys[idx].1, next, false)
}

/// Lines `[start, end)` where `end` is the line of the next entry (or the end), minus the blank and
/// comment lines before it, which belong to what follows. `indented` counts an indented comment
/// line as one of them too (a nested entry is followed by its siblings' comments).
fn trimmed_range(
    fm: &str,
    starts: &[usize],
    start: usize,
    next: usize,
    indented: bool,
) -> Range<usize> {
    let total = starts.len() - 1;
    let mut end = next.min(total);
    while end > start + 1 && is_separator(&fm[starts[end - 1]..starts[end]], indented) {
        end -= 1;
    }
    start..end.max(start + 1)
}

/// Length of `key:` (through the colon) at the start of `line`, verified to
/// spell `name`.
fn key_prefix_len(line: &str, name: &str) -> Option<usize> {
    let b = line.as_bytes();
    let (key_end, colon) = match *b.first()? {
        b'"' => {
            let mut i = 1;
            while i < b.len() && b[i] != b'"' {
                i += if b[i] == b'\\' { 2 } else { 1 };
            }
            (i + 1, true)
        }
        b'\'' => {
            let mut i = 1;
            while i < b.len() {
                if b[i] == b'\'' {
                    if b.get(i + 1) == Some(&b'\'') {
                        i += 2;
                        continue;
                    }
                    break;
                }
                i += 1;
            }
            (i + 1, true)
        }
        b' ' | b'\t' => return None,
        _ => {
            let mut i = 0;
            loop {
                let c = line[i..].find(':')? + i;
                match b.get(c + 1) {
                    None | Some(b' ') | Some(b'\t') | Some(b'\r') | Some(b'\n') => {
                        break (c, false)
                    }
                    _ => i = c + 1,
                }
            }
        }
    };
    if key_end > b.len() {
        return None;
    }
    let colon_at = if colon {
        let mut j = key_end;
        while b.get(j) == Some(&b' ') {
            j += 1;
        }
        if b.get(j) != Some(&b':') {
            return None;
        }
        j
    } else {
        key_end
    };
    let key_text = &line[..key_end];
    let ok = match yaml::parse(key_text) {
        Ok(Some(YNode::Map(_))) | Ok(Some(YNode::Seq(_))) | Err(_) | Ok(None) => false,
        Ok(Some(node)) => match node.to_json() {
            Json::String(s) => s == name,
            other => *other.to_string() == *name,
        },
    };
    ok.then_some(colon_at + 1)
}

/// The ` # comment` at the end of a one-line value (quote-aware).
fn trailing_comment(rest: &str) -> Option<&str> {
    let mut quote: Option<char> = None;
    let mut prev_space = true;
    let mut chars = rest.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match quote {
            Some('"') => {
                if c == '\\' {
                    chars.next();
                } else if c == '"' {
                    quote = None;
                }
            }
            Some(_) => {
                if c == '\'' {
                    if matches!(chars.peek(), Some((_, '\''))) {
                        chars.next();
                    } else {
                        quote = None;
                    }
                }
            }
            None => {
                if c == '#' && prev_space {
                    return Some(rest[i..].trim_end());
                }
                if (c == '"' || c == '\'') && prev_space {
                    quote = Some(c);
                }
            }
        }
        prev_space = c == ' ' || c == '\t';
    }
    None
}

fn detect_eol(text: &str, from: usize) -> &'static str {
    match text[from..].find('\n') {
        Some(i) if i > 0 && text.as_bytes()[from + i - 1] == b'\r' => "\r\n",
        _ => "\n",
    }
}

// ---------------------------------------------------------------------------
// Rendering values
// ---------------------------------------------------------------------------

fn indicator_start(s: &str) -> bool {
    let mut it = s.chars();
    let Some(first) = it.next() else { return true };
    match first {
        '-' | '?' | ':' => it.next().is_none_or(char::is_whitespace),
        ',' | '[' | ']' | '{' | '}' | '#' | '&' | '*' | '!' | '|' | '>' | '\'' | '"' | '%'
        | '@' | '`' => true,
        _ => false,
    }
}

/// Can `s` be written without quotes and read back as the same string? A key (`as_key`) keeps the
/// one-letter `y` / `n` plain, as the app's splicer (YAML 1.2) writes it
/// (`shared/nested-property-vectors.json`); as a value they are quoted.
fn plain_ok(s: &str, as_key: bool) -> bool {
    if s.is_empty() || s.trim() != s || s.chars().any(char::is_control) {
        return false;
    }
    if indicator_start(s) || s.contains(": ") || s.contains(" #") || s.ends_with(':') {
        return false;
    }
    if (reserved_word(s) && !(as_key && s.len() == 1)) || other_reader_type(s) {
        return false;
    }
    matches!(yaml::resolve_plain(s), YNode::Str { .. })
}

/// The YAML reserved plain scalars, in any case: `true`, `false`, `null`, `~` and YAML 1.1's
/// `yes`, `no`, `on`, `off`, `y`, `n` (Obsidian's tooling and other readers take them for booleans
/// or null). The one list on this side; the chat note's `RESERVED`
/// (`features/agent/web/lib/chat-note.ts`) is pinned to the same `shared/yaml-text-vectors.json`.
pub(crate) fn reserved_word(s: &str) -> bool {
    matches!(
        s.to_ascii_lowercase().as_str(),
        "true" | "false" | "null" | "~" | "yes" | "no" | "on" | "off" | "y" | "n"
    )
}

/// Text another YAML reader takes for a number, though Writer's own resolver may read it as text:
/// the YAML 1.2 core schema (the app's `yaml` package: `0x1`, `0o7`, `007`, `.inf`, `.nan`, `1e3`,
/// `5.`) and YAML 1.1 (`0b1`, `1_000`, `1:20`). Such text is quoted so it reads back as text
/// everywhere (`shared/yaml-text-vectors.json`).
fn other_reader_type(s: &str) -> bool {
    static RE: std::sync::OnceLock<regex_lite::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        regex_lite::Regex::new(concat!(
            r"^(?:",
            r"[-+]?[0-9][0-9_]*",
            r"|0o[0-7_]+|[-+]?0x[0-9a-fA-F_]+|[-+]?0b[01_]+",
            r"|[-+]?(?:\.[0-9_]+|[0-9][0-9_]*(?:\.[0-9_]*)?)(?:[eE][-+]?[0-9]+)?",
            r"|[-+]?\.(?:inf|Inf|INF)|\.(?:nan|NaN|NAN)",
            r"|[-+]?[0-9][0-9_]*(?::[0-5]?[0-9])+(?:\.[0-9_]*)?",
            r")$"
        ))
        .unwrap()
    })
    .is_match(s)
}

/// A text value as YAML: plain when it reads back as the same text, else double-quoted.
fn text_scalar(s: &str) -> String {
    scalar_text(s, false)
}

/// A key as YAML, like [`text_scalar`] (see [`plain_ok`] for the one difference).
fn key_scalar(s: &str) -> String {
    scalar_text(s, true)
}

fn scalar_text(s: &str, as_key: bool) -> String {
    if plain_ok(s, as_key) {
        s.to_string()
    } else {
        // JSON string escapes are valid YAML double-quoted escapes.
        serde_json::to_string(s).unwrap_or_else(|_| format!("\"{s}\""))
    }
}

fn typed_string(s: &str, hint: ValueType) -> Result<String, PatchError> {
    let t = s.trim();
    let bad = |what: &str| PatchError::InvalidValue(format!("the value is not a valid {what}"));
    match hint {
        ValueType::Date => yaml::parse_date(t)
            .map(|_| t.to_string())
            .ok_or_else(|| bad("date (YYYY-MM-DD)")),
        ValueType::DateTime => yaml::parse_datetime(t)
            .map(|_| t.to_string())
            .ok_or_else(|| bad("datetime (YYYY-MM-DDTHH:MM[:SS])")),
        ValueType::Number => match yaml::resolve_plain(t) {
            YNode::Int(_) | YNode::Float(_) => Ok(t.to_string()),
            _ => Err(bad("number")),
        },
        ValueType::Checkbox => match t.to_ascii_lowercase().as_str() {
            "true" => Ok("true".into()),
            "false" => Ok("false".into()),
            _ => Err(bad("checkbox value (true or false)")),
        },
        ValueType::Text | ValueType::List => Ok(text_scalar(s)),
    }
}

fn scalar(v: &Json, hint: Option<ValueType>) -> Result<String, PatchError> {
    match (v, hint) {
        (Json::Null, _) => Ok(String::new()),
        (Json::String(s), Some(h)) => typed_string(s, h),
        (Json::String(s), None) => Ok(text_scalar(s)),
        (Json::Bool(b), None | Some(ValueType::Checkbox)) => Ok(b.to_string()),
        (Json::Number(n), None | Some(ValueType::Number)) => Ok(n.to_string()),
        (Json::Bool(b), Some(ValueType::Text)) => Ok(text_scalar(&b.to_string())),
        (Json::Number(n), Some(ValueType::Text)) => Ok(text_scalar(&n.to_string())),
        (_, Some(h)) => Err(PatchError::InvalidValue(format!(
            "the value is not a valid {} value",
            h.name()
        ))),
        (_, None) => Err(PatchError::InvalidValue(
            "the value is not a text, number, checkbox, list or map".into(),
        )),
    }
}

// ---------------------------------------------------------------------------
// A list given as text
// ---------------------------------------------------------------------------

/// A JSON array whose every item is a string, number, boolean or null (`["[[A]]", 2, true]`): the
/// exact form of a list (an empty item, `  -`, reads back as null), each item as written
/// ([`json_as_written`]). A link like `[[2024]]` is valid JSON too, but an array of arrays, so it
/// is not one.
pub fn json_list(s: &str) -> Option<Vec<Json>> {
    if !s.trim().starts_with('[') {
        return None;
    }
    match json_as_written(s)? {
        Json::Array(items) if items.iter().all(|i| !i.is_array() && !i.is_object()) => Some(items),
        _ => None,
    }
}

/// `s` read as JSON with every number kept as written ([`json_number`]: never a re-print), or
/// `None` when it is not JSON. The text is checked by `serde_json` first, then walked.
pub fn json_as_written(s: &str) -> Option<Json> {
    let t = s.trim();
    serde_json::from_str::<serde::de::IgnoredAny>(t).ok()?;
    let mut r = AsWritten { s: t, i: 0 };
    let v = r.value()?;
    r.space();
    (r.i == t.len()).then_some(v)
}

/// The walk of [`json_as_written`] over text `serde_json` already accepted.
struct AsWritten<'a> {
    s: &'a str,
    i: usize,
}

impl AsWritten<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.as_bytes().get(self.i).copied()
    }

    fn space(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.i += 1;
        }
    }

    /// Skip `c` (after whitespace) when it is next.
    fn eat(&mut self, c: u8) -> bool {
        self.space();
        let next = self.peek() == Some(c);
        if next {
            self.i += 1;
        }
        next
    }

    fn value(&mut self) -> Option<Json> {
        self.space();
        match self.peek()? {
            b'[' => {
                self.i += 1;
                let mut items = Vec::new();
                while !self.eat(b']') {
                    items.push(self.value()?);
                    self.eat(b',');
                }
                Some(Json::Array(items))
            }
            b'{' => {
                self.i += 1;
                let mut map = serde_json::Map::new();
                while !self.eat(b'}') {
                    let Json::String(key) = self.value()? else {
                        return None;
                    };
                    self.eat(b':').then_some(())?;
                    map.insert(key, self.value()?);
                    self.eat(b',');
                }
                Some(Json::Object(map))
            }
            b'"' => {
                let start = self.i;
                self.i += 1;
                loop {
                    match self.peek()? {
                        b'\\' => self.i += 2,
                        b'"' => break,
                        _ => self.i += 1,
                    }
                }
                self.i += 1;
                serde_json::from_str(&self.s[start..self.i]).ok()
            }
            _ => {
                let start = self.i;
                while !matches!(
                    self.peek(),
                    None | Some(b',' | b']' | b'}' | b' ' | b'\t' | b'\n' | b'\r')
                ) {
                    self.i += 1;
                }
                Some(match &self.s[start..self.i] {
                    "true" => Json::Bool(true),
                    "false" => Json::Bool(false),
                    "null" => Json::Null,
                    number => json_number(number),
                })
            }
        }
    }
}

/// A JSON array that holds an array or an object and is not one link (`[{"a": 1}]`, `[1, [2]]`,
/// `[[1, 2]]`): never a list of scalars, so refused for a list ([`NOT_A_JSON_LIST`]). One item in
/// double brackets (`[[2024]]`, `[["a"]]`) is link text, not an array.
pub fn is_nested_json_array(s: &str) -> bool {
    match serde_json::from_str::<Json>(s.trim()) {
        Ok(Json::Array(items)) => {
            let scalar = |v: &Json| !v.is_array() && !v.is_object();
            let one_link = matches!(items.as_slice(), [Json::Array(inner)] if matches!(inner.as_slice(), [x] if scalar(x)));
            !one_link && !items.iter().all(scalar)
        }
        _ => false,
    }
}

/// A bare JSON number as the caller wrote it (`raw`): a number when JSON prints it the same way
/// and Writer reads that text back as a number (`42`, `1.5`), else the text itself (`1.10`, `1e3`,
/// `-0`, an id longer than a number), so the write never re-prints what was given.
pub fn json_number(raw: &str) -> Json {
    let t = raw.trim();
    let reads = matches!(yaml::resolve_plain(t), YNode::Int(_) | YNode::Float(_));
    // the printed form, compared as text (`Json == str` would compare a JSON string instead)
    let printed = |n: &serde_json::Number| n.to_string();
    match serde_json::from_str::<Json>(t) {
        Ok(Json::Number(n)) if reads && printed(&n) == t => Json::Number(n),
        _ => Json::String(t.to_string()),
    }
}

/// Why a value given for a list is refused: the one message of [`parse_list`] and of
/// `property:set` for a JSON array that is not a list of scalars.
pub const NOT_A_JSON_LIST: &str =
    "the value looks like a list but is not a JSON array of strings, numbers and booleans; \
     pass a JSON array (for example [\"a\", \"b\"]) or the items separated by commas";

/// The one reading of a list given as text (`property:set` and any caller that hands a string to
/// a list property), tried in this order:
///
/// - a JSON array of strings, numbers, booleans and nulls, item for item (the exact form,
///   [`json_list`]);
/// - several lines, or one line that opens with `- `: one item per line, a leading `- ` dropped
///   (`property:read` prints one item per line), blank lines skipped;
/// - one line: [`split_list_line`].
///
/// Items from text are strings. A value wholly in single `[` `]` that is not a JSON array of
/// scalars (`['a', 'b']`, `[a, b]`), and a JSON array that holds an array or an object
/// ([`is_nested_json_array`]), are refused, never guessed; text wholly in `[[` `]]` (links, or
/// prose between links: `[[A]] and [[B]]`) is read as text. Empty gives `[]`.
pub fn parse_list(s: &str) -> Result<Vec<Json>, PatchError> {
    if let Some(items) = json_list(s) {
        return Ok(items);
    }
    let t = trim_item(s);
    let bracketed =
        t.starts_with('[') && t.ends_with(']') && !(t.starts_with("[[") && t.ends_with("]]"));
    if bracketed || is_nested_json_array(t) {
        return Err(PatchError::InvalidValue(NOT_A_JSON_LIST.into()));
    }
    let items: Vec<String> = if t.contains('\n') || t.starts_with("- ") {
        s.lines()
            .filter_map(|l| {
                let l = trim_item(l);
                let l = l
                    .strip_prefix("- ")
                    .unwrap_or(if l == "-" { "" } else { l });
                kept_item(trim_item(l))
            })
            .collect()
    } else {
        split_list_line(s)
    };
    Ok(items.into_iter().map(Json::String).collect())
}

/// A trimmed item as a list holds it: unquoted, or `None` when it is empty (a quoted empty item,
/// `""`, is kept).
fn kept_item(t: &str) -> Option<String> {
    (!t.is_empty()).then(|| unquote(t))
}

/// [`parse_list`] for a `tags` property, each item through [`tag_item`].
pub fn parse_tag_list(s: &str) -> Result<Vec<Json>, PatchError> {
    Ok(parse_list(s)?
        .into_iter()
        .filter_map(|i| match i {
            Json::String(t) => tag_item(&t).map(Json::String),
            other => Some(other),
        })
        .collect())
}

/// One tag as the frontmatter holds it: every leading `#` dropped (`tag`, not `#tag`), the rest
/// trimmed, `None` when nothing is left; the twin of the properties panel's `splitTags`.
pub fn tag_item(s: &str) -> Option<String> {
    let tag = trim_item(s.trim_start_matches('#'));
    (!tag.is_empty()).then(|| tag.to_string())
}

/// The whitespace a list item is trimmed of: ASCII only (space, tab, LF, CR, VT, FF), the same set
/// as the TS twin, so both languages cut items alike.
const ITEM_SPACE: [char; 6] = [' ', '\t', '\n', '\r', '\u{b}', '\u{c}'];

fn trim_item(s: &str) -> &str {
    s.trim_matches(&ITEM_SPACE[..])
}

/// How [`split_list_line`] nests: every bracket, or (when those do not balance) only `[[` `]]`.
#[derive(Clone, Copy, PartialEq)]
enum Nesting {
    Brackets,
    Links,
}

/// One line of comma-separated items, trimmed, empty ones dropped (a quoted empty item, `""`, is
/// kept), an item wholly in quotes unquoted. A whole line that is one URL
/// (`crate::url_value::is_url`) is one item, its commas kept. A comma inside brackets (`[[Doe, John]]`, `[a](b, c)`) or inside an item that is
/// wholly quoted (`"Doe, John"`) does not split. A quote opens an item only where it starts the
/// item and its closing quote ends it (`'tis` is a word). When the brackets do not balance
/// (`happy :)`), only `[[` `]]` nest, so a link stays whole; only when those do not balance either
/// is the line split on every comma. The twin of `splitList` in `src/lib/property-conversion.ts`,
/// both pinned by `shared/list-text-vectors.json`.
pub fn split_list_line(s: &str) -> Vec<String> {
    if crate::url_value::is_url(trim_item(s)) {
        return vec![trim_item(s).to_string()];
    }
    let parts = split_nested(s, Nesting::Brackets)
        .or_else(|| split_nested(s, Nesting::Links))
        .unwrap_or_else(|| s.split(',').collect());
    parts
        .into_iter()
        .filter_map(|p| kept_item(trim_item(p)))
        .collect()
}

/// The parts of `s` split on the commas outside nesting and quoted items, or `None` when the
/// nesting does not balance.
fn split_nested(s: &str, nesting: Nesting) -> Option<Vec<&str>> {
    let cs: Vec<(usize, char)> = s.char_indices().collect();
    let next = |k: usize| cs.get(k + 1).map(|&(_, c)| c);
    let mut parts = Vec::new();
    let (mut start, mut depth) = (0usize, 0usize);
    let mut k = 0;
    while k < cs.len() {
        let (i, c) = cs[k];
        if (c == '"' || c == '\'') && trim_item(&s[start..i]).is_empty() {
            if let Some(end) = closing_quote(&cs, k) {
                let after = cs.get(end + 1).map_or(s.len(), |&(b, _)| b);
                let rest = s[after..].trim_start_matches(&ITEM_SPACE[..]);
                if rest.is_empty() || rest.starts_with(',') {
                    k = end + 1;
                    continue;
                }
            }
        }
        let (open, close) = match nesting {
            Nesting::Brackets => (matches!(c, '[' | '(' | '{'), matches!(c, ']' | ')' | '}')),
            Nesting::Links => (
                c == '[' && next(k) == Some('['),
                c == ']' && next(k) == Some(']'),
            ),
        };
        if open {
            depth += 1;
        } else if close {
            depth = depth.checked_sub(1)?;
        } else if c == ',' && depth == 0 {
            parts.push(&s[start..i]);
            start = i + 1;
        }
        // a link's two brackets are one step
        k += if nesting == Nesting::Links && (open || close) {
            2
        } else {
            1
        };
    }
    parts.push(&s[start..]);
    (depth == 0).then_some(parts)
}

/// The index in `cs` of the quote closing the one at `open` (`\"` inside double quotes and `''`
/// inside single quotes do not close).
fn closing_quote(cs: &[(usize, char)], open: usize) -> Option<usize> {
    let q = cs[open].1;
    let mut j = open + 1;
    while j < cs.len() {
        let c = cs[j].1;
        if q == '"' && c == '\\' {
            j += 2;
            continue;
        }
        if c == q {
            if q == '\'' && cs.get(j + 1).map(|&(_, n)| n) == Some('\'') {
                j += 2;
                continue;
            }
            return Some(j);
        }
        j += 1;
    }
    None
}

/// An item wholly in double quotes (JSON escapes) or single quotes (`''` is a quote) loses them.
fn unquote(s: &str) -> String {
    let b = s.as_bytes();
    if b.len() >= 2 && b[0] == b'"' && b[b.len() - 1] == b'"' {
        if let Ok(v) = serde_json::from_str::<String>(s) {
            return v;
        }
    }
    if b.len() >= 2 && b[0] == b'\'' && b[b.len() - 1] == b'\'' {
        return s[1..s.len() - 1].replace("''", "'");
    }
    s.to_string()
}

fn flow_json(v: &Json) -> String {
    v.to_string()
}

/// `(inline text, block lines)`; with block lines the key line carries no
/// value. Lines are indented relative to the key and have no line ending.
fn render(v: &Json, hint: Option<ValueType>) -> Result<(String, Vec<String>), PatchError> {
    let list_items: Option<Vec<Json>> = match (v, hint) {
        (Json::Array(a), None | Some(ValueType::List)) => Some(a.clone()),
        (Json::String(s), Some(ValueType::List)) => Some(parse_list(s)?),
        (Json::Null, Some(ValueType::List)) => Some(Vec::new()),
        (Json::Bool(_) | Json::Number(_), Some(ValueType::List)) => Some(vec![v.clone()]),
        (Json::Array(_), Some(h)) => {
            return Err(PatchError::InvalidValue(format!(
                "a list is not a valid {} value",
                h.name()
            )))
        }
        _ => None,
    };
    if let Some(items) = list_items {
        if items.is_empty() {
            return Ok(("[]".into(), Vec::new()));
        }
        let mut lines = Vec::with_capacity(items.len());
        for item in &items {
            let text = match item {
                Json::Array(_) | Json::Object(_) => flow_json(item),
                other => scalar(other, None)?,
            };
            lines.push(if text.is_empty() {
                "  -".to_string()
            } else {
                format!("  - {text}")
            });
        }
        return Ok((String::new(), lines));
    }
    if let (Json::Object(m), None) = (v, hint) {
        if m.is_empty() {
            return Ok(("{}".into(), Vec::new()));
        }
        let mut lines = Vec::new();
        for (k, val) in m {
            let text = match val {
                Json::Array(_) | Json::Object(_) => flow_json(val),
                other => scalar(other, None)?,
            };
            lines.push(
                format!("  {}: {}", key_scalar(k), text)
                    .trim_end()
                    .to_string(),
            );
        }
        return Ok((String::new(), lines));
    }
    Ok((scalar(v, hint)?, Vec::new()))
}

/// `name: value` as YAML lines (no line endings), for display.
pub fn render_entry(
    name: &str,
    value: &Json,
    hint: Option<ValueType>,
) -> Result<Vec<String>, PatchError> {
    let (inline, block) = render(value, hint)?;
    Ok(key_lines(&key_scalar(name), &inline, &block, None))
}

fn validate_name(name: &str) -> Result<(), PatchError> {
    if name.trim().is_empty() || name.chars().any(|c| c == '\n' || c == '\r') {
        return Err(PatchError::InvalidName(format!("{name:?}")));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Editing
// ---------------------------------------------------------------------------

fn key_lines(key_text: &str, inline: &str, block: &[String], comment: Option<&str>) -> Vec<String> {
    let mut first = format!("{key_text}:");
    if !inline.is_empty() {
        first.push(' ');
        first.push_str(inline);
    }
    if let Some(c) = comment {
        if block.is_empty() {
            first.push(' ');
            first.push_str(c);
        }
    }
    let mut lines = vec![first];
    lines.extend(block.iter().cloned());
    lines
}

fn join_lines(lines: &[String], eol: &str) -> String {
    let mut out = String::new();
    for l in lines {
        out.push_str(l);
        out.push_str(eol);
    }
    out
}

/// Set `name` to `value`. `hint` forces the YAML type (`property:set type=`). A dotted `name` that
/// is not itself a top-level key and starts with a property holding a map addresses a key inside
/// that map (`metadata.version`, see [`nested`]); an exact top-level name always wins.
pub fn set_property(
    text: &str,
    name: &str,
    value: &Json,
    hint: Option<ValueType>,
) -> Result<String, PatchError> {
    validate_name(name)?;
    if let Some(path) = nested::target(text, name) {
        return nested::set_nested(text, &path, value, hint);
    }
    let out = set_top_level(text, name, value, hint)?;
    // Like a nested write, the result is read back: one that no longer parses, or that moved
    // another property, is refused; a value equal to the one already there (same items, same
    // type) leaves the text as it was, so the comments of a block list's items stay. A number is
    // always written, since an equal number may be written another way (`1.10` for `1.1`).
    // (a note the reader refuses is refused earlier by the key scanner, so an error here is the
    // edit's own)
    let after = read_properties(&out).map_err(|e| {
        PatchError::InvalidValue(format!(
            "the edit would leave the frontmatter unreadable ({e})"
        ))
    })?;
    let before = read_properties(text).unwrap_or_default();
    let others = |ps: &[NoteProperty]| -> Vec<NoteProperty> {
        ps.iter().filter(|p| p.name != name).cloned().collect()
    };
    if others(&before) != others(&after) {
        return Err(PatchError::Unsupported(
            name.to_string(),
            "the change could not be applied without altering other properties".into(),
        ));
    }
    let new = after.into_iter().find(|p| p.name == name);
    let old = before.into_iter().find(|p| p.name == name);
    match (old, new) {
        (Some(o), Some(n)) if o.value == n.value && o.vtype == n.vtype && o.vtype != "number" => {
            Ok(text.to_string())
        }
        _ => Ok(out),
    }
}

fn set_top_level(
    text: &str,
    name: &str,
    value: &Json,
    hint: Option<ValueType>,
) -> Result<String, PatchError> {
    let (inline, block) = render(value, hint)?;
    let Some(span) = fm_span(text) else {
        // No frontmatter: create the block (spec 7.6).
        let bom = span_bom(text);
        let eol = detect_eol(text, bom);
        let mut out = String::with_capacity(text.len() + 32);
        out.push_str(&text[..bom]);
        out.push_str(&format!("---{eol}"));
        out.push_str(&join_lines(
            &key_lines(&key_scalar(name), &inline, &block, None),
            eol,
        ));
        out.push_str(&format!("---{eol}"));
        out.push_str(&text[bom..]);
        return Ok(out);
    };
    let fm = &text[span.fm_start..span.fm_end];
    let keys = scan_keys(fm)?;
    let eol = detect_eol(text, span.open_start);
    let matches: Vec<usize> = keys
        .iter()
        .enumerate()
        .filter(|(_, (k, _))| k == name)
        .map(|(i, _)| i)
        .collect();
    match matches.as_slice() {
        [] => {
            let lines = key_lines(&key_scalar(name), &inline, &block, None);
            let mut out = String::with_capacity(text.len() + 32);
            out.push_str(&text[..span.fm_end]);
            out.push_str(&join_lines(&lines, eol));
            out.push_str(&text[span.fm_end..]);
            Ok(out)
        }
        [idx] => {
            let starts = line_starts(fm);
            let range = entry_range(fm, &starts, &keys, *idx);
            let first = &fm[starts[range.start]..starts[range.start + 1]];
            let first = first.trim_end_matches(['\r', '\n']);
            let plen = key_prefix_len(first, name).ok_or_else(|| {
                PatchError::Unsupported(
                    name.to_string(),
                    "its key line has a layout this editor does not rewrite (flow mapping or multi-key line)".into(),
                )
            })?;
            let comment = (range.end - range.start == 1)
                .then(|| trailing_comment(&first[plen..]))
                .flatten();
            let lines = key_lines(&first[..plen - 1], &inline, &block, comment);
            let mut out = String::with_capacity(text.len() + 32);
            out.push_str(&text[..span.fm_start + starts[range.start]]);
            out.push_str(&join_lines(&lines, eol));
            out.push_str(&text[span.fm_start + starts[range.end]..]);
            Ok(out)
        }
        _ => Err(PatchError::Unsupported(
            name.to_string(),
            "the key appears more than once".into(),
        )),
    }
}

fn span_bom(text: &str) -> usize {
    if text.starts_with('\u{feff}') {
        3
    } else {
        0
    }
}

/// Remove `name` (its lines only; a dotted nested name like [`set_property`]). Fails with
/// [`PatchError::NotFound`] when the note has no such property.
pub fn remove_property(text: &str, name: &str) -> Result<String, PatchError> {
    validate_name(name)?;
    if let Some(path) = nested::target(text, name) {
        return nested::remove_nested(text, &path);
    }
    let Some(span) = fm_span(text) else {
        return Err(PatchError::NotFound(name.to_string()));
    };
    let fm = &text[span.fm_start..span.fm_end];
    let keys = scan_keys(fm)?;
    let matches: Vec<usize> = keys
        .iter()
        .enumerate()
        .filter(|(_, (k, _))| k == name)
        .map(|(i, _)| i)
        .collect();
    let idx = match matches.as_slice() {
        [] => return Err(PatchError::NotFound(name.to_string())),
        [i] => *i,
        _ => {
            return Err(PatchError::Unsupported(
                name.to_string(),
                "the key appears more than once".into(),
            ))
        }
    };
    let starts = line_starts(fm);
    let range = entry_range(fm, &starts, &keys, idx);
    let first = fm[starts[range.start]..starts[range.start + 1]].trim_end_matches(['\r', '\n']);
    if key_prefix_len(first, name).is_none() {
        return Err(PatchError::Unsupported(
            name.to_string(),
            "its key line has a layout this editor does not rewrite (flow mapping or multi-key line)".into(),
        ));
    }
    let mut out = String::with_capacity(text.len());
    out.push_str(&text[..span.fm_start + starts[range.start]]);
    out.push_str(&text[span.fm_start + starts[range.end]..]);
    Ok(out)
}

/// The lines of the top-level entry `name` as written in the front matter (comment, quoting
/// and spelling included; no trailing line break), `None` when the note has no such entry. An
/// entry the patcher cannot rewrite is an error.
pub(crate) fn raw_entry(text: &str, name: &str) -> Result<Option<String>, PatchError> {
    validate_name(name)?;
    let Some(span) = fm_span(text) else {
        return Ok(None);
    };
    let fm = &text[span.fm_start..span.fm_end];
    let keys = scan_keys(fm)?;
    let matches: Vec<usize> = keys
        .iter()
        .enumerate()
        .filter(|(_, (k, _))| k == name)
        .map(|(i, _)| i)
        .collect();
    let idx = match matches.as_slice() {
        [] => return Ok(None),
        [i] => *i,
        _ => {
            return Err(PatchError::Unsupported(
                name.to_string(),
                "the key appears more than once".into(),
            ))
        }
    };
    let starts = line_starts(fm);
    let mut range = entry_range(fm, &starts, &keys, idx);
    let first = fm[starts[range.start]..starts[range.start + 1]].trim_end_matches(['\r', '\n']);
    if key_prefix_len(first, name).is_none() {
        return Err(PatchError::Unsupported(
            name.to_string(),
            "its key line has a layout this editor does not rewrite (flow mapping or multi-key line)".into(),
        ));
    }
    // A keep-chomped block scalar (`|+`, `>+`) keeps the blank lines before the next entry as part
    // of its value; `entry_range` trims them as separators, so take them back here.
    if opens_keep_chomped_scalar(first, name) {
        let next = keys.get(idx + 1).map_or(usize::MAX, |k| k.1);
        let limit = next.min(starts.len() - 1);
        while range.end < limit && is_blank_line(&fm[starts[range.end]..starts[range.end + 1]]) {
            range.end += 1;
        }
    }
    let raw = &fm[starts[range.start]..starts[range.end]];
    let raw = raw.strip_suffix('\n').unwrap_or(raw);
    let raw = raw.strip_suffix('\r').unwrap_or(raw);
    Ok(Some(raw.to_string()))
}

/// Put the raw lines `entry` (as [`raw_entry`] returns them) as the entry of `name`, replacing
/// the note's own entry or appending at the end of the front matter (creating a block when there
/// is none). Every other byte stays; line endings follow the note's.
pub(crate) fn put_raw_entry(text: &str, name: &str, entry: &str) -> Result<String, PatchError> {
    validate_name(name)?;
    let lines: Vec<String> = entry
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l).to_string())
        .collect();
    let first = lines.first().ok_or_else(|| {
        PatchError::InvalidValue(format!("an empty entry cannot be put as {name}"))
    })?;
    if key_prefix_len(first, name).is_none() {
        return Err(PatchError::InvalidValue(format!(
            "the entry does not name {name}"
        )));
    }
    let Some(span) = fm_span(text) else {
        let bom = span_bom(text);
        let eol = detect_eol(text, bom);
        let mut out = String::with_capacity(text.len() + 32);
        out.push_str(&text[..bom]);
        out.push_str(&format!("---{eol}"));
        out.push_str(&join_lines(&lines, eol));
        out.push_str(&format!("---{eol}"));
        out.push_str(&text[bom..]);
        return Ok(out);
    };
    let fm = &text[span.fm_start..span.fm_end];
    let keys = scan_keys(fm)?;
    let eol = detect_eol(text, span.open_start);
    let matches: Vec<usize> = keys
        .iter()
        .enumerate()
        .filter(|(_, (k, _))| k == name)
        .map(|(i, _)| i)
        .collect();
    match matches.as_slice() {
        [] => {
            let mut out = String::with_capacity(text.len() + 32);
            out.push_str(&text[..span.fm_end]);
            out.push_str(&join_lines(&lines, eol));
            out.push_str(&text[span.fm_end..]);
            Ok(out)
        }
        [idx] => {
            let starts = line_starts(fm);
            let mut range = entry_range(fm, &starts, &keys, *idx);
            let first = &fm[starts[range.start]..starts[range.start + 1]];
            let first = first.trim_end_matches(['\r', '\n']);
            if key_prefix_len(first, name).is_none() {
                return Err(PatchError::Unsupported(
                    name.to_string(),
                    "its key line has a layout this editor does not rewrite (flow mapping or multi-key line)".into(),
                ));
            }
            // The restored entry carries its own trailing blank lines (a keep-chomped scalar's
            // value): drop the blank lines the replacement had there so they are not doubled
            // or gained. A keep-chomped scalar absorbs any blank line that follows it in the
            // replacement, even when the restored entry itself has none.
            let keep_chomped = opens_keep_chomped_scalar(first, name);
            if keep_chomped || lines.last().is_some_and(|l| l.trim().is_empty()) {
                let next = keys.get(*idx + 1).map_or(usize::MAX, |k| k.1);
                let limit = next.min(starts.len() - 1);
                while range.end < limit
                    && is_blank_line(&fm[starts[range.end]..starts[range.end + 1]])
                {
                    range.end += 1;
                }
            }
            let mut out = String::with_capacity(text.len() + 32);
            out.push_str(&text[..span.fm_start + starts[range.start]]);
            out.push_str(&join_lines(&lines, eol));
            out.push_str(&text[span.fm_start + starts[range.end]..]);
            Ok(out)
        }
        _ => Err(PatchError::Unsupported(
            name.to_string(),
            "the key appears more than once".into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Lines outside `old_lines` (old) and the matching new region are equal.
    fn only_changed(old: &str, new: &str, old_lines: Range<usize>, new_count: usize) {
        let o: Vec<&str> = old.split_inclusive('\n').collect();
        let n: Vec<&str> = new.split_inclusive('\n').collect();
        assert_eq!(&o[..old_lines.start], &n[..old_lines.start], "prefix");
        let tail = o.len() - old_lines.end;
        assert_eq!(&o[old_lines.end..], &n[n.len() - tail..], "suffix");
        assert_eq!(n.len(), o.len() - old_lines.len() + new_count, "count");
    }

    const NOTE: &str = "---\n# top comment\nstatus: draft # keep me\n\n# about due\ndue: 2024-03-01\n\"odd key\": 1\ntags: [a, b]\nrelated:\n  - \"[[X]]\"\n  # inner comment\n  - plain\nlast: end\n---\n# Body\n\ntext --- [[Link]]\n";

    /// `shared/list-text-vectors.json`, which the TS `splitList` tests read too.
    #[test]
    fn a_list_given_as_text_is_read_one_way() {
        let v: Json =
            serde_json::from_str(include_str!("../../../shared/list-text-vectors.json")).unwrap();
        let cases = |k: &str| v[k].as_array().unwrap().clone();
        for c in cases("line") {
            let got: Vec<Json> = split_list_line(c["text"].as_str().unwrap())
                .into_iter()
                .map(Json::String)
                .collect();
            assert_eq!(Json::Array(got), c["items"], "line {c}");
        }
        for c in cases("tags") {
            let got = parse_tag_list(c["text"].as_str().unwrap()).unwrap();
            assert_eq!(Json::Array(got), c["items"], "tags {c}");
        }
        for c in cases("list") {
            let got = parse_list(c["text"].as_str().unwrap());
            if c["error"] == true {
                let e = got.expect_err(&c.to_string());
                assert!(e.to_string().contains("JSON array"), "{e}");
            } else {
                assert_eq!(Json::Array(got.unwrap()), c["items"], "list {c}");
            }
        }
        // the app's joinList output (a copied Bases list cell) reads back as the same items
        for c in cases("join") {
            let got = parse_list(c["text"].as_str().unwrap()).unwrap();
            assert_eq!(Json::Array(got), c["items"], "join {c}");
        }
        assert!(json_list("[]").is_some() && json_list("[\"a\", 2]").is_some());
        assert!(json_list("[[A]]").is_none() && json_list("a\nb").is_none());
    }

    /// `shared/yaml-text-vectors.json`: text that some YAML reader takes for another type is
    /// quoted, and reads back as the same text here (the TS test checks the app's parser).
    #[test]
    fn text_scalars_read_back_as_text() {
        let v: Json =
            serde_json::from_str(include_str!("../../../shared/yaml-text-vectors.json")).unwrap();
        for c in v["cases"].as_array().unwrap() {
            let text = c["text"].as_str().unwrap();
            assert_eq!(text_scalar(text), c["yaml"].as_str().unwrap(), "{c}");
            assert_eq!(reserved_word(text), c["reserved"] == true, "{c}");
            let note = set_property("", "k", &json!(text), Some(ValueType::Text)).unwrap();
            let p = read_property(&note, "k").unwrap().unwrap();
            assert_eq!((p.value, p.vtype), (json!(text), "text"), "{c}");
        }
    }

    /// Every caller of the write path that hands a string to a list (the Bases cell command with
    /// `valueType: "list"`, `property:set`) goes through [`parse_list`]; an array is unchanged.
    #[test]
    fn a_string_for_a_list_goes_through_the_one_parser() {
        let s = set_property("", "p", &json!("[[Doe, John]], b"), Some(ValueType::List)).unwrap();
        assert_eq!(s, "---\np:\n  - \"[[Doe, John]]\"\n  - b\n---\n");
        let a = set_property(
            "",
            "p",
            &json!(["[[Doe, John]]", "b"]),
            Some(ValueType::List),
        )
        .unwrap();
        assert_eq!(a, s);
        assert_eq!(
            set_property("", "p", &json!(["a, b"]), None).unwrap(),
            "---\np:\n  - a, b\n---\n"
        );
    }

    /// A bare JSON number keeps the form it was written in, alone and as a list item; the items
    /// of an array are cut at its top-level commas, a string's own commas and brackets kept.
    #[test]
    fn a_json_number_keeps_its_written_form() {
        for (raw, want) in [
            ("42", json!(42)),
            ("1.5", json!(1.5)),
            ("-3", json!(-3)),
            (" 7 ", json!(7)),
            ("1.10", json!("1.10")),
            ("1e3", json!("1e3")),
            ("-0", json!("-0")),
            ("12345678901234567890", json!("12345678901234567890")),
            (
                "123456789012345678901234",
                json!("123456789012345678901234"),
            ),
        ] {
            assert_eq!(json_number(raw), want, "{raw}");
        }
        assert_eq!(
            json_list(r#" [ "a,b" , 1.10,"\"],",null, true ] "#).unwrap(),
            vec![
                json!("a,b"),
                json!("1.10"),
                json!("\"],"),
                Json::Null,
                json!(true)
            ]
        );
        assert_eq!(json_list("[]").unwrap(), Vec::<Json>::new());
        assert_eq!(json_list("[ 2 ]").unwrap(), vec![json!(2)]);
    }

    /// The read-back check (no other property moves) passes every ordinary write, a value that
    /// looks like another key included; a number is rewritten even when equal, in the form given.
    #[test]
    fn the_read_back_lets_ordinary_writes_through() {
        let note = "---\np: 1.1\nq: 2\n---\n";
        let out = set_property(note, "p", &json!("x\nq: 9"), Some(ValueType::Text)).unwrap();
        assert_eq!(out, "---\np: \"x\\nq: 9\"\nq: 2\n---\n");
        assert_eq!(
            set_property(note, "p", &json!("1.10"), Some(ValueType::Number)).unwrap(),
            "---\np: 1.10\nq: 2\n---\n"
        );
    }

    #[test]
    fn value_type_names_come_from_the_one_list() {
        assert_eq!(
            ValueType::names(),
            "text, list, number, checkbox, date, datetime"
        );
        for t in ValueType::ALL {
            assert_eq!(ValueType::parse(&t.name().to_uppercase()), Some(t));
        }
    }

    #[test]
    fn marker_lines_are_one_based() {
        let keys = scan_keys("a: 1\nb:\n  c: 2\nd: [x]\n").unwrap();
        assert_eq!(
            keys,
            vec![("a".into(), 0), ("b".into(), 1), ("d".into(), 3)]
        );
    }

    #[test]
    fn replaces_only_the_key_line_and_keeps_inline_comment() {
        let new = set_property(NOTE, "status", &json!("done"), None).unwrap();
        assert!(new.contains("status: done # keep me\n"));
        only_changed(NOTE, &new, 2..3, 1);
    }

    #[test]
    fn replaces_block_list_and_keeps_following_keys() {
        let new = set_property(NOTE, "related", &json!(["[[Y]]", "z w"]), None).unwrap();
        assert!(new.contains("related:\n  - \"[[Y]]\"\n  - z w\nlast: end\n"));
        // old range: lines 8..12 (key, 3 list lines incl. comment) -> 3 lines
        only_changed(NOTE, &new, 8..12, 3);
        assert!(!new.contains("inner comment"));
    }

    #[test]
    fn flow_list_to_scalar_and_quoted_key() {
        let new = set_property(NOTE, "tags", &json!("x"), None).unwrap();
        assert!(new.contains("tags: x\nrelated:"));
        only_changed(NOTE, &new, 7..8, 1);
        let new = set_property(NOTE, "odd key", &json!(2), None).unwrap();
        assert!(new.contains("\"odd key\": 2\n"));
        only_changed(NOTE, &new, 6..7, 1);
    }

    #[test]
    fn comments_and_blank_lines_between_entries_survive() {
        let new = set_property(NOTE, "due", &json!("2024-04-02"), Some(ValueType::Date)).unwrap();
        assert!(new.contains("\n\n# about due\ndue: 2024-04-02\n\"odd key\""));
        only_changed(NOTE, &new, 5..6, 1);
        let removed = remove_property(NOTE, "status").unwrap();
        only_changed(NOTE, &removed, 2..3, 0);
        assert!(removed.contains("# top comment\n\n# about due"));
    }

    #[test]
    fn appends_new_key_before_closing_fence() {
        let new = set_property(NOTE, "added", &json!(true), None).unwrap();
        assert!(new.contains("last: end\nadded: true\n---\n# Body"));
        only_changed(NOTE, &new, 13..13, 1);
    }

    #[test]
    fn crlf_and_bom_are_kept() {
        let src = "\u{feff}---\r\ntitle: A\r\ntags:\r\n  - a\r\n---\r\nBody\r\n";
        let new = set_property(src, "tags", &json!(["a", "b"]), None).unwrap();
        assert_eq!(
            new,
            "\u{feff}---\r\ntitle: A\r\ntags:\r\n  - a\r\n  - b\r\n---\r\nBody\r\n"
        );
        let new = set_property(src, "n", &json!(3), None).unwrap();
        assert_eq!(
            new,
            "\u{feff}---\r\ntitle: A\r\ntags:\r\n  - a\r\nn: 3\r\n---\r\nBody\r\n"
        );
        assert_eq!(
            remove_property(src, "tags").unwrap(),
            "\u{feff}---\r\ntitle: A\r\n---\r\nBody\r\n"
        );
    }

    #[test]
    fn creates_block_when_missing() {
        assert_eq!(
            set_property("Body\n", "a", &json!("b"), None).unwrap(),
            "---\na: b\n---\nBody\n"
        );
        assert_eq!(
            set_property("\u{feff}Body\r\nx\r\n", "a", &json!([1, 2]), None).unwrap(),
            "\u{feff}---\r\na:\r\n  - 1\r\n  - 2\r\n---\r\nBody\r\nx\r\n"
        );
        assert_eq!(
            set_property("", "a", &json!(1), None).unwrap(),
            "---\na: 1\n---\n"
        );
        // An unterminated leading `---` is a horizontal rule, not frontmatter.
        assert_eq!(
            set_property("---\nhr\n", "a", &json!(1), None).unwrap(),
            "---\na: 1\n---\n---\nhr\n"
        );
    }

    #[test]
    fn empty_frontmatter_block_gets_the_key() {
        assert_eq!(
            set_property("---\n---\nx\n", "a", &json!(1), None).unwrap(),
            "---\na: 1\n---\nx\n"
        );
    }

    #[test]
    fn unparsable_frontmatter_is_never_touched() {
        let broken = "---\nkey: [oops\nother: : :\n---\nBody\n";
        assert!(matches!(
            set_property(broken, "a", &json!(1), None),
            Err(PatchError::Unparsable(_))
        ));
        assert!(matches!(
            remove_property(broken, "key"),
            Err(PatchError::Unparsable(_))
        ));
        assert!(matches!(
            set_property("---\n- a\n- b\n---\n", "a", &json!(1), None),
            Err(PatchError::Unparsable(_))
        ));
    }

    #[test]
    fn flow_mapping_and_duplicates_are_explicit_errors() {
        assert!(matches!(
            set_property("---\n{a: 1, b: 2}\n---\n", "a", &json!(2), None),
            Err(PatchError::Unsupported(..))
        ));
        assert!(matches!(
            set_property("---\na: 1\na: 2\n---\n", "a", &json!(3), None),
            Err(PatchError::Unsupported(..))
        ));
    }

    #[test]
    fn remove_missing_is_not_found() {
        assert_eq!(
            remove_property(NOTE, "nope"),
            Err(PatchError::NotFound("nope".into()))
        );
        assert_eq!(
            remove_property("no frontmatter", "a"),
            Err(PatchError::NotFound("a".into()))
        );
    }

    #[test]
    fn removing_the_last_key_keeps_an_empty_block() {
        assert_eq!(
            remove_property("---\na: 1\n---\nx\n", "a").unwrap(),
            "---\n---\nx\n"
        );
    }

    #[test]
    fn value_rendering() {
        let r = |v: Json, h: Option<ValueType>| {
            let out = set_property("---\n---\n", "k", &v, h).unwrap();
            out.trim_start_matches("---\n")
                .trim_end_matches("---\n")
                .to_string()
        };
        assert_eq!(r(json!(true), None), "k: true\n");
        assert_eq!(r(json!(2.5), None), "k: 2.5\n");
        assert_eq!(r(json!("5"), None), "k: \"5\"\n");
        assert_eq!(r(json!("true"), Some(ValueType::Checkbox)), "k: true\n");
        assert_eq!(r(json!("7"), Some(ValueType::Number)), "k: 7\n");
        assert_eq!(r(json!(7), Some(ValueType::Text)), "k: \"7\"\n");
        assert_eq!(
            r(json!("2024-01-05"), Some(ValueType::Date)),
            "k: 2024-01-05\n"
        );
        assert_eq!(r(json!("2024-01-05"), None), "k: \"2024-01-05\"\n");
        assert_eq!(
            r(json!("2024-01-05T10:30:00"), Some(ValueType::DateTime)),
            "k: 2024-01-05T10:30:00\n"
        );
        assert_eq!(
            r(json!("a, b ,c"), Some(ValueType::List)),
            "k:\n  - a\n  - b\n  - c\n"
        );
        assert_eq!(r(json!([]), None), "k: []\n");
        assert_eq!(r(json!(null), None), "k:\n");
        assert_eq!(r(json!("plain words"), None), "k: plain words\n");
        assert_eq!(r(json!("a: b"), None), "k: \"a: b\"\n");
        assert_eq!(r(json!("[[Note]]"), None), "k: \"[[Note]]\"\n");
        assert_eq!(r(json!("#tag"), None), "k: \"#tag\"\n");
        assert_eq!(r(json!(" pad"), None), "k: \" pad\"\n");
        assert_eq!(r(json!("two\nlines"), None), "k: \"two\\nlines\"\n");
        assert_eq!(r(json!(""), None), "k: \"\"\n");
        assert_eq!(r(json!("null"), None), "k: \"null\"\n");
        assert_eq!(r(json!("-x"), None), "k: -x\n");
        assert_eq!(r(json!("Yes"), None), "k: \"Yes\"\n");
        assert_eq!(r(json!("- x"), None), "k: \"- x\"\n");
        assert_eq!(
            r(json!({"a": 1, "b": "x y"}), None),
            "k:\n  a: 1\n  b: x y\n"
        );
    }

    #[test]
    fn invalid_values_are_rejected() {
        let bad = |v: Json, h: ValueType| set_property("", "k", &v, Some(h)).unwrap_err();
        assert!(matches!(
            bad(json!("2024-13-40"), ValueType::Date),
            PatchError::InvalidValue(_)
        ));
        assert!(matches!(
            bad(json!("abc"), ValueType::Number),
            PatchError::InvalidValue(_)
        ));
        assert!(matches!(
            bad(json!("yes"), ValueType::Checkbox),
            PatchError::InvalidValue(_)
        ));
        assert!(matches!(
            bad(json!(["a"]), ValueType::Text),
            PatchError::InvalidValue(_)
        ));
        assert!(matches!(
            set_property("", " ", &json!(1), None),
            Err(PatchError::InvalidName(_))
        ));
    }

    #[test]
    fn set_then_read_round_trips_every_type() {
        let cases: Vec<(Json, Option<ValueType>, &str)> = vec![
            (json!("hello world"), None, "text"),
            (json!("12"), Some(ValueType::Text), "text"),
            (json!(12), None, "number"),
            (json!(true), None, "bool"),
            (json!("2024-02-03"), Some(ValueType::Date), "date"),
            (
                json!("2024-02-03T04:05:06"),
                Some(ValueType::DateTime),
                "datetime",
            ),
            (json!(["a", "b c", "[[L]]"]), None, "list"),
            (json!("[[Note|alias]]"), None, "link"),
        ];
        for (value, hint, vtype) in cases {
            let out = set_property("---\nz: 1\n---\nbody\n", "k", &value, hint).unwrap();
            let props = read_properties(&out).unwrap();
            let p = props.iter().find(|p| p.name == "k").unwrap();
            assert_eq!(p.value, value, "value for {value}");
            assert_eq!(p.vtype, vtype, "type for {value}");
            let back = remove_property(&out, "k").unwrap();
            assert_eq!(back, "---\nz: 1\n---\nbody\n");
        }
    }

    #[test]
    fn read_properties_keeps_file_order() {
        let p = read_properties("---\nb: 1\na: 2\n---\n").unwrap();
        let names: Vec<_> = p.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["b", "a"]);
        assert!(read_properties("no fm").unwrap().is_empty());
        assert!(read_properties("---\nk: [oops\n---\n").is_err());
    }

    #[test]
    fn raw_keep_chomped_entry_consumes_replacement_blank_lines() {
        let old = "---\ncreated_at: |+\n  la\nupdated_at: 2026-12-01\n---\nBody\n";
        let raw = raw_entry(old, "created_at").unwrap().unwrap();
        assert_eq!(raw, "created_at: |+\n  la");
        // the replacement adds a blank line the old entry did not have: it is consumed, not
        // absorbed into the restored scalar's value
        let replacement = "---\ncreated_at: |+\n  la\n\nupdated_at: 2026-12-01\n---\nMore\n";
        let out = put_raw_entry(replacement, "created_at", &raw).unwrap();
        assert_eq!(
            out,
            "---\ncreated_at: |+\n  la\nupdated_at: 2026-12-01\n---\nMore\n"
        );
        // a whitespace-only trailing line in the entry still consumes the replacement's blanks
        let spaced = format!("{raw}\n ");
        let out = put_raw_entry(replacement, "created_at", &spaced).unwrap();
        assert_eq!(
            out,
            "---\ncreated_at: |+\n  la\n \nupdated_at: 2026-12-01\n---\nMore\n"
        );
        // an entry with its own trailing blank keeps it and drops the replacement's
        let old = "---\ncreated_at: |+\n  la\n\nupdated_at: 2026-12-01\n---\nBody\n";
        let raw = raw_entry(old, "created_at").unwrap().unwrap();
        assert_eq!(raw, "created_at: |+\n  la\n");
        let out = put_raw_entry(replacement, "created_at", &raw).unwrap();
        assert_eq!(
            out,
            "---\ncreated_at: |+\n  la\n\nupdated_at: 2026-12-01\n---\nMore\n"
        );
    }
}
