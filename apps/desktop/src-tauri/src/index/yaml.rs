//! Lenient YAML front-end for frontmatter.
//!
//! `yaml-rust2`'s own `Yaml` tree loses whether a scalar was quoted, and the
//! index must tell `date: 2024-01-05` (a date) from `date: "2024-01-05"` (text).
//! So this module drives the event parser directly and builds a small typed
//! tree ([`YNode`]) with its own scalar resolution (YAML 1.2 core schema plus
//! ISO dates/datetimes, the subset Obsidian properties distinguish).

use crate::bases::datetime;
use serde_json::{Map, Number, Value};
use yaml_rust2::parser::{Event, MarkedEventReceiver, Parser, Tag};
use yaml_rust2::scanner::{Marker, TScalarStyle};
use yaml_rust2::{Yaml, YamlEmitter};

/// Hard cap on materialised nodes; protects against alias bombs.
const MAX_NODES: usize = 200_000;

#[derive(Debug, Clone, PartialEq)]
pub enum YNode {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    /// `quoted` is true for single/double quoted and block scalars.
    Str {
        s: String,
        quoted: bool,
    },
    /// Unquoted `YYYY-MM-DD`. `ms` is naive milliseconds since the Unix epoch
    /// (the wall-clock date read as UTC midnight).
    Date {
        raw: String,
        ms: i64,
    },
    /// Unquoted ISO datetime. Naive wall-clock ms unless the text carries an
    /// offset, in which case it is converted to UTC.
    DateTime {
        raw: String,
        ms: i64,
    },
    Seq(Vec<YNode>),
    Map(Vec<(String, YNode)>),
}

impl YNode {
    pub fn to_json(&self) -> Value {
        match self {
            YNode::Null => Value::Null,
            YNode::Bool(b) => Value::Bool(*b),
            YNode::Int(i) => Value::Number((*i).into()),
            YNode::Float(f) => Number::from_f64(*f).map_or(Value::Null, Value::Number),
            YNode::Str { s, .. } | YNode::Date { raw: s, .. } | YNode::DateTime { raw: s, .. } => {
                Value::String(s.clone())
            }
            YNode::Seq(items) => Value::Array(items.iter().map(YNode::to_json).collect()),
            YNode::Map(pairs) => {
                let mut map = Map::new();
                for (k, v) in pairs {
                    map.insert(k.clone(), v.to_json());
                }
                Value::Object(map)
            }
        }
    }
}

enum Frame {
    Seq(Vec<YNode>, usize),
    Map(Vec<(String, YNode)>, Option<String>, usize),
}

#[derive(Default)]
struct Builder {
    stack: Vec<Frame>,
    anchors: std::collections::HashMap<usize, YNode>,
    root: Option<YNode>,
    nodes: usize,
    error: Option<String>,
    /// The chat note's TS semantics: duplicates and multiple documents are errors.
    strict: bool,
    documents: usize,
}

impl Builder {
    fn fail(&mut self, msg: impl Into<String>) {
        if self.error.is_none() {
            self.error = Some(msg.into());
        }
    }

    fn attach(&mut self, node: YNode, anchor: usize) {
        if anchor > 0 {
            self.anchors.insert(anchor, node.clone());
        }
        match self.stack.last_mut() {
            None => self.root = Some(node),
            Some(Frame::Seq(items, _)) => items.push(node),
            Some(Frame::Map(pairs, pending, _)) => match pending.take() {
                None => {
                    let key = key_string(&node);
                    *pending = Some(key);
                }
                Some(key) => {
                    // Duplicate keys: last one wins, keeping first position. The chat note's
                    // TS `yaml.parse` refuses them at every level instead.
                    let dup = pairs.iter().position(|(k, _)| *k == key);
                    if let Some(idx) = dup {
                        if self.strict {
                            self.fail(format!("Map keys must be unique: {key}"));
                        } else {
                            pairs[idx].1 = node;
                        }
                    } else {
                        pairs.push((key, node));
                    }
                }
            },
        }
    }
}

fn key_string(node: &YNode) -> String {
    match node {
        YNode::Null => "null".to_string(),
        YNode::Bool(b) => b.to_string(),
        YNode::Int(i) => i.to_string(),
        YNode::Float(f) => f.to_string(),
        YNode::Str { s, .. } | YNode::Date { raw: s, .. } | YNode::DateTime { raw: s, .. } => {
            s.clone()
        }
        other => other.to_json().to_string(),
    }
}

