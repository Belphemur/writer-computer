//! A search's `where`: one Bases filter expression ANDed with the text query.
//!
//! The language, its types, dates and links, and the error messages are the Bases engine's
//! (`crate::bases`, run over the index-backed `IndexSource`): nothing here evaluates or restates
//! a comparison. The search side only decides who narrows what: the search's own SQL (its scope,
//! its text hits) is handed to the row source as a scope condition, so the engine verifies only
//! the files the search already accepts (plus its own pushdown of the expression); the paths it
//! accepts then restrict the ordinary ranked search (`SearchOptions::only_paths`).

use super::bases_source::run_base_view_in;
use super::search::{conditions, SearchOptions};
use super::search_plan::Plan;
use super::search_query::{parse_query, Expr};
use super::{Index, IndexError};
use crate::bases::context::SystemClock;
use crate::bases::document::{Document, Filter};
use std::sync::Arc;

type Res<T> = Result<T, IndexError>;

/// Evaluate `opts.bases_filter` (when set) for `query` and store the accepted paths in
/// `opts.only_paths`; the filter is then spent. Call it once per search, before the first page.
pub fn resolve_filter(index: &Arc<Index>, query: &str, opts: &mut SearchOptions) -> Res<()> {
    let Some(src) = opts.bases_filter.take() else {
        return Ok(());
    };
    if src.trim().is_empty() {
        return Ok(());
    }
    // a bad expression is an error whatever the text matches: checked before any early return
    check_functions(&src)?;
    let expr = parse_query(query, opts.as_you_type)?;
    // the files the search itself accepts: its text and filters, its scope; no query is every file
    let (pred, mut args, named) = match Plan::compile(&expr) {
        Some(plan) => {
            let (p, a) = plan.plain();
            (p, a, plan.named_kinds)
        }
        None if expr == Expr::Empty => ("1".to_string(), Vec::new(), Vec::new()),
        None => {
            opts.only_paths = Some(Arc::new(Vec::new()));
            return Ok(());
        }
    };
    let (opt_sql, opt_args) = conditions(&named, opts)?;
    args.extend(opt_args);
    let zone = crate::local_time::Zone::system()
        .map_err(|e| IndexError::Internal(format!("local time zone: {e}")))?;
    let mut doc = Document::default();
    doc.filters = Some(Filter::Expr(src.clone()));
    let result = run_base_view_in(
        index,
        &doc,
        None,
        None,
        &SystemClock { zone },
        Some((format!("({pred}){opt_sql}"), args)),
    )?;
    if let Some(e) = result.error {
        let mut msg = format!("where `{src}`: {}", e.message);
        if let Some(p) = e.path {
            msg.push_str(&format!(" (in {p})"));
        }
        return Err(IndexError::Invalid(msg));
    }
    opts.only_paths = Some(Arc::new(result.rows.into_iter().map(|r| r.path).collect()));
    Ok(())
}

/// [`Index::search`] with the options' `bases_filter` applied.
pub fn search_filtered(
    index: &Arc<Index>,
    query: &str,
    opts: &SearchOptions,
) -> Res<super::search::SearchPage> {
    let mut opts = opts.clone();
    resolve_filter(index, query, &mut opts)?;
    index.search(query, &opts)
}

/// An unknown function or method in `src` is an error whatever the data is: the engine reports it
/// per row, so a filter that no file reaches would otherwise answer "no matches". The names are
/// the engine's own table (`bases::functions`). A syntax error is left to the engine, which says
/// where it is.
fn check_functions(src: &str) -> Res<()> {
    use crate::bases::ast::Expr as B;
    use crate::bases::functions::FunctionInfo;
    let ast = match crate::bases::parser::parse(src) {
        Ok(ast) => ast,
        Err(e) => {
            // the wording of the engine's own filter syntax error
            let (line, col) = e.line_col(src);
            return Err(IndexError::Invalid(format!(
                "where `{src}`: {} (line {line}, column {col})",
                e.message
            )));
        }
    };
    let infos = crate::bases::functions::function_infos();
    /// `Some(message)` when no function of that kind and name takes `n` arguments.
    fn check(infos: &[FunctionInfo], kind: &str, name: &str, n: usize) -> Option<String> {
        let same: Vec<&FunctionInfo> = infos
            .iter()
            .filter(|f| f.kind == kind && f.name == name)
            .collect();
        if same.is_empty() {
            return Some(format!("unknown function {name}()"));
        }
        if same
            .iter()
            .any(|f| n >= f.min_args && f.max_args.is_none_or(|m| n <= m))
        {
            return None;
        }
        Some(format!("{name}() does not take {n} argument(s)"))
    }
    fn walk(e: &B, infos: &[FunctionInfo], bad: &mut Option<String>) {
        match e {
            B::Call(callee, args) => {
                match &**callee {
                    B::Ident(n) => {
                        if let Some(m) = check(infos, "global", n, args.len()) {
                            bad.get_or_insert(m);
                        }
                    }
                    B::Member(recv, m) => {
                        if let Some(msg) = check(infos, "method", m, args.len()) {
                            bad.get_or_insert(msg);
                        }
                        walk(recv, infos, bad);
                    }
                    other => walk(other, infos, bad),
                }
                args.iter().for_each(|a| walk(a, infos, bad));
            }
            B::Member(r, _) | B::Unary(_, r) => walk(r, infos, bad),
            B::Index(a, b) | B::Binary(_, a, b) => {
                walk(a, infos, bad);
                walk(b, infos, bad);
            }
            B::List(v) => v.iter().for_each(|a| walk(a, infos, bad)),
            _ => {}
        }
    }
    let mut bad = None;
    walk(&ast, &infos, &mut bad);
    match bad {
        Some(msg) => Err(IndexError::Invalid(format!(
            "where `{src}`: {msg}; `writer functions` lists them"
        ))),
        None => Ok(()),
    }
}
