//! The `.chart` file (`SPECs/charts-spec.md` "The file"): one owner of its keys, how they are read
//! and validated, and how the file is written back. Tauri-free.
//!
//! The file is YAML, read with the index's YAML front end (`index::yaml`, node-capped against
//! alias bombs). It is kept as written, key order and unknown keys included ([`ChartFile`]); a
//! rewrite re-emits it (comments are not kept, as for `.base` files). Two readings:
//!
//! - lenient, [`ChartFile::source_link`]: the `source` as a link, for the index and the rename,
//!   so a chart with a bad `type` still shows in backlinks and follows a rename;
//! - strict, [`ChartFile::check`]: every problem with the key it is about and how to fix it, and
//!   the [`ChartSpec`] the data is drawn from.
//!
//! [`KEYS`] and [`SERIES_KEYS`] are the one list of keys: unknown-key reports, the CLI help (a test
//! holds `cli::SPEC_HELP` to them) and the spec's section are checked against them.

use super::source;
use super::table::{words, ColumnType};
use crate::index::yaml::{self, YNode};
use serde_json::{Map, Value as Json};

/// The suffix of a chart file.
pub const SUFFIX: &str = ".chart";

/// A key of the file: its name, whether it must be given, and what it holds.
pub struct Key {
    pub name: &'static str,
    pub required: bool,
    pub doc: &'static str,
}

const fn key(name: &'static str, required: bool, doc: &'static str) -> Key {
    Key {
        name,
        required,
        doc,
    }
}

/// The keys of a chart, in the order Writer writes them.
pub const KEYS: &[Key] = &[
    key("type", true, "bar, line, area, pie or scatter"),
    key(
        "source",
        true,
        "one wiki link: a base's view [[x.base#View]] or a note's table [[Note#^id]]",
    ),
    key("x", true, "the column of the x axis (a pie's slice names)"),
    key(
        "y",
        true,
        "the series: a list of {field, aggregate?, label?, type?, axis?}",
    ),
    key("group", false, "a column whose values split each series"),
    key("stack", false, "true stacks the series of bars and areas"),
    key(
        "columns",
        false,
        "column types when the inferred one is wrong: {name: number|date|text|boolean}",
    ),
    key("title", false, "the chart's title"),
    key("xLabel", false, "the x axis' label"),
    key("yLabel", false, "the y axis' label"),
    key("legend", false, "false hides the legend"),
    key("sort", false, "x, -x, a series field, or -field"),
    key("limit", false, "at most this many points"),
];

/// The keys of one series (an item of `y`).
pub const SERIES_KEYS: &[Key] = &[
    key("field", true, "a column of numbers"),
    key("aggregate", false, "count, sum, avg, min or max"),
    key("label", false, "the series' name"),
    key(
        "type",
        false,
        "bar, line, area or scatter (a line over bars)",
    ),
    key("axis", false, "right puts the series on a second axis"),
];

words!(
    /// What a chart, or one of its series, draws.
    ChartType { Bar "bar", Line "line", Area "area", Pie "pie", Scatter "scatter" }
);

words!(
    /// How rows that share an `x` (and a `group`) value are combined.
    Aggregate { Count "count", Sum "sum", Avg "avg", Min "min", Max "max" }
);

words!(
    /// The axis a series is drawn against.
    Axis { Left "left", Right "right" }
);

