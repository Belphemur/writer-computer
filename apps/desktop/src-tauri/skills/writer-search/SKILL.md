---
name: writer-search
description: "Search the text of a vault with the `writer` CLI (full-text, ranked, with tag/path/file/kind/ext filters): notes, PDFs, code files and drawings. Use when the user asks to find notes, mentions, phrases, lines or a PDF's contents in the vault, or when you must locate where something is written before reading or editing it. Also use to decide between full-text search and the cheaper property, tag, link and file queries."
---

# Searching a vault with Writer

Two commands query the vault's full-text index (SQLite FTS5). Both are read-only. See the `writer-cli` skill for the general grammar, vault selection and exit codes.

```
writer search query=<query> [path=<folder>] [limit=<n>] [format=text|json] [archived] [total] [case] [score]
writer search:context query=<query> [path=<folder>] [limit=<n>] [format=text|json] [archived] [case] [score]
```

- `search` lists matching **files**, best match first (one path per line, or a JSON array of paths with `format=json`; with `score`, each path is prefixed `1.00 text `, and in the agent pane, where `score` is on, JSON items are objects `{path, score, match}`). `total` prints only the number of matching files. `limit=` caps files.
- `search:context` lists matching **lines** as `path:line: text`, best file first. JSON is an array of `{path, line, text}`. `limit=` caps lines, so it is the one to use before editing: the line numbers let you read just the right region. A PDF hit has a page instead of a line (`path:p3: text`, JSON `{path, page, text}`), and a drawing's text has neither (`path: text`).
- `path=<folder>` restricts to a folder (a vault-relative folder, not a pattern). The in-query `path:` filter below is different: it matches anywhere in the path.
- What is searched is the vault's listed files by **kind**: `note` (Markdown), `pdf` (the text of the pages, plus the document title), `code` (the text files the code-files setting lists), `drawing` (the text of an Excalidraw drawing's elements). `image` and `base` files are found by name only, and a PDF that is encrypted or damaged is found by name only. Hidden folders, `.obsidian`, secret-looking names (`.env`, `secrets.yaml`) and other attachments are not searched. Files in the **archive folder** (archived agent projects, `Archive/Projects` unless the user changed it) are left out too, as they are from `writer files` and `folders`: add the `archived` flag when the user asks about archived or old projects, or a search that should find something finds nothing. Links and backlinks still reach archived notes.

`score` adds how confident the result is (below). Without it the output is only paths, or `path:line: text`. In Writer's agent pane, when it offers them as tools, these are the `writer` server's tools `search` and `search_context` (your tool list shows their full names; without them, run `writer search` in the shell) (`query`, `path`, `limit`, `format` as strings, `total`, `case`, `score` and `archived` as booleans); there `score` is on unless you pass `false`. Pass the query as plain text: the quoting section below is only for the shell, so a lone phrase is `"exact phrase"` with its own quotes and nothing extra.

## Query syntax

Terms are separated by spaces and ANDed. Matching is by whole word, case-insensitive, and folds accents (`resume` finds `Résumé`). Operators are **uppercase only**: `or`, `and` and `not` are ordinary words.

| Write                     | Meaning                                                                                                                                                     |
| ------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `word`                    | notes containing the word                                                                                                                                   |
| `"two words"`             | the exact phrase                                                                                                                                            |
| `plan*`                   | prefix: `plan`, `planning`, `plans` (there is no stemming)                                                                                                  |
| `a b`, `a AND b`          | both (`AND` is implicit between adjacent terms)                                                                                                             |
| `a OR b`                  | either                                                                                                                                                      |
| `NOT a`, `-a`, `-"a b"`   | exclude files containing it                                                                                                                                 |
| `( )`                     | group, nested up to 8 deep: `(a OR b) c`                                                                                                                    |
| `tag:project`, `tag:#a/b` | notes with that tag; nested tags match their ancestors                                                                                                      |
| `path:Projects/2025`      | path contains the text (`folder:` is a synonym; quote it if it has spaces: `path:"my dir"`)                                                                 |
| `file:recipe`             | file name contains the text                                                                                                                                 |
| `kind:pdf`                | that file kind: `note`, `pdf`, `code`, `drawing`, `image`, `base`; repeated `kind:` (and `ext:`) are alternatives; an unknown kind is an error listing them |
| `ext:py`                  | that file extension, without the dot                                                                                                                        |
| `/regex/`                 | the whole query is a regular expression scan (see below)                                                                                                    |

Precedence is `NOT` > `AND` > `OR`, and parentheses override it: `a OR b c` is `a OR (b AND c)`. **Filters are terms like any other**, so they work inside `OR`, `NOT` and groups: `tag:aws-cost OR "hidden cost" OR waste` finds notes with the tag **or** either text; `(tag:a OR tag:b) -kind:pdf`; `waste NOT path:Archive`. The `path=` parameter is different: it limits the whole query to a folder.

Rules and limits:

- Mistakes are explicit errors (exit 1) that say what to fix: an unclosed `(`, an empty `()`, an operator with a missing side (`a OR`, `NOT`), an unknown `kind:`. To search for a literal parenthesis or operator word, quote it (`"(draft"`, `"OR"`). A `(` inside a word (`f(x)`) is plain text.
- A query of filters alone (`tag:x`, `kind:pdf`, `path:x`, `(tag:a OR tag:b)`) lists every matching file, opened first then newest modified, with no lines (`search:context` says so: add a word). A query with only exclusions (`-draft`, `NOT path:Archive`) or nothing matches nothing: add a word or a filter. Punctuation-only terms are dropped.
- A file found only through a filter branch of an `OR` (`tag:x OR word`, the file has the tag but not the word) is listed after the files that contain the text, newest first, with score 0 and no line.
- No `line:`/`section:` operators. Words like `NEAR` or `:` inside text are plain data.
- At most 2000 characters, 64 terms and filters, 8 levels of parentheses; beyond that it is an error (exit 1).
- Title matches rank highest, then headings, tags, property values and body text.
- `case` makes spelling exact (and accents significant). It examines at most the 5000 best matches, and a file found only through a filter branch has no line to check, so it is left out.
- `/regex/` (the query starts and ends with `/`) scans note text and file names line by line in path order, case-insensitive unless `case` is given. It has no lookaround and does not combine with `where`. It covers Markdown notes only; use it only when words and prefixes cannot express the pattern.
- No hits prints `No matches` (with the folder and filters it had), never nothing; `format=json` prints `[]`.

