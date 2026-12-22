//! Read-only commands over the index and file text: `search`,
//! `search:context`, properties, aliases, tags, tasks, links, `outline`,
//! `wordcount`; plus the property writers (`property:set/remove`), which go
//! through the shared frontmatter patcher.

use super::args::Args;
use super::cmd_files::count;
use super::format::{cell_text, json_pretty, list_lines, pretty_object, render, Table};
use super::registry::CommandSpec;
use super::{CliError, Ctx};
use crate::index::patch::{self, ValueType};
use crate::index::{FileFilter, MetaSelector, Relevance, SearchHit, SearchOptions, TaskFilter};
use crate::property_types::{self, PropertyType};
use crate::vault_ops;
use serde_json::{json, Value as Json};
use std::collections::BTreeMap;

fn render_table(t: &Table, format: &str, header: bool) -> Result<String, CliError> {
    render(t, format, header).map_err(CliError::fail)
}

fn parse_limit(args: &Args) -> Result<Option<usize>, CliError> {
    match args.get("limit") {
        None => Ok(None),
        Some(l) => l
            .trim()
            .parse::<usize>()
            .map(Some)
            .map_err(|_| CliError::Usage("limit= must be a number".into())),
    }
}

// ---------------------------------------------------------------------------
// search
// ---------------------------------------------------------------------------

/// `query=/regex/` is the explicit regular-expression mode (regex-lite, no
/// lookaround, a scan over the note text); every other query runs on the
/// full-text index (`Index::search`, see SPECs/search-spec.md). Case-insensitive
/// unless the `case` flag is given.
struct Matcher {
    re: regex_lite::Regex,
}

impl Matcher {
    /// `Ok(None)` when `query` is not written as `/regex/`.
    fn regex(query: &str, case: bool) -> Result<Option<Matcher>, CliError> {
        if query.len() > 2 && query.starts_with('/') && query.ends_with('/') {
            let re = regex_lite::RegexBuilder::new(&query[1..query.len() - 1])
                .case_insensitive(!case)
                .build()
                .map_err(|e| CliError::fail(format!("invalid regular expression: {e}")))?;
            return Ok(Some(Matcher { re }));
        }
        Ok(None)
    }

    fn is_match(&self, s: &str) -> bool {
        self.re.is_match(s)
    }
}

/// The query, which may be left out when `where=` filters on properties alone.
fn require_query(args: &Args) -> Result<&str, CliError> {
    let q = args.get("query").unwrap_or("");
    if q.is_empty() && args.get("where").is_none_or(|w| w.trim().is_empty()) {
        return Err(CliError::Usage(
            "query= (words, filters) or where= (a property filter) is required".into(),
        ));
    }
    Ok(q)
}

fn regex_refuses_where(args: &Args) -> Result<(), CliError> {
    match args.get("where") {
        Some(_) => Err(CliError::Usage(
            "where= does not combine with a /regex/ query (a scan, not the index); use words"
                .into(),
        )),
        None => Ok(()),
    }
}

fn regex_files(ctx: &Ctx, args: &Args) -> Result<Vec<crate::index::FileRow>, CliError> {
    Ok(ctx
        .index()?
        .query_files(&FileFilter {
            folder: args.get("path").map(str::to_string),
            ext: Some("md".into()),
            exclude_folder: ctx.exclude_folder(args, args.get("path"))?,
            ..FileFilter::default()
        })?
        .rows)
}

/// Hits per index page while the CLI collects an unbounded result.
const SEARCH_PAGE: u32 = 200;

/// Ranked full-text hits for `query`, paged internally until `want` items
/// (counted by `count`) are collected or the matches run out.
fn fts_collect(
    ctx: &Ctx,
    args: &Args,
    query: &str,
    max_snippets: u32,
    count: impl Fn(&SearchHit) -> usize,
    want: Option<usize>,
) -> Result<Vec<SearchHit>, CliError> {
    let index = ctx.index()?;
    let mut opts = SearchOptions {
        folder: args.get("path").map(str::to_string),
        exclude_folder: ctx.exclude_folder(args, args.get("path"))?,
        case_sensitive: args.flag("case"),
        limit: Some(SEARCH_PAGE),
        snippet_len: Some(0),
        max_snippets: Some(max_snippets),
        ..SearchOptions::default()
    };
    opts.bases_filter = args.get("where").map(str::to_string);
    crate::index::resolve_filter(index, query, &mut opts)?;
    let mut out: Vec<SearchHit> = Vec::new();
    let mut counted = 0usize;
    loop {
        let page = index.search(query, &opts)?;
        let n = page.hits.len();
        for h in page.hits {
            counted += count(&h);
            out.push(h);
        }
        if want.is_some_and(|w| counted >= w) || (n as u32) < SEARCH_PAGE {
            return Ok(out);
        }
        opts.offset += SEARCH_PAGE;
    }
}