impl MarkedEventReceiver for Builder {
    fn on_event(&mut self, ev: Event, _mark: Marker) {
        self.nodes += 1;
        if self.nodes > MAX_NODES {
            self.fail("frontmatter too large or too deeply aliased");
            return;
        }
        match ev {
            Event::Scalar(value, style, anchor, tag) => {
                let node = if self.strict {
                    resolve_scalar_chat(&value, style, tag.as_ref())
                } else {
                    resolve_scalar(&value, style, tag.as_ref())
                };
                self.attach(node, anchor);
            }
            Event::SequenceStart(anchor, _) => self.stack.push(Frame::Seq(Vec::new(), anchor)),
            Event::MappingStart(anchor, _) => {
                self.stack.push(Frame::Map(Vec::new(), None, anchor));
            }
            Event::SequenceEnd => match self.stack.pop() {
                Some(Frame::Seq(items, anchor)) => self.attach(YNode::Seq(items), anchor),
                _ => self.fail("unbalanced sequence"),
            },
            Event::MappingEnd => match self.stack.pop() {
                Some(Frame::Map(pairs, pending, anchor)) => {
                    if pending.is_some() {
                        self.fail("mapping key without value");
                    }
                    self.attach(YNode::Map(pairs), anchor);
                }
                _ => self.fail("unbalanced mapping"),
            },
            Event::Alias(id) => match self.anchors.get(&id).cloned() {
                Some(node) => self.attach(node, 0),
                None => self.fail("alias to unknown anchor"),
            },
            Event::DocumentStart => {
                self.documents += 1;
                if self.strict && self.documents > 1 {
                    self.fail("Source contains multiple documents");
                }
            }
            Event::Nothing | Event::StreamStart | Event::StreamEnd | Event::DocumentEnd => {}
        }
    }
}

/// Parse the first YAML document of `text` (a byte order mark before it is no part of it). An empty
/// document yields `None`.
pub fn parse(text: &str) -> Result<Option<YNode>, String> {
    let mut builder = Builder::default();
    let mut parser = Parser::new_from_str(super::frontmatter::strip_bom(text));
    parser
        .load(&mut builder, false)
        .map_err(|e| format!("invalid YAML: {e}"))?;
    if let Some(err) = builder.error {
        return Err(err);
    }
    Ok(builder.root)
}

/// Parse a chat note's frontmatter with the desktop twin's `yaml.parse` semantics: the YAML 1.2
/// core schema for plain scalars, and errors for duplicate mapping keys and multiple documents
/// (the index's general [`parse`] stays last-wins and first-document, its callers rely on it).
pub fn parse_chat(text: &str) -> Result<Option<YNode>, String> {
    let mut builder = Builder {
        strict: true,
        ..Builder::default()
    };
    let mut parser = Parser::new_from_str(text);
    parser
        .load(&mut builder, true)
        .map_err(|e| format!("invalid YAML: {e}"))?;
    if let Some(err) = builder.error {
        return Err(err);
    }
    Ok(builder.root)
}

/// The YAML text of a tree: the one emitter (a `.base` and a `.chart` file are written with it). A
/// string that would read as something else is quoted, a float always reads back as one (`5.0`,
/// `1e20`), and there is no `---`.
pub fn emit(node: &YNode) -> String {
    let mut out = String::new();
    // writing to a String cannot fail
    let _ = YamlEmitter::new(&mut out).dump(&yaml_of(node));
    format!("{}\n", out.strip_prefix("---\n").unwrap_or(&out))
}

fn yaml_of(node: &YNode) -> Yaml {
    match node {
        YNode::Null => Yaml::Null,
        YNode::Bool(b) => Yaml::Boolean(*b),
        YNode::Int(i) => Yaml::Integer(*i),
        // `{f}` would write a whole number
        YNode::Float(f) => Yaml::Real(format!("{f:?}")),
        YNode::Str { s, .. } | YNode::Date { raw: s, .. } | YNode::DateTime { raw: s, .. } => {
            Yaml::String(s.clone())
        }
        YNode::Seq(items) => Yaml::Array(items.iter().map(yaml_of).collect()),
        YNode::Map(pairs) => Yaml::Hash(
            pairs
                .iter()
                .map(|(k, v)| (Yaml::String(k.clone()), yaml_of(v)))
                .collect(),
        ),
    }
}

/// What of `text` its tree does not hold, so a rewrite through [`emit`] drops it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Unkept {
    pub comments: bool,
    /// A second document after the one [`parse`] reads.
    pub documents: bool,
}

