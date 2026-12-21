//! Query executor: a [`Document`], a view name and a [`RowSource`] in, a
//! plain-data [`BaseQueryResult`] out (filters, formulas, sort, groupBy,
//! limit, summaries). The result serializes with serde for the Tauri command
//! and for the CLI formatters (json/csv/tsv/md/paths).
//!
//! Pipeline: effective filter = global AND view -> pushdown hint -> candidate
//! rows from the source -> **every** candidate verified against the full
//! filter (correctness never depends on the source honouring the hint) ->
//! sort keys and group keys -> stable sort -> group -> limit -> cells for the
//! kept rows -> summaries. Semantics for the gaps in the docs: U2, U7, U8 in
//! [`super::choices`].

use super::ast::{BinaryOp, Expr, PropertyId};
use super::choices::{self, FilterErrorPolicy};
use super::context::{Clock, FileMeta, RowContext};
use super::document::{Direction, Document, Filter, Node, RowKind, View};
use super::interp::{Dialect, FormulaSet, Interp, Scope};
use super::lexer::ParseError;
use super::parser;
use super::value::{compare_for_sort, ErrorKind, ErrorValue, Value};
use crate::local_time::Zone;
use serde::ser::{Serialize, SerializeMap, Serializer};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::rc::Rc;

// ---------------------------------------------------------------------------
// Data source seam
// ---------------------------------------------------------------------------