pub fn search(ctx: &Ctx, args: &Args, spec: &CommandSpec) -> Result<String, CliError> {
    let format = args.format(spec)?;
    let query = require_query(args)?;
    let limit = parse_limit(args)?;
    let mut hits: Vec<String> = Vec::new();
    let mut rel: Vec<Relevance> = Vec::new();
    if let Some(m) = Matcher::regex(query, args.flag("case"))? {
        regex_refuses_where(args)?;
        let root = ctx.root()?.to_path_buf();
        for row in regex_files(ctx, args)? {
            if limit.is_some_and(|l| hits.len() >= l) {
                break;
            }
            let mut hit = m.is_match(&row.name);
            if !hit {
                match vault_ops::read_text(&root.join(&row.path)) {
                    Ok(text) => hit = text.lines().any(|l| m.is_match(l)),
                    Err(e) => ctx.warn(format!("skipped {}: {e}", row.path)),
                }
            }
            if hit {
                hits.push(row.path);
                rel.push(Relevance::REGEX);
            }
        }
    } else {
        // Snippets are only needed to verify `case`.
        let found = fts_collect(ctx, args, query, 0, |_| 1, limit)?;
        if args.flag("score") && !args.flag("total") {
            rel = crate::index::relevance(&found, crate::index::has_text_terms(query)?);
        }
        hits = found.into_iter().map(|h| h.path).collect();
        if let Some(l) = limit {
            hits.truncate(l);
        }
    }
    if args.flag("total") {
        return Ok(count(hits.len()));
    }
    if args.flag("score") {
        return Ok(if format == "json" {
            let v: Vec<Json> = hits
                .iter()
                .zip(&rel)
                .map(|(path, r)| json!({"path": path, "score": r.score, "match": r.kind.as_str()}))
                .collect();
            format!("{}\n", json_pretty(&Json::Array(v)))
        } else if hits.is_empty() {
            no_matches(args, query)
        } else {
            list_lines(
                hits.iter()
                    .zip(&rel)
                    .map(|(path, r)| format!("{}{path}", score_prefix(r))),
            )
        });
    }
    Ok(if format == "json" {
        format!("{}\n", json_pretty(&json!(hits)))
    } else if hits.is_empty() {
        no_matches(args, query)
    } else {
        list_lines(hits)
    })
}

/// What a text-format search prints for no hits, so silence is never read as a failure: `No
/// matches`, naming the folder scope and the filters of the query when it had any.
fn no_matches(args: &Args, query: &str) -> String {
    let mut scope: Vec<String> = args
        .get("path")
        .map(|p| format!("path={p}"))
        .into_iter()
        .collect();
    scope.extend(crate::index::filter_labels(query).unwrap_or_default());
    scope.extend(args.get("where").map(|w| format!("where={w}")));
    if scope.is_empty() {
        "No matches\n".to_string()
    } else {
        format!("No matches ({})\n", scope.join(", "))
    }
}

/// `writer functions`: the functions of the filter language, from the engine's own table.
pub fn functions(_ctx: &Ctx, args: &Args, spec: &CommandSpec) -> Result<String, CliError> {
    let format = args.format(spec)?;
    let name = args.get("name");
    let infos: Vec<_> = crate::bases::functions::function_infos()
        .into_iter()
        .filter(|f| name.is_none_or(|n| f.name == n))
        .collect();
    if infos.is_empty() {
        return Err(CliError::fail(format!(
            "no function named {}; run `writer functions` for the list",
            name.unwrap_or("")
        )));
    }
    Ok(if format == "json" {
        format!("{}\n", json_pretty(&json!(infos)))
    } else {
        list_lines(infos.iter().map(|f| {
            let on = if f.kind == "global" {
                String::new()
            } else {
                format!(" [on {}]", f.receivers.join("|"))
            };
            format!("{}{on}: {}", f.signature, f.doc)
        }))
    })
}

/// Where a matching line sits: a line of the file, a page of a PDF, or nowhere a reader could go
/// to (a line of extracted text, like a drawing's label).
enum Place {
    Line(usize),
    Page(u32),
    Extracted,
}

struct Located {
    path: String,
    place: Place,
    text: String,
    /// Its file's confidence, filled only with the `score` flag.
    rel: Option<Relevance>,
}

/// The text form of a relevance, in front of a result: `0.92 text ` (two decimals), or `- filter `
/// when there is no score. The one place that decides it, for `search` and `search:context`.
fn score_prefix(r: &Relevance) -> String {
    let s = r.score.map_or("-".to_string(), |s| format!("{s:.2}"));
    format!("{s} {} ", r.kind.as_str())
}

fn place_of(s: &crate::index::Snippet) -> Place {
    match (s.page, s.in_file) {
        (Some(page), _) => Place::Page(page),
        (None, true) => Place::Line(s.line as usize),
        (None, false) => Place::Extracted,
    }
}