/// How many `#` of a file are tried as a comment ([`unkept`] parses the text once for each).
const COMMENT_TRIES: usize = 64;

/// What a rewrite of `text` drops. A `#` that may start a comment (first on its line or after a
/// blank) starts one when the text reads the same without the rest of its line, so quoting and
/// block scalars are told apart by the parser itself and not by a second reading of YAML.
pub fn unkept(text: &str) -> Unkept {
    let text = super::frontmatter::strip_bom(text);
    let Ok(tree) = parse(text) else {
        return Unkept::default();
    };
    let comment = |at: usize| {
        let end = text[at..].find('\n').map_or(text.len(), |n| at + n);
        let without = format!("{}{}", &text[..at], &text[end..]);
        parse(&without).is_ok_and(|t| t == tree)
    };
    let comments = text
        .match_indices('#')
        .map(|(at, _)| at)
        .filter(|at| {
            text[..*at]
                .chars()
                .next_back()
                .is_none_or(char::is_whitespace)
        })
        .take(COMMENT_TRIES)
        .any(comment);

    #[derive(Default)]
    struct Documents(usize);
    impl MarkedEventReceiver for Documents {
        fn on_event(&mut self, ev: Event, _mark: Marker) {
            self.0 += usize::from(matches!(ev, Event::DocumentStart));
        }
    }
    let mut documents = Documents::default();
    // the first document reads, so an error is in what comes after it
    let rest_fails = Parser::new_from_str(text)
        .load(&mut documents, true)
        .is_err();
    Unkept {
        comments,
        documents: rest_fails || documents.0 > 1,
    }
}

fn resolve_scalar(s: &str, style: TScalarStyle, tag: Option<&Tag>) -> YNode {
    if style != TScalarStyle::Plain {
        return YNode::Str {
            s: s.to_string(),
            quoted: true,
        };
    }
    if let Some(tag) = tag {
        if tag.suffix == "str" {
            return YNode::Str {
                s: s.to_string(),
                quoted: true,
            };
        }
    }
    resolve_plain(s)
}

pub fn resolve_plain(s: &str) -> YNode {
    match s {
        "" | "~" | "null" | "Null" | "NULL" => return YNode::Null,
        "true" | "True" | "TRUE" => return YNode::Bool(true),
        "false" | "False" | "FALSE" => return YNode::Bool(false),
        _ => {}
    }
    if let Some(n) = parse_number(s) {
        return n;
    }
    if let Some(ms) = parse_date(s) {
        return YNode::Date {
            raw: s.to_string(),
            ms,
        };
    }
    if let Some(ms) = parse_datetime(s) {
        return YNode::DateTime {
            raw: s.to_string(),
            ms,
        };
    }
    YNode::Str {
        s: s.to_string(),
        quoted: false,
    }
}

/// Decimal integers and finite floats. Leading-zero integers (`007`) and
/// `.inf`/`.nan` stay text: they are identifiers far more often than numbers.
fn parse_number(s: &str) -> Option<YNode> {
    let body = s.strip_prefix(['+', '-']).unwrap_or(s);
    if body.is_empty() {
        return None;
    }
    let bytes = body.as_bytes();
    if bytes.iter().all(u8::is_ascii_digit) {
        if bytes.len() > 1 && bytes[0] == b'0' {
            return None;
        }
        return s.parse::<i64>().ok().map(YNode::Int);
    }
    let first_ok = bytes[0].is_ascii_digit() || (bytes[0] == b'.' && bytes.len() > 1);
    if !first_ok
        || !bytes
            .iter()
            .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-'))
    {
        return None;
    }
    if bytes.len() > 1 && bytes[0] == b'0' && bytes[1].is_ascii_digit() {
        return None;
    }
    let f: f64 = s.parse().ok()?;
    f.is_finite().then_some(YNode::Float(f))
}

/// The chat note's YAML 1.2 core-schema scalar resolution (npm `yaml` 2.9): quoted/block scalars
/// stay strings; plain ones resolve null/bool/core int and float forms, with no date typing.
fn resolve_scalar_chat(s: &str, style: TScalarStyle, tag: Option<&Tag>) -> YNode {
    if style != TScalarStyle::Plain {
        return YNode::Str {
            s: s.to_string(),
            quoted: true,
        };
    }
    if let Some(tag) = tag {
        if tag.suffix == "str" {
            return YNode::Str {
                s: s.to_string(),
                quoted: true,
            };
        }
    }
    resolve_plain_chat(s)
}

