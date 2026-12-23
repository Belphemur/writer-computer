//! The `writer chart:*` commands (`SPECs/charts-spec.md` "Commands"): `create`, `update`, `read`
//! and `data` work on the files with the app closed, through `vault_ops` confinement and its
//! atomic write (the one write path of the CLI). Tagged with the feature, so the CLI's one gate
//! answers "turned off" while `features.charts.enabled` is false.

use super::chart_file::{ChartFile, ChartSpec, Checked, Problem, SUFFIX};
use super::series::{self, ChartData};
use super::source::{self, SourceEnv};
use crate::cli::args::Args;
use crate::cli::format::{json_pretty, render, Table};
use crate::cli::registry::{
    cmd, p, path_param, req, reqj, suffixed, with_suffix, words, CommandSpec, ParamSpec, NO_FLAGS,
};
use crate::cli::{plural, problems_message, write_back, CliError, Ctx};
use crate::code_files::read_text_guarded;
use crate::index::yaml;
use crate::vault_ops::{self, Confined, Seen};
use serde_json::{json, Map, Value as Json};

const FEATURE: Option<&str> = Some("charts");
const GROUP: &str = "Charts";

/// A chart's `path=`: `Charts/Revenue` is `Charts/Revenue.chart`.
const SUFFIXES: &[&str] = &[SUFFIX];
const CHART: ParamSpec = suffixed(
    path_param(req("path", "the chart, e.g. Charts/Revenue.chart")),
    SUFFIXES,
);
const NEW_CHART: ParamSpec = suffixed(
    path_param(req("path", "new chart, e.g. Charts/Revenue.chart")),
    SUFFIXES,
);

/// The spec of `chart:create`: every key of the model (`chart_file::KEYS`, a test holds them
/// together).
pub const SPEC_HELP: &str = "JSON, or @<vault file>, or - for stdin: {\"type\":\"bar|line|area|pie|scatter\",\"source\":\"[[x.base#View]] or [[Note#^id]]\",\"x\":column,\"y\":[{\"field\":column,\"aggregate\"?:\"count|sum|avg|min|max\",\"label\"?,\"type\"?:\"bar|line|area|scatter\",\"axis\"?:\"left|right\"}],\"group\"?:column,\"stack\"?:bool,\"columns\"?:{column:\"number|date|text|boolean\"},\"title\"?,\"xLabel\"?,\"yLabel\"?,\"legend\"?:bool,\"sort\"?:\"x|-x|field|-field\",\"limit\"?:n}";

const UPDATE_HELP: &str = "JSON, or @<vault file>, or - for stdin: the keys to change, as in chart:create's spec; null removes a key";

const CHECK_HELP: &str =
    "validate the chart and read its source, list every problem, write nothing";

const READ_FORMATS: &[&str] = &["text", "json"];

pub static COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        feature: FEATURE,
        row: words("Created chart", "Creating chart").previews(
            "check",
            "Checked chart",
            "Checking chart",
        ),
        ..cmd!(
            "chart:create",
            GROUP,
            "Create a chart from a spec over a base's view or a note's table (never overwrites)",
            &[NEW_CHART, reqj("spec", SPEC_HELP)],
            &[("check", CHECK_HELP)],
            &[],
            None,
            writes,
            create
        )
    },
    CommandSpec {
        feature: FEATURE,
        row: words("Updated chart", "Updating chart").previews(
            "check",
            "Checked chart",
            "Checking chart",
        ),
        ..cmd!(
            "chart:update",
            GROUP,
            "Change the keys of a chart",
            &[CHART, reqj("spec", UPDATE_HELP)],
            &[("check", CHECK_HELP)],
            &[],
            None,
            writes,
            update
        )
    },
    CommandSpec {
        feature: FEATURE,
        row: words("Read chart", "Reading chart"),
        ..cmd!(
            "chart:read",
            GROUP,
            "Print a chart's spec (text), or with its path and source (json)",
            &[CHART, p("format", "text | json")],
            NO_FLAGS,
            READ_FORMATS,
            Some("text"),
            reads,
            read
        )
    },
    CommandSpec {
        feature: FEATURE,
        row: words("Read chart data", "Reading chart data"),
        ..cmd!(
            "chart:data",
            GROUP,
            "Print the table a chart draws: its source's columns and types, the rows after grouping and aggregation, and the warnings",
            &[
                CHART,
                p("format", "text | json"),
                p("limit", "print at most this many rows")
            ],
            &[("raw", "the source's rows, before grouping and aggregation")],
            READ_FORMATS,
            Some("text"),
            reads,
            data
        )
    },
];