pub fn search_context(ctx: &Ctx, args: &Args, spec: &CommandSpec) -> Result<String, CliError> {
    let format = args.format(spec)?;
    let query = require_query(args)?;
    let limit = parse_limit(args)?;
    let scored = args.flag("score");
    let mut hits: Vec<Located> = Vec::new();
    if let Some(m) = Matcher::regex(query, args.flag("case"))? {
        regex_refuses_where(args)?;
        let root = ctx.root()?.to_path_buf();
        'files: for row in regex_files(ctx, args)? {
            let text = match vault_ops::read_text(&root.join(&row.path)) {
                Ok(t) => t,
                Err(e) => {
                    ctx.warn(format!("skipped {}: {e}", row.path));
                    continue;
                }
            };
            for (i, line) in text.lines().enumerate() {
                if m.is_match(line) {
                    if limit.is_some_and(|l| hits.len() >= l) {
                        break 'files;
                    }
                    hits.push(Located {
                        path: row.path.clone(),
                        place: Place::Line(i + 1),
                        text: line.trim_end().to_string(),
                        rel: scored.then_some(Relevance::REGEX),
                    });
                }
            }
        }
    } else {
        // Lines come from text terms: a query of filters alone lists files (no lines), and
        // paging through every one of them to find that out would walk the vault.
        let found = if crate::index::has_text_terms(query)? {
            fts_collect(ctx, args, query, u32::MAX, |h| h.snippets.len(), limit)?
        } else {
            Vec::new()
        };
        let rels = if scored {
            crate::index::relevance(&found, true)
                .into_iter()
                .map(Some)
                .collect()
        } else {
            vec![None; found.len()]
        };
        for (h, rel) in found.into_iter().zip(rels) {
            if h.stale {
                ctx.warn(format!(
                    "{} changed while searching; lines are current",
                    h.path
                ));
            }
            for s in h.snippets {
                hits.push(Located {
                    path: h.path.clone(),
                    place: place_of(&s),
                    text: s.text,
                    rel,
                });
            }
        }
        if let Some(l) = limit {
            hits.truncate(l);
        }
    }
    Ok(if format == "json" {
        let v: Vec<Json> = hits
            .iter()
            .map(|h| {
                let mut o = match h.place {
                    Place::Line(l) => json!({"path": h.path, "line": l, "text": h.text}),
                    Place::Page(p) => json!({"path": h.path, "page": p, "text": h.text}),
                    Place::Extracted => json!({"path": h.path, "text": h.text}),
                };
                if let Some(r) = &h.rel {
                    o["score"] = json!(r.score);
                    o["match"] = json!(r.kind.as_str());
                }
                o
            })
            .collect();
        format!("{}\n", json_pretty(&Json::Array(v)))
    } else if hits.is_empty() {
        if Matcher::regex(query, false)?.is_some() || crate::index::has_text_terms(query)? {
            no_matches(args, query)
        } else {
            // filters and where= alone list files, never lines
            "No lines: the query has no words to find (filters and where= only select files); add a word, or use search to list the files\n".to_string()
        }
    } else {
        list_lines(hits.into_iter().map(|h| {
            // `score match ` first (`0.92 text `, `- regex `): fixed tokens, then the line as ever.
            let prefix = h.rel.as_ref().map_or(String::new(), score_prefix);
            match h.place {
                Place::Line(l) => format!("{prefix}{}:{l}: {}", h.path, h.text),
                Place::Page(p) => format!("{prefix}{}:p{p}: {}", h.path, h.text),
                Place::Extracted => format!("{prefix}{}: {}", h.path, h.text),
            }
        }))
    })
}

// ---------------------------------------------------------------------------
// properties
// ---------------------------------------------------------------------------

fn compact(v: &Json) -> String {
    match v {
        Json::String(_) | Json::Null | Json::Bool(_) | Json::Number(_) => cell_text(v),
        other => other.to_string(),
    }
}

