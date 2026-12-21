//! A search's `where`: one Bases filter expression ANDed with the text query.
//!
//! The language, its types, dates and links, and the error messages are the Bases engine's
//! (`crate::bases`, run over the index-backed `IndexSource`): nothing here evaluates or restates
//! a comparison. The search side only decides who narrows what: the search's own SQL (its scope,
//! its text hits) is handed to the row source as a scope condition, so the engine verifies only
//! the files the search already accepts (plus its own pushdown of the expression); the paths it
//! accepts then restrict the ordinary ranked search (`SearchOptions::only_paths`).

use super::bases_source::IndexSource;
use super::search::{conditions, SearchOptions};
use super::search_plan::Plan;
use super::search_query::{parse_query, Expr};
use super::{Index, IndexError};
use crate::bases::context::SystemClock;
use crate::bases::document::{Document, Filter};
use crate::bases::query::{run_view, QueryOptions};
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
    let source = IndexSource::new(Arc::clone(index), zone, None)?
        .with_scope(format!("({pred}){opt_sql}"), args);
    let mut doc = Document::default();
    doc.filters = Some(Filter::Expr(src.clone()));
    let result = run_view(
        &doc,
        None,
        &source,
        &SystemClock { zone },
        &QueryOptions::default(),
    );
    if let Some(e) = result.error {
        let mut msg = format!("where `{src}`: {}", e.message);
        if let Some(p) = e.path {
            msg.push_str(&format!(" (in {p})"));
        }
        return Err(IndexError::Invalid(msg));
    }
    if let Some(e) = source.take_error() {
        return Err(IndexError::Internal(e));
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
