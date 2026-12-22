//! The query language: user text to one AST. Nothing here knows SQL or FTS5 syntax.
//!
//! Grammar (whitespace separated tokens; operators are uppercase only):
//!
//! ```text
//! or     := and ( "OR" and )*
//! and    := unary ( "AND"? unary )*          adjacent terms are an implicit AND
//! unary  := ( "NOT" | "-" ) unary | "(" or ")" | atom
//! atom   := word | word* | "a phrase" | "a phrase"* | key:value | key:"a value"
//! ```
//!
//! Precedence is `NOT` > `AND` > `OR`; parentheses override it. `key:` is a filter of the
//! registry `search_filters` and is a term like any other. An operator word inside quotes, or
//! written `-OR`, is data, and so is a `(` that is not at the start of a token (`NEAR(a`) and a `)`
//! with no group open.
//!
//! Errors (explicit `Invalid`, so an agent can act on them): an unclosed `(`, an empty group `()`,
//! an operator missing an operand (`a OR`, `OR a`, `NOT`), an unknown `kind:`, and the limits
//! (characters, terms, nesting). With `as_you_type` (the palette, while the user types) none of
//! these is an error: a dangling operator or an incomplete `kind:p` is ignored and open groups
//! close at the end.
//!
//! The compile step to SQL and FTS5 is `search_plan`.

use super::search_filters::{self, Filter};
use super::IndexError;

pub const MAX_QUERY_CHARS: usize = 2000;
/// Terms and filters together.
pub const MAX_TERMS: usize = 64;
/// Nested parentheses.
pub const MAX_DEPTH: usize = 8;

/// A word or phrase to find in a file's text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Term {
    pub text: String,
    /// Prefix match on the last token (`word*`).
    pub prefix: bool,
    /// A bare word (not a quoted phrase): eligible for `as_you_type`.
    pub bare: bool,
}

impl Term {
    /// Alphanumeric words of the term as typed (the case-sensitive post-filter compares them).
    pub fn words(&self) -> Vec<String> {
        self.text
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(str::to_string)
            .collect()
    }
}

/// Whether `text` has any token at all: pure punctuation (`---`) has none, and FTS5 would reject
/// or ignore it, so such a term is dropped.
pub fn has_token(text: &str) -> bool {
    super::fts::space_cjk(text)
        .chars()
        .any(char::is_alphanumeric)
}

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Term(Term),
    Filter(Filter),
    Not(Box<Expr>),
    And(Vec<Expr>),
    Or(Vec<Expr>),
    /// What a term with no token, or a group of them, leaves behind: the identity of `AND`/`OR`.
    Empty,
}

impl Expr {
    fn and_of(parts: Vec<Expr>) -> Expr {
        Self::join(parts, true)
    }

    fn or_of(parts: Vec<Expr>) -> Expr {
        Self::join(parts, false)
    }

    /// An `And`/`Or` of `parts`: empties dropped, same-operator children flattened, one child
    /// returned as itself.
    fn join(parts: Vec<Expr>, and: bool) -> Expr {
        let mut out = Vec::new();
        for p in parts {
            match p {
                Expr::Empty => {}
                Expr::And(c) if and => out.extend(c),
                Expr::Or(c) if !and => out.extend(c),
                other => out.push(other),
            }
        }
        match out.len() {
            0 => Expr::Empty,
            1 => out.pop().expect("one"),
            _ if and => Expr::And(out),
            _ => Expr::Or(out),
        }
    }

    fn negate(inner: Expr) -> Expr {
        match inner {
            Expr::Empty => Expr::Empty,
            other => Expr::Not(Box::new(other)),
        }
    }

    /// Every term with its polarity (`false` under an odd number of `NOT`s).
    pub fn walk_terms<'a>(&'a self, positive: bool, f: &mut impl FnMut(&'a Term, bool)) {
        match self {
            Expr::Term(t) => f(t, positive),
            Expr::Not(e) => e.walk_terms(!positive, f),
            Expr::And(c) | Expr::Or(c) => c.iter().for_each(|e| e.walk_terms(positive, f)),
            Expr::Filter(_) | Expr::Empty => {}
        }
    }