pub fn properties(ctx: &Ctx, args: &Args, spec: &CommandSpec) -> Result<String, CliError> {
    let format = args.format(spec)?;
    let name = args.get("name");
    if let Some(s) = args.get("sort") {
        if s != "count" {
            return Err(CliError::Usage("sort= only supports count".into()));
        }
    }
    if let Some(t) = ctx.target_opt(args)? {
        if args.flag("counts") || args.get("sort").is_some() {
            return Err(CliError::Usage(
                "counts and sort= apply to the vault-wide list, not to one file".into(),
            ));
        }
        let text = vault_ops::read_text(&t.abs)?;
        let mut props = patch::read_properties(&text).map_err(|e| CliError::fail(e.to_string()))?;
        if let Some(n) = name {
            props.retain(|p| p.name == n);
        }
        if args.flag("total") {
            return Ok(count(props.len()));
        }
        return Ok(match format.as_str() {
            "json" => format!(
                "{}\n",
                pretty_object(
                    &props
                        .into_iter()
                        .map(|p| (p.name, p.value))
                        .collect::<Vec<_>>(),
                    0
                )
            ),
            "tsv" => list_lines(
                props
                    .iter()
                    .map(|p| format!("{}\t{}", p.name, compact(&p.value))),
            ),
            _ => {
                let mut lines = Vec::new();
                for p in &props {
                    lines.extend(
                        patch::render_entry(&p.name, &p.value, ValueType::from_index_type(p.vtype))
                            .map_err(|e| CliError::fail(e.to_string()))?,
                    );
                }
                list_lines(lines)
            }
        });
    }
    let index = ctx.index()?;
    let mut list = index.properties()?;
    // `types`: each name with its effective type (`relationships` included), the app's own report
    let types: std::collections::HashMap<String, String> = if args.flag("types") {
        crate::property_types::report(index.root(), index.properties_for_types()?)
            .into_iter()
            .map(|p| (p.key, p.ty.wire_name().to_string()))
            .collect()
    } else {
        Default::default()
    };
    let ty = |k: &str| types.get(k).cloned();
    if let Some(n) = name {
        list.retain(|p| p.key == n);
    }
    if args.get("sort") == Some("count") {
        list.sort_by(|a, b| b.count.cmp(&a.count).then(a.key.cmp(&b.key)));
    }
    if args.flag("total") {
        return Ok(count(list.len()));
    }
    let counts = args.flag("counts");
    Ok(match format.as_str() {
        "json" => {
            let v: Vec<Json> = list
                .iter()
                .map(|p| {
                    let mut o = json!({"name": p.key});
                    if counts {
                        o["count"] = json!(p.count);
                    }
                    if let Some(t) = ty(&p.key) {
                        o["type"] = json!(t);
                    }
                    o
                })
                .collect();
            format!("{}\n", json_pretty(&Json::Array(v)))
        }
        "tsv" => list_lines(list.iter().map(|p| {
            let mut cols = vec![p.key.clone()];
            if counts {
                cols.push(p.count.to_string());
            }
            cols.extend(ty(&p.key));
            cols.join("\t")
        })),
        _ => list_lines(list.iter().map(|p| {
            let mut tail = Vec::new();
            if counts {
                tail.push(p.count.to_string());
            }
            tail.extend(ty(&p.key));
            if tail.is_empty() {
                format!("- {}", yaml_key(&p.key))
            } else if counts {
                format!("{}: {}", yaml_key(&p.key), tail.join(", "))
            } else {
                format!("- {}: {}", yaml_key(&p.key), tail.join(", "))
            }
        })),
    })
}

fn yaml_key(k: &str) -> String {
    patch::render_entry(k, &Json::Null, None)
        .ok()
        .and_then(|l| l.first().map(|s| s.trim_end_matches(':').to_string()))
        .unwrap_or_else(|| k.to_string())
}

fn require_markdown(rel: &str) -> Result<(), CliError> {
    if vault_ops::is_markdown_rel(rel) {
        Ok(())
    } else {
        Err(CliError::fail(format!(
            "{rel} is not a markdown note; properties live in markdown frontmatter"
        )))
    }
}

/// Where the type `property:set` writes comes from: the first of these that answers
/// (`SPECs/writer-cli-spec.md`, `property:set`).
#[derive(Clone, Copy, PartialEq)]
enum TypeFrom {
    /// `type=`
    Arg,
    /// the vault's record (Writer's or Obsidian's), or `tags` / `aliases` by name
    Recorded,
    /// the value the note already holds (widened to a list when the vault holds lists)
    Note,
    /// what the other notes' values say
    Inferred,
    /// the value itself (a JSON array is a list, a JSON object a map, a bare JSON number a
    /// number, true/false a checkbox), anything else text
    Value,
}

/// The type to write, whether a `relationships` / `url` value is written as a list, where the
/// type came from, and the `type=` text as the caller typed it.
struct Resolved {
    ty: PropertyType,
    list: bool,
    from: TypeFrom,
    typed: Option<String>,
}

/// What `value=` was given as: JSON first, else text. The parameter is literal
/// ([`super::registry::ParamSpec::literal`]): the command line has already applied its escapes and
/// quote rule to non-JSON text (`args::literal_value`), the MCP path hands it over as written, and
/// neither turns `@<file>` or `-` into anything else.
enum Given {
    /// a JSON array of strings, numbers, booleans and nulls ([`patch::json_list`], each item as
    /// written), and its text as given
    List(Vec<Json>, String),
    /// a JSON array holding an array or a map that is not one link (`[{"a": 1}]`, `[[1, 2]]`,
    /// [`patch::is_nested_json_array`]): written only as text on purpose (`type=text`), refused
    /// otherwise
    Nested(String),
    /// a JSON object (numbers as written, [`patch::json_as_written`]), and its text as given
    Map(Json, String),
    /// a JSON string: exactly this text, never split
    Exact(String),
    /// a bare JSON number ([`patch::json_number`]: a number when it reads back as written, else
    /// its text), or true / false
    Scalar(Json),
    /// JSON `null`: no value
    Null,
    /// not JSON (link text that is valid JSON, `[[2024]]`, is text too)
    Text(String),
}

impl Given {
    fn read(raw: &str) -> Given {
        let json = raw.trim().to_string();
        if let Some(items) = patch::json_list(raw) {
            return Given::List(items, json);
        }
        if patch::is_nested_json_array(raw) {
            return Given::Nested(json);
        }
        match patch::json_as_written(raw) {
            Some(map @ Json::Object(_)) => Given::Map(map, json),
            Some(Json::String(s)) if json.starts_with('"') => Given::Exact(s),
            // a number not written the way it reads back is its text (`json_number`)
            Some(n @ (Json::Number(_) | Json::String(_) | Json::Bool(_))) => Given::Scalar(n),
            Some(Json::Null) => Given::Null,
            // not JSON, or one link that is valid JSON (`[[2024]]`)
            _ => Given::Text(raw.to_string()),
        }
    }

