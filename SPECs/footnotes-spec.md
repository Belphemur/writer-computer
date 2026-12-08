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

UI text: the section title is "Footnotes", and the command is "Insert footnote". No other new UI text.

## Edge cases

- A footnote's text that itself contains a reference renders that reference as plain `[^x]` text. Nested footnotes are not followed.
- An empty definition `[^1]:` renders as an empty entry. It is still a valid definition, so MD066 accepts it.
- A note with only unused definitions still gets the end section.
- Definitions inside callouts and blockquotes collapse with their `>` prefix lines. The callout decoration and the footnote collapse must not fight; a test covers it.
- Very long footnotes in the hover card scroll inside the card (max height), never the editor.
- A reference inside a heading renders as a number. The outline and section rail show the heading text without the label.

## Tests

The list is in the ADR's Implementation Plan. Each row of the Behaviour table maps to at least one test.

## Real-window checks

- No viewport jump when footnotes are added, removed or expanded above the reader, and when KaTeX renders math inside an entry.
- The hover card position and scrolling.
- Collapse and expand while typing inside a definition (the caret never jumps out).
- Theme CSS for `.footnotes`, `.footnote-ref` and `.footnote-backref` in plugin-rendered Markdown.