    /// Every filter with its polarity.
    pub fn walk_filters<'a>(&'a self, positive: bool, f: &mut impl FnMut(&'a Filter, bool)) {
        match self {
            Expr::Filter(x) => f(x, positive),
            Expr::Not(e) => e.walk_filters(!positive, f),
            Expr::And(c) | Expr::Or(c) => c.iter().for_each(|e| e.walk_filters(positive, f)),
            Expr::Term(_) | Expr::Empty => {}
        }
    }

    pub fn has_filter(&self) -> bool {
        let mut any = false;
        self.walk_filters(true, &mut |_, _| any = true);
        any
    }

    /// Whether the query selects anything: a term or filter that is not only excluded. A query
    /// of exclusions alone (`-draft`, `NOT path:Archive`) matches nothing.
    pub fn selects(&self) -> bool {
        let mut any = false;
        self.walk_terms(true, &mut |_, pos| any |= pos);
        self.walk_filters(true, &mut |_, pos| any |= pos);
        any
    }
}

enum Tok {
    LParen,
    RParen,
    And,
    Or,
    Not,
    /// An operand; the flag is "a positive bare word" (the `as_you_type` prefix candidate).
    Atom(Expr, bool),
}

struct Lexer {
    c: Vec<char>,
    i: usize,
    depth: usize,
    atoms: usize,
    /// `as_you_type`: a filter value that is not valid yet (`kind:p`) is dropped, not an error.
    lenient: bool,
    toks: Vec<Tok>,
}

impl Lexer {
    fn skip_ws(&mut self) {
        while self.c.get(self.i).is_some_and(|c| c.is_whitespace()) {
            self.i += 1;
        }
    }

    /// Up to the closing quote (the opening one already consumed); an unterminated quote runs to
    /// the end.
    fn quoted(&mut self) -> String {
        let mut s = String::new();
        while let Some(&c) = self.c.get(self.i) {
            self.i += 1;
            if c == '"' {
                break;
            }
            s.push(c);
        }
        s
    }

    fn atom(&mut self, e: Expr, bare: bool) -> Result<(), IndexError> {
        if e != Expr::Empty {
            self.atoms += 1;
            if self.atoms > MAX_TERMS {
                return Err(IndexError::Invalid(format!(
                    "search query has more than {MAX_TERMS} terms"
                )));
            }
        }
        self.toks.push(Tok::Atom(e, bare));
        Ok(())
    }

    fn term(
        &mut self,
        text: String,
        prefix: bool,
        bare: bool,
        positive: bool,
    ) -> Result<(), IndexError> {
        if !has_token(&text) {
            return self.atom(Expr::Empty, false);
        }
        self.atom(Expr::Term(Term { text, prefix, bare }), bare && positive)
    }

    fn lex(mut self) -> Result<Vec<Tok>, IndexError> {
        loop {
            self.skip_ws();
            let Some(&ch) = self.c.get(self.i) else { break };
            if ch == '(' {
                self.depth += 1;
                if self.depth > MAX_DEPTH {
                    return Err(IndexError::Invalid(format!(
                        "search query nests parentheses more than {MAX_DEPTH} deep"
                    )));
                }
                self.toks.push(Tok::LParen);
                self.i += 1;
                continue;
            }
            if ch == ')' {
                // with no group open it is punctuation, which has no token
                if self.depth > 0 {
                    self.depth -= 1;
                    self.toks.push(Tok::RParen);
                }
                self.i += 1;
                continue;
            }
            let mut negated = false;
            if ch == '-' {
                // a lone `-` (or one before a space or `)`) is not an exclusion
                if self
                    .c
                    .get(self.i + 1)
                    .is_none_or(|n| n.is_whitespace() || *n == ')')
                {
                    self.i += 1;
                    continue;
                }
                self.toks.push(Tok::Not);
                self.i += 1;
                if self.c[self.i] == '(' {
                    continue;
                }
                negated = true;
            }
            if self.c[self.i] == '"' {
                self.i += 1;
                let text = self.quoted();
                let prefix = self.c.get(self.i) == Some(&'*');
                if prefix {
                    self.i += 1;
                }
                self.term(text, prefix, false, !negated)?;
                continue;
            }
            self.word(negated)?;
        }
        Ok(self.toks)
    }

