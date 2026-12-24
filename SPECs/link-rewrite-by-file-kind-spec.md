# Link rewriting by file kind

Decision: [ADR 2026-12-21, let each file kind say how its links are rewritten on a rename](../docs/decisions/2026-12-21-let-each-file-kind-say-how-its-links-are-rewritten-on-a-rename.md). The rename itself: [`filename-links-and-rename-spec.md`](filename-links-and-rename-spec.md) (`relocate::move_path`, the one function that renames or moves a vault file). File kinds: [`search-spec.md`](search-spec.md) "File kinds".

Status: built 2026-12-21 (Rust, plus the TypeScript tests that pin the open-tab reload). Not verified in a real window: see "Not verified".

## The rule

When a file is renamed or moved, every link to it is rewritten in every file whose **kind** says how. A kind says so in the one file-kind registry (`index/kinds.rs`), next to how its links are read. `relocate/` names no file format.

## What changes for a user

- Renaming or moving a note, an image or any other file updates the links to it inside drawings: plain `.excalidraw` files and `.excalidraw.md` files alike.
- `writer move` lists those files in its plan (`dry-run`) and in `format=json` (`edits[{path, links}]`) like any other referrer.
- Nothing changes for notes and `.base` files.

## The registry entry

`FileKind.links: Option<LinkRewrite>`:

