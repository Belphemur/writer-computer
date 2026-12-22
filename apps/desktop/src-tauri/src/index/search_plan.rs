//! Compile a query AST (`search_query`) into SQL and FTS5: the one evaluation of the language.
//!
//! The rule: a maximal subtree of text terms becomes one FTS5 `MATCH` expression (a *leaf*), the
//! filters stay bound SQL conditions, and everything above them is `AND` / `OR` / `NOT` in SQL
//! over the `files` rows. User text reaches SQL only as bound parameters, every term quoted.
//!
//! A flat old-style query (`a b -c tag:x`) is the special case of one leaf and some conditions:
//! its leaf drives the query exactly as before (`FROM notes_fts CROSS JOIN files`), so its
//! results, scores and speed are unchanged. There is no second path for it.
//!
//! Rank: a file's score is the sum of the `-bm25` of the leaves it matches (positive polarity
//! only). A file found only through a filter branch of an `OR` has score 0, no snippet, and sorts
//! after every scored file, newest modified first (the order of a query of filters alone).

use super::fts::{space_cjk, BM25_WEIGHTS};
use super::search_query::{Expr, Term};
use rusqlite::types::Value as SqlValue;

/// One `MATCH` expression over `notes_fts`.
struct Leaf {
    fts: String,
    /// Not under a `NOT`: it adds to the score.
    scoring: bool,
}

enum Node {
    Leaf(usize),
    Filter(super::search_filters::Filter),
    Not(Box<Node>),
    And(Vec<Node>),
    Or(Vec<Node>),
}

pub struct Plan {
    leaves: Vec<Leaf>,
    node: Node,
    /// The terms to look for in lines (not under a `NOT`).
    pub positives: Vec<Term>,
    /// The positive terms ORed: what the per-line matcher looks for.
    pub line_expr: Option<String>,
    /// Kind ids the query's own `kind:` filters name (a scoped kind is found only when named).
    pub named_kinds: Vec<String>,
}

/// The page query's pieces (`SELECT ... {from} WHERE {where_}`); `binds` follow the text order.
pub struct Scored {
    /// `WITH l1 AS MATERIALIZED (...) ` or empty: the other leaves, each run once.
    pub with: String,
    pub from: String,
    pub where_: String,
    pub score: String,
    pub binds: Vec<SqlValue>,
    /// Some matches may have no score (a filter branch): their order needs a tie-break.
    pub has_unscored: bool,
}

/// `"text"` or `"text"*` for FTS5, with every CJK character spaced as the index has it. The text
/// has a token (`has_token`), so FTS5 never sees a term it would reject.
fn fts_term(t: &Term) -> String {
    let spaced = space_cjk(&t.text);
    let mut out = String::with_capacity(spaced.len() + 4);
    out.push('"');
    for c in spaced.chars() {
        if c == '"' {
            out.push('"');
        }
        if c != '\0' {
            out.push(c);
        }
    }
    out.push('"');
    if t.prefix {
        out.push('*');
    }
    out
}

/// The FTS5 form of a text-only subtree, when it has one: every operand quoted and parenthesised,
/// `NOT` only as FTS5's binary `a NOT b` (so an `AND` needs a positive operand, and a bare `NOT`
/// or an `OR` with a `NOT` inside has none).
fn fts_of(e: &Expr) -> Option<String> {
    match e {
        Expr::Term(t) => Some(fts_term(t)),
        Expr::Or(c) => {
            let parts: Option<Vec<String>> = c.iter().map(fts_of).collect();
            Some(format!("({})", parts?.join(" OR ")))
        }
        Expr::And(c) => fts_and(c.iter()),
        _ => None,
    }
}

fn fts_and<'a>(children: impl Iterator<Item = &'a Expr>) -> Option<String> {
    let (mut pos, mut neg) = (Vec::new(), Vec::new());
    for c in children {
        match c {
            Expr::Not(x) => neg.push(fts_of(x)?),
            other => pos.push(fts_of(other)?),
        }
    }
    if pos.is_empty() {
        return None;
    }
    let mut s = format!("({})", pos.join(" AND "));
    if !neg.is_empty() {
        s = format!("({s} NOT ({}))", neg.join(" OR "));
    }
    Some(s)
}

struct Compiler {
    leaves: Vec<Leaf>,
}

impl Compiler {
    fn leaf(&mut self, fts: String, scoring: bool) -> Node {
        self.leaves.push(Leaf { fts, scoring });
        Node::Leaf(self.leaves.len() - 1)
    }

    fn compile(&mut self, e: &Expr, positive: bool) -> Node {
        if !e.has_filter() {
            if let Some(f) = fts_of(e) {
                return self.leaf(f, positive);
            }
        }
        match e {
            Expr::Filter(f) => Node::Filter(f.clone()),
            Expr::Not(x) => Node::Not(Box::new(self.compile(x, !positive))),
            Expr::And(c) => self.group(c, positive, true),
            Expr::Or(c) => self.group(c, positive, false),
            // a term always has an FTS form, and `Empty` is gone after parsing
            Expr::Term(_) | Expr::Empty => unreachable!("handled as a text leaf"),
        }
    }

