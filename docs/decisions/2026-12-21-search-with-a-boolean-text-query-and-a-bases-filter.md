---
status: accepted
date: 2026-12-21
decision-makers: Writer maintainers
---

# Search with a boolean text query and a Bases filter

## Context and Problem Statement

Search runs on the vault index (`src-tauri/src/index/`, FTS5 table `notes_fts`, spec [`SPECs/search-spec.md`](../../SPECs/search-spec.md), ADR [2026-11-15](2026-11-15-fts5-note-content-search-design.md)). One parser (`index/search_query.rs`) serves the search dialog, the palette, `writer search`, `writer search:context` and the agent's search tool.

On 2026-12-21 an agent in a real chat called the tool with `tag:aws-cost OR "hidden cost" OR "waste" OR "unattached" OR "idle"` inside a folder and got an empty answer with no message. The language at that date:

- `OR` joins text terms only. `AND`, `NOT`, `(` and `)` are read as plain text.
- Filters (`tag:`, `path:`, `folder:`, `file:`, `kind:`, `ext:`) are always ANDed with the whole query, so `tag:x OR "phrase"` silently means `tag:x AND "phrase"`.
- A front matter property cannot be searched at all.
- Zero hits print nothing, which an agent reads as a failure or as "no such tool output".

The maintainer asked for three things: boolean queries that work (`AND`, `OR`, parentheses; "we do use SQLite after all"), search by properties in **the same language as Bases**, and documentation of the `query` argument and every other argument that is clear to an agent in the tool schema and the CLI help.

Writer already has a complete property language: the Bases engine (`src-tauri/src/bases/`, Tauri-free, no dependency on the `bases` feature switch) with its lexer, parser, interpreter, function registry and an index-backed row source with SQL pushdown (`index/bases_source.rs`).

## Decision Drivers

- One source of truth per piece of knowledge (`.agents/skills/engineering-philosophy/SKILL.md`, DRY > SOLID > KISS): one text parser, one compile step, one owner of property comparison.
- User text never becomes FTS5 syntax or SQL (ADR 2026-11-15): every term is quoted and bound, filters are bound conditions.
- Queries written before this decision keep their results, ranking and snippets.
- An agent can write a correct query from the tool schema alone, and can tell "no match" from "bad query".
- No new dependency.

## Considered Options

For the text query:

- T1. Parse to one tree and compile it to SQL: a subtree of text terms becomes one FTS5 `MATCH` expression, a subtree that mixes text and shorthand filters combines row sets in SQL.
- T2. Pass a sanitised boolean expression to FTS5 and keep filters ANDed with the whole query.
- T3. Evaluate the tree in Rust over one row set per term.
- T4. A separate search engine with its own index.

For properties:

- P1. A separate filter argument whose value is a Bases expression, evaluated by the Bases engine and ANDed with the text query.
- P2. One language: the query is a Bases expression and full-text matching is a new Bases function (`search("…")`); plain words are shorthand.
- P3. A Bases expression as one term inside the text query (`{status == "open"} OR "hidden cost"`).
- P4. Obsidian's `[property:value]` term with exact matching, written into the search parser.

## Decision Outcome

Chosen options: **T1** and **P1** (P1 chosen by the maintainer on 2026-12-21 over P2 and P3; the surface is designed first for agents, the tool and the CLI).

1. **The text language** (`index/search_query.rs`), one grammar for every caller:
   - Terms: `word`, `"a phrase"`, `word*` and `"a phrase"*` (prefix on the last token).
   - Operators, uppercase only: `AND` (also implicit between adjacent terms), `OR`, `NOT`, and `-term` as before. Lowercase `and`, `or`, `not` are words. An operator inside quotes is data.
   - Parentheses group, nested, up to a depth limit.
   - Precedence: `NOT`, then `AND`, then `OR`. Parentheses override.
   - Shorthand filters are terms like any other: `tag:x`, `path:x` / `folder:x`, `file:x`, `kind:x`, `ext:x`. They can stand inside `OR`, `NOT` and groups. Filter kinds live in one registry (name, how the value is read, its bound SQL condition, its one-line documentation); the parser, the compiler and the documentation read that registry.
   - Limits: 2,000 characters, 64 terms, the nesting depth. Malformed input (unbalanced parentheses, an operator with no operand, an empty group) follows one written rule in the spec: an `Invalid` error whose message says how to fix the query, except in the palette's as-you-type mode, where an incomplete query is not an error.