    /// A bare word, an operator or a `key:value` filter.
    fn word(&mut self, negated: bool) -> Result<(), IndexError> {
        let start = self.i;
        while self.c.get(self.i).is_some_and(|c| !c.is_whitespace()) {
            self.i += 1;
        }
        let raw: String = self.c[start..self.i].iter().collect();
        // `key:"a value"`: the value may hold spaces, so read it from the text again
        if let Some((key, rest)) = raw.split_once(':') {
            if let Some(spec) = search_filters::lookup(key) {
                if rest.starts_with('"') {
                    self.i = start + key.chars().count() + 2;
                    let value = self.quoted();
                    return self.filter(spec, &value);
                }
            }
        }
        // trailing `)` close open groups
        let mut word = raw;
        let mut closers = 0;
        while closers < self.depth && word.ends_with(')') {
            word.pop();
            closers += 1;
        }
        let mut done = false;
        if !negated {
            let op = match word.as_str() {
                "AND" => Some(Tok::And),
                "OR" => Some(Tok::Or),
                "NOT" => Some(Tok::Not),
                _ => None,
            };
            if let Some(op) = op {
                self.toks.push(op);
                done = true;
            }
        }
        if !done {
            match word
                .split_once(':')
                .and_then(|(k, v)| Some((search_filters::lookup(k)?, v)))
            {
                Some((spec, value)) => self.filter(spec, value)?,
                None => {
                    let prefix = word.ends_with('*');
                    if prefix {
                        word.pop();
                    }
                    self.term(word, prefix, true, !negated)?;
                }
            }
        }
        for _ in 0..closers {
            self.depth -= 1;
            self.toks.push(Tok::RParen);
        }
        Ok(())
    }

    fn filter(
        &mut self,
        spec: &'static search_filters::FilterSpec,
        value: &str,
    ) -> Result<(), IndexError> {
        let value = value.trim();
        if value.is_empty() {
            return self.atom(Expr::Empty, false);
        }
        match Filter::new(spec, value) {
            Ok(f) => self.atom(Expr::Filter(f), false),
            Err(_) if self.lenient => self.atom(Expr::Empty, false),
            Err(e) => Err(e),
        }
    }
}

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
    strict: bool,
    /// `NOT`s and groups open now: bounded by [`MAX_DEPTH`] like the parentheses.
    depth: usize,
}

fn dangling(op: &str) -> IndexError {
    IndexError::Invalid(format!(
        "`{op}` needs a term on each side; write the word without {op} to search for it, or quote it"
    ))
}

impl Parser {
    fn is(&self, f: impl Fn(&Tok) -> bool) -> bool {
        self.toks.get(self.pos).is_some_and(f)
    }

    fn or_expr(&mut self) -> Result<Option<Expr>, IndexError> {
        let mut parts = Vec::new();
        let mut missing = false;
        let first = self.and_expr()?;
        missing |= first.is_none() && self.is(|t| matches!(t, Tok::Or));
        parts.extend(first);
        while self.is(|t| matches!(t, Tok::Or)) {
            self.pos += 1;
            let next = self.and_expr()?;
            missing |= next.is_none();
            parts.extend(next);
        }
        if missing && self.strict {
            return Err(dangling("OR"));
        }
        Ok((!parts.is_empty()).then(|| Expr::or_of(parts)))
    }

    fn and_expr(&mut self) -> Result<Option<Expr>, IndexError> {
        // an operand and whether an explicit `AND` came before it
        let mut ops: Vec<(Expr, bool)> = Vec::new();
        let mut explicit = false;
        loop {
            if self.is(|t| matches!(t, Tok::And)) {
                self.pos += 1;
                if (ops.is_empty() || explicit) && self.strict {
                    return Err(dangling("AND"));
                }
                explicit = true;
                continue;
            }
            match self.unary()? {
                Some(e) => {
                    ops.push((e, explicit));
                    explicit = false;
                }
                None => break,
            }
        }
        if explicit && self.strict {
            return Err(dangling("AND"));
        }
        if ops.is_empty() {
            return Ok(None);
        }
        Ok(Some(Expr::and_of(alternatives(ops))))
    }

