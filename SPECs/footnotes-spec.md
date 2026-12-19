# Footnotes

Status: accepted, in progress. Design and rationale: ADR [2026-12-07 Render Obsidian footnotes in the editor from one shared footnote syntax module](../docs/decisions/2026-12-07-render-obsidian-footnotes-in-the-editor-from-one-shared-footnote-syntax-module.md). The ADR owns the syntax rules and the architecture. This spec owns the behaviour a user sees, the edge cases, and what is left to check in a real window.

## Problem

`[^1]` and `[^1]: text` are plain text in the editor and in rendered Markdown. Obsidian users write sources and asides as footnotes, often with wiki links inside them.

## Behaviour

| Situation                                              | What the user sees                                                                                                                                                           |
| ------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `Claim[^1].` with `[^1]: Smith 2020` defined           | `Claim¹.`. The definition line is collapsed. The end of the note shows **Footnotes**, with `1. Smith 2020 ↩`.                                                                |
| Same label used twice                                  | Both references show `¹`. The entry shows `↩ a ↩ b`, each returning to its own reference.                                                                                    |
| `[^note]`, `[^smith-2020]`                             | Numbered by first use like any label. The raw label shows only under the caret.                                                                                              |
| `^[An aside with [[Other note]]]`                      | A number at that spot. The entry renders the aside, and the wiki link is clickable.                                                                                          |
| Hover over `¹`                                         | A card with the rendered footnote text: links, bold, code and math.                                                                                                          |
| Click `¹`                                              | Scrolls to its entry in the end section.                                                                                                                                     |
| Click `↩`                                              | Scrolls back to that reference.                                                                                                                                              |
| Click an entry's text                                  | The caret moves into the definition, which expands for editing. Moving the caret away collapses it again.                                                                    |
| Caret, selection or a Find hit inside a definition     | Its raw lines show.                                                                                                                                                          |
| `[^x]` with no definition                              | Shown as `[^x]`, styled as broken (danger colour, no number). Lint MD066 flags it.                                                                                           |
| A definition no one references                         | Listed after the numbered entries, without a number, marked unused. Lint MD066 flags it.                                                                                     |
| Label defined twice                                    | The first definition wins; lint flags the second.                                                                                                                            |
| Definition with indented continuation lines            | One footnote of several paragraphs. All its lines collapse together.                                                                                                         |
| `[^1]` inside code, math or a link destination         | Not a footnote.                                                                                                                                                              |
| Insert footnote (palette, context menu, a user hotkey) | `[^n]` at the caret, with `n` the lowest free number, and `[^n]: ` at the end of the note, below existing definitions. The caret lands in the new definition. One undo step. |
| Plugin views, embeds, agent-pane Markdown              | Superscript links and a **Footnotes** section at the end, sanitised, with Obsidian's class names.                                                                            |
| Renaming a note linked from a footnote                 | The link inside the footnote is rewritten like any other link.                                                                                                               |

Beyond the table, as built:

- A reference, an inline footnote or a definition inside a footnote's own text is not followed: it takes no number and counts as no use. A definition used only inside another footnote's text is listed as unused.
- A reference in a Markdown table cell counts like any other (it numbers its footnote and is a use of it), but the editor draws no number there: the table is drawn by the tables feature, which shows the cell as written. Drawing the number inside cells is phase 2 (a service the tables feature reads). MD066 counts it too.
- A definition is collapsed with the blank lines up to the next definition, so a run of definitions leaves no gaps. A definition that shares its line with something else (a list bullet) is not a definition: footnotes are recognised at the left edge of a note or a quote.
- A line `[^x]: ...` interrupts a paragraph, like a list or a quote does. An unindented line right after a definition continues its paragraph (lazy continuation, as in a list item).
- The caret or a selection that touches a definition's lines, its end included, shows them. Arrow keys skip a collapsed definition; the caret at the very end of the note, after a collapsed last definition, shows it.
- A click on a reference, a back arrow or an entry's text acts like a link press (`SPECs/link-activation-spec.md`), with the same result for a plain, middle and Cmd/Ctrl click. A link, tag or wiki link inside an entry or the hover card behaves as it does in the note.
- A definition that lost to an earlier one with the same label (the duplicate) is listed after the unused ones, marked "duplicate", and collapses like any definition, so its text is visible in the section.
- While a long note is still being parsed, a reference whose definition is not found yet is styled as pending (muted), not broken, and the section lists no unused or duplicate definitions (they may be used or defined in the part not parsed). Insert footnote then reads the note's text instead of the tree, so it never reuses a label.
- A footnote label in a heading is left out of the heading's text in the outline and in anchors (`stripReferences`).
- Known cost: the model is rebuilt from the whole tree on every edit (as callouts are). An incremental rescan is not done.
- Insert footnote writes `[^n]` after the main selection (several ranges: the main one only). The definition goes one line below definitions that end the note, otherwise after a blank line. It is one transaction, so one undo.
- Rendered HTML (the `marked` extension, `lib/footnotes/marked-extension.ts`): references are superscript links (`fnref-N-k`) to an entry (`fn-N`), and one `<section class="footnotes">` at the end lists the numbered entries with their back arrows. The shared sanitiser admits only `section`, the classes `footnote-ref`, `footnotes`, `footnote-backref` and the `fn-…`/`fnref-…` ids. An unresolved reference stays as written. Unused and duplicate definitions follow the ordered entries, unnumbered, marked unused/duplicate.