    /// An `And`/`Or` with a filter somewhere or a `NOT` FTS5 cannot say: its text-only children
    /// that have an FTS form merge into one leaf, the rest compile on their own.
    fn group(&mut self, children: &[Expr], positive: bool, and: bool) -> Node {
        let (mut text, mut rest): (Vec<&Expr>, Vec<&Expr>) = (Vec::new(), Vec::new());
        for c in children {
            if !c.has_filter() && fts_of(c).is_some() {
                text.push(c);
            } else if and && !c.has_filter() && matches!(c, Expr::Not(x) if fts_of(x).is_some()) {
                // a text exclusion joins the leaf of its siblings (`a b -c`: one MATCH)
                text.push(c);
            } else {
                rest.push(c);
            }
        }
        let mut nodes = Vec::new();
        let merged = if and {
            fts_and(text.iter().copied())
        } else {
            (!text.is_empty()).then(|| {
                format!(
                    "({})",
                    text.iter()
                        .filter_map(|c| fts_of(c))
                        .collect::<Vec<_>>()
                        .join(" OR ")
                )
            })
        };
        match merged {
            Some(f) => nodes.push(self.leaf(f, positive)),
            // only exclusions: each stands alone as `NOT leaf`
            None => rest.extend(text),
        }
        for c in rest {
            nodes.push(self.compile(c, positive));
        }
        if nodes.len() == 1 {
            return nodes.pop().expect("one");
        }
        if and {
            Node::And(nodes)
        } else {
            Node::Or(nodes)
        }
    }
}

impl Plan {
    /// `None` when the query selects nothing (empty, punctuation, or only exclusions).
    pub fn compile(expr: &Expr) -> Option<Plan> {
        if !expr.selects() {
            return None;
        }
        let mut c = Compiler { leaves: Vec::new() };
        let node = c.compile(expr, true);
        let mut positives = Vec::new();
        expr.walk_terms(true, &mut |t, pos| {
            if pos {
                positives.push(t.clone());
            }
        });
        let line_expr = (!positives.is_empty()).then(|| {
            positives
                .iter()
                .map(fts_term)
                .collect::<Vec<_>>()
                .join(" OR ")
        });
        let mut named_kinds = Vec::new();
        expr.walk_filters(true, &mut |f, pos| {
            if let (true, Some(k)) = (pos, f.kind_name()) {
                named_kinds.push(k.to_string());
            }
        });
        Some(Plan {
            leaves: c.leaves,
            node,
            positives,
            line_expr,
            named_kinds,
        })
    }

    /// The query has text a file must contain (a leaf that is not excluded), so files are ranked
    /// and have lines; without it the query lists the files its filters accept, whatever it
    /// excludes (`tag:x -draft` is a filter query).
    pub fn has_text(&self) -> bool {
        self.leaves.iter().any(|l| l.scoring)
    }

    /// The condition without scores: a leaf is `f.id IN (...MATCH ?)`. Used for counts and for the
    /// listing of a query of filters alone.
    pub fn plain(&self) -> (String, Vec<SqlValue>) {
        let mut binds = Vec::new();
        let sql = self.render(
            &self.node,
            &mut |i, binds| {
                binds.push(self.leaves[i].fts.clone().into());
                "f.id IN (SELECT rowid FROM notes_fts WHERE notes_fts MATCH ?)".to_string()
            },
            &mut binds,
        );
        (sql, binds)
    }

    /// The condition the query's filter branches alone satisfy: every scoring text leaf is false,
    /// an excluded one stays. `None` when the query has no filter, so no file can match through
    /// one (`Foo OR tag:x` is satisfied by a tagged file whatever its text says).
    pub fn via_filters(&self) -> Option<(String, Vec<SqlValue>)> {
        fn has_filter(n: &Node) -> bool {
            match n {
                Node::Leaf(_) => false,
                Node::Filter(_) => true,
                Node::Not(x) => has_filter(x),
                Node::And(c) | Node::Or(c) => c.iter().any(has_filter),
            }
        }
        if !has_filter(&self.node) {
            return None;
        }
        let mut binds = Vec::new();
        let sql = self.render(
            &self.node,
            &mut |i, binds| {
                if self.leaves[i].scoring {
                    "0".to_string()
                } else {
                    binds.push(self.leaves[i].fts.clone().into());
                    "f.id IN (SELECT rowid FROM notes_fts WHERE notes_fts MATCH ?)".to_string()
                }
            },
            &mut binds,
        );
        Some((sql, binds))
    }