## Filtering on properties: `where`

`where=<expression>` is a filter on **properties** in the Bases language, the same expressions a `.base` file's filters use, evaluated by the same engine (so equality, types, dates, links and `file.*` fields behave as they do in a base), and it works whether or not the Bases feature is on. It is ANDed with `query`; with no `query` it lists every file the expression accepts, with no lines. Text and properties are only ever ANDed: there is no `OR` between a word and a property.

```
writer search 'where=status == "open"'
writer search 'query=budget' 'where=file.hasTag("aws-cost") && created_at > date("2026-01-01")'
writer search:context 'query=invoice' 'where=note["due date"] < today()' path=Finance
writer search 'where=aliases.contains("Plan")'
```

- Property names in use, with their types: `writer properties types`. The functions and their signatures: `writer functions` (`name=<function>` narrows). The language itself: the `writer-bases` skill when it is installed.
- A PDF, drawing or code file has no properties (its comparisons are false; `file.*` fields still work). A property the vault does not have is null.
- A syntax or evaluation error is reported with the expression and its position (exit 1), never an empty result. Quote the whole `where=...` argument for the shell, because the expression has spaces and quotes.

## Quoting for the shell and the CLI parser

The shell removes your outer quotes, then Writer strips **one more pair** of quotes if the value both starts and ends with the same quote character. So a query that begins and ends with a double quote (a lone phrase, or `"a" OR "b"`) would lose its quotes. Wrap the whole query in one extra pair of double quotes:

```
writer search 'query=""exact phrase""'                 # one phrase
writer search 'query=""red fox" OR "blue fox""'        # starts and ends with a phrase
writer search 'query=tag:project "exact phrase"'       # starts with a letter: no extra quotes needed
writer search:context 'query=-draft meeting*' path=Projects limit=20
writer search 'query=quarterly budget kind:pdf'        # only PDFs
writer search:context 'query=parse_config kind:code'   # only code files
```

When in doubt, run `writer search:context` and check that the hits contain the phrase.

## Choosing the right query

Use the cheaper, exact commands when the question is structured:

- Notes with a tag: `writer tag name=project verbose`, or `tag:project` inside a search to combine with words.
- A frontmatter value of one note: `writer property:read file=Recipe name=status`; the property names in use: `writer properties counts`.
- A property value of every note at once: `where=` above (`status == "open"`), or `writer properties types` for the names.
- Files by name or folder: `writer files folder=Projects`, or `file:name` in a search.
- Who links to a note: `writer graph:backlinks file=Recipe format=json`; unlinked mentions are a search for the file name. A note's name is its file name: `[[Recipe]]` links to `Recipe.md`, never to a note that merely has `title: Recipe` or a `# Recipe` heading (those are searchable text, ranked below file-name matches).
- Open tasks: `writer tasks todo verbose`.
- Filtered tables over many properties: a base view, see the `writer-bases` skill.

Use search for words, phrases and anything in the body.

## Reading the score

With `score`, `search` puts `score match ` before each path (`0.92 text notes/a.md`; JSON: `[{path, score, match}]`), and `search:context` before each line (`0.92 text notes/a.md:6: ...`; JSON adds `score` and `match` to each line object, the file's value). `total` ignores it.

- `score` is 0.00 to 1.00 **relative to the best match of this query**: the top hit is always 1.00, a hit at 0.40 is well below it. It is not a probability and says nothing across queries: a 1.00 can still be the wrong note when the query is vague.
- `match` is `text` (a full-text hit: the confident kind), `filter` (a query of filters alone: a list, no ranking) or `regex` (a scan, no ranking). Without a ranking the score is `-` (`null` in JSON). Treat any result without a score as unranked and read it to verify.
- Trust a clear gap (one hit at 1.00 and the next far lower); when several hits sit close to 1.00 or all are low, narrow the query or read the top few before acting.

## Reading results

- Paths are vault-relative with forward slashes; pass them back as `path=`.
- Lines come from the file as it is on disk now. If a note changed after the index was updated, stderr carries `writer: <path> changed while searching; lines are current` and that hit may no longer contain the match: re-run the search or read the file.
- Many hits: add `limit=`, narrow with `path=`, `tag:` or `-exclusions`, or use `total` first to see the size.

## Index state and errors

The CLI refreshes the vault index before it answers, so results reflect the files on disk. The first run in a large vault, or after many changes, can take a moment.

- `writer: the vault index is busy (the Writer app may be scanning this vault); try again in a moment` (exit 1): another process holds the index. Wait a few seconds and retry; do not retry in a tight loop.
- Writer's own in-app search reports `the vault index is still being built; try again when it is ready` while the first scan runs. The CLI does not return that message, but the cause is the same: wait and retry.
- A usage error (exit 2) means a bad parameter or an empty `query=`. `limit=` must be a number.
- If a search surprisingly finds nothing, check the vault (`writer vault`), that you are not searching with `case` or a too-narrow `path=`, and that the word is a whole word (use `word*`).