UI text: the section title is "Footnotes", the palette command is "Insert footnote" (the Insert menu shows it as "Footnote"), a duplicate definition is marked "duplicate", and in rendered HTML an unused definition is marked "unused". No other new UI text.

## Edge cases

- A footnote's text that itself contains a reference renders that reference as plain `[^x]` text. Nested footnotes are not followed.
- An empty definition `[^1]:` renders as an empty entry. It is still a valid definition, so MD066 accepts it.
- A note with only unused definitions still gets the end section.
- Definitions inside callouts and blockquotes collapse with their `>` prefix lines. The callout decoration and the footnote collapse must not fight; a test covers it.
- Very long footnotes in the hover card scroll inside the card (max height), never the editor.
- A reference inside a heading renders as a number. The outline and section rail show the heading text without the label.

## Lint

MD066 (`footnote_validation`, rumdl 0.4.2) is registered and on by default (`features/lint/rules.json`, Settings > Lint). It flags a reference with no definition (once per label), a definition no one references and a duplicate definition (the second). Compared with the editor's syntax (ADR 2026-12-07), as pinned by `src-tauri/src/lint/tests.rs`:

| Case                                     | Editor                                  | MD066                                           |
| ---------------------------------------- | --------------------------------------- | ----------------------------------------------- |
| Label with whitespace (`[^two words]`)   | Not a footnote                          | A footnote: a reference and a definition match  |
| Inline footnote `^[text]`                | A footnote, numbered                    | Not seen: no reference, no definition           |
| Reference inside another footnote's text | Not followed, no use                    | A reference: the label counts as used           |
| `[^1]` inside math, or `[[^1]]`          | Not a footnote                          | A reference (code spans and blocks are skipped) |
| Definition indented by 4+ columns        | Continuation text of the footnote above | Neither a reference nor a definition            |
| Reference used many times, no definition | One broken reference per use            | One finding, on the first use                   |

These are left as they are: the rule is rumdl's, and a stricter or looser one would be a patch around it. Both agree on definitions in a blockquote, indented continuation lines, empty definitions, code, case-insensitive labels and first-wins duplicates.

## Tests

The list is in the ADR's Implementation Plan. Each row of the Behaviour table that is in phase 1 (the editor, authoring, lint and the index) maps to at least one test:

- `tests/footnotes-syntax.test.ts`: the grammar (`syntax.ts`) and the model (`model.ts`): label characters, reuse, case-insensitive match, first definition wins, nesting, back-link letters, the next free number.
- `tests/footnotes-editor.test.ts`: real editors: the Lezer nodes (continuation lines, quotes, no reference in code or math), numbers, collapse, the Footnotes section and its back arrows, broken and unused entries, reveal, Find reveals a hit in a definition, a definition inside a callout, jumps both ways (plain, middle and Cmd/Ctrl click), the hover card, text rendering without raw HTML, math, Insert footnote (placement, selection, one undo step).
- `tests/footnotes-commands.test.ts`: the palette entry, its hotkey entry without a default key, the Insert menu item.
- Rust: `index/note.rs` (`links_inside_footnotes_are_body_links`), `lint/tests.rs` (MD066 findings and the table above).

Phase 2, done for the agent pane: `tests/footnotes-marked.test.ts` (extension output, numbering, reuse, multi-paragraph, unused and broken references), `features/agent/tests/agent-footnotes.test.tsx` (agent rendering, the sanitiser allowlist, streaming a definition in), `features/agent/tests/agent-footnotes-links.test.tsx` (footnote anchors scroll within the chat's scroller; links inside footnote text and other anchors unchanged). Still to do: the Obsidian plugin renderer's call site and the shim's tests.

## Real-window checks

- No viewport jump when footnotes are added, removed or expanded above the reader, and when KaTeX renders math inside an entry.
- The hover card position and scrolling.
- Collapse and expand while typing inside a definition (the caret never jumps out).
- A jump to an entry when the Footnotes section is far off screen (it is not in the DOM until the note's end is near): the entry is looked for on the next frame, and a miss is logged.
- The blank gaps: a collapsed definition is a block replace over whole lines; confirm it leaves no empty line, in a note, in a quote and in a callout (a callout whose last line is a collapsed definition loses its bottom rounding).
- Clicking just right of a footnote number or on the Footnotes title: the caret should land at the nearest text, not jump.
- Theme CSS for `.footnotes`, `.footnote-ref` and `.footnote-backref` in plugin-rendered Markdown.