    /// The value as one text: what a scalar type validates (a number as written), and the JSON
    /// text of a list or a map, as given, written as text on purpose (`type=text`).
    fn text(&self) -> String {
        match self {
            Given::Exact(s)
            | Given::Text(s)
            | Given::Nested(s)
            | Given::List(_, s)
            | Given::Map(_, s)
            | Given::Scalar(Json::String(s)) => s.clone(),
            Given::Scalar(v) => v.to_string(),
            Given::Null => String::new(),
        }
    }

    /// For `relationships` / `url`: the value is a list of them (a JSON array, or text that
    /// [`PropertyType::split_items`] splits into links or URLs).
    fn is_list_of(&self, ty: PropertyType) -> bool {
        match self {
            Given::List(..) => true,
            Given::Text(t) => ty.split_items(t).is_some(),
            _ => false,
        }
    }
}

/// The vault's knowledge of `name`, read from the index by name. A failure fails the write and
/// says what decides without it (`skip`).
fn lookup_vault_type(
    ctx: &Ctx,
    name: &str,
    skip: &str,
) -> Result<property_types::VaultType, CliError> {
    let counts = ctx
        .index()
        .and_then(|index| Ok(index.property_for_types(name)?))
        .map_err(|e| {
            CliError::fail(format!(
                "cannot look up the vault's type of {name} ({}); {skip}",
                e.text()
            ))
        })?;
    Ok(property_types::vault_type(&counts, name))
}

/// The type a held value says: a held URL is a `url` the way a held link is a `relationships`,
/// and a held list of links or of URLs is one of them (like the vault's inference).
fn held_type(p: &patch::NoteProperty) -> PropertyType {
    let all = |f: fn(&str) -> bool, items: &[Json]| {
        !items.is_empty() && items.iter().all(|i| i.as_str().is_some_and(f))
    };
    let vtype = match &p.value {
        Json::String(t) if p.vtype == "text" && crate::url_value::is_url(t) => "url",
        Json::Array(items) if all(crate::index::markdown::is_link_text, items) => "links",
        Json::Array(items) if all(crate::url_value::is_url, items) => "urls",
        _ => p.vtype,
    };
    property_types::infer_from_values(&BTreeMap::from([(vtype.to_string(), 1)]))
}

/// The rule, first that answers: `type=`; the recorded type (or `tags`/`aliases` by name); the
/// type the note holds, in the note's own shape, widened to a list only when the vault holds lists
/// and the value is a JSON array or two or more links or URLs; the type the other notes' values
/// say; the value's own JSON kind; text. `relationships` and `url` (one value or a list) are a
/// list when the value is a list of them or the vault holds lists. The index is read only when the
/// answer needs it.
fn set_type(
    ctx: &Ctx,
    args: &Args,
    held: Option<&patch::NoteProperty>,
    name: &str,
    given: &Given,
) -> Result<Resolved, CliError> {
    let typed = args.get("type").map(str::to_string);
    let arg = match &typed {
        None => None,
        Some(s) => Some(PropertyType::parse_arg(s).ok_or_else(|| {
            CliError::Usage(format!(
                "unknown type \"{s}\" ({})",
                PropertyType::arg_names()
            ))
        })?),
    };
    let r = |ty, list, from| Resolved {
        ty,
        list,
        from,
        typed: typed.clone(),
    };
    let either = |ty: PropertyType| matches!(ty, PropertyType::Relationships | PropertyType::Url);
    let vault_type = |skip| lookup_vault_type(ctx, name, skip);
    const TYPE_SKIPS: &str = "pass type= to skip the lookup";
    // one value or a list: the value says, else the vault's lists (the index read only then;
    // type= does not skip it, a JSON array or type=text does)
    let list_for = |ty: PropertyType| -> Result<bool, CliError> {
        Ok(either(ty)
            && (given.is_list_of(ty) || vault_type("pass a JSON array, or type=text")?.multi))
    };
    if let Some(ty) = arg {
        return Ok(r(ty, list_for(ty)?, TypeFrom::Arg));
    }
    if let Some(ty) = property_types::recorded_type(ctx.root()?, name) {
        return Ok(r(ty, list_for(ty)?, TypeFrom::Recorded));
    }
    if let Some(p) = held.filter(|p| p.vtype != "null") {
        let ty = held_type(p);
        if p.value.is_array() {
            return Ok(r(ty, true, TypeFrom::Note));
        }
        let widens =
            given.is_list_of(PropertyType::Relationships) || given.is_list_of(PropertyType::Url);
        if widens {
            let vault = vault_type(TYPE_SKIPS)?;
            if vault.multi {
                let widened = vault
                    .inferred
                    .filter(|t| t.can_hold_list())
                    .unwrap_or(PropertyType::Multitext);
                return Ok(r(widened, true, TypeFrom::Note));
            }
        }
        return Ok(r(ty, false, TypeFrom::Note));
    }
    let vault = vault_type(TYPE_SKIPS)?;
    if let Some(ty) = vault.inferred {
        let list = either(ty) && (vault.multi || given.is_list_of(ty));
        return Ok(r(ty, list, TypeFrom::Inferred));
    }
    let value = |ty| r(ty, false, TypeFrom::Value);
    Ok(match given {
        Given::List(..) | Given::Nested(_) => r(PropertyType::Multitext, true, TypeFrom::Value),
        Given::Map(..) => value(PropertyType::Object),
        Given::Scalar(Json::Bool(_)) => value(PropertyType::Checkbox),
        Given::Scalar(Json::Number(_)) => value(PropertyType::Number),
        // a date or a datetime is written as one, like it reads back
        Given::Exact(s) | Given::Text(s) => match crate::index::yaml::resolve_plain(s) {
            crate::index::yaml::YNode::Date { .. } => value(PropertyType::Date),
            crate::index::yaml::YNode::DateTime { .. } => value(PropertyType::Datetime),
            _ => value(PropertyType::Text),
        },
        _ => value(PropertyType::Text),
    })
}