    fn unary(&mut self) -> Result<Option<Expr>, IndexError> {
        let Some(tok) = self.toks.get(self.pos) else {
            return Ok(None);
        };
        match tok {
            Tok::Not => {
                self.pos += 1;
                self.depth += 1;
                if self.depth > MAX_DEPTH {
                    return Err(IndexError::Invalid(format!(
                        "search query nests NOT and parentheses more than {MAX_DEPTH} deep"
                    )));
                }
                let inner = self.unary();
                self.depth -= 1;
                match inner? {
                    Some(e) => Ok(Some(Expr::negate(e))),
                    None if self.strict => Err(IndexError::Invalid(
                        "`NOT` needs a term after it; write -word or NOT word".into(),
                    )),
                    None => Ok(None),
                }
            }
            Tok::LParen => {
                self.pos += 1;
                let inner = self.or_expr()?;
                if self.is(|t| matches!(t, Tok::RParen)) {
                    self.pos += 1;
                } else if self.strict {
                    return Err(IndexError::Invalid(
                        "unclosed `(`: add the missing `)`, or quote the text to search for a literal parenthesis".into(),
                    ));
                }
                match inner {
                    Some(e) => Ok(Some(e)),
                    None if self.strict => Err(IndexError::Invalid(
                        "empty group `()`: put a term inside the parentheses".into(),
                    )),
                    None => Ok(Some(Expr::Empty)),
                }
            }
            Tok::Atom(e, _) => {
                let e = e.clone();
                self.pos += 1;
                Ok(Some(e))
            }
            Tok::RParen | Tok::And | Tok::Or => Ok(None),
        }
    }
}