    /// The leaf that must match for any file to match (a conjunct from the root): it drives the
    /// query as the old flat query's `MATCH` did.
    fn driver(&self) -> Option<usize> {
        fn find(n: &Node, leaves: &[Leaf]) -> Option<usize> {
            match n {
                Node::Leaf(i) if leaves[*i].scoring => Some(*i),
                Node::And(c) => c.iter().find_map(|n| find(n, leaves)),
                _ => None,
            }
        }
        find(&self.node, &self.leaves)
    }

    /// The page query's pieces: the driver leaf is the FTS table itself (and its `bm25` the
    /// score), other leaves are left-joined subqueries.
    pub fn scored(&self) -> Scored {
        let driver = self.driver();
        let (mut with, mut from, mut from_binds) = (Vec::new(), String::new(), Vec::new());
        let mut score = Vec::new();
        for (i, leaf) in self.leaves.iter().enumerate() {
            if Some(i) == driver {
                score.push(format!("-bm25(notes_fts, {BM25_WEIGHTS})"));
                continue;
            }
            // MATERIALIZED: a plain subquery is flattened and FTS5 would run once per outer row
            with.push(format!(
                "l{i} AS MATERIALIZED (SELECT rowid AS id, -bm25(notes_fts, {BM25_WEIGHTS}) AS s \
                 FROM notes_fts WHERE notes_fts MATCH ?)"
            ));
            from.push_str(&format!(" LEFT JOIN l{i} ON l{i}.id = f.id"));
            from_binds.push(SqlValue::from(leaf.fts.clone()));
            if leaf.scoring {
                score.push(format!("COALESCE(l{i}.s, 0)"));
            }
        }
        let mut where_binds = Vec::new();
        let mut where_ = String::new();
        if let Some(d) = driver {
            where_.push_str("notes_fts MATCH ? AND ");
            where_binds.push(SqlValue::from(self.leaves[d].fts.clone()));
        }
        let pred = self.render(
            &self.node,
            &mut |i, _| {
                if Some(i) == driver {
                    "1".to_string()
                } else {
                    format!("l{i}.id IS NOT NULL")
                }
            },
            &mut where_binds,
        );
        where_.push_str(&pred);
        let base = match driver {
            Some(_) => "notes_fts CROSS JOIN files f ON f.id = notes_fts.rowid",
            None => "files f",
        };
        from_binds.extend(where_binds);
        Scored {
            with: if with.is_empty() {
                String::new()
            } else {
                format!("WITH {} ", with.join(", "))
            },
            from: format!("{base}{from}"),
            where_,
            score: if score.is_empty() {
                "0.0".into()
            } else {
                score.join(" + ")
            },
            binds: from_binds,
            has_unscored: driver.is_none(),
        }
    }

    /// For the fuzzy fallback: the conditions the file must still satisfy whatever its text says,
    /// the query with text unknown (`tag:x OR foo` constrains nothing, `tag:x foo` needs the tag).
    pub fn fuzzy_condition(&self) -> Option<(String, Vec<SqlValue>)> {
        fn project(n: &Node) -> Option<Node> {
            match n {
                Node::Leaf(_) => None,
                Node::Filter(f) => Some(Node::Filter(f.clone())),
                Node::Not(x) => {
                    // only a filter-only operand is known
                    let p = project(x)?;
                    fn pure(n: &Node) -> bool {
                        match n {
                            Node::Leaf(_) => false,
                            Node::Filter(_) => true,
                            Node::Not(x) => pure(x),
                            Node::And(c) | Node::Or(c) => c.iter().all(pure),
                        }
                    }
                    pure(x).then(|| Node::Not(Box::new(p)))
                }
                Node::And(c) => {
                    let mut parts: Vec<Node> = c.iter().filter_map(project).collect();
                    match parts.len() {
                        0 => None,
                        1 => parts.pop(),
                        _ => Some(Node::And(parts)),
                    }
                }
                Node::Or(c) => {
                    let parts: Option<Vec<Node>> = c.iter().map(project).collect();
                    parts.map(Node::Or)
                }
            }
        }
        let node = project(&self.node)?;
        let mut binds = Vec::new();
        let sql = self.render(
            &node,
            &mut |_, _| unreachable!("no leaf is projected"),
            &mut binds,
        );
        Some((sql, binds))
    }

    fn render(
        &self,
        n: &Node,
        leaf: &mut dyn FnMut(usize, &mut Vec<SqlValue>) -> String,
        binds: &mut Vec<SqlValue>,
    ) -> String {
        match n {
            Node::Leaf(i) => leaf(*i, binds),
            Node::Filter(f) => {
                let (sql, b) = f.sql();
                binds.extend(b);
                sql
            }
            Node::Not(x) => format!("NOT ({})", self.render(x, leaf, binds)),
            Node::And(c) | Node::Or(c) => {
                let sep = if matches!(n, Node::And(_)) {
                    " AND "
                } else {
                    " OR "
                };
                let parts: Vec<String> = c.iter().map(|x| self.render(x, leaf, binds)).collect();
                format!("({})", parts.join(sep))
            }
        }
    }
}