/// The chart `path=` names (with `.chart` added when it has another suffix or none).
fn chart_path(ctx: &Ctx, args: &Args) -> Result<Confined, CliError> {
    let input = args
        .get("path")
        .ok_or_else(|| CliError::Usage("path= is required".into()))?;
    ctx.confine(&with_suffix(input, SUFFIXES))
}

/// An existing chart.
fn existing(ctx: &Ctx, args: &Args) -> Result<Confined, CliError> {
    let c = chart_path(ctx, args)?;
    if !c.abs.is_file() {
        return Err(CliError::fail(format!("file not found: {}", c.rel)));
    }
    Ok(c)
}

/// A chart's file, read with the size guard of every opened file.
fn load(c: &Confined) -> Result<(ChartFile, String), CliError> {
    let fail = |e: String| CliError::fail(format!("{}: {e}", c.rel));
    let text = read_text_guarded(&c.abs).map_err(|e| fail(e.to_string()))?;
    Ok((ChartFile::parse(&text).map_err(fail)?, text))
}

/// The line a rewrite of `text` prints when something of it is not kept.
fn unkept_warning(text: &str) -> Option<String> {
    let u = yaml::unkept(text);
    let what = match (u.comments, u.documents) {
        (false, false) => return None,
        (true, false) => "the comments of the file are",
        (false, true) => "the second YAML document of the file is",
        (true, true) => "the comments and the second YAML document of the file are",
    };
    Some(format!("{what} not kept"))
}

/// `spec=` as a JSON object: text that is not one is a usage error.
fn spec_object(args: &Args) -> Result<Map<String, Json>, CliError> {
    let raw = args
        .get("spec")
        .ok_or_else(|| CliError::Usage("spec= is required".into()))?;
    match serde_json::from_str(raw) {
        Ok(Json::Object(m)) => Ok(m),
        Ok(_) => Err(CliError::Usage(
            "spec= is a JSON object of keys (type, source, x, y)".into(),
        )),
        Err(e) => Err(CliError::Usage(format!("spec= is not JSON: {e}"))),
    }
}