/// The JSON value and patcher hint `given` is written as under `res`.
fn write_value(
    name: &str,
    res: &Resolved,
    given: &Given,
) -> Result<(Json, Option<ValueType>), CliError> {
    let refuse = |why: &str| Err(type_error(name, res, why));
    let text_on_purpose = res.from == TypeFrom::Arg && res.ty == PropertyType::Text;
    if matches!(given, Given::Nested(_)) && !text_on_purpose {
        return refuse(patch::NOT_A_JSON_LIST);
    }
    Ok(match res.ty {
        PropertyType::Object => match given {
            Given::Map(m, _) => (m.clone(), None),
            Given::Null => (Json::Null, None),
            _ => return refuse("an object value is a JSON object ({\"key\": \"value\"})"),
        },
        PropertyType::Tags => {
            // like a tag given as text: an empty item is dropped
            let tag = |i: &Json| match i {
                Json::String(t) => patch::tag_item(t).map(Json::String),
                Json::Null => None,
                other => Some(other.clone()),
            };
            let items: Vec<Json> = match given {
                Given::List(items, _) => items.iter().filter_map(tag).collect(),
                Given::Exact(s) => patch::tag_item(s).map(Json::String).into_iter().collect(),
                Given::Scalar(v) => vec![v.clone()],
                Given::Null => Vec::new(),
                Given::Map(..) => return refuse("a JSON object is a map; pass type=object"),
                Given::Text(t) | Given::Nested(t) => {
                    patch::parse_tag_list(t).map_err(|e| type_error(name, res, &e.to_string()))?
                }
            };
            (Json::Array(items), Some(ValueType::List))
        }
        ty if ty.write_hint(res.list) == Some(ValueType::List) => {
            let json = match given {
                Given::List(items, _) => Json::Array(items.clone()),
                Given::Exact(s) => json!([s]),
                Given::Scalar(v) => json!([v]),
                Given::Null => Json::Null,
                Given::Map(..) => return refuse("a JSON object is a map; pass type=object"),
                // a link or a URL keeps its own commas: split only into links / URLs
                Given::Text(t) | Given::Nested(t) => match ty {
                    PropertyType::Relationships | PropertyType::Url => {
                        json!(ty.split_items(t).unwrap_or_else(|| vec![t.clone()]))
                    }
                    _ => Json::String(t.clone()),
                },
            };
            (json, Some(ValueType::List))
        }
        ty => {
            let hint = ty.write_hint(res.list);
            match given {
                // an explicit JSON array or map is never written as text, unless asked for
                Given::List(..) if !text_on_purpose => {
                    return refuse("a JSON array is a list; pass type=list or type=text")
                }
                Given::Map(..) if !text_on_purpose => {
                    return refuse("a JSON object is a map; pass type=object or type=text")
                }
                Given::Null => (Json::Null, hint),
                other => (Json::String(other.text()), hint),
            }
        }
    })
}

/// What a property holds, for the command's answer: `list, 3 items`, `text`, ...
fn written_shape(p: &patch::NoteProperty) -> String {
    match &p.value {
        Json::Array(items) if items.len() == 1 => "list, 1 item".into(),
        Json::Array(items) => format!("list, {} items", items.len()),
        _ => shape_kind(p).into(),
    }
}

/// `list`, or the value's own type (`text`, `link`, `number`, `checkbox`, ...).
fn shape_kind(p: &patch::NoteProperty) -> &'static str {
    match (&p.value, p.vtype) {
        (Json::Array(_), _) => "list",
        (_, "bool") => "checkbox",
        (_, "null") => "empty",
        (_, other) => other,
    }
}

/// The note's own key for `name=` (another case, never a look-alike): the one case rule of
/// `property:set`, `property:read` and `property:remove` (`patch::note_key`).
fn key_in(text: &str, args: &Args) -> Result<String, CliError> {
    patch::note_key(text, args.require("name")?).map_err(|e| CliError::fail(e.to_string()))
}

