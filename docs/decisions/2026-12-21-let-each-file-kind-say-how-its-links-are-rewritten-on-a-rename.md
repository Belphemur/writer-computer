---
status: accepted
date: 2026-12-21
decision-makers: Writer maintainers
---

# Let each file kind say how its links are rewritten on a rename

## Context and Problem Statement

Renaming or moving a vault file goes through one function, `relocate::move_path` (ADR [2026-12-01](2026-12-01-one-rename-for-every-rename-through-relocate-links-rewritten-in-every-note-chats-included.md), spec [`SPECs/filename-links-and-rename-spec.md`](../../SPECs/filename-links-and-rename-spec.md)), which rewrites every link to the moved file. Which files it rewrites links **in** is a branch in `relocate/mod.rs`: Markdown notes go to `rewrite_text_many`, `.base` files to `rewrite_base_text`, and every other file is skipped.

So a plain `Drawing.excalidraw` (JSON) whose element links to `[[Note]]` is left pointing at the old name when `Note.md` is renamed. The index knows the link (the `drawing` file kind reports it through `Extracted::links`, so it is a backlink), but nothing rewrites it. The spec lists it under "Known limits". A `Drawing.excalidraw.md` is rewritten as Markdown text: its `## Element Links` lines change, while the same link inside the encoded `## Drawing` block is not looked at.

Found on 2026-12-21 while designing charts, a new file type whose file holds a link to its data. The maintainer asked to close the gap now.

File kinds already have one registry (`index/kinds.rs` `FileKind`, core kinds plus `Feature::file_kinds()`), which says per kind how its text and its links are **read**. Nothing there says how its links are **written**.

## Decision Drivers

- A rename never leaves a stale link in a file Writer knows how to read links from.
- Registry over per-case branches (`docs/consolidation.md`, the engineering philosophy): the next file kind with links is one entry, not an edit to `relocate/`.
- `relocate/` stays Tauri-free and names no feature; a feature never needs `relocate/` to know its format.
- The guarantees of a rename do not weaken: plan writes nothing, apply is all-or-nothing, a stale index can miss a file and never cause a wrong edit, edits are byte-minimal.
- A feature's kill switch must not turn a rename into data damage.

## Considered Options

- A. A rewrite entry on the file kind: `FileKind` gains how links in a file of that kind are rewritten and how its referrers are found; `relocate/` asks the registry and holds no per-kind branch.
- B. One more branch in `relocate/mod.rs` for `.excalidraw`, and another for each later kind.
- C. Rewrite links in any text file with the Markdown rewriter.
- D. Keep links out of non-Markdown files: store an id in the file and resolve it through the index.

## Decision Outcome

Chosen option: **A**.