fn resolve_plain_chat(s: &str) -> YNode {
    match s {
        "" | "~" | "null" | "Null" | "NULL" => return YNode::Null,
        "true" | "True" | "TRUE" => return YNode::Bool(true),
        "false" | "False" | "FALSE" => return YNode::Bool(false),
        _ => {}
    }
    if let Some(n) = parse_number_chat(s) {
        return n;
    }
    YNode::Str {
        s: s.to_string(),
        quoted: false,
    }
}

fn number_from_digits(radix: u32, digits: &str) -> Option<YNode> {
    match u64::from_str_radix(digits, radix) {
        Ok(n) if n <= i64::MAX as u64 => Some(YNode::Int(n as i64)),
        _ => {
            let f = digits.chars().fold(0.0f64, |acc, c| {
                acc * radix as f64 + c.to_digit(radix).unwrap() as f64
            });
            Some(YNode::Float(f))
        }
    }
}

/// YAML 1.2 core schema numbers as npm `yaml` resolves them: decimal integers with any leading
/// zeros and an optional sign, `0x`/`0o` unsigned ints, `.inf`/`.nan` specials (case variants of
/// the core schema), and floats with a dot or exponent.
fn parse_number_chat(s: &str) -> Option<YNode> {
    let (sign, unsigned) = match s.as_bytes().first() {
        Some(b'+') => (1.0, &s[1..]),
        Some(b'-') => (-1.0, &s[1..]),
        _ => (1.0, s),
    };
    match s {
        ".inf" | ".Inf" | ".INF" | "+.inf" | "+.Inf" | "+.INF" => {
            return Some(YNode::Float(f64::INFINITY));
        }
        "-.inf" | "-.Inf" | "-.INF" => return Some(YNode::Float(f64::NEG_INFINITY)),
        ".nan" | ".NaN" | ".NAN" => return Some(YNode::Float(f64::NAN)),
        _ => {}
    }
    if let Some(hex) = s.strip_prefix("0x") {
        if !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return number_from_digits(16, hex);
        }
        return None;
    }
    if let Some(oct) = s.strip_prefix("0o") {
        if !oct.is_empty() && oct.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
            return number_from_digits(8, oct);
        }
        return None;
    }
    if unsigned.is_empty() {
        return None;
    }
    let all_digits = unsigned.bytes().all(|b| b.is_ascii_digit());
    if all_digits {
        if let Ok(n) = s.parse::<i64>() {
            return Some(YNode::Int(n));
        }
        let f: f64 = s.parse().ok()?;
        return Some(YNode::Float(f));
    }
    // float grammar: digits/dot mantissa with at least one digit, optional exponent
    let bytes = unsigned.as_bytes();
    let mut i = 0;
    let mut int_digits = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
        int_digits += 1;
    }
    let mut frac_digits = 0;
    let mut has_dot = false;
    if i < bytes.len() && bytes[i] == b'.' {
        has_dot = true;
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
            frac_digits += 1;
        }
    }
    if int_digits == 0 && frac_digits == 0 {
        return None;
    }
    let mut has_exp = false;
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        has_exp = true;
        i += 1;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            i += 1;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return None;
        }
    }
    if i != bytes.len() || (!has_dot && !has_exp) {
        return None;
    }
    let f: f64 = s.parse().ok()?;
    Some(YNode::Float(if sign < 0.0 { -f.abs() } else { f }))
}

/// `YYYY-MM-DD`, as local-naive milliseconds. The grammar is the one of [`datetime::parse_date_parts`]
/// (the Bases engine's, `shared/date-vectors.json`): the index types a value a date exactly when
/// Bases reads it as one.
pub fn parse_date(s: &str) -> Option<i64> {
    let p = datetime::parse_date_parts(s)?;
    (!p.has_time).then_some(p.wall_ms)
}