/// Repeated positive filters that are alternatives (`kind:pdf kind:code`) become one `OR` when
/// no explicit `AND` joins them: the rule of the first query language, kept for queries written
/// that way. It is the registry's flag (`FilterSpec::alternatives`), not a case here.
fn alternatives(ops: Vec<(Expr, bool)>) -> Vec<Expr> {
    let mut out: Vec<Expr> = Vec::new();
    let mut groups: Vec<(&'static search_filters::FilterSpec, usize)> = Vec::new();
    for (e, explicit) in ops {
        // an explicit `AND` ends every run: `kind:pdf AND tag:x kind:code` keeps the pdf required
        if explicit {
            groups.clear();
        }
        if let Expr::Filter(f) = &e {
            let spec = f.spec();
            if spec.alternatives && !explicit {
                if let Some(&(_, at)) = groups.iter().find(|(s, _)| std::ptr::eq(*s, spec)) {
                    match &mut out[at] {
                        Expr::Or(v) => v.push(e),
                        first => {
                            let head = std::mem::replace(first, Expr::Empty);
                            *first = Expr::Or(vec![head, e]);
                        }
                    }
                    continue;
                }
                groups.push((spec, out.len()));
            }
        }
        out.push(e);
    }
    out
}

/// Parse `input`. `as_you_type` (the palette): a trailing bare word with no space after it is a
/// prefix, and nothing structural is an error (see the module doc).
pub fn parse_query(input: &str, as_you_type: bool) -> Result<Expr, IndexError> {
    if input.chars().count() > MAX_QUERY_CHARS {
        return Err(IndexError::Invalid(format!(
            "search query is longer than {MAX_QUERY_CHARS} characters"
        )));
    }
    let mut toks = Lexer {
        c: input.chars().collect(),
        i: 0,
        depth: 0,
        atoms: 0,
        lenient: as_you_type,
        toks: Vec::new(),
    }
    .lex()?;
    if as_you_type && !input.ends_with(char::is_whitespace) {
        // an excluded word is no prefix candidate, written `-har` or `NOT har`
        let after_not = toks.len() >= 2 && matches!(toks[toks.len() - 2], Tok::Not);
        if let Some(Tok::Atom(Expr::Term(t), true)) = toks.last_mut() {
            t.prefix = !after_not;
        }
    }
    let mut p = Parser {
        toks,
        pos: 0,
        strict: !as_you_type,
        depth: 0,
    };
    let mut parts = Vec::new();
    loop {
        parts.extend(p.or_expr()?);
        if p.pos >= p.toks.len() {
            break;
        }
        if p.strict {
            return Err(IndexError::Invalid("unexpected `)` or operator".into()));
        }
        // while typing, an operator or `)` with nothing to attach to is skipped
        p.pos += 1;
    }
    let expr = Expr::and_of(parts);
    Ok(expr)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(text: &str) -> Expr {
        Expr::Term(Term {
            text: text.into(),
            prefix: false,
            bare: true,
        })
    }

    fn p(q: &str) -> Expr {
        parse_query(q, false).unwrap()
    }

    fn err(q: &str) -> String {
        match parse_query(q, false) {
            Err(IndexError::Invalid(m)) => m,
            other => panic!("{q:?} should be Invalid, got {other:?}"),
        }
    }

    #[test]
    fn precedence_is_not_then_and_then_or() {
        assert_eq!(p("a b"), Expr::And(vec![t("a"), t("b")]));
        assert_eq!(p("a AND b"), Expr::And(vec![t("a"), t("b")]));
        assert_eq!(
            p("a OR b c"),
            Expr::Or(vec![t("a"), Expr::And(vec![t("b"), t("c")])])
        );
        assert_eq!(
            p("a OR b -c"),
            Expr::Or(vec![
                t("a"),
                Expr::And(vec![t("b"), Expr::Not(Box::new(t("c")))])
            ])
        );
        assert_eq!(
            p("(a OR b) c"),
            Expr::And(vec![Expr::Or(vec![t("a"), t("b")]), t("c")])
        );
        assert_eq!(
            p("NOT a b"),
            Expr::And(vec![Expr::Not(Box::new(t("a"))), t("b")])
        );
        assert_eq!(
            p("NOT (a OR b)"),
            Expr::Not(Box::new(Expr::Or(vec![t("a"), t("b")])))
        );
        assert_eq!(p("((a))"), t("a"));
        assert_eq!(
            p("NOT NOT a"),
            Expr::Not(Box::new(Expr::Not(Box::new(t("a")))))
        );
    }

    #[test]
    fn operators_are_uppercase_and_quoted_or_dashed_ones_are_data() {
        assert_eq!(p("a or b"), Expr::And(vec![t("a"), t("or"), t("b")]));
        assert_eq!(p("a and b"), Expr::And(vec![t("a"), t("and"), t("b")]));
        let Expr::And(v) = p("a \"OR\" b") else {
            panic!()
        };
        assert!(matches!(&v[1], Expr::Term(x) if x.text == "OR" && !x.bare));
        assert_eq!(p("-OR"), Expr::Not(Box::new(t("OR"))));
        assert_eq!(
            p("a -NOT"),
            Expr::And(vec![t("a"), Expr::Not(Box::new(t("NOT")))])
        );
    }

    #[test]
    fn phrases_prefixes_and_syntax_characters() {
        let Expr::Term(x) = p("\"exact phrase\"*") else {
            panic!()
        };
        assert!(x.prefix && x.text == "exact phrase");
        let Expr::Term(x) = p("alp*") else { panic!() };
        assert!(x.prefix && x.text == "alp");
        // a parenthesis inside a word is data, so is a `)` with no group open
        assert_eq!(p("NEAR(a b)"), Expr::And(vec![t("NEAR(a"), t("b)")]));
        assert_eq!(p("foo(bar)"), t("foo(bar)"));
        assert_eq!(p("(foo(bar))"), t("foo(bar)"));
        assert_eq!(p("col:x ^start"), Expr::And(vec![t("col:x"), t("^start")]));
        assert_eq!(
            p("\"unterminated phrase"),
            Expr::Term(Term {
                text: "unterminated phrase".into(),
                prefix: false,
                bare: false
            })
        );
        // punctuation has no token
        assert_eq!(p("!!! ---"), Expr::Empty);
        assert_eq!(p(""), Expr::Empty);
        assert_eq!(p("a OR !!!"), t("a"));
        assert!(!p("-onlyneg").selects());
        assert!(p("-a b").selects());
    }

    #[test]
    fn filters_are_terms_with_their_own_values() {
        let e = p("tag:#Project path:\"My Dir\") file:note");
        let mut labels = Vec::new();
        e.walk_filters(true, &mut |f, _| labels.push(f.label()));
        assert_eq!(labels, ["tag:project", "path:My Dir", "file:note"]);
        assert_eq!(p("tag:"), Expr::Empty);
        assert!(matches!(p("tag:%%%"), Expr::Filter(_)));
        let e = p("tag:a OR \"b c\" -kind:pdf");
        assert!(matches!(e, Expr::Or(_)));
        assert!(matches!(p("NOT path:Archive"), Expr::Not(_)));
        assert!(matches!(p("-path:x"), Expr::Not(_)));
        assert!(p("(tag:a OR tag:b) -kind:pdf").selects());
        assert!(!p("NOT path:Archive").selects());
        let m = err("kind:spreadsheet x");
        assert!(
            m.contains("spreadsheet") && m.contains("pdf") && m.contains("note"),
            "{m}"
        );
        err("-kind:nope x");
    }

    #[test]
    fn repeated_kind_and_ext_are_alternatives_unless_anded_explicitly() {
        let e = p("budget kind:PDF kind:code -kind:image ext:.Py ext:md");
        let Expr::And(v) = e else { panic!() };
        assert_eq!(v.len(), 4, "{v:?}");
        assert!(matches!(&v[1], Expr::Or(k) if k.len() == 2));
        assert!(matches!(&v[3], Expr::Or(k) if k.len() == 2));
        let Expr::And(v) = p("kind:pdf AND kind:code") else {
            panic!()
        };
        assert!(v.iter().all(|e| matches!(e, Expr::Filter(_))));
        // alternatives only join the same filter
        let Expr::And(v) = p("kind:pdf ext:py") else {
            panic!()
        };
        assert_eq!(v.len(), 2);
    }

    #[test]
    fn structural_mistakes_are_explicit_errors() {
        assert!(err("(a OR b").contains("unclosed"));
        assert!(err("a (").contains("unclosed"));
        assert!(err("a ()").contains("empty group"));
        assert!(err("a OR").contains("OR"));
        assert!(err("OR a").contains("OR"));
        assert!(err("a OR OR b").contains("OR"));
        assert!(err("a AND").contains("AND"));
        assert!(err("AND a").contains("AND"));
        assert!(err("a AND AND b").contains("AND"));
        assert!(err("NOT").contains("NOT"));
        assert!(err("a NOT").contains("NOT"));
        assert!(err("(OR a)").contains("OR"));
        // a stray `)` is data, not an error
        assert_eq!(p("a) b"), Expr::And(vec![t("a)"), t("b")]));
        assert_eq!(p(") a"), t("a"));
    }

    #[test]
    fn limits_are_explicit_errors() {
        let many = (0..65)
            .map(|i| format!("w{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        err(&many);
        err(&"a".repeat(MAX_QUERY_CHARS + 1));
        let deep = format!(
            "{}a{}",
            "(".repeat(MAX_DEPTH + 1),
            ")".repeat(MAX_DEPTH + 1)
        );
        assert!(err(&deep).contains("nests"));
        let ok = format!("{}a{}", "(".repeat(MAX_DEPTH), ")".repeat(MAX_DEPTH));
        assert_eq!(p(&ok), t("a"));
    }

    #[test]
    fn as_you_type_prefixes_the_trailing_bare_word_and_never_flashes_an_error() {
        let a = |q: &str| parse_query(q, true).unwrap();
        let Expr::And(v) = a("alpha har") else {
            panic!()
        };
        assert!(matches!(&v[1], Expr::Term(x) if x.prefix));
        // `-har` and `NOT har` are the same while typing: an exclusion is never a prefix
        assert_eq!(a("alpha -har"), a("alpha NOT har"));
        assert!(
            matches!(&a("alpha har ")  , Expr::And(v) if matches!(&v[1], Expr::Term(x) if !x.prefix))
        );
        assert!(
            matches!(&a("alpha \"har\""), Expr::And(v) if matches!(&v[1], Expr::Term(x) if !x.prefix))
        );
        assert!(matches!(&a("alpha -har"), Expr::And(v) if matches!(&v[1], Expr::Not(_))));
        // mid-typing: every prefix of an operator-heavy query parses
        let full = "(alpha OR beta*) AND NOT \"x y\" -tag:z OR (kind:pdf";
        for end in 0..=full.len() {
            if full.is_char_boundary(end) {
                parse_query(&full[..end], true)
                    .unwrap_or_else(|e| panic!("{:?}: {e}", &full[..end]));
            }
        }
        assert_eq!(a("alpha OR "), t("alpha"));
        assert_eq!(a("("), Expr::Empty);
        assert_eq!(
            a("(har"),
            Expr::Term(Term {
                text: "har".into(),
                prefix: true,
                bare: true
            })
        );
    }
}