pub fn property_set(ctx: &Ctx, args: &Args, _: &CommandSpec) -> Result<String, CliError> {
    let t = ctx.target(args)?;
    require_markdown(&t.rel)?;
    let text = vault_ops::read_text(&t.abs)?;
    let name = &key_in(&text, args)?;
    let given = Given::read(args.require("value")?);
    let held = patch::read_property(&text, name).map_err(|e| CliError::fail(e.to_string()))?;
    let res = set_type(ctx, args, held.as_ref(), name, &given)?;
    let (json, hint) = write_value(name, &res, &given)?;
    vault_ops::set_property_file(ctx.root()?, &t.abs, name, &json, hint).map_err(|e| match e {
        vault_ops::VaultOpError::Patch(patch::PatchError::InvalidValue(why)) => {
            type_error(name, &res, &why)
        }
        other => other.into(),
    })?;
    let after = patch::read_property(&vault_ops::read_text(&t.abs)?, name)
        .ok()
        .flatten();
    let mut written = after
        .as_ref()
        .map(written_shape)
        .unwrap_or_else(|| "empty".into());
    if let (Some(before), Some(after)) = (&held, &after) {
        let (was, now) = (shape_kind(before), shape_kind(after));
        if before.vtype != "null" && (was == "list") != (now == "list") {
            written.push_str(&format!("; was {was}, now {now}"));
        }
    }
    Ok(format!("Set {name} in {} ({written})\n", t.rel))
}

/// A value that cannot be the resolved type: the property, the type, where it came from and how
/// to write another type. `why` names the problem, never the value (it would reach the logs and
/// the agent's transcript).
fn type_error(name: &str, res: &Resolved, why: &str) -> CliError {
    let ty = res.ty.wire_name();
    CliError::fail(match res.from {
        TypeFrom::Arg => {
            let typed = res.typed.as_deref().unwrap_or(ty);
            format!("cannot set {name} as {typed} (type={typed}): {why}")
        }
        TypeFrom::Value => format!("cannot set {name}: {why}"),
        from => {
            let whose = match from {
                TypeFrom::Recorded => "in this vault's type record",
                TypeFrom::Note => "in this note",
                _ => "in this vault",
            };
            format!("cannot set {name}: {why}; it is {ty} {whose}, pass type=<type> to write another type")
        }
    })
}

pub fn property_read(ctx: &Ctx, args: &Args, spec: &CommandSpec) -> Result<String, CliError> {
    let t = ctx.target(args)?;
    require_markdown(&t.rel)?;
    let text = vault_ops::read_text(&t.abs)?;
    let name = &key_in(&text, args)?;
    let p = patch::read_property(&text, name)
        .map_err(|e| CliError::fail(e.to_string()))?
        .ok_or_else(|| CliError::fail(format!("property not found: {name} in {}", t.rel)))?;
    // format=json: the value as JSON, what `property:set value=` takes back (a text is a JSON
    // string, a list an array, a map an object, a number a number, a checkbox true/false), except
    // a list holding maps or lists, which `Given::Nested` refuses
    if args.format(spec)? == "json" {
        return Ok(format!("{}\n", p.value));
    }
    Ok(match &p.value {
        Json::Array(items) => list_lines(items.iter().map(compact)),
        Json::Object(_) => format!("{}\n", p.value),
        other => format!("{}\n", cell_text(other)),
    })
}

pub fn property_remove(ctx: &Ctx, args: &Args, _: &CommandSpec) -> Result<String, CliError> {
    let t = ctx.target(args)?;
    require_markdown(&t.rel)?;
    let name = &key_in(&vault_ops::read_text(&t.abs)?, args)?;
    vault_ops::remove_property_file(ctx.root()?, &t.abs, name)?;
    Ok(format!("Removed {name} from {}\n", t.rel))
}

// ---------------------------------------------------------------------------
// tags
// ---------------------------------------------------------------------------

pub fn tags(ctx: &Ctx, args: &Args, spec: &CommandSpec) -> Result<String, CliError> {
    let format = args.format(spec)?;
    if let Some(s) = args.get("sort") {
        if s != "count" {
            return Err(CliError::Usage("sort= only supports count".into()));
        }
    }
    let mut rows: Vec<(String, i64)> = match ctx.target_opt(args)? {
        Some(t) => {
            if args.flag("counts") || args.get("sort").is_some() {
                return Err(CliError::Usage(
                    "counts and sort= apply to the vault-wide list, not to one file".into(),
                ));
            }
            let meta = ctx
                .index()?
                .get_metadata(&MetaSelector::Paths(vec![t.rel.clone()]))?;
            let mut set = BTreeMap::new();
            for n in meta.notes {
                for tag in n.tags {
                    set.insert(tag.tag, 1);
                }
            }
            set.into_iter().collect()
        }
        None => ctx
            .index()?
            .tags()?
            .into_iter()
            .map(|t| (t.tag, t.count))
            .collect(),
    };
    if args.get("sort") == Some("count") {
        rows.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    }
    if args.flag("total") {
        return Ok(count(rows.len()));
    }
    let counts = args.flag("counts");
    let mut t = if counts {
        Table::new(&["tag", "count"])
    } else {
        Table::new(&["tag"])
    };
    for (tag, n) in rows {
        let mut row = vec![json!(format!("#{tag}"))];
        if counts {
            row.push(json!(n));
        }
        t.push(row);
    }
    render_table(&t, &format, false)
}