/// A date with a time, `YYYY-MM-DD[T ]HH:MM[:SS[.fff]][Z|+hh[:mm]|-hh[:mm]]` (one grammar,
/// see [`parse_date`]): UTC milliseconds when it wrote an offset, else the wall clock as if UTC.
pub fn parse_datetime(s: &str) -> Option<i64> {
    let p = datetime::parse_date_parts(s)?;
    p.has_time
        .then(|| p.wall_ms - p.offset_min.unwrap_or(0) as i64 * datetime::MS_PER_MINUTE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalars_resolve_by_style() {
        let n = parse("a: 2024-01-05\nb: \"2024-01-05\"\nc: 2024-01-05T10:30:00\nd: 12\ne: '12'\nf:\ng: ~\nh: true\ni: \"true\"\nj: 1.5")
            .unwrap()
            .unwrap();
        let YNode::Map(m) = n else { panic!() };
        let get = |k: &str| m.iter().find(|(key, _)| key == k).unwrap().1.clone();
        assert!(matches!(get("a"), YNode::Date { .. }));
        assert!(matches!(get("b"), YNode::Str { quoted: true, .. }));
        assert!(matches!(get("c"), YNode::DateTime { .. }));
        assert_eq!(get("d"), YNode::Int(12));
        assert!(matches!(get("e"), YNode::Str { quoted: true, .. }));
        assert_eq!(get("f"), YNode::Null);
        assert_eq!(get("g"), YNode::Null);
        assert_eq!(get("h"), YNode::Bool(true));
        assert!(matches!(get("i"), YNode::Str { .. }));
        assert_eq!(get("j"), YNode::Float(1.5));
    }

    #[test]
    fn date_math() {
        assert_eq!(parse_date("1970-01-02"), Some(86_400_000));
        assert_eq!(parse_date("2024-02-30"), None);
        assert_eq!(parse_datetime("1970-01-01T00:00:01Z"), Some(1000));
        assert_eq!(parse_datetime("1970-01-01T01:00:00+01:00"), Some(0));
        assert_eq!(parse_datetime("1970-01-01 00:00"), Some(0));
        assert_eq!(parse_datetime("1970-01-01T25:00"), None);
    }

    /// The index types a value a date or a datetime exactly when the Bases engine reads it as one:
    /// the same vectors (`shared/date-vectors.json`) as `bases::datetime` and the web.
    #[test]
    fn typing_follows_the_one_date_grammar() {
        let file: serde_json::Value =
            serde_json::from_str(include_str!("../../../shared/date-vectors.json")).unwrap();
        for v in file["vectors"].as_array().unwrap() {
            let input = v["input"].as_str().unwrap();
            if input != input.trim() {
                continue; // a YAML plain scalar carries no outer space
            }
            let got = resolve_plain(input);
            let want = match (v["valid"].as_bool().unwrap(), v["hasTime"].as_bool()) {
                (true, Some(true)) => "datetime",
                (true, _) => "date",
                _ => "text",
            };
            let is = match got {
                YNode::Date { .. } => "date",
                YNode::DateTime { .. } => "datetime",
                _ => "text",
            };
            assert_eq!(is, want, "{input:?}");
        }
    }

    #[test]
    fn a_datetime_is_utc_with_its_offset_else_the_wall_clock() {
        assert_eq!(
            parse_datetime("2026-12-18T14:42:07-05:00"),
            parse_datetime("2026-12-18T19:42:07Z")
        );
        assert_eq!(parse_datetime("2026-12-18"), None);
        assert_eq!(parse_date("2026-12-18T14:42"), None);
    }

    #[test]
    fn numbers_stay_conservative() {
        assert_eq!(
            resolve_plain("007"),
            YNode::Str {
                s: "007".into(),
                quoted: false
            }
        );
        assert_eq!(resolve_plain("-3"), YNode::Int(-3));
        assert!(matches!(resolve_plain(".inf"), YNode::Str { .. }));
        assert!(matches!(resolve_plain("1.2.3"), YNode::Str { .. }));
    }

    #[test]
    fn what_is_emitted_reads_back_the_same() {
        let text = "a: 5.0\nb: 1e20\nc: \"5\"\nd: \"true\"\ne:\n  - 1\n  - x: ~\n";
        let tree = parse(text).unwrap().unwrap();
        let out = emit(&tree);
        assert_eq!(parse(&out).unwrap().unwrap().to_json(), tree.to_json());
        assert!(out.starts_with("a: 5.0\nb: 1e20\nc: \"5\"\n"), "{out}");
    }

    #[test]
    fn comments_and_later_documents_are_told_from_text() {
        let got = |text: &str| {
            let u = unkept(text);
            (u.comments, u.documents)
        };
        for text in [
            "a: \"[[N#^t]]\"\n",
            "a: \"x # y\"\n",
            "a: 'x # y'\n",
            "a: |\n  # in a block\n",
            "---\na: 1\n",
        ] {
            assert_eq!(got(text), (false, false), "{text:?}");
        }
        for text in [
            "# c\na: 1\n",
            "a: 1 # c",
            "\u{feff}# c\r\na: 1\r\n",
            "a: \"x # y\" # c\n",
        ] {
            assert_eq!(got(text), (true, false), "{text:?}");
        }
        assert_eq!(got("a: 1\n---\nb: 2\n"), (false, true));
        assert_eq!(got("a: 1\n---\nb: [\n"), (false, true));
    }

    #[test]
    fn a_byte_order_mark_is_no_part_of_the_first_key() {
        assert_eq!(parse("\u{feff}a: 1\n"), parse("a: 1\n"));
    }

    #[test]
    fn broken_yaml_is_an_error() {
        assert!(parse("key: [unclosed").is_err());
        assert!(parse("a: b: c").is_err());
        assert_eq!(parse("").unwrap(), None);
    }

    #[test]
    fn chat_parse_matches_yaml_1_2_core_numbers_and_refuses_strict_violations() {
        let one = |src: &str| parse_chat(&format!("k: {src}")).unwrap().unwrap();
        let YNode::Map(pairs) = one("007") else {
            panic!()
        };
        assert_eq!(pairs[0].1, YNode::Int(7));
        for (src, want) in [
            ("0x10", YNode::Int(16)),
            ("0o10", YNode::Int(8)),
            ("-007", YNode::Int(-7)),
            ("+1", YNode::Int(1)),
            ("00", YNode::Int(0)),
            ("00.5", YNode::Float(0.5)),
            (".5", YNode::Float(0.5)),
            ("5.", YNode::Float(5.0)),
            ("1e3", YNode::Float(1000.0)),
            ("1.0", YNode::Float(1.0)),
            (
                "1_000",
                YNode::Str {
                    s: "1_000".into(),
                    quoted: false,
                },
            ),
            (
                "0b10",
                YNode::Str {
                    s: "0b10".into(),
                    quoted: false,
                },
            ),
            (
                "0X10",
                YNode::Str {
                    s: "0X10".into(),
                    quoted: false,
                },
            ),
            (
                "-0x10",
                YNode::Str {
                    s: "-0x10".into(),
                    quoted: false,
                },
            ),
            (
                ".Nan",
                YNode::Str {
                    s: ".Nan".into(),
                    quoted: false,
                },
            ),
            ("true", YNode::Bool(true)),
            ("TRUE", YNode::Bool(true)),
            (
                "yes",
                YNode::Str {
                    s: "yes".into(),
                    quoted: false,
                },
            ),
            ("null", YNode::Null),
            (
                "\"007\"",
                YNode::Str {
                    s: "007".into(),
                    quoted: true,
                },
            ),
        ] {
            let YNode::Map(pairs) = one(src) else {
                panic!()
            };
            assert_eq!(pairs[0].1, want, "{src}");
        }
        for (src, inf, neg) in [
            (".inf", true, false),
            ("+.INF", true, false),
            ("-.Inf", true, true),
        ] {
            let YNode::Map(pairs) = one(src) else {
                panic!()
            };
            match pairs[0].1 {
                YNode::Float(f) => {
                    assert!(inf && f.is_infinite(), "{src}");
                    assert_eq!(f.is_sign_negative(), neg, "{src}");
                }
                ref other => panic!("{src}: {other:?}"),
            }
        }
        for src in [".nan", ".NaN", ".NAN"] {
            let YNode::Map(pairs) = one(src) else {
                panic!()
            };
            assert!(matches!(pairs[0].1, YNode::Float(f) if f.is_nan()), "{src}");
        }
        assert!(parse_chat("a: 1\n  b: 1\n  b: 2\n").is_err());
        assert!(parse_chat("a:\n  b: 1\n  b: 2\n").is_err());
        assert!(parse_chat("a: {b: 1, b: 2}\n").is_err());
        assert!(parse_chat("a: 1\na: 2\n").is_err());
        assert!(parse_chat("a: 1\n...\ncustom: 1\n").is_err());
        assert!(parse_chat("a: 1\n---\nc: 2\n").is_err());
        assert!(parse_chat("a: 1\n...\n").is_ok());
        // the index's general parser keeps its leniency
        assert!(parse("a: 1\na: 2\n").is_ok());
    }

    #[test]
    fn anchors_and_duplicates() {
        let n = parse("a: &x [1, 2]\nb: *x\nk: 1\nk: 2").unwrap().unwrap();
        let YNode::Map(m) = n else { panic!() };
        assert_eq!(m.len(), 3);
        assert_eq!(m[1].1, m[0].1);
        assert_eq!(m[2].1, YNode::Int(2));
    }
}