/// The chart's source read from the vault, for the chart at `rel`.
fn with_env<T>(ctx: &Ctx, rel: &str, f: impl FnOnce(&SourceEnv<'_>) -> T) -> Result<T, CliError> {
    let clock = ctx.env.clock()?;
    let env = SourceEnv {
        root: ctx.root()?,
        index: ctx.index()?,
        clock: &clock,
        from: rel,
    };
    Ok(f(&env))
}

/// A chart checked against its source: every problem (the file's, then the source's and the
/// columns'), or the data with the warnings of both.
struct Valid {
    spec: ChartSpec,
    data: ChartData,
    /// The warnings of the file.
    of_file: Vec<String>,
}

impl Valid {
    /// The warnings, in the order of the pipeline: the file's, the source's (only those about a
    /// column the spec names, unless `all`; one about the whole source always) and the drawing's.
    fn warnings(&self, all: bool) -> Vec<String> {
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

    /// `warning: …` lines for a command's text: what bears on the chart as it is drawn.
    fn warning_lines(&self) -> String {
        warning_lines(&self.warnings(false))
    }
}

fn validate(
    ctx: &Ctx,
    rel: &str,
    file: &ChartFile,
    mut problems: Vec<Problem>,
) -> Result<Valid, CliError> {
    let Checked {
        spec,
        problems: own,
        warnings: of_file,
    } = file.check();
    let clean = problems.is_empty() && own.is_empty();
    let source_ok = !spec.source.is_empty() && !own.iter().any(|p| p.key == "source");
    problems.extend(own);
    let data = match (clean, source_ok) {
        (true, _) => with_env(ctx, rel, |env| series::chart_data(env, &spec))?.map_or_else(
            |p| {
                problems.extend(p);
                None
            },
            Some,
        ),
        // the file has problems: still list what the source says about its columns
        (false, true) => {
            match with_env(ctx, rel, |env| {
                source::resolve(env, &spec.source, &spec.columns)
            })? {
                Ok(r) => problems.extend(series::check_columns(&spec, &r.table)),
                Err(m) => problems.push(Problem::new("source", m)),
            }
            None
        }
        (false, false) => None,
    };
    match data {
        Some(data) if problems.is_empty() => Ok(Valid {
            spec,
            data,
            of_file,
        }),
        _ => Err(CliError::fail(format!(
            "{rel}: {}",
            problems_message(&problems.iter().map(Problem::to_string).collect::<Vec<_>>())
        ))),
    }
}

/// `line chart, 2 series, 12 points from [[Budget#^sales-q3]]`.
fn summary(v: &Valid) -> String {
    format!(
        "{} chart, {}, {} from {}",
        v.spec.kind.name(),
        plural(v.data.drawn.series.len(), "series", "series"),
        plural(v.data.drawn.rows.len(), "point", "points"),
        v.spec.source
    )
}

fn warning_lines(warnings: &[String]) -> String {
    warnings.iter().map(|w| format!("warning: {w}\n")).collect()
}

pub fn create(ctx: &Ctx, args: &Args, _: &CommandSpec) -> Result<String, CliError> {
    let c = chart_path(ctx, args)?;
    let file = ChartFile::from_json(&Json::Object(spec_object(args)?)).map_err(CliError::Usage)?;
    let exists = || {
        Problem::new(
            "path",
            format!("{} already exists; chart:update changes it", c.rel),
        )
    };
    let mut pre = Vec::new();
    if c.abs.is_dir() {
        pre.push(Problem::new("path", format!("{} is a folder", c.rel)));
    } else if c.abs.exists() {
        pre.push(exists());
    }
    let v = validate(ctx, &c.rel, &file, pre)?;
    if args.flag("check") {
        return Ok(format!(
            "OK: would create {}: {} (nothing written)\n{}",
            c.rel,
            summary(&v),
            v.warning_lines()
        ));
    }
    // the check again, as part of the write: the validation took time
    if !vault_ops::create_bytes(&c.abs, file.to_yaml().as_bytes())? {
        return Err(CliError::fail(format!("{}: {}", c.rel, exists())));
    }
    Ok(format!(
        "Created {}: {}\n{}",
        c.rel,
        summary(&v),
        v.warning_lines()
    ))
}

pub fn update(ctx: &Ctx, args: &Args, _: &CommandSpec) -> Result<String, CliError> {
    let c = existing(ctx, args)?;
    let patch = spec_object(args)?;
    if patch.is_empty() {
        return Err(CliError::Usage(
            "spec= has no keys; give the keys to change (null removes one)".into(),
        ));
    }
    let seen = Seen::of(&c.abs)?;
    let (mut file, text) = load(&c)?;
    file.update(&patch);
    let mut v = validate(ctx, &c.rel, &file, Vec::new())?;
    v.of_file.extend(unkept_warning(&text));
    let keys = patch.keys().cloned().collect::<Vec<_>>().join(", ");
    if args.flag("check") {
        return Ok(format!(
            "OK: would update {} in {}: {} (nothing written)\n{}",
            keys,
            c.rel,
            summary(&v),
            v.warning_lines()
        ));
    }
    write_back(&c.rel, &c.abs, &file.to_yaml(), &seen)?;
    Ok(format!(
        "Updated {} in {}: {}\n{}",
        keys,
        c.rel,
        summary(&v),
        v.warning_lines()
    ))
}

pub fn read(ctx: &Ctx, args: &Args, spec: &CommandSpec) -> Result<String, CliError> {
    let c = existing(ctx, args)?;
    let (file, _) = load(&c)?;
    if args.format(spec)? == "text" {
        return Ok(format!("{}\n", json_pretty(&file.to_json())));
    }
    let source = match file.source_link() {
        None => Json::Null,
        Some(link) => {
            let found = with_env(ctx, &c.rel, |env| source::locate(env, &link))?;
            let (kind, path) = match found {
                Ok((k, p)) => (Some(k.id), Some(p)),
                Err(_) => (
                    source::pointer(&link)
                        .ok()
                        .as_ref()
                        .and_then(source::kind_of)
                        .map(|k| k.id),
                    None,
                ),
            };
            json!({"link": link, "kind": kind, "path": path})
        }
    };
    Ok(format!(
        "{}\n",
        json_pretty(&json!({"path": c.rel, "spec": file.to_json(), "source": source}))
    ))
}

pub fn data(ctx: &Ctx, args: &Args, spec: &CommandSpec) -> Result<String, CliError> {
    let format = args.format(spec)?;
    let limit = match args.get("limit") {
        None => None,
        Some(s) => Some(
            s.parse::<usize>()
                .ok()
                .filter(|n| *n > 0)
                .ok_or_else(|| CliError::Usage("limit= is a whole number above 0".into()))?,
        ),
    };
    let raw = args.flag("raw");
    let c = existing(ctx, args)?;
    let v = validate(ctx, &c.rel, &load(&c)?.0, Vec::new())?;
    let (table, drawn) = (&v.data.table, &v.data.drawn);
    let most = limit.unwrap_or(usize::MAX);
    let (header, total, shown): (Vec<String>, usize, Vec<Vec<Json>>) = if raw {
        (
            table.columns.iter().map(|c| c.name.clone()).collect(),
            table.rows.len(),
            table
                .rows
                .iter()
                .take(most)
                .map(|r| {
                    r.iter()
                        .map(|d| d.as_ref().map_or(Json::Null, |d| d.json()))
                        .collect()
                })
                .collect(),
        )
    } else {
        (
            drawn.header(),
            drawn.rows.len(),
            drawn
                .rows
                .iter()
                .take(most)
                .map(series::Drawn::row_json)
                .collect(),
        )
    };
    let columns: Vec<Json> = table
        .columns
        .iter()
        .map(|c| json!({"name": c.name, "type": c.ty.name()}))
        .collect();
    let source = json!({"link": v.spec.source, "kind": v.data.kind.id, "path": v.data.path});
    if format == "json" {
        let mut out = json!({
            "path": c.rel,
            "type": v.spec.kind.name(),
            "source": source,
            "columns": columns,
            "raw": raw,
            "header": header,
            "rows": shown,
            "total": total,
            "warnings": v.warnings(true),
        });
        if !raw {
            let d = series::drawn_json(drawn);
            out["x"] = d["x"].clone();
            out["series"] = d["series"].clone();
        }
        return Ok(format!("{}\n", json_pretty(&out)));
    }
    let mut out = format!(
        "{}: {}\nsource: {} in {}\ncolumns: {}\n\n",
        c.rel,
        summary(&v),
        v.data.kind.label,
        v.data.path,
        table
            .columns
            .iter()
            .map(|c| format!("{} ({})", c.name, c.ty.name()))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let printed = shown.len();
    out.push_str(
        &render(
            &Table {
                cols: header,
                rows: shown,
            },
            "text",
            true,
        )
        .map_err(CliError::fail)?,
    );
    if printed < total {
        out.push_str(&format!("({printed} of {total} rows)\n"));
    }
    let warnings = v.warnings(raw);
    if !warnings.is_empty() {
        out.push('\n');
        out.push_str(&warning_lines(&warnings));
    }
    Ok(out)
}