pub fn tag(ctx: &Ctx, args: &Args, _: &CommandSpec) -> Result<String, CliError> {
    let raw = args.require("name")?;
    let files = ctx.index()?.tag_files(raw)?;
    let name = format!(
        "#{}",
        raw.trim()
            .trim_start_matches('#')
            .trim_end_matches('/')
            .to_lowercase()
    );
    if args.flag("total") {
        return Ok(count(files.len()));
    }
    let mut out = format!("{name}\t{}\n", files.len());
    if args.flag("verbose") {
        out.push_str(&list_lines(files));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// tasks
// ---------------------------------------------------------------------------

pub fn tasks(ctx: &Ctx, args: &Args, spec: &CommandSpec) -> Result<String, CliError> {
    // a filter, a sort or a limit asks for rows of the Bases engine (the tasks feature's core)
    if ["filter", "sort", "limit"]
        .iter()
        .any(|k| args.get(k).is_some())
        || args.flag("desc")
    {
        return super::cmd_tasks::query(ctx, args, spec);
    }
    let format = args.format(spec)?;
    let (done, todo) = (args.flag("done"), args.flag("todo"));
    if done && todo {
        return Err(CliError::Usage("use only one of done, todo".into()));
    }
    if args.get("status").is_some() && (done || todo) {
        return Err(CliError::Usage(
            "status= cannot be combined with done/todo".into(),
        ));
    }
    let target = ctx.target_opt(args)?;
    let list = ctx.index()?.tasks(&TaskFilter {
        path: target.map(|t| t.rel),
        status: args.get("status").map(str::to_string),
        done: if done {
            Some(true)
        } else if todo {
            Some(false)
        } else {
            None
        },
        ..TaskFilter::default()
    })?;
    if args.flag("total") {
        return Ok(count(list.len()));
    }
    if format == "text" {
        if args.flag("verbose") {
            let mut out = String::new();
            let mut last = "";
            for t in &list {
                if t.path != last {
                    out.push_str(&format!("{}\n", t.path));
                    last = &t.path;
                }
                out.push_str(&format!("  {}: [{}] {}\n", t.line, t.status, t.text));
            }
            return Ok(out);
        }
        return Ok(list_lines(list.iter().map(|t| {
            format!("{}:{}: [{}] {}", t.path, t.line, t.status, t.text)
        })));
    }
    let mut table = Table::new(&["path", "line", "status", "text"]);
    for t in list {
        table.push(vec![
            json!(t.path),
            json!(t.line),
            json!(t.status),
            json!(t.text),
        ]);
    }
    render_table(&table, &format, false)
}

// ---------------------------------------------------------------------------
// structure
// ---------------------------------------------------------------------------

pub fn outline(ctx: &Ctx, args: &Args, spec: &CommandSpec) -> Result<String, CliError> {
    let format = args.format(spec)?;
    let t = ctx.target(args)?;
    let meta = ctx
        .index()?
        .get_metadata(&MetaSelector::Paths(vec![t.rel.clone()]))?;
    let headings = meta
        .notes
        .into_iter()
        .next()
        .map(|n| n.headings)
        .ok_or_else(|| CliError::fail(format!("{} is not in the vault index", t.rel)))?;
    if args.flag("total") {
        return Ok(count(headings.len()));
    }
    let min = headings.iter().map(|h| h.level).min().unwrap_or(1);
    Ok(match format.as_str() {
        "json" => {
            let v: Vec<Json> = headings
                .iter()
                .map(|h| json!({"level": h.level, "text": h.text, "line": h.line}))
                .collect();
            format!("{}\n", json_pretty(&Json::Array(v)))
        }
        "md" => list_lines(
            headings
                .iter()
                .map(|h| format!("{} {}", "#".repeat(h.level.clamp(1, 6) as usize), h.text)),
        ),
        _ => list_lines(
            headings
                .iter()
                .map(|h| format!("{}{}", "  ".repeat((h.level - min).max(0) as usize), h.text)),
        ),
    })
}

pub fn wordcount(ctx: &Ctx, args: &Args, _: &CommandSpec) -> Result<String, CliError> {
    let t = ctx.target(args)?;
    let row = ctx
        .index()?
        .get_file(&t.rel)?
        .ok_or_else(|| CliError::fail(format!("{} is not in the vault index", t.rel)))?;
    let (Some(words), Some(chars)) = (row.words, row.chars) else {
        return Err(CliError::fail(format!("{} is not a markdown note", t.rel)));
    };
    Ok(match (args.flag("words"), args.flag("characters")) {
        (true, false) => format!("{words}\n"),
        (false, true) => format!("{chars}\n"),
        _ => format!("words\t{words}\ncharacters\t{chars}\n"),
    })
}
