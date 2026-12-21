//! The registry of the query language's filters (`tag:x`, `path:x`, `file:x`, `kind:x`, `ext:x`).
//!
//! One entry per filter owns everything about it: the keys that name it, how a value is read
//! (and refused), the bound SQL condition it becomes, and whether repeats are alternatives. The
//! parser (`search_query`) only looks a key up and builds a [`Filter`]; the planner
//! (`search_plan`) only asks a filter for its SQL. Adding the next filter is one entry here plus
//! its words in [`QUERY_HELP`]; a contract test (`search_tests`) fails when the help, the skill
//! or the registry disagree.

use super::query::like_escape;
use super::IndexError;
use rusqlite::types::Value as SqlValue;

/// The query grammar as the CLI help and the MCP tool schema show it (`cli/registry.rs` `QUERY`).
/// The one text of the language: the `writer-search` skill and the spec are checked against it by
/// a test, never copied from it by hand.
pub const QUERY_HELP: &str = "words, \"a phrase\", pre* (prefix), -word or NOT word, AND (implicit), OR, ( ) groups; \
precedence NOT > AND > OR; operators are uppercase only. Filters are terms too and work inside OR, NOT and groups: \
tag:x, path:x (or folder:x; path:\"my dir\" for spaces), file:x, kind:pdf (note, pdf, code, drawing, image, base), ext:py. \
Examples: tag:aws-cost OR \"hidden cost\" OR waste; (budget OR forecast) kind:pdf -draft; plan* NOT path:Archive. \
A query written /regex/ is a regular-expression scan instead";

/// How one filter reads its value and becomes SQL.
pub struct FilterSpec {
    /// The keys that name it, case-insensitive; the first is the canonical one (`path`, `folder`).
    pub keys: &'static [&'static str],
    /// Repeated positive uses in one run of implicit ANDs are alternatives (`kind:pdf kind:code`).
    pub alternatives: bool,
    /// The value is a file kind id, so a scoped kind it names is searchable (`index::kinds`).
    pub names_kind: bool,
    /// The canonical value: `Ok(None)` is a value that can never match (an invalid tag), an
    /// error one the user must fix (an unknown kind).
    build: fn(&str) -> Result<Option<String>, IndexError>,
    /// The condition over `files f` (all values bound) for a canonical value.
    sql: fn(&str) -> (String, Vec<SqlValue>),
}

fn like(col: &str, v: &str) -> (String, Vec<SqlValue>) {
    (
        format!("{col} LIKE ? ESCAPE '\\'"),
        vec![format!("%{}%", like_escape(v)).into()],
    )
}

fn keep(v: &str) -> Result<Option<String>, IndexError> {
    Ok(Some(v.to_string()))
}

fn build_kind(v: &str) -> Result<Option<String>, IndexError> {
    let id = v.to_lowercase();
    if super::kinds::by_id(&id).is_none() {
        return Err(IndexError::Invalid(format!(
            "unknown kind \"{v}\"; known kinds: {}",
            super::kinds::ids().join(", ")
        )));
    }
    Ok(Some(id))
}

pub static FILTERS: &[FilterSpec] = &[
    FilterSpec {
        keys: &["path", "folder"],
        alternatives: false,
        names_kind: false,
        build: keep,
        sql: |v| like("f.path", v),
    },
    FilterSpec {
        keys: &["file"],
        alternatives: false,
        names_kind: false,
        build: keep,
        sql: |v| like("f.basename", v),
    },
    FilterSpec {
        keys: &["tag"],
        alternatives: false,
        names_kind: false,
        build: |v| Ok(super::markdown::normalize_tag(v)),
        sql: |v| {
            (
                "EXISTS (SELECT 1 FROM tags t WHERE t.file_id = f.id AND t.tag = ?)".into(),
                vec![v.to_string().into()],
            )
        },
    },
    FilterSpec {
        keys: &["kind"],
        alternatives: true,
        names_kind: true,
        build: build_kind,
        sql: |v| ("f.kind = ?".into(), vec![v.to_string().into()]),
    },
    FilterSpec {
        keys: &["ext"],
        alternatives: true,
        names_kind: false,
        build: |v| Ok(Some(v.trim_start_matches('.').to_lowercase())),
        sql: |v| ("f.ext = ?".into(), vec![v.to_string().into()]),
    },
];

/// The filter named by `key` (any case).
pub fn lookup(key: &str) -> Option<&'static FilterSpec> {
    let key = key.to_lowercase();
    FILTERS.iter().find(|s| s.keys.contains(&key.as_str()))
}

/// Every key of every filter, for the documentation contract test.
pub fn all_keys() -> Vec<&'static str> {
    FILTERS
        .iter()
        .flat_map(|s| s.keys.iter().copied())
        .collect()
}

/// One use of a filter in a query.
#[derive(Clone)]
pub struct Filter {
    spec: &'static FilterSpec,
    /// The canonical value; `None` can never match.
    value: Option<String>,
}

impl std::fmt::Debug for Filter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.label())
    }
}

impl PartialEq for Filter {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.spec, other.spec) && self.value == other.value
    }
}

impl Filter {
    pub fn new(spec: &'static FilterSpec, raw: &str) -> Result<Filter, IndexError> {
        Ok(Filter {
            spec,
            value: (spec.build)(raw)?,
        })
    }

    pub fn spec(&self) -> &'static FilterSpec {
        self.spec
    }

    /// The bound condition over `files f`.
    pub fn sql(&self) -> (String, Vec<SqlValue>) {
        match &self.value {
            Some(v) => (self.spec.sql)(v),
            None => ("0".into(), Vec::new()),
        }
    }

    /// The kind id it names, when it is a `kind:` filter.
    pub fn kind_name(&self) -> Option<&str> {
        if self.spec.names_kind {
            self.value.as_deref()
        } else {
            None
        }
    }

    /// `key:value`, for messages.
    pub fn label(&self) -> String {
        format!(
            "{}:{}",
            self.spec.keys[0],
            self.value.as_deref().unwrap_or("(invalid)")
        )
    }
}