/// What `sort` orders by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SortBy {
    X,
    Field(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sort {
    pub by: SortBy,
    pub descending: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Series {
    /// Its place in `y` (what a message about it says: `y[1]`).
    pub at: usize,
    pub field: String,
    pub aggregate: Option<Aggregate>,
    pub label: Option<String>,
    pub kind: Option<ChartType>,
    pub axis: Axis,
}

impl Series {
    /// The series' name: its label, else its field, with its aggregate when another series of `all`
    /// draws the same field (`cost (sum)`, `cost (count)`).
    pub fn name(&self, all: &[Series]) -> String {
        let repeated = || all.iter().filter(|s| s.field == self.field).count() > 1;
        match (&self.label, self.aggregate) {
            (Some(label), _) => label.clone(),
            (None, Some(a)) if repeated() => format!("{} ({})", self.field, a.name()),
            (None, _) => self.field.clone(),
        }
    }
}

/// A chart as validated: what the data is drawn from. Built even when some keys are wrong (a wrong
/// key keeps its default and is a problem), so the checks against the source can still list
/// theirs.
#[derive(Debug, Clone, PartialEq)]
pub struct ChartSpec {
    pub kind: ChartType,
    pub source: String,
    pub x: String,
    pub y: Vec<Series>,
    pub group: Option<String>,
    pub stack: bool,
    pub columns: Vec<(String, ColumnType)>,
    pub title: Option<String>,
    pub x_label: Option<String>,
    pub y_label: Option<String>,
    pub legend: bool,
    pub sort: Option<Sort>,
    pub limit: Option<usize>,
}

impl ChartSpec {
    /// The series the chart draws: every one, or a pie's first.
    pub fn drawn(&self) -> &[Series] {
        match self.kind {
            ChartType::Pie => &self.y[..self.y.len().min(1)],
            _ => &self.y,
        }
    }

    /// Does a key of the spec name the column `name`?
    pub fn names_column(&self, name: &str) -> bool {
        self.x == name
            || self.group.as_deref() == Some(name)
            || self.y.iter().any(|s| s.field == name)
            || self.columns.iter().any(|(c, _)| c == name)
    }

    /// Do the drawn series combine rows (they all have an aggregate)?
    pub fn aggregates(&self) -> bool {
        let drawn = self.drawn();
        drawn.iter().all(|s| s.aggregate.is_some()) && !drawn.is_empty()
    }
}

/// One problem of a chart: the key it is about (`y[1].field`) and what to do.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, specta::Type)]
pub struct Problem {
    pub key: String,
    pub message: String,
}

impl Problem {
    pub fn new(key: impl Into<String>, message: impl Into<String>) -> Problem {
        Problem {
            key: key.into(),
            message: message.into(),
        }
    }
}

impl std::fmt::Display for Problem {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(out, "{}: {}", self.key, self.message)
    }
}

/// The strict reading: the spec, every problem, and the warnings (unknown keys, ignored keys).
#[derive(Debug, Clone, PartialEq)]
pub struct Checked {
    pub spec: ChartSpec,
    pub problems: Vec<Problem>,
    pub warnings: Vec<String>,
}

/// The file as written: its top-level keys in order, unknown ones included.
#[derive(Debug, Clone, PartialEq)]
pub struct ChartFile {
    keys: Vec<(String, YNode)>,
}

impl ChartFile {
    /// Reads a chart file. An error when it is not YAML or not a mapping of keys.
    pub fn parse(text: &str) -> Result<ChartFile, String> {
        match yaml::parse(text)? {
            Some(YNode::Map(mut keys)) => {
                // a `source` written without quotes reads as a list in a list: it is the link, and a
                // rewrite writes it quoted (the emitter would spread the list over several lines)
                if let Some((_, node)) = keys.iter_mut().find(|(k, _)| k == "source") {
                    if let Some(s) = crate::index::frontmatter::unquoted_link(node) {
                        *node = YNode::Str { s, quoted: true };
                    }
                }
                Ok(ChartFile { keys })
            }
            None => Err(
                "the file is empty; a chart is a YAML mapping of keys (type, source, x, y)".into(),
            ),
            Some(_) => Err("a chart is a YAML mapping of keys (type, source, x, y)".into()),
        }
    }

    /// A chart from a spec given as JSON (`chart:create`): an object of keys.
    pub fn from_json(spec: &Json) -> Result<ChartFile, String> {
        let Json::Object(map) = spec else {
            return Err("the spec is a JSON object of keys (type, source, x, y)".into());
        };
        let mut file = ChartFile { keys: Vec::new() };
        file.update(map);
        Ok(file)
    }

    /// What "New chart" writes: a form and nothing else, so the tab lists what is still to give,
    /// each key with what it takes ([`KEYS`]).
    pub fn starter() -> ChartFile {
        let mut file = ChartFile { keys: Vec::new() };
        file.update(&Map::from_iter([(
            "type".to_string(),
            Json::from(ChartType::Bar.name()),
        )]));
        file
    }

    /// Sets the keys of `patch` (`chart:update`): a value replaces the key's, `null` removes the
    /// key. A new key goes in the place [`KEYS`] gives it, an unknown one at the end.
    pub fn update(&mut self, patch: &Map<String, Json>) {
        for (k, v) in patch {
            if v.is_null() {
                self.keys.retain(|(name, _)| name != k);
                continue;
            }
            let node = node_of(v);
            if let Some(slot) = self.keys.iter_mut().find(|(name, _)| name == k) {
                slot.1 = node;
                continue;
            }
            let rank = |name: &str| KEYS.iter().position(|key| key.name == name);
            // after the last key that comes before it in the table; an unknown key at the end
            let at = match rank(k) {
                Some(r) => self
                    .keys
                    .iter()
                    .rposition(|(name, _)| rank(name).is_some_and(|o| o < r))
                    .map_or(0, |i| i + 1),
                None => self.keys.len(),
            };
            self.keys.insert(at, (k.clone(), node));
        }
    }

    /// The file's text.
    pub fn to_yaml(&self) -> String {
        let body = yaml::emit(&YNode::Map(self.keys.clone()));
        // the emitter quotes `y` for YAML 1.1 readers (a boolean there); Writer reads YAML 1.2,
        // where it is the key `y`, and the key is written as the spec shows it
        match body.strip_prefix("\"y\":") {
            Some(rest) => format!("y:{rest}"),
            None => body.replace("\n\"y\":", "\ny:"),
        }
    }

    /// The file as JSON, keys in file order: what `chart:read` prints and `chart:create` takes.
    pub fn to_json(&self) -> Json {
        YNode::Map(self.keys.clone()).to_json()
    }

    fn get(&self, name: &str) -> Option<&YNode> {
        self.keys.iter().find(|(k, _)| k == name).map(|(_, v)| v)
    }

    /// The `source` as a link (`[[x]]`), quoted or not, whatever else the file holds: the lenient
    /// reading the index and the rename use. `None` when there is no such text.
    pub fn source_link(&self) -> Option<String> {
        let YNode::Str { s, .. } = self.get("source")? else {
            return None;
        };
        let link = s.trim();
        (link.starts_with("[[") && link.ends_with("]]")).then(|| link.to_string())
    }

    /// The text of `title`, if it is text.
    pub fn title(&self) -> Option<String> {
        self.get("title").and_then(text_of)
    }

    /// The strict reading of every key.
    pub fn check(&self) -> Checked {
        let mut c = Check::default();
        for (name, _) in &self.keys {
            if !KEYS.iter().any(|k| k.name == name) {
                c.warn(format!("{name}: unknown key; it is kept and not read"));
            }
        }
        for k in KEYS.iter().filter(|k| k.required) {
            if self.get(k.name).is_none() {
                c.problem(k.name, format!("missing; give {}", k.doc));
            }
        }
        let kind = self
            .get("type")
            .and_then(|n| c.word::<ChartType>("type", n, ChartType::parse, ChartType::words))
            .unwrap_or(ChartType::Bar);
        let source = self
            .get("source")
            .map_or_else(String::new, |n| match self.source_link() {
                Some(link) => {
                    if let Err(m) = source::check_link(&link) {
                        c.problem("source", m);
                    }
                    link
                }
                None => {
                    c.problem(
                        "source",
                        format!(
                            "{} is not a wiki link; give {}, quoted",
                            shown(n),
                            source::forms()
                        ),
                    );
                    String::new()
                }
            });
        let x = self
            .get("x")
            .and_then(|n| c.text("x", n))
            .unwrap_or_default();
        let y = self.get("y").map(|n| c.series(n)).unwrap_or_default();
        let group = self.get("group").and_then(|n| c.text("group", n));
        let stack = self
            .get("stack")
            .and_then(|n| c.bool("stack", n))
            .unwrap_or(false);
        let columns = self
            .get("columns")
            .map(|n| c.columns(n))
            .unwrap_or_default();
        let title = self.get("title").and_then(|n| c.text("title", n));
        let x_label = self.get("xLabel").and_then(|n| c.text("xLabel", n));
        let y_label = self.get("yLabel").and_then(|n| c.text("yLabel", n));
        let legend = self
            .get("legend")
            .and_then(|n| c.bool("legend", n))
            .unwrap_or(true);
        let sort =
            self.get("sort")
                .and_then(|n| c.text("sort", n))
                .map(|s| match s.strip_prefix('-') {
                    Some(rest) => (rest.to_string(), true),
                    None => (s, false),
                });
        let limit = self.get("limit").and_then(|n| match n {
            YNode::Int(i) if *i > 0 => usize::try_from(*i).ok(),
            other => {
                c.problem(
                    "limit",
                    format!("{} is not a whole number above 0", shown(other)),
                );
                None
            }
        });
        let mut spec = ChartSpec {
            kind,
            source,
            x,
            y,
            group,
            stack,
            columns,
            title,
            x_label,
            y_label,
            legend,
            sort: None,
            limit,
        };
        if let Some((by, descending)) = sort {
            spec.sort = c.sort(&spec, by, descending);
        }
        c.rules(&spec);
        Checked {
            spec,
            problems: c.problems,
            warnings: c.warnings,
        }
    }
}

#[derive(Default)]
struct Check {
    problems: Vec<Problem>,
    warnings: Vec<String>,
}

impl Check {
    fn problem(&mut self, key: impl Into<String>, message: impl Into<String>) {
        self.problems.push(Problem::new(key, message));
    }

    fn warn(&mut self, message: String) {
        self.warnings.push(message);
    }

    fn text(&mut self, key: &str, node: &YNode) -> Option<String> {
        let t = text_of(node);
        match &t {
            Some(s) if s.trim().is_empty() => {
                self.problem(key, "is empty; give a value or remove the key");
                None
            }
            Some(_) => t,
            None => {
                self.problem(key, format!("{} is not text", shown(node)));
                None
            }
        }
    }

    fn bool(&mut self, key: &str, node: &YNode) -> Option<bool> {
        match node {
            YNode::Bool(b) => Some(*b),
            other => {
                self.problem(key, format!("{} is not true or false", shown(other)));
                None
            }
        }
    }

    fn word<T>(
        &mut self,
        key: &str,
        node: &YNode,
        parse: fn(&str) -> Option<T>,
        words: fn() -> String,
    ) -> Option<T> {
        let text = self.text(key, node)?;
        let found = parse(&text);
        if found.is_none() {
            self.problem(key, format!("\"{text}\" is not one of {}", words()));
        }
        found
    }

    fn series(&mut self, node: &YNode) -> Vec<Series> {
        let YNode::Seq(items) = node else {
            self.problem(
                "y",
                format!(
                    "{} is not a list; give a list of series such as [{{field: revenue}}]",
                    shown(node)
                ),
            );
            return Vec::new();
        };
        if items.is_empty() {
            self.problem(
                "y",
                "is empty; give at least one series such as {field: revenue}",
            );
        }
        let mut out = Vec::new();
        for (i, item) in items.iter().enumerate() {
            let at = format!("y[{i}]");
            let YNode::Map(keys) = item else {
                self.problem(
                    &at,
                    format!(
                        "{} is not a series; write it as {{field: <column>}}",
                        shown(item)
                    ),
                );
                continue;
            };
            let get = |name: &str| keys.iter().find(|(k, _)| k == name).map(|(_, v)| v);
            for (name, _) in keys {
                if !SERIES_KEYS.iter().any(|k| k.name == name) {
                    self.warn(format!("{at}.{name}: unknown key; it is kept and not read"));
                }
            }
            let Some(field) = get("field") else {
                self.problem(
                    format!("{at}.field"),
                    "missing; give the column of the series",
                );
                continue;
            };
            let Some(field) = self.text(&format!("{at}.field"), field) else {
                continue;
            };
            let aggregate = get("aggregate").and_then(|n| {
                self.word(
                    &format!("{at}.aggregate"),
                    n,
                    Aggregate::parse,
                    Aggregate::words,
                )
            });
            let label = get("label").and_then(|n| self.text(&format!("{at}.label"), n));
            let kind = get("type").and_then(|n| {
                let k = self.word(&format!("{at}.type"), n, ChartType::parse, ChartType::words)?;
                if k == ChartType::Pie {
                    self.problem(
                        format!("{at}.type"),
                        "a series cannot be a pie; give bar, line, area or scatter, or make the chart's type pie",
                    );
                    return None;
                }
                Some(k)
            });
            let axis = get("axis")
                .and_then(|n| self.word(&format!("{at}.axis"), n, Axis::parse, Axis::words))
                .unwrap_or(Axis::Left);
            out.push(Series {
                at: i,
                field,
                aggregate,
                label,
                kind,
                axis,
            });
        }
        out
    }

    fn columns(&mut self, node: &YNode) -> Vec<(String, ColumnType)> {
        let YNode::Map(pairs) = node else {
            self.problem(
                "columns",
                format!(
                    "{} is not a mapping; write it as {{<column>: {}}}",
                    shown(node),
                    ColumnType::words().replace(", ", "|")
                ),
            );
            return Vec::new();
        };
        pairs
            .iter()
            .filter_map(|(name, v)| {
                let ty = self.word(
                    &format!("columns.{name}"),
                    v,
                    ColumnType::parse,
                    ColumnType::words,
                )?;
                Some((name.clone(), ty))
            })
            .collect()
    }

    fn sort(&mut self, spec: &ChartSpec, by: String, descending: bool) -> Option<Sort> {
        let sort = |by| Some(Sort { by, descending });
        if by == "x" || by == spec.x {
            return sort(SortBy::X);
        }
        let fields: Vec<&str> = spec.drawn().iter().map(|s| s.field.as_str()).collect();
        if !fields.contains(&by.as_str()) {
            self.problem(
                "sort",
                format!(
                    "\"{by}\" is not x or the field of a drawn series; give x, -x{}",
                    fields
                        .iter()
                        .map(|f| format!(", {f}, -{f}"))
                        .collect::<String>()
                ),
            );
            return None;
        }
        let of_field = fields.iter().filter(|f| **f == by).count();
        if of_field > 1 {
            self.problem(
                "sort",
                format!("\"{by}\" is the field of {of_field} series, so it names no one order; give x or -x, or draw the field once"),
            );
            return None;
        }
        if spec.group.is_some() {
            self.problem("sort", "with group, a chart sorts by x only; give x or -x");
            return None;
        }
        sort(SortBy::Field(by))
    }

    /// The rules between keys.
    fn rules(&mut self, spec: &ChartSpec) {
        let drawn = spec.drawn();
        let some = drawn.iter().filter(|s| s.aggregate.is_some()).count();
        if some > 0 && some < drawn.len() {
            self.problem(
                "y",
                "some series have an aggregate and some do not; give every series one, or none",
            );
        }
        match spec.kind {
            ChartType::Pie => {
                if spec.group.is_some() {
                    self.problem("group", "a pie has no groups; remove the key");
                }
                if spec.y.len() > 1 {
                    self.warn("y: a pie draws only the first series".into());
                }
                if spec.stack {
                    self.warn("stack: a pie does not stack; it is ignored".into());
                }
            }
            ChartType::Scatter if spec.stack => {
                self.warn("stack: a scatter does not stack; it is ignored".into());
            }
            _ => {}
        }
    }
}

/// The text of a scalar (a number or a date written without quotes is its text).
fn text_of(node: &YNode) -> Option<String> {
    match node {
        YNode::Str { s, .. } | YNode::Date { raw: s, .. } | YNode::DateTime { raw: s, .. } => {
            Some(s.clone())
        }
        YNode::Int(i) => Some(i.to_string()),
        YNode::Float(f) => Some(f.to_string()),
        _ => None,
    }
}

/// A value as a message quotes it.
fn shown(node: &YNode) -> String {
    match node {
        YNode::Null => "an empty value".into(),
        YNode::Seq(_) => "a list".into(),
        YNode::Map(_) => "a mapping".into(),
        other => node_json_text(other),
    }
}

fn node_json_text(node: &YNode) -> String {
    serde_json::to_string(&node.to_json()).unwrap_or_default()
}

/// A JSON value as a node of the file.
fn node_of(v: &Json) -> YNode {
    match v {
        Json::Null => YNode::Null,
        Json::Bool(b) => YNode::Bool(*b),
        Json::Number(n) => match n.as_i64() {
            Some(i) => YNode::Int(i),
            None => YNode::Float(n.as_f64().unwrap_or_default()),
        },
        Json::String(s) => YNode::Str {
            s: s.clone(),
            quoted: true,
        },
        Json::Array(a) => YNode::Seq(a.iter().map(node_of).collect()),
        Json::Object(m) => YNode::Map(m.iter().map(|(k, v)| (k.clone(), node_of(v))).collect()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const FULL: &str = "type: line\nsource: \"[[Budget#^sales-q3]]\"\nx: month\ny:\n  - field: revenue\n  - field: cost\n    label: Costs\n    type: bar\n    axis: right\ngroup: region\nstack: true\ncolumns:\n  month: date\ntitle: Revenue and cost\nxLabel: Month\nyLabel: EUR\nlegend: false\nsort: -x\nlimit: 12\n";

    fn checked(text: &str) -> Checked {
        ChartFile::parse(text).unwrap().check()
    }

    fn problems(text: &str) -> Vec<String> {
        checked(text)
            .problems
            .iter()
            .map(Problem::to_string)
            .collect()
    }

    #[test]
    fn every_key_of_the_model_is_read() {
        let c = checked(FULL);
        assert!(c.problems.is_empty() && c.warnings.is_empty(), "{c:?}");
        let s = c.spec;
        assert_eq!(s.kind, ChartType::Line);
        assert_eq!(s.source, "[[Budget#^sales-q3]]");
        assert_eq!(s.x, "month");
        assert_eq!(s.y.len(), 2);
        assert_eq!(s.y[1].name(&s.y), "Costs");
        assert_eq!(s.y[1].kind, Some(ChartType::Bar));
        assert_eq!(s.y[1].axis, Axis::Right);
        assert_eq!(s.group.as_deref(), Some("region"));
        assert!(s.stack && !s.legend);
        assert_eq!(s.columns, [("month".to_string(), ColumnType::Date)]);
        assert_eq!(s.title.as_deref(), Some("Revenue and cost"));
        assert_eq!(
            (s.x_label.as_deref(), s.y_label.as_deref()),
            (Some("Month"), Some("EUR"))
        );
        assert_eq!(
            s.sort,
            Some(Sort {
                by: SortBy::X,
                descending: true
            })
        );
        assert_eq!(s.limit, Some(12));
        // every key of the table appears in the full example: the table and the reader agree
        let file = ChartFile::parse(FULL).unwrap();
        for k in KEYS {
            assert!(
                file.get(k.name).is_some(),
                "{} is not in the example",
                k.name
            );
        }
        for k in SERIES_KEYS.iter().filter(|k| k.name != "aggregate") {
            assert!(FULL.contains(&format!("{}:", k.name)), "{}", k.name);
        }
    }

    #[test]
    fn a_file_with_every_problem_lists_every_one_with_its_key() {
        let got = problems(
            "type: donut\nsource: Budget\ny:\n  - field: revenue\n    aggregate: mean\n  - label: x\n  - 3\nstack: yes\nlimit: 0\nlegend: 1\ncolumns:\n  a: money\n",
        );
        assert_eq!(
            got,
            [
                "x: missing; give the column of the x axis (a pie's slice names)",
                "type: \"donut\" is not one of bar, line, area, pie, scatter",
                "source: \"Budget\" is not a wiki link; give a base's view [[x.base#View]] or a note's table [[Note#^id]], quoted",
                "y[0].aggregate: \"mean\" is not one of count, sum, avg, min, max",
                "y[1].field: missing; give the column of the series",
                "y[2]: 3 is not a series; write it as {field: <column>}",
                "stack: \"yes\" is not true or false",
                "columns.a: \"money\" is not one of number, date, text, boolean",
                "legend: 1 is not true or false",
                "limit: 0 is not a whole number above 0",
            ]
        );
    }

    #[test]
    fn missing_keys_say_what_to_give() {
        assert_eq!(
            problems("title: t\n"),
            [
                "type: missing; give bar, line, area, pie or scatter",
                "source: missing; give one wiki link: a base's view [[x.base#View]] or a note's table [[Note#^id]]",
                "x: missing; give the column of the x axis (a pie's slice names)",
                "y: missing; give the series: a list of {field, aggregate?, label?, type?, axis?}",
            ]
        );
    }

    #[test]
    fn the_rules_between_keys_are_problems_or_warnings() {
        let base = "source: \"[[B#^t]]\"\nx: m\n";
        assert_eq!(
            problems(&format!(
                "{base}type: bar\ny:\n  - field: a\n    aggregate: sum\n  - field: b\n"
            )),
            ["y: some series have an aggregate and some do not; give every series one, or none"]
        );
        let c = checked(&format!(
            "{base}type: pie\ny:\n  - field: a\n  - field: b\ngroup: g\nstack: true\n"
        ));
        assert_eq!(
            c.problems
                .iter()
                .map(Problem::to_string)
                .collect::<Vec<_>>(),
            ["group: a pie has no groups; remove the key"]
        );
        assert_eq!(
            c.warnings,
            [
                "y: a pie draws only the first series",
                "stack: a pie does not stack; it is ignored"
            ]
        );
        assert_eq!(
            problems(&format!("{base}type: bar\ny:\n  - field: a\n    type: pie\n")),
            ["y[0].type: a series cannot be a pie; give bar, line, area or scatter, or make the chart's type pie"]
        );
        assert_eq!(
            problems(&format!("{base}type: bar\ny:\n  - field: a\nsort: b\n")),
            ["sort: \"b\" is not x or the field of a drawn series; give x, -x, a, -a"]
        );
        assert_eq!(
            problems(&format!(
                "{base}type: bar\ny:\n  - field: a\ngroup: g\nsort: -a\n"
            )),
            ["sort: with group, a chart sorts by x only; give x or -x"]
        );
        let c = checked(&format!("{base}type: bar\ny:\n  - field: a\nsort: -a\n"));
        assert_eq!(
            c.spec.sort,
            Some(Sort {
                by: SortBy::Field("a".into()),
                descending: true
            })
        );
    }

    #[test]
    fn unknown_keys_are_warnings_and_survive_a_rewrite_in_place() {
        let text = "type: bar\ncolour: red\nsource: \"[[B#^t]]\"\nx: m\ny:\n  - field: a\n    dash: true\n";
        let c = checked(text);
        assert!(c.problems.is_empty(), "{:?}", c.problems);
        assert_eq!(
            c.warnings,
            [
                "colour: unknown key; it is kept and not read",
                "y[0].dash: unknown key; it is kept and not read"
            ]
        );
        let mut file = ChartFile::parse(text).unwrap();
        file.update(json!({"title": "T", "type": "line"}).as_object().unwrap());
        let out = file.to_yaml();
        assert_eq!(
            out,
            "type: line\ncolour: red\nsource: \"[[B#^t]]\"\nx: m\ny:\n  - field: a\n    dash: true\ntitle: T\n"
        );
        assert_eq!(ChartFile::parse(&out).unwrap().to_json(), file.to_json());
    }

    #[test]
    fn null_removes_a_key_and_new_keys_take_their_place_in_the_table() {
        let mut file =
            ChartFile::from_json(&json!({"y": [{"field": "a"}], "type": "bar"})).unwrap();
        file.update(
            json!({"source": "[[B#^t]]", "x": "m", "stack": true, "y": null})
                .as_object()
                .unwrap(),
        );
        assert_eq!(
            file.to_yaml(),
            "type: bar\nsource: \"[[B#^t]]\"\nx: m\nstack: true\n"
        );
        assert!(ChartFile::from_json(&json!([1])).is_err());
    }

    #[test]
    fn the_source_reads_quoted_or_as_the_unquoted_list_yaml_makes_of_it() {
        for text in [
            "source: \"[[Budget#^q3]]\"\n",
            "source: '[[Budget#^q3]]'\n",
            "source: [[Budget#^q3]]\n",
        ] {
            let f = ChartFile::parse(text).unwrap();
            assert_eq!(f.source_link().as_deref(), Some("[[Budget#^q3]]"), "{text}");
        }
        let f = ChartFile::parse("type: donut\nsource: \"[[Budget#^q3]]\"\n").unwrap();
        assert_eq!(
            f.source_link().as_deref(),
            Some("[[Budget#^q3]]"),
            "lenient"
        );
        assert_eq!(
            ChartFile::parse("source: plain\n").unwrap().source_link(),
            None
        );
    }

    #[test]
    fn a_source_written_without_quotes_stays_a_link_through_a_rewrite() {
        let mut f = ChartFile::parse("# by hand\ntype: bar\nsource: [[Budget#^q3]]\n").unwrap();
        assert_eq!(f.to_json()["source"], "[[Budget#^q3]]");
        f.update(json!({"x": "m"}).as_object().unwrap());
        assert_eq!(
            f.to_yaml(),
            "type: bar\nsource: \"[[Budget#^q3]]\"\nx: m\n",
            "on its line and quoted, where a rename finds it; comments are not kept"
        );
    }

    #[test]
    fn numbers_and_text_keep_their_kind_through_a_rewrite() {
        let text = "title: \"2026\"\na: 5.0\nb: 1e20\nc: \"true\"\nd: 7\n";
        let file = ChartFile::parse(text).unwrap();
        assert_eq!(
            ChartFile::parse(&file.to_yaml()).unwrap().to_json(),
            file.to_json()
        );
        assert_eq!(file.to_json()["title"], "2026");
    }

    #[test]
    fn a_pie_sorts_by_the_series_it_draws() {
        let pie = "type: pie\nsource: \"[[B#^t]]\"\nx: m\ny:\n  - field: a\n  - field: b\n";
        assert_eq!(
            problems(&format!("{pie}sort: -b\n")),
            ["sort: \"b\" is not x or the field of a drawn series; give x, -x, a, -a"]
        );
        assert!(problems(&format!("{pie}sort: -a\n")).is_empty());
    }

    #[test]
    fn a_scatter_ignores_stack_with_a_warning() {
        let c =
            checked("type: scatter\nsource: \"[[B#^t]]\"\nx: m\ny:\n  - field: a\nstack: true\n");
        assert!(c.problems.is_empty());
        assert_eq!(
            c.warnings,
            ["stack: a scatter does not stack; it is ignored"]
        );
    }

    #[test]
    fn a_file_that_is_not_a_mapping_says_so() {
        assert!(ChartFile::parse("").unwrap_err().contains("empty"));
        assert!(ChartFile::parse("- a\n").unwrap_err().contains("mapping"));
        assert!(ChartFile::parse("a: [\n").unwrap_err().contains("YAML"));
    }

    #[test]
    fn json_and_yaml_round_trip_in_file_order() {
        let file = ChartFile::parse(FULL).unwrap();
        let again = ChartFile::from_json(&file.to_json()).unwrap();
        assert_eq!(again.to_yaml(), ChartFile::parse(FULL).unwrap().to_yaml());
        assert_eq!(again.check(), file.check());
    }
}