1. **The registry entry.** `FileKind` gains `links: Option<LinkRewrite>`: a function from the file's text, its path before and after the move, the moves, and the resolvers of the vault before and after, to the new text with the count of links changed and skipped (the shape `rewrite_text_many` and `rewrite_base_text` already return), plus how the kind's referrers are found (`Referrers::Backlinks` when the index holds the kind's links, `Referrers::NameScan` when it does not: the cheap "the text holds a moved name" test bases use today).
2. **`relocate/` asks the registry.** For each candidate it takes the kind of the path (`kinds::kind_of_path`), and the kind's `links` entry, or skips the file. The `is_note` / `is_base` branch and `is_base` leave `relocate/mod.rs`. The note kind's entry is `rewrite_text_many`; the base kind's is `rewrite_base_text` with `NameScan`. Their behaviour does not change: the existing tests pass without an edit to their expectations.
3. **Drawings.** The `drawing` kind's entry is written by the Excalidraw feature beside its codec (`features/excalidraw/rust/`):
   - a plain `.excalidraw`: the `link` of each element is rewritten inside the JSON, every other byte kept;
   - a `.excalidraw.md`: the link is rewritten in every place the file holds it (the `## Element Links` lines and the element inside the `## Drawing` block, `json` or `compressed-json`), through the feature's codec, so the two never disagree; front matter, the banner and unknown sections stay byte for byte, and Markdown links elsewhere in the file are rewritten as in any note;
   - an element whose link changed moves on (its `version`), so a drawing open in a tab takes the new link through the existing reload and does not write the old one back.
4. **The kill switch.** A kind's `links` entry is used whether its feature is on or off: it is static data compiled in, like the kind's suffixes. With the feature off the index holds no links for the kind, so its referrers are found by name scan. A rename with a feature off rewrites the same files as with it on.
5. **Guarantees unchanged.** Candidates are re-read and every link re-resolved before and after the move; a file that cannot be read or parsed is reported (`unreadable`) and never rewritten in part; staging, the stale-referrer check, the atomic commit and the rollback apply to every kind alike.
6. **A link form is the kind's own.** What counts as a link in a kind is what its extractor reports. A test holds the two together for every kind that has both: each link the extractor reports for a fixture is rewritten by the kind's entry, and the rewritten file's extracted links are the new targets.

### Consequences

- Good, because renaming a note or an image fixes the links in drawings, and any later file kind (charts) gets rename safety by one registry entry.
- Good, because `relocate/` no longer names file formats.
- Bad, because a `.excalidraw.md` is rewritten through the codec, so a `compressed-json` block is re-encoded: more bytes change than for a note.
- Bad, because with a feature off the name scan reads more files than a backlink lookup would.
- Neutral: `.canvas` and other files Writer has no link reader for stay outside this decision; they stay in the spec's limits.

## Implementation Plan

- **Affected paths**: `apps/desktop/src-tauri/src/index/kinds.rs` (`FileKind.links`, `LinkRewrite`, `Referrers`, the core kinds' entries), `src/relocate/mod.rs` (candidates and dispatch through the registry), `src/relocate/linkfix.rs` (the two existing rewriters behind the entry type, unchanged in behaviour), `features/bases/rust/` (the base kind's entry), `features/excalidraw/rust/` (the drawing entry beside `extract.rs` and `excalidraw_md.rs`), `features/contract_tests.rs` if the manifest lists kinds' capabilities, `src/relocate/tests.rs`, `cli/tests.rs`, `features/excalidraw/rust/tests/`, `SPECs/link-rewrite-by-file-kind-spec.md`, `SPECs/filename-links-and-rename-spec.md` ("Known limits", the referrers paragraph), `SPECs/excalidraw-spec.md` ("Links in the index").
- **Pattern**: the file-kind registry (ADR 2026-11-18); `relocate/` and `index/` stay Tauri-free and name no feature (a boundary test says so); byte-minimal edits; one write path (`relocate::apply`).
- **Not to do**: no new branch on a file extension in `relocate/`; no second parser of drawings outside the feature's codec; no change to how links resolve; no rewrite of a file the kind's reader could not parse.
- **Tests**: a renamed note updates the link in a plain `.excalidraw` and in a `.excalidraw.md` with each encoding, with the rest of the file byte for byte; alias and heading forms (`[[Note|a]]`, `[[Note#H]]`); a moved image embedded in a drawing; a folder move; the drawing itself moved (its relative links follow it); a URL link untouched; an unparsable drawing reported and left alone; dry run counts; the feature switched off gives the same edits; the open-tab reload takes the new link; rollback when staging fails on a drawing; the extractor and rewriter contract for every kind; a boundary test that `relocate/` holds no file suffix; every existing `relocate` and CLI move test unchanged.

### Verification

- [ ] `writer move` of a note rewrites `[[Note]]` in a plain `.excalidraw` and reports it in the plan and in `format=json`.
- [ ] The same for `.excalidraw.md`, in `json` and `compressed-json`, with the `## Element Links` line and the element agreeing afterwards.
- [ ] With `features.excalidraw.enabled` off and with `features.bases.enabled` off, a rename produces the same edits as with them on.
- [ ] No file suffix or kind id appears in `relocate/` outside tests (boundary test).
- [ ] Every `relocate` and `cli` move test that existed before passes without an edit to its expectations.
- [ ] A drawing open in a tab shows the new link after the rename and saves it.
- [ ] `SPECs/link-rewrite-by-file-kind-spec.md` exists and the "Known limits" of the rename spec no longer lists drawings.

## Pros and Cons of the Options

### A. A rewrite entry on the file kind (chosen)

- Good, because reading and writing a kind's links sit in one registry, owned by the kind.
- Bad, because the core kinds' rewriters are reached through one more indirection.

### B. One more branch per kind in `relocate/`

- Good, because it is the smallest change today.
- Bad, because `relocate/` would name every format, and each new kind edits core.

### C. The Markdown rewriter on any text

- Bad, because a link inside JSON needs JSON escaping and an encoded block is not text; it would corrupt files.

### D. Ids resolved through the index

- Bad, because the files would no longer be readable by Obsidian's Excalidraw plugin, and Writer's rule is that links resolve by file name.

## More Information

- Spec: [`SPECs/link-rewrite-by-file-kind-spec.md`](../../SPECs/link-rewrite-by-file-kind-spec.md). Related: [one rename for every rename](2026-12-01-one-rename-for-every-rename-through-relocate-links-rewritten-in-every-note-chats-included.md), [file kinds contributed by features](2026-11-18-let-features-contribute-file-kinds-and-text-extractors-to-search.md), [Excalidraw](2026-11-18-draw-natively-with-a-built-in-excalidraw-feature-compatible-with-obsidian-drawings.md).
- Accepted on the maintainer's instruction of 2026-12-21 ("Close the gap today").

## Amended 2026-12-21 (as built; decided in auto mode, review)

- The lookup is `kinds::link_kind_of` (the decision text says `kind_of_path`); the shared types live in the leaf module
  `index/link_rewrite.rs`.
- "An open drawing never saves the old link back" holds for a drawing with no unsaved edit on the rewritten element. With
  one, the open copy can win the merge and save the old link: a rename flushes no open buffer and has no seam to re-apply
  its rewrite, and building one is left out (limit in `SPECs/link-rewrite-by-file-kind-spec.md`).
- An `.excalidraw.md` with no `## Drawing` block is rewritten as a note; one with a damaged block is left alone and counted
  as unreadable in the result the app gets.
- A `.markdown` file stays a note to a rename without being listed or indexed.