| Part        | Meaning                                                                                                                                                                                                                                                                                                 |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `rewrite`   | A function of a `LinkSource` (the file's text, its path before and after the move, the moved paths, the vault's path index before and after). It returns the new text, the number of links changed and the number skipped, or `Unparsable` (the file is reported and left as it is). It writes nothing. |
| `referrers` | How files of the kind that may link to a moved file are found: `Backlinks` (the index holds the kind's links) or `NameScan` (the file's text holds the name of something that moves, compared the way links resolve; then the kind's rewrite decides).                                                  |

A kind with no entry is never rewritten. The kind of a file is found by its name alone, the longest suffix across the whole registry whatever the gates say (`kinds::link_kind_of`): an entry is compiled-in data, so the lookup does not depend on a feature being on. A chat note is a `.md` file there, so a note.

| Kind               | Entry                                               | Referrers                                     |
| ------------------ | --------------------------------------------------- | --------------------------------------------- |
| `note` (and chats) | `linkfix::rewrite_text_many`, as before             | backlinks, plus the moved note itself         |
| `base`             | `linkfix::rewrite_base_text`, as before             | name scan                                     |
| `drawing`          | the Excalidraw feature's rewriter, beside its codec | backlinks; name scan while the feature is off |
| `chart`            | the Charts feature's rewriter of its `source`       | backlinks; name scan while the feature is off |
| every other kind   | none                                                |                                               |

## How `relocate` uses it

1. Candidates: the index's backlinks of each moved file, each moved file whose kind has an entry (its relative links follow it), and the files of the kinds whose referrers are found by name (`kinds::scans_by_name`) whose text holds a moved name (the cheap test before the parse, compared the way links resolve).
2. Each candidate is read again and passed to its kind's `rewrite`. Every link is resolved before and after the move, so a stale index row can miss a file and never cause a wrong edit.
3. A candidate that cannot be read, or that its kind cannot parse, is reported as `unreadable` and left exactly as it is.
4. The edits join the plan. Staging, the check that no referrer changed since planning, the atomic commit and the rollback are the same for every kind.

## Drawings

A drawing's links are the `link` of its elements (`[[Note]]`, `[[Note|alias]]`, `[[Note#Heading]]`, or a URL) and, in a `.excalidraw.md`, its embedded files (`## Embedded Files`, `id: [[target]]`).

- **Plain `.excalidraw`**: the element's `link` string is rewritten inside the JSON, with JSON escaping kept correct. Every other byte of the file stays.
- **`.excalidraw.md`**: the link is rewritten in every place the file holds it: the `## Element Links` line and the element inside the `## Drawing` block, in the `json` and `compressed-json` encodings, through the feature's codec, so the two always agree. Front matter, the banner and unknown sections stay byte for byte; CRLF is kept. Markdown links elsewhere in the file are rewritten as in a note.
- **Which links**: a wiki link that resolves to a moved file. The form is kept (alias, heading, a path-qualified link stays path-qualified; a bare link stays bare while it still resolves to the file, otherwise it becomes path-qualified), the same rules as in notes. A URL, and a wiki link to a file that does not move, are not touched.
- **How**: the data is patched as JSON text, never parsed and written again: the string literal of each changed `link` (and the `text` / `originalText` of a text element, so the data agrees with its `## Text Elements` line) with correct JSON escaping, and the element's `version`. A `compressed-json` block is decompressed, patched and compressed again (`excalidraw_md::edit_data`, the codec's own locate/encode, so the front matter, banner, unknown sections, `## Embedded Files` and CRLF stay byte for byte; the Markdown parts are rewritten by the note rewriter, which leaves the data fence alone). Elements marked deleted are left as they are. A drawing note with no `## Drawing` block at all is rewritten as a note (nothing to disagree with); a damaged block or bad JSON is `Unparsable`, reported as unreadable (the plan's `unreadable`; `Moved.unreadable` and `RelocateResult.unreadable` carry the count to the app, logged as a warning, no dialog).
- **An open drawing**: an element whose link changed gets a higher `version`, so a tab or a full screen showing the drawing takes the new link through the live reload and never saves the old one back.
- **The drawing itself moves**: its own relative links follow it, like a note's.

## The kill switch

A kind's entry applies whether its feature is on or off. The registry (`index/kinds.rs`) already holds every compiled-in kind: only the lookups that list files read the gates, so the rewrite is reached by `link_kind_of`, which does not. With the feature off the index lists none of the kind's files (a plain `.excalidraw`, a `.base`), so it holds no links for it: `scans_by_name` is true for such a kind, and because the index cannot name its files either, `relocate` walks the vault with the index's own walker (`index::walk_builder_with`) under a policy with no feature off, only when some kind with an entry is unlisted. A folder move adds those files to the moves too (`plan.moved`), so they are rewritten and travel at their new place. The name scan skips a file above its kind's read guard (`Extract::max_bytes`, the one the index applies), on or off. A `.excalidraw.md` is a plain note to the index while the feature is off, so its backlinks find it, and `link_kind_of` still gives it the drawing's entry. A rename with `features.excalidraw.enabled` or `features.bases.enabled` off produces the same edits as with it on (a test per combination). One consequence: a `.base` is now rewritten with the bases feature off too, as the decision says (it was left alone before).

## Design rules

Each rule has a test that fails when it is broken.

- **One registry for a kind's links** (DRY): how a kind's links are read (`extract`) and written (`links`) sit on the same `FileKind`. Contract test: for every kind with both, each link the extractor reports for the kind's fixture (links to `Old`, `[[Old]]` and `[[Old#H|a]]`, both or one for a kind with a single link such as a chart) is rewritten when its target moves, and the rewritten file's extracted links are the new targets.
- **No format in `relocate/`** (single responsibility): a boundary test fails on a file suffix or a kind id in `relocate/mod.rs`, the dispatcher, outside its tests (`linkfix.rs` is the note and base rewriters themselves: the Markdown syntax they read).
- **One write path**: only `relocate::apply` writes the edits. A kind's `rewrite` returns text.
- **Old behaviour is the regression net**: the `relocate` and CLI move tests that existed before pass without an edit to their expectations.

## Tests

Rust: `features/excalidraw/rust/tests/rename.rs` (a plain `.excalidraw` and a `.excalidraw.md` in `json`, CRLF and `compressed-json` after a note rename, byte for byte outside the links, the two places agreeing, alias and heading forms, a URL and a deleted element untouched, a moved embedded image, a folder move, the drawing itself moved, an unparsable drawing reported and left alone, the feature off), `features/excalidraw/rust/link_rewrite.rs` (the JSON scanner and patch, escaping), `relocate/tests.rs` (rollback when a drawing's commit fails, the same edits with `bases` and `excalidraw` off in each combination, the extractor and rewriter contract for every kind that has both, the boundary test: `relocate/mod.rs` holds no suffix or kind id), `cli/tests.rs` (`writer move` lists and rewrites a drawing: plan lines, `format=json`, dry run writes nothing). The `relocate` and `cli` move tests that existed before pass unedited. TypeScript: the open drawing takes the new link on reload and does not save the old one back (`features/excalidraw/tests/session.test.ts`, `reconcile.test.ts`).

## Limits

- `.canvas` files and other files Writer has no link reader for are not rewritten.
- A `compressed-json` drawing block is re-encoded when one of its links changes, so more bytes change than the link.
- A drawing with unsaved edits in a tab is rewritten on disk; the live reload merges it by element version.
- The index reports only an element's `link` as a link of a plain drawing, so a plain `.excalidraw` that links a note only in the text of a text element is not found as a referrer (it is rewritten when another link finds it). Making the extractor report text links is a change to backlinks and the graph, not done here.
- The count of a `.excalidraw.md` is the larger of the Markdown's and the data's, since the same link is in both; a text element counts once whichever of `text`, `originalText` and `rawText` held the link.
- **An open drawing with unsaved edits on the same element** can still save the old link back: the rename moves the element's `version` on by one, so a tab whose copy is at the same version or higher keeps its own link (local wins by version). A rename flushes no open buffer, of a note or a drawing, and the live reload has no list of what a rename rewrote to re-apply; fixing it is new plumbing (a rename result the open sessions can carry into their merge), not built. The rule "the reload never saves the old link back" holds for a drawing without unsaved edits on that element.
- With a feature off the vault is walked once per rename (only then) to find the kind's unindexed files; a cache would need watcher invalidation, so it is not done. The name scan also reads what the kind's own reader finds (a link inside a compressed block, or spelled with JSON escapes), not only the raw text.
- A wiki link written inside an external URL (`https://x/?q=[[Old]]`) is read as a link by the note scanner, in notes and in a drawing's Markdown lines alike, and is rewritten there and in the data: changing that is a change to the note scanner, not to the kind.
- Discovery differs by feature state: a link only in the text of a text element is found as a referrer with the feature off (name scan reads the whole text) and not with it on (the index reports element `link`s only).
- An element with no `version` (Excalidraw always writes one) is rewritten without a bump.
- With the excalidraw feature off, a `.excalidraw.md` whose only copy of a link is inside a `compressed-json` block (no `## Element Links` line) is not found by name.

## Not verified

Without a real window: a drawing open in a tab (or the full screen) taking the rewritten link through the live reload (the merge is pinned by `session.test.ts` and `reconcile.test.ts`, the tab itself is not driven); Obsidian's Excalidraw plugin opening a `.excalidraw.md` whose compressed block was re-encoded here (the encoder is the codec's own, pinned to lz-string vectors); the rename of a real, large vault with a feature off (the walk).