2. **The evaluation**: parse to one tree, then compile once.
   - A subtree of text terms only is emitted as one `MATCH` expression with explicit parentheses and operators (FTS5 treats `NOT` as binary and rejects a query of exclusions only; the compiler owns those rules).
   - A subtree that mixes text and filters is compiled to SQL set operations over file ids.
   - The flat queries of before are a special case of the tree. There is no second query path.
3. **Ranking and snippets**: unchanged for text matches. A file matched only through a filter branch of an `OR` (no text hit) comes after the text matches, in the order filter-only queries already use (opened first, then newest modified), with no snippet.
4. **Properties: the `where` argument**, on `search` and `search:context`, in the CLI and the agent tool.
   - Its value is one Bases filter expression, the language of `.base` files: `status == "open" && file.hasTag("aws-cost")`, `note["due date"] < now()`, the functions of `bases/functions.rs`.
   - It is parsed and evaluated by the Bases engine through the index-backed row source. Equality, types, dates, links and `file.*` fields are whatever Bases does; search restates none of it. `created_at` and `updated_at` are properties like any other.
   - The result is the text query's hits ANDed with the filter. `where` alone lists every file the filter accepts, in the filter-only order, with no snippets.
   - Text and properties are only ever ANDed. ORing a property with a text term is out of scope.
   - It works with the `bases` feature switched off: the engine is core.
   - A syntax error returns the engine's message with its position; an evaluation error is an `Invalid` error naming the cause. Neither is an empty result.
5. **Zero hits** print `No matches` in the CLI's text format and the agent tool, with the filters, the path and the `where` expression that were in force named briefly. The JSON format stays a valid empty result.
6. **Documentation is part of the decision.** The description of `query`, of `where` and of every other argument (`path`, `limit`, the format, the case option, the score flag, the regex mode) comes from the command registry (`cli/registry.rs`), which feeds the CLI help, the agent tool's schema and the command reference of the `writer-cli` skill. Each says what the argument does, its default and how it combines with the query. `query` carries the grammar in a few lines and examples; `where` carries four examples (equality, a tag, a date comparison, a list) and names the commands that list the vault's property names with their types and the Bases functions. The function table is served from `function_infos()`, never copied.
7. **Design rules in the spec.** `SPECs/search-spec.md` gains a "Design rules" section that states the engineering philosophy for search, each rule with the test that fails when it is broken:
   - DRY: one parser and one tree for every caller; one compile step; one filter registry; one text per argument for help, schema and skill; the Bases engine is the only owner of the property language; shared vectors in `shared/` for any Rust and TypeScript twin.
   - SOLID: parsing knows no SQL; the compiler sees user text only as bound parameters; ranking and snippets are separate from matching; a filter's SQL lives in its registry entry; `index/` stays Tauri-free.
   - KISS, after the two above: the simplest evaluation that satisfies them. It never justifies a second path (a special case for flat queries, a hand-written copy of the documentation).

### Consequences

- Good, because the query that failed means what it reads, and so does any combination of text, tags, paths and kinds.
- Good, because properties are searched with a language the vault's users and agents already have, with one implementation of typed comparison.
- Good, because an agent can tell an empty result from a bad query, and learns the syntax from the tool schema.
- Bad, because there are two languages in one command: a text language in `query` and an expression language in `where`. The documentation has to make the split obvious.
- Bad, because text and properties cannot be ORed. The revisit trigger is a real need for it; P2 is the path then.
- Bad, because a mixed `OR` of text and filters costs more than one `MATCH`: several row sets are combined in SQL.
- Neutral: the search dialog gets the operators and no filter editor in this decision.

## Implementation Plan

