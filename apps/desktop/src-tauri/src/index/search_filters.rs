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

/// The grammar before the filters, written once.
const GRAMMAR: &str = "words, \"a phrase\", pre* (prefix), -word or NOT word, AND (implicit), OR, ( ) groups; \
precedence NOT > AND > OR; operators are uppercase only. Filters are terms too and work inside OR, NOT and groups: ";

/// What follows the filters, written once: examples, the regex scan.
const EXAMPLES: &str = ". Examples: tag:budget OR \"hidden cost\" OR waste; (budget OR forecast) kind:pdf -draft; plan* NOT path:Archive. \
A query written /regex/ is a regular-expression scan instead";

/// The query grammar as the CLI help and the MCP tool schema show it (`cli/registry.rs` `QUERY`),
/// built from the filter registry (each entry's key, example and `doc`), the file kinds and the
/// limits. The one text of the language: the generated filter table of the `writer-search` skill
/// and of the spec come from the same registry, and a test checks the prose around them.
pub fn query_help() -> &'static str {
    static HELP: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        let filters: Vec<String> = FILTERS
            .iter()
            .map(|f| {
                let alias = match f.keys.get(1) {
                    Some(k) => format!("or {k}:; "),
                    None => String::new(),
                };
                format!(
                    "{}:{} ({alias}{})",
                    f.keys[0],
                    f.example,
                    f.doc_with_values()
                )
            })
            .collect();
        format!(
            "{GRAMMAR}{}{EXAMPLES}. Limits: {} characters, {} terms and filters, {} levels of parentheses",
            filters.join(", "),
            super::search_query::MAX_QUERY_CHARS,
            super::search_query::MAX_TERMS,
            super::search_query::MAX_DEPTH,
        )
    });
    &HELP
}

/// The rows of the filter table (skill and spec): the keys with the example value, and the doc.
pub fn filter_rows() -> Vec<(String, String)> {
    FILTERS
        .iter()
        .map(|f| {
            let keys: Vec<String> = f
                .keys
                .iter()
                .map(|k| format!("`{k}:{}`", f.example))
                .collect();
            (keys.join(", "), f.doc_with_values())
        })
        .collect()
}

/// How one filter reads its value and becomes SQL.
pub struct FilterSpec {
    /// The keys that name it, case-insensitive; the first is the canonical one (`path`, `folder`).
    pub keys: &'static [&'static str],
    /// Repeated positive uses in one run of implicit ANDs are alternatives (`kind:pdf kind:code`).
    pub alternatives: bool,
    /// The value is a file kind id, so a scoped kind it names is searchable (`index::kinds`).
    pub names_kind: bool,
    /// An example value for the documentation (`pdf` in `kind:pdf`).
    pub example: &'static str,
    /// The one-line documentation of the filter: the query help, the skill and the spec show it.
    pub doc: &'static str,
    /// The canonical value: `Ok(None)` is a value that can never match (an invalid tag), an
    /// error one the user must fix (an unknown kind).
    build: fn(&str) -> Result<Option<String>, IndexError>,
    /// The condition over `files f` (all values bound) for a canonical value.
    sql: fn(&str) -> (String, Vec<SqlValue>),
}

impl FilterSpec {
    /// [`doc`](Self::doc), with the file kinds a `kind:` names (the unscoped ones: a chat is
    /// found only through a query that asks for it).
    pub fn doc_with_values(&self) -> String {
        if !self.names_kind {
            return self.doc.to_string();
        }
        let scoped = super::kinds::scoped_ids();
        let ids: Vec<&str> = super::kinds::ids()
            .into_iter()
            .filter(|i| !scoped.contains(i))
            .collect();
        format!("{}: {}", self.doc, ids.join(", "))
    }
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
        example: "Projects/2025",
        doc: "path contains the text; quote it if it has spaces, `path:\"my dir\"`",
        alternatives: false,
        names_kind: false,
        build: keep,
        sql: |v| like("f.path", v),
    },
    FilterSpec {
        keys: &["file"],
        example: "recipe",
        doc: "file name contains the text",
        alternatives: false,
        names_kind: false,
        build: keep,
        sql: |v| like("f.basename", v),
    },
    FilterSpec {
        keys: &["tag"],
        example: "project",
        doc: "notes with that tag; nested tags match their ancestors",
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
        example: "pdf",
        doc: "that file kind; repeated uses are alternatives; an unknown kind is an error listing them",
        alternatives: true,
        names_kind: true,
        build: build_kind,
        sql: |v| ("f.kind = ?".into(), vec![v.to_string().into()]),
    },
    FilterSpec {
        keys: &["ext"],
        example: "py",
        doc: "that file extension, without the dot; repeated uses are alternatives",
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