/// Narrowing hint derived from the top-level AND conjuncts of the filters. A
/// source may use it to return fewer candidates (SQL pushdown) but must return
/// a **superset** of the matching rows; the engine re-checks everything.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PushdownHint {
    /// What the base's rows are (`rows:`): one per file, or one per task of the files below.
    pub rows: RowKind,
    /// `file.inFolder("x")`: every listed folder must contain the file.
    pub folders: Vec<String>,
    /// `file.ext == "md"` (without the dot).
    pub ext: Option<String>,
    /// Each entry is one `file.hasTag(a, b, ...)` conjunct (any-of inside,
    /// all conjuncts must hold).
    pub tags_any: Vec<Vec<String>>,
    /// `property <op> literal` on note properties.
    pub comparisons: Vec<Comparison>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub enum CompareOp {
    Eq,
    Ne,
    Lt,
    Gt,
    Le,
    Ge,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Comparison {
    /// Note property name.
    pub property: String,
    pub op: CompareOp,
    pub value: Value,
}

/// Where rows come from: the vault index in the app and the CLI, an in-memory
/// list in tests.
pub trait RowSource {
    /// Candidate rows, in a stable order (path order recommended: without a
    /// `sort` the result keeps this order).
    fn candidates(&self, hint: &PushdownHint) -> Result<Vec<Rc<dyn RowContext>>, String>;

    /// The `this` row (base file, embedding note or active file; U15).
    fn this_row(&self) -> Option<Rc<dyn RowContext>> {
        None
    }
}

#[derive(Clone, Copy, Debug)]
pub struct QueryOptions {
    /// What a filter evaluation error does (U4, spec 7.5).
    pub filter_errors: FilterErrorPolicy,
    /// The language the expressions follow. A document with `dialect: dql` selects the DQL
    /// dialect whatever this says (and then a row whose filter fails is dropped, as in Dataview).
    pub dialect: Dialect,
}

impl Default for QueryOptions {
    fn default() -> Self {
        QueryOptions {
            filter_errors: choices::FILTER_ERROR_POLICY,
            dialect: Dialect::Bases,
        }
    }
}

/// The dialect a document asks for: `dialect: dql` (a Writer extension key of the lowered DQL
/// query, `crate::dql`), else Bases.
fn doc_dialect(doc: &Document) -> Dialect {
    match doc.extra.iter().find(|(k, _)| k == "dialect") {
        Some((_, Node::Str(s))) if s == "dql" => Dialect::Dql,
        _ => Dialect::Bases,
    }
}

// ---------------------------------------------------------------------------
// Result
// ---------------------------------------------------------------------------

/// A value plus its display string, so consumers never re-implement display.
#[derive(Clone, Debug, PartialEq)]
pub struct Cell {
    pub value: Value,
    pub display: String,
    /// The zone a date with a time prints its offset in (`display` and the JSON form).
    pub zone: Zone,
}

impl Cell {
    pub fn new(value: Value, zone: Zone) -> Cell {
        let display = value.display_in(zone);
        Cell {
            value,
            display,
            zone,
        }
    }
}

/// The generated TypeScript describes a cell by [`super::wire::CellWire`], the shape the manual
/// `Serialize` below writes (a test keeps the two equal).
impl specta::Type for Cell {
    fn definition(types: &mut specta::Types) -> specta::datatype::DataType {
        <super::wire::CellWire as specta::Type>::definition(types)
    }
}

impl Serialize for Cell {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let j = self.value.to_json_in(self.zone);
        let mut m = s.serialize_map(None)?;
        if let serde_json::Value::Object(o) = &j {
            for (k, v) in o {
                m.serialize_entry(k, v)?;
            }
        }
        m.serialize_entry("display", &self.display)?;
        m.end()
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ViewInfo {
    pub name: String,
    #[serde(rename = "type")]
    pub view_type: String,
    /// Index in `views`, `None` for the implicit view of a base without views.
    pub index: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct Column {
    /// Property id as written in `order`.
    pub id: String,
    /// Canonical key (`PropertyId::key`).
    pub key: String,
    pub display_name: String,
    /// Summary configured for this column.
    pub summary: Option<String>,
    /// Pixel width from the view's `columnSize`, matched on the canonical key.
    pub width: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, specta::Type)]
pub struct Row {
    /// Vault-relative path of the file.
    pub path: String,
    /// The task's 1-based line in that file (rows of a `rows: tasks` base only; absent for a file).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub line: Option<u32>,
    /// One cell per column.
    pub cells: Vec<Cell>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, specta::Type)]
pub struct Group {
    pub key: Cell,
    /// Range of this group in the flat `rows`.
    pub start: usize,
    pub len: usize,
    /// Per column, `None` where no summary is configured.
    pub summaries: Vec<Option<Cell>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub enum QueryErrorKind {
    ViewNotFound,
    FilterSyntax,
    FilterEval,
    Source,
    /// The `.base` text itself does not parse.
    Document,
}

/// The explicit error state of a view (spec 7.5): shown instead of rows.
#[derive(Clone, Debug, PartialEq, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct QueryError {
    pub kind: QueryErrorKind,
    pub message: String,
    /// The offending filter expression.
    pub expression: Option<String>,
    /// The row on which evaluation failed.
    pub path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct BaseQueryResult {
    pub view: ViewInfo,
    /// Names of every view of the base, in file order (view switcher).
    pub available_views: Vec<String>,
    pub columns: Vec<Column>,
    /// Flat rows in final order (group order when grouped, limit applied).
    pub rows: Vec<Row>,
    pub groups: Option<Vec<Group>>,
    /// Summaries over all shown rows, aligned with `columns`.
    pub summaries: Vec<Option<Cell>>,
    /// Rows that passed the filters, before `limit`.
    pub total_matched: usize,
    pub error: Option<QueryError>,
    pub warnings: Vec<String>,
}

impl BaseQueryResult {
    /// The explicit error state for a `.base` text that does not parse.
    pub fn document_error(message: String) -> BaseQueryResult {
        BaseQueryResult {
            view: ViewInfo {
                name: String::new(),
                view_type: String::new(),
                index: None,
            },
            available_views: Vec::new(),
            columns: Vec::new(),
            rows: Vec::new(),
            groups: None,
            summaries: Vec::new(),
            total_matched: 0,
            error: Some(QueryError {
                kind: QueryErrorKind::Document,
                message,
                expression: None,
                path: None,
            }),
            warnings: Vec::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// Filters
// ---------------------------------------------------------------------------

enum Compiled {
    Expr(String, Expr),
    And(Vec<Compiled>),
    Or(Vec<Compiled>),
    Not(Vec<Compiled>),
}

fn compile_filter(f: &Filter) -> Result<Compiled, (String, ParseError)> {
    Ok(match f {
        Filter::Expr(src) => Compiled::Expr(
            src.clone(),
            parser::parse(src).map_err(|e| (src.clone(), e))?,
        ),
        Filter::And(v) => Compiled::And(v.iter().map(compile_filter).collect::<Result<_, _>>()?),
        Filter::Or(v) => Compiled::Or(v.iter().map(compile_filter).collect::<Result<_, _>>()?),
        Filter::Not(v) => Compiled::Not(v.iter().map(compile_filter).collect::<Result<_, _>>()?),
    })
}

/// A filter evaluation failure: the expression and the error value.
struct FilterFailure {
    expression: String,
    error: ErrorValue,
}

fn eval_filter(c: &Compiled, it: &Interp) -> Result<bool, FilterFailure> {
    match c {
        Compiled::Expr(src, ast) => match it.eval(ast, &Scope::root()) {
            Value::Error(e) => Err(FilterFailure {
                expression: src.clone(),
                error: e,
            }),
            v => Ok(it.truthy(&v)),
        },
        Compiled::And(v) => {
            for x in v {
                if !eval_filter(x, it)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        Compiled::Or(v) => {
            for x in v {
                if eval_filter(x, it)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        Compiled::Not(v) => {
            for x in v {
                if eval_filter(x, it)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
    }
}

// ---------------------------------------------------------------------------
// Pushdown extraction
// ---------------------------------------------------------------------------

/// The parsed AND-conjuncts of `filters`: top-level `Filter::And` groups and inline `&&` inside
/// an expression, in order. `Or` and `Not` are left out (nothing can be pushed down or relied on).
fn conjunct_exprs(filters: &[&Filter]) -> Vec<Expr> {
    fn sources<'a>(f: &'a Filter, out: &mut Vec<&'a str>) {
        match f {
            Filter::Expr(s) => out.push(s),
            Filter::And(v) => v.iter().for_each(|x| sources(x, out)),
            Filter::Or(_) | Filter::Not(_) => {}
        }
    }
    fn split(expr: Expr, out: &mut Vec<Expr>) {
        match expr {
            Expr::Binary(BinaryOp::And, l, r) => {
                split(*l, out);
                split(*r, out);
            }
            other => out.push(other),
        }
    }
    let mut srcs = Vec::new();
    for f in filters {
        sources(f, &mut srcs);
    }
    let mut out = Vec::new();
    for src in srcs {
        if let Ok(ast) = parser::parse(src) {
            split(ast, &mut out);
        }
    }
    out
}

fn is_file_properties(e: &Expr) -> bool {
    matches!(e, Expr::Member(o, n) if n == "properties" && matches!(&**o, Expr::Ident(ns) if ns == "file"))
}

/// The note property a direct comparison reads (`name`, `note.name`, `note["name"]`). Wrappers
/// that change the compared value (`date(name)`, `name.date()`, `file.properties.name`) are left
/// to the verification pass of `pushdown_hint`.
fn direct_property_name(e: &Expr) -> Option<String> {
    match e {
        Expr::Ident(n) if !matches!(n.as_str(), "file" | "note" | "formula" | "this") => {
            Some(n.clone())
        }
        Expr::Member(o, n) if matches!(&**o, Expr::Ident(ns) if ns == "note") => Some(n.clone()),
        Expr::Index(o, i) => match (&**o, &**i) {
            (Expr::Ident(ns), Expr::Str(k)) if ns == "note" => Some(k.clone()),
            _ => None,
        },
        _ => None,
    }
}

/// Append every note property `e` refers to, including directly wrapped references:
/// `note.<name>`, `note["<name>"]`, `file.properties.<name>`, member chains on a property
/// (`note.created_at.date()`, `created_at.year`), global calls such as `date(created_at)` or
/// `if(true, created_at, null)`, method-call arguments (`[date(...)].contains(created_at)`) and
/// value arithmetic (`created_at + "1d"`).
fn property_names(e: &Expr, out: &mut Vec<String>) {
    let mut push = |p: String| {
        if !out.contains(&p) {
            out.push(p);
        }
    };
    match e {
        Expr::Ident(n) if !matches!(n.as_str(), "file" | "note" | "formula" | "this") => {
            push(n.clone());
        }
        Expr::Member(o, n) => {
            if matches!(&**o, Expr::Ident(ns) if ns == "note") || is_file_properties(o) {
                push(n.clone());
            } else {
                let namespace = matches!(
                    &**o,
                    Expr::Ident(ns)
                        if matches!(ns.as_str(), "file" | "note" | "formula" | "this" | "task")
                );
                if !namespace {
                    property_names(o, out);
                }
            }
        }
        Expr::Index(o, i) => match (&**o, &**i) {
            (Expr::Ident(ns), Expr::Str(k)) if ns == "note" => push(k.clone()),
            (o, Expr::Str(k)) if is_file_properties(o) => push(k.clone()),
            (o, _) => {
                let namespace = matches!(
                    o,
                    Expr::Ident(ns)
                        if matches!(ns.as_str(), "file" | "note" | "formula" | "this" | "task")
                );
                if !namespace {
                    property_names(o, out);
                }
                property_names(i, out);
            }
        },
        Expr::Call(callee, args) => match &**callee {
            Expr::Ident(n)
                if !matches!(n.as_str(), "file" | "note" | "formula" | "this" | "task") =>
            {
                for arg in args {
                    property_names(arg, out);
                }
            }
            // Predicate methods test a value instead of reading it (`created_at.isType("date")`
            // is true for any stamped instant), so their result does not pin the property's value.
            Expr::Member(_, m) if matches!(m.as_str(), "isType" | "isTruthy" | "isEmpty") => {}
            Expr::Member(recv, _) => {
                property_names(recv, out);
                for arg in args {
                    property_names(arg, out);
                }
            }
            other => property_names(other, out),
        },
        Expr::List(items) => {
            for item in items {
                property_names(item, out);
            }
        }
        Expr::Unary(_, v) => property_names(v, out),
        Expr::Binary(_, l, r) => {
            property_names(l, out);
            property_names(r, out);
        }
        _ => {}
    }
}

fn literal(e: &Expr) -> Option<Value> {
    match e {
        Expr::Number(n) => Some(Value::Number(*n)),
        Expr::Str(s) => Some(Value::String(s.clone())),
        Expr::Bool(b) => Some(Value::Bool(*b)),
        Expr::Null => Some(Value::Null),
        _ => None,
    }
}

fn is_file_member(e: &Expr, name: &str) -> bool {
    matches!(e, Expr::Member(o, n) if n == name && matches!(&**o, Expr::Ident(ns) if ns == "file"))
}

fn flip(op: CompareOp) -> CompareOp {
    match op {
        CompareOp::Lt => CompareOp::Gt,
        CompareOp::Gt => CompareOp::Lt,
        CompareOp::Le => CompareOp::Ge,
        CompareOp::Ge => CompareOp::Le,
        o => o,
    }
}

fn compare_op(op: BinaryOp) -> Option<CompareOp> {
    Some(match op {
        BinaryOp::Eq => CompareOp::Eq,
        BinaryOp::Ne => CompareOp::Ne,
        BinaryOp::Lt => CompareOp::Lt,
        BinaryOp::Gt => CompareOp::Gt,
        BinaryOp::Le => CompareOp::Le,
        BinaryOp::Ge => CompareOp::Ge,
        _ => return None,
    })
}

fn equality_expr_properties(e: &Expr, out: &mut Vec<String>) {
    if let Expr::Binary(BinaryOp::Eq, l, r) = e {
        property_names(l, out);
        property_names(r, out);
    }
    match e {
        Expr::List(items) => items.iter().for_each(|x| equality_expr_properties(x, out)),
        Expr::Member(o, _) => equality_expr_properties(o, out),
        Expr::Index(o, i) => {
            equality_expr_properties(o, out);
            equality_expr_properties(i, out);
        }
        Expr::Call(c, args) => {
            equality_expr_properties(c, out);
            args.iter().for_each(|a| equality_expr_properties(a, out));
        }
        Expr::Unary(_, v) => equality_expr_properties(v, out),
        Expr::Binary(_, l, r) => {
            equality_expr_properties(l, out);
            equality_expr_properties(r, out);
        }
        _ => {}
    }
}

fn equality_filter_properties(f: &Filter, out: &mut Vec<String>) {
    match f {
        Filter::Expr(src) => {
            if let Ok(ast) = parser::parse(src) {
                equality_expr_properties(&ast, out);
            }
        }
        Filter::And(v) | Filter::Or(v) | Filter::Not(v) => {
            for child in v {
                equality_filter_properties(child, out);
            }
        }
    }
}

/// Properties compared equal anywhere in `filters` (either side, whatever the other side is—a
/// literal, `date(...)`, arithmetic or a method-call argument—inside `and`/`or`/`not` groups
/// included): what `base:create` refuses when Writer owns the key and would overwrite it at
/// creation. (`conjunct_exprs` keeps its AND-only scope for `pushdown_hint`.)
pub fn equality_properties(filters: &[&Filter]) -> Vec<String> {
    let mut out = Vec::new();
    for f in filters {
        equality_filter_properties(f, &mut out);
    }
    out
}

/// Hint from the AND-conjuncts of the effective filters. Anything not
/// recognised is simply left for the verification pass.
pub fn pushdown_hint(filters: &[&Filter]) -> PushdownHint {
    let mut hint = PushdownHint::default();
    for ast in conjunct_exprs(filters) {
        match &ast {
            Expr::Call(callee, args) => {
                if let Expr::Member(recv, m) = &**callee {
                    let on_file = matches!(&**recv, Expr::Ident(n) if n == "file");
                    if on_file && m == "inFolder" {
                        if let [Expr::Str(f)] = args.as_slice() {
                            hint.folders.push(f.trim().trim_matches('/').to_string());
                        }
                    } else if on_file && m == "hasTag" {
                        let tags: Vec<String> = args
                            .iter()
                            .filter_map(|a| match a {
                                Expr::Str(s) => Some(s.clone()),
                                _ => None,
                            })
                            .collect();
                        if tags.len() == args.len() && !tags.is_empty() {
                            hint.tags_any.push(tags);
                        }
                    }
                }
            }
            Expr::Binary(op, l, r) => {
                let Some(cop) = compare_op(*op) else { continue };
                if cop == CompareOp::Eq {
                    if let (true, Expr::Str(s)) = (is_file_member(l, "ext"), &**r) {
                        hint.ext = Some(s.clone());
                        continue;
                    }
                    if let (true, Expr::Str(s)) = (is_file_member(r, "ext"), &**l) {
                        hint.ext = Some(s.clone());
                        continue;
                    }
                }
                if let (Some(p), Some(v)) = (direct_property_name(l), literal(r)) {
                    hint.comparisons.push(Comparison {
                        property: p,
                        op: cop,
                        value: v,
                    });
                } else if let (Some(v), Some(p)) = (literal(l), direct_property_name(r)) {
                    hint.comparisons.push(Comparison {
                        property: p,
                        op: flip(cop),
                        value: v,
                    });
                }
            }
            _ => {}
        }
    }
    hint
}

// ---------------------------------------------------------------------------
// Execution
// ---------------------------------------------------------------------------

/// A row with no data, the receiver of custom summaries (`values`).
struct NullRow;

impl RowContext for NullRow {
    fn path(&self) -> String {
        String::new()
    }
    fn meta(&self) -> FileMeta {
        FileMeta::default()
    }
    fn properties(&self) -> Vec<(String, Value)> {
        Vec::new()
    }
    fn tags(&self) -> Vec<String> {
        Vec::new()
    }
    fn links(&self) -> Vec<super::value::LinkValue> {
        Vec::new()
    }
    fn embeds(&self) -> Vec<super::value::LinkValue> {
        Vec::new()
    }
    fn backlinks(&self) -> Vec<String> {
        Vec::new()
    }
    fn resolve_link(&self, _: &str) -> Option<String> {
        None
    }
    fn context_for_path(&self, _: &str) -> Option<Rc<dyn RowContext>> {
        None
    }
}

struct Matched<'a> {
    interp: Interp<'a>,
    path: String,
    line: Option<u32>,
    sort: Vec<Value>,
    group: Value,
}

/// The sort and group keys of one row that passed the filters.
fn keys_of<'a>(
    interp: Interp<'a>,
    path: String,
    line: Option<u32>,
    sort_ids: &[PropertyId],
    group_id: &Option<PropertyId>,
) -> Matched<'a> {
    let sort = sort_ids.iter().map(|id| interp.eval_property(id)).collect();
    let group = group_id
        .as_ref()
        .map(|id| interp.eval_property(id))
        .unwrap_or(Value::Null);
    Matched {
        interp,
        path,
        line,
        sort,
        group,
    }
}

/// Run one view of `doc`. `view_name` `None` selects the first view (or the
/// implicit table when the base has none).
pub fn run_view(
    doc: &Document,
    view_name: Option<&str>,
    source: &dyn RowSource,
    clock: &dyn Clock,
    opts: &QueryOptions,
) -> BaseQueryResult {
    let mut opts = *opts;
    if doc_dialect(doc) == Dialect::Dql {
        opts.dialect = Dialect::Dql;
    }
    if opts.dialect == Dialect::Dql {
        opts.filter_errors = FilterErrorPolicy::RowFails;
    }
    let opts = &opts;
    let implicit;
    let (view, index) = match (doc.view(view_name), view_name) {
        (Some(v), _) => (v, doc.views.iter().position(|x| std::ptr::eq(x, v))),
        (None, None) if doc.views.is_empty() => {
            implicit = View::default_table();
            (&implicit, None)
        }
        (None, _) => {
            let wanted = view_name.unwrap_or("");
            return BaseQueryResult {
                view: ViewInfo {
                    name: wanted.to_string(),
                    view_type: String::new(),
                    index: None,
                },
                available_views: doc.views.iter().map(|v| v.name.clone()).collect(),
                columns: Vec::new(),
                rows: Vec::new(),
                groups: None,
                summaries: Vec::new(),
                total_matched: 0,
                error: Some(QueryError {
                    kind: QueryErrorKind::ViewNotFound,
                    message: format!("no view named \"{wanted}\""),
                    expression: None,
                    path: None,
                }),
                warnings: Vec::new(),
            };
        }
    };
    execute(doc, view, index, source, clock, opts)
}

fn default_title(id: &PropertyId) -> String {
    id.key()
}

fn columns_of(doc: &Document, view: &View) -> Vec<(Column, PropertyId)> {
    let ids: Vec<String> = match &view.order {
        Some(o) => o.clone(),
        None => vec!["file.name".to_string()],
    };
    ids.into_iter()
        .map(|id| {
            let pid = PropertyId::parse(&id);
            let key = pid.key();
            let display_name = doc
                .property_config(&key)
                .and_then(|c| c.display_name.clone())
                .unwrap_or_else(|| default_title(&pid));
            let summary = view
                .summaries
                .iter()
                .find(|(k, _)| PropertyId::parse(k).key() == key)
                .map(|(_, s)| s.clone());
            let width = view
                .column_size
                .iter()
                .find(|(k, _)| PropertyId::parse(k).key() == key)
                .and_then(|(_, n)| match n {
                    Node::Int(i) => Some(*i as f64),
                    Node::Real(f) => Some(*f),
                    _ => None,
                });
            (
                Column {
                    id,
                    key,
                    display_name,
                    summary,
                    width,
                },
                pid,
            )
        })
        .collect()
}

fn execute(
    doc: &Document,
    view: &View,
    index: Option<usize>,
    source: &dyn RowSource,
    clock: &dyn Clock,
    opts: &QueryOptions,
) -> BaseQueryResult {
    let cols = columns_of(doc, view);
    let mut result = BaseQueryResult {
        view: ViewInfo {
            name: view.name.clone(),
            view_type: view.view_type.clone(),
            index,
        },
        available_views: doc.views.iter().map(|v| v.name.clone()).collect(),
        columns: cols.iter().map(|(c, _)| c.clone()).collect(),
        rows: Vec::new(),
        groups: None,
        summaries: Vec::new(),
        total_matched: 0,
        error: None,
        warnings: doc.warnings.clone(),
    };
    let fail = |mut r: BaseQueryResult,
                kind,
                message: String,
                expr: Option<String>,
                path: Option<String>| {
        r.error = Some(QueryError {
            kind,
            message,
            expression: expr,
            path,
        });
        r
    };

    // 1. filters
    let filters: Vec<&Filter> = doc.filters.iter().chain(view.filters.iter()).collect();
    let mut compiled = Vec::new();
    for f in &filters {
        match compile_filter(f) {
            Ok(c) => compiled.push(c),
            Err((src, pe)) => {
                let (line, col) = pe.line_col(&src);
                return fail(
                    result,
                    QueryErrorKind::FilterSyntax,
                    format!("{} (line {line}, column {col})", pe.message),
                    Some(src),
                    None,
                );
            }
        }
    }
    let formulas = FormulaSet::compile(&doc.formulas);
    let this = source.this_row();

    // 2. candidates, verified
    let mut hint = pushdown_hint(&filters);
    hint.rows = doc.rows;
    let candidates = match source.candidates(&hint) {
        Ok(c) => c,
        Err(msg) => return fail(result, QueryErrorKind::Source, msg, None, None),
    };

    let sort_ids: Vec<PropertyId> = view
        .sort
        .iter()
        .map(|s| PropertyId::parse(&s.property))
        .collect();
    let group_id = view
        .group_by
        .as_ref()
        .map(|g| PropertyId::parse(&g.property));

    let steps = match flatten_steps(view) {
        Ok(s) => s,
        Err((src, pe)) => {
            let (line, col) = pe.line_col(&src);
            return fail(
                result,
                QueryErrorKind::FilterSyntax,
                format!("{} (line {line}, column {col})", pe.message),
                Some(src),
                None,
            );
        }
    };
    let dql_group = match dql_group(view) {
        Ok(g) => g,
        Err((src, pe)) => {
            let (line, col) = pe.line_col(&src);
            return fail(
                result,
                QueryErrorKind::FilterSyntax,
                format!("{} (line {line}, column {col})", pe.message),
                Some(src),
                None,
            );
        }
    };
    let new_interp = |row: Rc<dyn RowContext>| {
        Interp::new(clock, &formulas, row, this.clone()).with_dialect(opts.dialect)
    };

    let mut matched: Vec<Matched> = Vec::new();
    // Rows that passed the filters, kept as rows (not yet `Matched`) only while FLATTEN steps
    // still have to expand them.
    let mut passed: Vec<Rc<dyn RowContext>> = Vec::new();
    'rows: for row in candidates {
        let interp = new_interp(row.clone());
        for c in &compiled {
            match eval_filter(c, &interp) {
                Ok(true) => {}
                Ok(false) => continue 'rows,
                Err(f) => match opts.filter_errors {
                    FilterErrorPolicy::RowFails => continue 'rows,
                    FilterErrorPolicy::ErrorState => {
                        return fail(
                            result,
                            QueryErrorKind::FilterEval,
                            f.error.message,
                            Some(f.expression),
                            Some(row.path()),
                        )
                    }
                },
            }
        }
        if steps.is_empty() {
            matched.push(keys_of(
                interp,
                row.path(),
                row.line(),
                &sort_ids,
                &group_id,
            ));
        } else {
            passed.push(row);
        }
    }
    if !steps.is_empty() {
        for row in flatten_rows(passed, &steps, &new_interp) {
            let (path, line) = (row.path(), row.line());
            matched.push(keys_of(new_interp(row), path, line, &sort_ids, &group_id));
        }
    }
    result.total_matched = matched.len();

    // 3. stable multi-key sort
    if !view.sort.is_empty() {
        matched.sort_by(|a, b| {
            for (i, key) in view.sort.iter().enumerate() {
                let mut o = compare_for_sort(&a.sort[i], &b.sort[i]);
                if key.direction == Direction::Desc {
                    o = o.reverse();
                }
                if o != Ordering::Equal {
                    return o;
                }
            }
            Ordering::Equal
        });
    }

    if let (Some(group), Some(by)) = (&dql_group, &view.group_by) {
        return group_rows(
            result,
            matched,
            &cols,
            by.direction,
            group,
            view,
            &new_interp,
        );
    }

    // 4. group, 5. limit
    let mut order: Vec<usize> = (0..matched.len()).collect();
    let mut group_spans: Vec<(Value, usize, usize)> = Vec::new(); // key, start, len
    if let Some(g) = &view.group_by {
        let mut buckets: Vec<(Value, Vec<usize>)> = Vec::new();
        let mut index_of: HashMap<String, usize> = HashMap::new();
        for (i, m) in matched.iter().enumerate() {
            let k = group_key_string(&m.group);
            match index_of.get(&k) {
                Some(&b) => buckets[b].1.push(i),
                None => {
                    index_of.insert(k, buckets.len());
                    buckets.push((m.group.clone(), vec![i]));
                }
            }
        }
        buckets = order_groups(buckets, g.direction, view.group_order.as_deref());
        order.clear();
        for (key, idxs) in buckets {
            let start = order.len();
            order.extend(idxs.iter().copied());
            group_spans.push((key, start, idxs.len()));
        }
    }
    if let Some(limit) = view.limit {
        let limit = limit.min(usize::MAX as u64) as usize;
        order.truncate(limit);
        for g in group_spans.iter_mut() {
            let end = (g.1 + g.2).min(limit);
            g.2 = end.saturating_sub(g.1.min(limit));
        }
        group_spans.retain(|g| g.2 > 0);
    }

    // 6. cells for the kept rows
    let mut col_values: Vec<Vec<Value>> = vec![Vec::with_capacity(order.len()); cols.len()];
    for &i in &order {
        let m = &matched[i];
        let mut cells = Vec::with_capacity(cols.len());
        for (ci, (_, pid)) in cols.iter().enumerate() {
            let v = m.interp.eval_property(pid);
            col_values[ci].push(v.clone());
            cells.push(Cell::new(v, clock.zone()));
        }
        result.rows.push(Row {
            path: m.path.clone(),
            line: m.line,
            cells,
        });
    }

    // 7. summaries
    let customs = CustomSummaries::compile(&doc.summaries);
    let summarize_range = |start: usize, len: usize| -> Vec<Option<Cell>> {
        cols.iter()
            .enumerate()
            .map(|(ci, (c, _))| {
                c.summary.as_ref().map(|name| {
                    Cell::new(
                        summarize(name, &col_values[ci][start..start + len], &customs, clock),
                        clock.zone(),
                    )
                })
            })
            .collect()
    };
    result.summaries = summarize_range(0, order.len());
    if view.group_by.is_some() {
        result.groups = Some(
            group_spans
                .into_iter()
                .map(|(key, start, len)| Group {
                    key: Cell::new(key, clock.zone()),
                    start,
                    len,
                    summaries: summarize_range(start, len),
                })
                .collect(),
        );
    }
    result
}

/// Canonical string such that equal values (per `Value::equals`) share a key.
fn group_key_string(v: &Value) -> String {
    match v {
        Value::Null | Value::Error(_) => "n".into(),
        Value::Bool(b) => format!("b{b}"),
        Value::Number(n) => format!("#{n:?}"),
        Value::String(s) => format!("s{s}"),
        Value::Html(s) => format!("h{s}"),
        Value::Image(s) => format!("i{s}"),
        Value::Icon(s) => format!("c{s}"),
        Value::Date(d) => format!("d{}", d.ms),
        Value::Duration(d) => format!("u{}:{}", d.months, d.millis),
        Value::Link(l) => match &l.resolved {
            Some(p) => format!("p{p}"),
            None => format!("t{}", l.target.to_lowercase()),
        },
        Value::File(f) => format!("p{}", f.path),
        Value::Regexp(r) => format!("r{}/{}", r.source, r.flags),
        Value::List(l) => format!(
            "[{}]",
            l.iter()
                .map(group_key_string)
                .collect::<Vec<_>>()
                .join("\u{1}")
        ),
        Value::Object(o) => {
            let mut parts: Vec<String> = o
                .iter()
                .map(|(k, v)| format!("{k}={}", group_key_string(v)))
                .collect();
            parts.sort();
            format!("{{{}}}", parts.join("\u{1}"))
        }
    }
}

/// U8: manual `groupOrder` entries first, the rest in key order.
fn order_groups(
    mut buckets: Vec<(Value, Vec<usize>)>,
    dir: Direction,
    manual: Option<&[Node]>,
) -> Vec<(Value, Vec<usize>)> {
    let mut out = Vec::new();
    if let Some(manual) = manual {
        for entry in manual {
            let want = node_to_value(entry);
            if let Some(i) = buckets.iter().position(|(k, _)| k.equals(&want)) {
                out.push(buckets.remove(i));
            }
        }
    }
    buckets.sort_by(|a, b| {
        let o = compare_for_sort(&a.0, &b.0);
        if dir == Direction::Desc {
            o.reverse()
        } else {
            o
        }
    });
    out.extend(buckets);
    out
}

fn node_to_value(n: &Node) -> Value {
    match n {
        Node::Null => Value::Null,
        Node::Bool(b) => Value::Bool(*b),
        Node::Int(i) => Value::Number(*i as f64),
        Node::Real(f) => Value::Number(*f),
        Node::Str(s) => Value::String(s.clone()),
        Node::Seq(v) => Value::List(v.iter().map(node_to_value).collect()),
        Node::Map(m) => Value::Object(
            m.iter()
                .map(|(k, v)| (k.clone(), node_to_value(v)))
                .collect(),
        ),
    }
}

// ---------------------------------------------------------------------------
// Summaries
// ---------------------------------------------------------------------------

/// Built-in summary names (Obsidian's documented list plus `Count`, U2).
pub const BUILTIN_SUMMARIES: &[&str] = &[
    "Count",
    "Sum",
    "Average",
    "Min",
    "Max",
    "Range",
    "Median",
    "Stddev",
    "Earliest",
    "Latest",
    "Checked",
    "Unchecked",
    "Empty",
    "Filled",
    "Unique",
];

struct CustomSummaries {
    defs: Vec<(String, Result<Expr, ParseError>)>,
}

impl CustomSummaries {
    fn compile(pairs: &[(String, String)]) -> CustomSummaries {
        CustomSummaries {
            defs: pairs
                .iter()
                .map(|(n, s)| (n.clone(), parser::parse(s)))
                .collect(),
        }
    }
}

fn canonical_builtin(name: &str) -> Option<&'static str> {
    BUILTIN_SUMMARIES
        .iter()
        .find(|b| **b == name)
        .or_else(|| {
            BUILTIN_SUMMARIES
                .iter()
                .find(|b| b.eq_ignore_ascii_case(name))
        })
        .copied()
}

fn numbers_of(values: &[Value]) -> Vec<f64> {
    values
        .iter()
        .filter_map(|v| match v {
            Value::Number(n) => Some(*n),
            _ => None,
        })
        .collect()
}

fn dates_of(values: &[Value]) -> Vec<super::value::DateValue> {
    values
        .iter()
        .filter_map(|v| match v {
            Value::Date(d) => Some(*d),
            _ => None,
        })
        .collect()
}

/// Compute summary `name` over a column's values.
pub fn summarize_builtin(name: &str, values: &[Value], zone: Zone) -> Option<Value> {
    let name = canonical_builtin(name)?;
    let nums = numbers_of(values);
    let num = |f: fn(&[f64]) -> f64| -> Value {
        if nums.is_empty() {
            Value::Null
        } else {
            Value::Number(f(&nums))
        }
    };
    Some(match name {
        "Count" => Value::Number(values.len() as f64),
        "Sum" => Value::Number(nums.iter().sum()),
        "Average" => num(|n| n.iter().sum::<f64>() / n.len() as f64),
        "Min" => num(|n| n.iter().copied().fold(f64::INFINITY, f64::min)),
        "Max" => num(|n| n.iter().copied().fold(f64::NEG_INFINITY, f64::max)),
        "Median" => num(|n| {
            let mut s = n.to_vec();
            s.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));
            if s.len() % 2 == 1 {
                s[s.len() / 2]
            } else {
                (s[s.len() / 2 - 1] + s[s.len() / 2]) / 2.0
            }
        }),
        "Stddev" => num(|n| {
            let mean = n.iter().sum::<f64>() / n.len() as f64;
            (n.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / n.len() as f64).sqrt()
        }),
        "Range" => {
            if !nums.is_empty() {
                let min = nums.iter().copied().fold(f64::INFINITY, f64::min);
                let max = nums.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                Value::Number(max - min)
            } else {
                let d = dates_of(values);
                match (
                    d.iter().min_by(|a, b| a.order(b)),
                    d.iter().max_by(|a, b| a.order(b)),
                ) {
                    (Some(a), Some(b)) => Value::Duration(
                        super::datetime::DurationValue::from_millis(b.elapsed_since(a, zone)),
                    ),
                    _ => Value::Null,
                }
            }
        }
        "Earliest" | "Latest" => {
            let d = dates_of(values);
            let pick = if name == "Earliest" {
                d.iter().min_by(|a, b| a.order(b))
            } else {
                d.iter().max_by(|a, b| a.order(b))
            };
            pick.map(|x| Value::Date(*x)).unwrap_or(Value::Null)
        }
        "Checked" => Value::Number(
            values
                .iter()
                .filter(|v| matches!(v, Value::Bool(true)))
                .count() as f64,
        ),
        "Unchecked" => Value::Number(
            values
                .iter()
                .filter(|v| matches!(v, Value::Bool(false)))
                .count() as f64,
        ),
        "Empty" => Value::Number(values.iter().filter(|v| v.is_empty()).count() as f64),
        "Filled" => Value::Number(values.iter().filter(|v| !v.is_empty()).count() as f64),
        "Unique" => {
            let mut seen: Vec<String> = Vec::new();
            for v in values.iter().filter(|v| !v.is_empty()) {
                let k = group_key_string(v);
                if !seen.contains(&k) {
                    seen.push(k);
                }
            }
            Value::Number(seen.len() as f64)
        }
        _ => return None,
    })
}

fn summarize(name: &str, values: &[Value], customs: &CustomSummaries, clock: &dyn Clock) -> Value {
    if let Some(v) = summarize_builtin(name, values, clock.zone()) {
        return v;
    }
    let Some((_, def)) = customs.defs.iter().find(|(n, _)| n == name) else {
        return Value::err(
            ErrorKind::UnknownFormula,
            format!("unknown summary \"{name}\""),
        );
    };
    let expr = match def {
        Ok(e) => e,
        Err(pe) => return super::interp::syntax_value(pe),
    };
    let formulas = FormulaSet::default();
    let interp = Interp::new(clock, &formulas, Rc::new(NullRow), None);
    let sc = Scope::root();
    let sc = sc.child(vec![("values", Value::List(values.to_vec()))]);
    interp.eval(expr, &sc)
}

// ---------------------------------------------------------------------------
// Writer extensions used by lowered DQL queries (crate::dql, SPECs/dataview-spec.md)
// ---------------------------------------------------------------------------

/// A row with one more field: what `FLATTEN expr AS name` makes of each element.
struct FlatRow {
    inner: Rc<dyn RowContext>,
    name: String,
    value: Value,
}

impl RowContext for FlatRow {
    fn path(&self) -> String {
        self.inner.path()
    }
    fn meta(&self) -> FileMeta {
        self.inner.meta()
    }
    fn properties(&self) -> Vec<(String, Value)> {
        let mut props: Vec<(String, Value)> = self
            .inner
            .properties()
            .into_iter()
            .filter(|(k, _)| *k != self.name)
            .collect();
        props.push((self.name.clone(), self.value.clone()));
        props
    }
    fn property(&self, key: &str) -> Option<Value> {
        if key == self.name {
            Some(self.value.clone())
        } else {
            self.inner.property(key)
        }
    }
    fn tags(&self) -> Vec<String> {
        self.inner.tags()
    }
    fn task_field(&self, name: &str) -> Option<Value> {
        self.inner.task_field(name)
    }
    fn line(&self) -> Option<u32> {
        self.inner.line()
    }
    fn links(&self) -> Vec<super::value::LinkValue> {
        self.inner.links()
    }
    fn embeds(&self) -> Vec<super::value::LinkValue> {
        self.inner.embeds()
    }
    fn backlinks(&self) -> Vec<String> {
        self.inner.backlinks()
    }
    fn resolve_link(&self, text: &str) -> Option<String> {
        self.inner.resolve_link(text)
    }
    fn context_for_path(&self, path: &str) -> Option<Rc<dyn RowContext>> {
        self.inner.context_for_path(path)
    }
    fn inline_fields(&self) -> Vec<(String, Value)> {
        self.inner.inline_fields()
    }
    fn list_items(&self) -> Vec<Value> {
        self.inner.list_items()
    }
}

/// The row of one `GROUP BY` group: `key` (and the `AS` name) and `rows`, the member rows as
/// page objects.
struct GroupRow {
    props: Vec<(String, Value)>,
    /// The member rows: a `rows.file.name` reaches the file of each through them.
    members: Vec<Rc<dyn RowContext>>,
}

impl RowContext for GroupRow {
    fn path(&self) -> String {
        String::new()
    }
    fn meta(&self) -> FileMeta {
        FileMeta::default()
    }
    fn properties(&self) -> Vec<(String, Value)> {
        self.props.clone()
    }
    fn tags(&self) -> Vec<String> {
        Vec::new()
    }
    fn links(&self) -> Vec<super::value::LinkValue> {
        Vec::new()
    }
    fn embeds(&self) -> Vec<super::value::LinkValue> {
        Vec::new()
    }
    fn backlinks(&self) -> Vec<String> {
        Vec::new()
    }
    fn resolve_link(&self, _: &str) -> Option<String> {
        None
    }
    fn context_for_path(&self, path: &str) -> Option<Rc<dyn RowContext>> {
        let own = self.members.iter().find(|m| m.path() == path);
        own.cloned()
            .or_else(|| self.members.first()?.context_for_path(path))
    }
}

/// One `FLATTEN`: the expression, the name of the new field, and the `WHERE` filters that
/// follow it (they may use the new field).
struct FlattenStep {
    expr: Expr,
    name: String,
    filters: Vec<Compiled>,
}

fn compile_where(node: Option<&Node>) -> Result<Vec<Compiled>, (String, ParseError)> {
    let Some(Node::Seq(items)) = node else {
        return Ok(Vec::new());
    };
    items
        .iter()
        .filter_map(Node::as_str)
        .map(|src| compile_filter(&Filter::Expr(src.to_string())))
        .collect()
}

fn field<'a>(map: &'a [(String, Node)], key: &str) -> Option<&'a Node> {
    map.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

/// `flatten: [{expr, as, where?}]` of a view: the FLATTEN steps, in order.
fn flatten_steps(view: &View) -> Result<Vec<FlattenStep>, (String, ParseError)> {
    let Some((_, Node::Seq(items))) = view.extra.iter().find(|(k, _)| k == "flatten") else {
        return Ok(Vec::new());
    };
    let mut steps = Vec::new();
    for item in items {
        let Node::Map(m) = item else { continue };
        let Some(src) = field(m, "expr").and_then(Node::as_str) else {
            continue;
        };
        let name = field(m, "as")
            .and_then(Node::as_str)
            .unwrap_or("value")
            .to_string();
        steps.push(FlattenStep {
            expr: parser::parse(src).map_err(|e| (src.to_string(), e))?,
            name,
            filters: compile_where(field(m, "where"))?,
        });
    }
    Ok(steps)
}

/// Expand each row by every step: a list yields one row per element, any other value one row
/// carrying it, an error drops the row; then the step's filters.
fn flatten_rows<'a>(
    mut rows: Vec<Rc<dyn RowContext>>,
    steps: &[FlattenStep],
    new_interp: &dyn Fn(Rc<dyn RowContext>) -> Interp<'a>,
) -> Vec<Rc<dyn RowContext>> {
    for step in steps {
        let mut out: Vec<Rc<dyn RowContext>> = Vec::new();
        for row in rows {
            let it = new_interp(row.clone());
            let items = match it.eval(&step.expr, &Scope::root()) {
                Value::Error(_) => continue,
                Value::List(l) => l,
                other => vec![other],
            };
            for value in items {
                out.push(Rc::new(FlatRow {
                    inner: row.clone(),
                    name: step.name.clone(),
                    value,
                }));
            }
        }
        out.retain(|row| {
            let it = new_interp(row.clone());
            step.filters
                .iter()
                .all(|f| eval_filter(f, &it).unwrap_or(false))
        });
        rows = out;
    }
    rows
}

/// `dqlGroup: {as, where?, sort?}` of a view with a `groupBy`: DQL's `GROUP BY`, which turns
/// the groups themselves into the rows (`key`, `rows`) instead of grouping the rows, and the
/// `WHERE` / `SORT` clauses that come after it.
struct DqlGroup {
    name: String,
    filters: Vec<Compiled>,
    sort: Vec<(PropertyId, Direction)>,
}

fn dql_group(view: &View) -> Result<Option<DqlGroup>, (String, ParseError)> {
    let Some((_, Node::Map(m))) = view.extra.iter().find(|(k, _)| k == "dqlGroup") else {
        return Ok(None);
    };
    let sort = match field(m, "sort") {
        Some(Node::Seq(keys)) => keys
            .iter()
            .filter_map(|k| match k {
                Node::Map(km) => {
                    let id = PropertyId::parse(field(km, "property")?.as_str()?);
                    let dir = match field(km, "direction").and_then(Node::as_str) {
                        Some("DESC") => Direction::Desc,
                        _ => Direction::Asc,
                    };
                    Some((id, dir))
                }
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    Ok(Some(DqlGroup {
        name: field(m, "as")
            .and_then(Node::as_str)
            .unwrap_or("key")
            .to_string(),
        filters: compile_where(field(m, "where"))?,
        sort,
    }))
}

/// The group-rows result: groups by key (ascending, like Dataview), one row per group, then the
/// post-group filters, sorts and `limit`.
fn group_rows<'a>(
    mut result: BaseQueryResult,
    matched: Vec<Matched<'a>>,
    cols: &[(Column, PropertyId)],
    direction: Direction,
    group: &DqlGroup,
    view: &View,
    new_interp: &dyn Fn(Rc<dyn RowContext>) -> Interp<'a>,
) -> BaseQueryResult {
    let mut buckets: Vec<(Value, Vec<usize>)> = Vec::new();
    let mut index_of: HashMap<String, usize> = HashMap::new();
    for (i, m) in matched.iter().enumerate() {
        let k = group_key_string(&m.group);
        match index_of.get(&k) {
            Some(&b) => buckets[b].1.push(i),
            None => {
                index_of.insert(k, buckets.len());
                buckets.push((m.group.clone(), vec![i]));
            }
        }
    }
    let buckets = order_groups(buckets, direction, None);
    let mut rows: Vec<Interp<'a>> = Vec::new();
    for (key, idxs) in buckets {
        let pages = idxs
            .iter()
            .map(|&i| super::dialect::page_object(&matched[i].interp))
            .collect();
        let mut props = vec![("key".to_string(), key.clone())];
        if group.name != "key" {
            props.push((group.name.clone(), key));
        }
        props.push(("rows".to_string(), Value::List(pages)));
        let members = idxs
            .iter()
            .map(|&i| matched[i].interp.row.clone())
            .collect();
        rows.push(new_interp(Rc::new(GroupRow { props, members })));
    }
    rows.retain(|it| {
        group
            .filters
            .iter()
            .all(|f| eval_filter(f, it).unwrap_or(false))
    });
    if !group.sort.is_empty() {
        let mut keyed: Vec<(Vec<Value>, Interp<'a>)> = rows
            .into_iter()
            .map(|it| {
                (
                    group
                        .sort
                        .iter()
                        .map(|(id, _)| it.eval_property(id))
                        .collect(),
                    it,
                )
            })
            .collect();
        keyed.sort_by(|a, b| {
            for (i, (_, dir)) in group.sort.iter().enumerate() {
                let mut o = compare_for_sort(&a.0[i], &b.0[i]);
                if *dir == Direction::Desc {
                    o = o.reverse();
                }
                if o != Ordering::Equal {
                    return o;
                }
            }
            Ordering::Equal
        });
        rows = keyed.into_iter().map(|(_, it)| it).collect();
    }
    result.total_matched = rows.len();
    if let Some(limit) = view.limit {
        rows.truncate(limit.min(usize::MAX as u64) as usize);
    }
    result.rows = rows
        .iter()
        .map(|it| Row {
            path: String::new(),
            line: None,
            cells: cols
                .iter()
                .map(|(_, pid)| Cell::new(it.eval_property(pid), it.zone()))
                .collect(),
        })
        .collect();
    result.summaries = vec![None; cols.len()];
    result
}