- **Affected paths**: `apps/desktop/src-tauri/src/index/search_query.rs` (grammar, tree, filter registry), `index/search.rs` (compile, ranking, the `where` intersection), `index/bases_source.rs` and `bases/query.rs` (called, behaviour unchanged; a new public function is allowed), `index/search_tests.rs`, `cli/cmd_query.rs`, `cli/registry.rs` (argument descriptions), `cli/mcp.rs` (schema), `src-tauri/skills/writer-search/`, `src-tauri/skills/writer-cli/references/commands.md` (generated), `managed_skills/bundle.rs` (`BUNDLE_VERSION` and fingerprint), `commands/index.rs` (`index_search`), `apps/desktop/src/lib/content-search.ts` and the palette's content search if the as-you-type rule changes, `SPECs/search-spec.md`.
- **Pattern**: registry over per-case branches (`docs/consolidation.md`); bound parameters only; the Bases engine is called, never copied; decisions made alone during the build are added to More Information as dated notes.
- **Not to do**: no `[property:value]` term; no second evaluator of properties; no change of behaviour inside `bases/`; no index schema change for this decision; no new dependency.
- **Tests**: the maintainer's query on a fixture vault; each operator, precedence and nesting; filters inside `OR` and `NOT`; the existing flat-query tests unchanged, as the regression net; malformed input per the written rule; the arbitrary-input fuzz extended to operator-heavy strings (never an SQL or FTS error); `where` alone, with text, with each property type (string, number, boolean, date, list, link), with `created_at` and `updated_at`, with the `bases` feature off, with a syntax error and an evaluation error; the zero-hit text; goldens for the CLI help and the tool schema that carry the operators and every argument's description; a contract test that the filter registry, the parser and the documentation list the same filters.

### Verification

- [ ] `writer search` with `tag:aws-cost OR "hidden cost" OR waste` returns the notes that have the tag or contain a phrase.
- [ ] `(a OR b) c`, `a OR b c`, `NOT a b` and nested groups return the sets precedence predicts, each pinned by a test.
- [ ] Every search test that existed before this change passes without an edit to its expectations.
- [ ] 1,500 random strings, operator-heavy ones included, never produce an SQL or FTS5 error.
- [ ] `where='status == "open"'` alone lists the matching notes; with a `query` it narrows the text hits; a syntax error names the position.
- [ ] `where` works with `features.bases.enabled` off.
- [ ] Zero hits print `No matches` in text format and for the agent tool; JSON is a valid empty result.
- [ ] The agent tool's schema and `writer help search` both show the grammar of `query`, the `where` examples and a description for every argument, from one source.
- [ ] The perf smoke test's query latency does not regress for flat queries; the cost of a mixed `OR` and of a `where` filter is recorded in the spec.
- [ ] `SPECs/search-spec.md` has the "Design rules" section, each rule naming its test.

## Pros and Cons of the Options

### T1. One tree compiled to SQL (chosen)

- Good, because filters can stand anywhere in the expression and old queries are a special case.
- Bad, because the compiler has to own FTS5's operator quirks.

### T2. Boolean expression to FTS5 only

- Good, because it is the smallest change.
- Bad, because FTS5 cannot hold a tag or path condition, so `tag:x OR "phrase"`, the query that failed, still cannot work.

### T3. Evaluate in Rust over per-term row sets

- Good, because every combination is possible.
- Bad, because it is a second query engine beside SQLite and loads whole row sets into memory.

### T4. A separate search engine

- Bad, because it is a new dependency and a second index to keep in step with the vault index.

### P1. A `where` argument in the Bases language (chosen)

- Good, because the property language has one owner, already built and tested, and each language stays in its own argument.
- Bad, because text and properties can only be ANDed.

### P2. One language with a text function

- Good, because everything mixes with `OR`, and Bases views could filter on note text.
- Bad, because it adds a function to the Bases engine backed by the FTS index, and the palette must tell plain words from an expression.

### P3. A Bases expression inline in the text query

- Good, because it mixes with `OR` without a new argument.
- Bad, because one syntax nested in another is hard to document and to type.

### P4. `[property:value]` in the search parser

- Good, because Obsidian users know it.
- Bad, because it restates property comparison outside the Bases engine and covers equality only.

## More Information

- Spec: [`SPECs/search-spec.md`](../../SPECs/search-spec.md) ("Query language", "Design rules"). Related: [FTS5 search design](2026-11-15-fts5-note-content-search-design.md), which this decision extends and does not supersede; [file kinds in search](2026-11-18-let-features-contribute-file-kinds-and-text-extractors-to-search.md); the Bases engine's own rules in `src-tauri/src/bases/README.md`.
- Not decided here: moving search into a built-in feature with its own switch; a filter editor in the search dialog; saved searches.
- Decided by the lead, for the maintainer's review: precedence `NOT` > `AND` > `OR` with uppercase operators only; a file matched only through a filter branch ranks after text matches with no snippet.
- 2026-12-21: accepted by the maintainer as written.

## Amended 2026-12-21 (as built; decided in auto mode, review)

The functions a `where` expression can call are listed by a new read-only command, `writer functions [name=]`, from the
Bases engine's own `function_infos()`; property names are listed by the existing `writer properties types`. No
`[property:value]` shorthand was built. Query latency and the cost of `where` are not measured yet.
