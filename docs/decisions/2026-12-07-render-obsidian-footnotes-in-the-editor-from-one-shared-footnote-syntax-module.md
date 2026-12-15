---
status: accepted
date: 2026-12-07
decision-makers: Writer maintainers
---

# Render Obsidian footnotes in the editor from one shared footnote syntax module

## Context and Problem Statement

Footnotes are plain text everywhere in Writer. In the editor `[^1]` and `[^1]: text` are unstyled, not clickable, and nothing connects a reference to its definition (`@lezer/markdown`'s `GFM` set has no footnotes). The plugin markdown renderer lists them as "Not supported yet" (ADR [2026-11-13](2026-11-13-render-plugin-markdown-with-marked-and-dompurify.md)), the agent pane's renderer ignores them, and the Obsidian API shim reports no footnote data (`note-structure.ts`: "no footnote definitions"). The 2026-10-04 typing QA pass flagged the gap. Writers coming from Obsidian use footnotes for sources and asides, often with wiki links inside them.

Only the spellcheck/lint mask knows the syntax (`markdown_mask.rs` skips labels). rumdl 0.3.6, already a dependency, ships MD066 `footnote_validation`, which `features/lint/rules.json` does not register.

How do we parse, display, navigate and author footnotes in the editor and in rendered Markdown, with one definition of the syntax and no new dependency? Spec: [`SPECs/footnotes-spec.md`](../../SPECs/footnotes-spec.md).

## Decision Drivers

- Obsidian parity: the syntax Obsidian accepts, numbered by first use, inline footnotes, hover, jump to the footnote and back.
- The file is the only source of truth: Writer never renumbers, moves or rewrites footnotes.
- Links inside footnote text (wiki and Markdown) render, click like every link (`SPECs/link-activation-spec.md`) and stay real links for the index, backlinks, graph and rename.
- One parser for the syntax (`docs/consolidation.md`): the editor, the HTML renderers and the shim agree on what a footnote is.
- Native editing: typing, undo, find and selection behave as in any text; the editor's reveal-on-cursor convention (`docs/editor.md`, callouts ADR [2026-11-16](2026-11-16-callouts-in-editor.md)).
- No scroll jumps from height changes (`docs/editor.md`, `docs/design.md`: `scrollIntoScroller`, never DOM `scrollIntoView`).
- No new dependency.

## Considered Options

Display:

1. **Superscript references, collapsed definitions, a rendered Footnotes section at the end of the note** (Obsidian's Reading view brought into the editor).
2. Superscript references with definitions kept visible and styled where written, no end section.
3. Styling only: tint `[^id]` and definitions, no numbering, hover or jump.

Rendering footnote text (hover card, end section):

1. **A small core renderer from the editor's own Lezer parse.**
2. A read-only CodeMirror view per footnote.
3. Move the `marked` + DOMPurify renderer into core and render the text with it.

Rendered HTML outside the editor:

1. **Our own `marked` extension built on the shared syntax module.**
2. The `marked-footnote` npm package.
3. Editor only for now.

## Decision Outcome

Chosen: superscript references, collapsed definitions and a rendered end section; footnote text rendered from the editor's parse; our own `marked` extension. Option 1 in each group, chosen by the maintainer on 2026-12-07.

- One parse means the hover and the end section show exactly what the note says, links included, with no second Markdown engine in the editor. A read-only editor per footnote is heavy and nests focus and selection. `marked` in core would be a second parser whose output can differ.
- One syntax module shared by the `marked` extension keeps a single definition of labels, inline footnotes and continuation lines. `marked-footnote` would be a second definition and a new dependency.

### Syntax (the one definition: `src/lib/footnotes/syntax.ts`)

- **Reference** `[^label]`: the label is one or more characters, none of them whitespace or `]` (Obsidian's rule), so `[^1]`, `[^smith-2020]` and `[^note]` all work. Not a reference inside code, math, wiki links or link destinations.
- **Definition** `[^label]: text` at the start of a line (up to 3 spaces of indent, also inside a blockquote). Following lines indented by 4 spaces or a tab, and blank lines followed by such lines, continue it (multi-paragraph footnotes).
- **Inline footnote** `^[text]`: the text is the footnote, with balanced brackets, on one paragraph.
- **Numbering**: by first reference in document order, inline footnotes included. A label referenced again reuses its number.
- **Matching**: labels match case-insensitively after trimming, like link labels. When a label is defined twice, the first definition wins.
- A reference with no definition stays a reference with no number, styled as broken. A definition no one references is listed in the end section without a number, marked unused.

### Editor

- **Lezer extension** in `src/lib/prosemark-core/markdown/footnotes.ts`: nodes `FootnoteReference`, `FootnoteDefinition` (block, with its continuation lines), `InlineFootnote`, each with a `FootnoteLabel` / `FootnoteMark` child, registered beside the other prosemark syntax extensions in `editor-extensions.ts`.
- **One `StateField`** (`components/editor-area/footnote-decorations.ts`; block-spanning replacements must not come from a view plugin) derives the footnote model from the tree through `src/lib/footnotes/model.ts`: numbers, definitions, every reference position and the broken/unused ones. It emits:
  - a replace widget over each `[^label]` and `^[text]`: a superscript number (`<sup class="cm-footnote-ref">`), or the label styled as broken;
  - a replace over each definition block (all its lines), registered as atomic ranges, so the definition is collapsed where it is written;
  - one block widget after the last line, when the note has footnotes: the **Footnotes** section, a numbered list of rendered footnote texts, each with one ↩ per reference (↩ a, ↩ b…). Unused definitions follow, unnumbered and marked.
- **Reveal**: a reference or inline footnote shows its raw text while the selection touches it. A definition block shows its raw lines while the selection is inside it. This is the callouts rule, and it uses the hide extension's existing predicates (`lib/prosemark-core/hide/`).
- **Navigation** (one module, `footnote-navigation.ts`, through `src/lib/link-activation.ts`, scrolling with `scrollIntoScroller`):
  - clicking a reference scrolls to its entry in the end section;
  - an entry's ↩ goes back to that reference;
  - clicking an entry's text puts the caret at the start of its definition's text, which reveals it for editing.

  Footnote targets are in-note, so a middle click or Cmd/Ctrl+click on a footnote does the same as a plain click; links inside footnote text keep the browser-link behaviour.

- **Hover**: a CodeMirror `hoverTooltip` over a reference shows the rendered footnote text. It is styled like the existing lint tooltips (`lint-tooltip-theme.ts`).
- **Footnote text renderer** `src/lib/footnotes/render-inline.ts`: walks the definition's (or inline footnote's) parsed inline nodes and builds DOM. It covers text, emphasis, strong, strikethrough, highlight, inline code, wiki links, Markdown links, URLs, tags and inline math. Math goes through `katexLibrary` from `katex-loader.ts`: a placeholder until it loads, then the KaTeX render. Every link goes through link-activation, the same as in the note. Block content inside a multi-paragraph footnote renders paragraph by paragraph; other block kinds (code fences, lists) render as their text. No `innerHTML` from note text.
- **Heights**: the end section's `estimatedHeight` is derived from its entry count. A change in the section's height is measured, never guessed. This follows the `docs/editor.md` block-widget rules, so the viewport does not jump when footnotes are added above the reader.

### Authoring

- **Insert footnote** command (registry `src/lib/keybindings/registry.ts`, palette, editor context menu): inserts `[^n]` at the caret, where `n` is the lowest unused number. It appends `[^n]: ` on a new line at the end of the note, after a blank line, below any existing definitions there. The caret lands in that definition, which is revealed. It is one undo step. No default shortcut, as in Obsidian; users bind one in Settings > Hotkeys.

### Lint

Register rumdl MD066 `footnote_validation` in `features/lint/rules.json`, on by default. It flags a reference with no definition and a definition with no reference. First check MD066's own rules against the syntax above (labels, blockquotes, inline footnotes); a difference is recorded in the spec, not patched around.

### Rendered HTML

- `src/lib/footnotes/marked-extension.ts`: a `marked` extension (tokenizers for references, inline footnotes and definitions, from `syntax.ts`, plus a renderer). It outputs `<sup class="footnote-ref"><a href="#fn-N" id="fnref-N-k">N</a></sup>` and one `<section class="footnotes"><ol>…<a class="footnote-backref" href="#fnref-N-k">↩</a></ol></section>` at the end, in Obsidian's class names, so theme CSS applies. Both `marked` users install it: the plugin renderer (`features/obsidian-host/web/host/api/markdown-render.ts`) and the agent pane (`features/agent/web/lib/markdown.ts`). Clicking a footnote anchor scrolls within its own container through `scrollIntoScroller`.
- The shared DOMPurify allowlist (`src/lib/safe-html.ts`) gains only `section`, the classes `footnote-ref`, `footnotes`, `footnote-backref` and `fn-…`/`fnref-…` ids, sanitised as plain text. No inline handlers.

### Obsidian API shim

`metadataCache.getFileCache()` reports `footnotes` (`FootnoteCache`: `id`, `position`) and, where `obsidian.d.ts` defines it, `footnoteRefs`. Note sections (`note-structure.ts`) include `footnoteDefinition` sections. Both read the model from `src/lib/footnotes/`.

### Links and the index

Footnote text is note text, so a `[[wiki link]]` or `[text](note.md)` inside a definition or inline footnote is already a body link for the Rust index (`index/note.rs`, `edges.rs`), the graph, backlinks and `relocate` rename rewriting. A test pins it; no Rust change is expected.

### Consequences

- Good, because footnotes read like Obsidian's Reading view while staying plain text: undo, find, clipboard, export, Git and every other tool see the same file.
- Good, because links in footnotes are first-class: rendered, clickable, indexed and rewritten on rename.
- Good, because one syntax module serves the editor, both HTML renderers and the shim, and MD066 reuses rumdl's own validation.
- Bad, because collapsed definitions hide text the user wrote. Find (Cmd+F) must reveal a hit inside a definition: the selection reveal handles it, and the spec has a test for it.
- Bad, because the core inline renderer is a second way to render inline Markdown next to `marked`. It is limited to footnote text and built from the editor's parse, so the two cannot disagree about what the note says. Moving another surface onto it would need its own decision.
- Neutral, because the end section is a widget, not text. It does not print or export from the editor (non-goal), and Obsidian's own Reading view behaves the same way.

## Non-goals

- Renumbering, reordering or moving footnotes in the file. Writer never rewrites them.
- Footnotes inside Bases table cells, properties or frontmatter.
- Export or print of the end section.
- A footnotes settings page or a feature switch. Footnotes are core Markdown syntax, like callouts and math.
- Footnote labels with spaces (Obsidian rejects them too).
- Autocomplete after `[^`. Footnotes are written far less often than note links, so the maintainer dropped it on 2026-12-07. Insert footnote covers new ones.

## Implementation Plan

- **Affected paths**:
  - New: `apps/desktop/src/lib/footnotes/` (`syntax.ts`, `model.ts`, `render-inline.ts`, `marked-extension.ts`, CSS).
  - New: `src/lib/prosemark-core/markdown/footnotes.ts`.
  - New: `src/components/editor-area/footnote-decorations.ts` and `footnote-navigation.ts`.
  - Wiring: `editor-extensions.ts`, `src/lib/keybindings/registry.ts`, `docs/keyboard-shortcuts.md`.
  - Lint: `features/lint/rules.json`.
  - HTML renderers: `features/obsidian-host/web/host/api/markdown-render.ts`, `features/agent/web/lib/markdown.ts`, `src/lib/safe-html.ts`.
  - Shim: `features/obsidian-host/web/host/api/note-structure.ts` and the metadata cache.
- **Dependencies**: none new.
- **Patterns to follow**:
  - The callouts layout: one `src/lib/<syntax>/` module used by the editor and the renderer, a `StateField` for block replacements, reveal through the hide extension's predicates.
  - The `mathMarkdown.ts` / `tags.ts` Lezer extensions.
  - `link-activation.ts` for every click.
  - `scrollIntoScroller` for every scroll.
  - `docs/editor.md` block-widget rules: `estimatedHeight`, buttons inside widgets, `posAtDOM` boundaries.
- **Patterns to avoid**:
  - a second footnote regex anywhere (the shim and the renderers all read `src/lib/footnotes/`);
  - `innerHTML` with note text;
  - DOM `scrollIntoView`;
  - writing to the file except through the Insert footnote command;
  - SVG in the sanitizer allowlist.
- **Tests**:
  - `syntax.ts` and `model.ts`: label characters, reuse, case-insensitive match, first-wins duplicates, continuation lines, blockquote definitions, inline footnotes, no references in code or math.
  - Editor (jsdom): numbering, collapse, reveal on selection, Find reveals a hit in a definition, the end section entries and ↩ per reference, jumping both ways, broken and unused styling.
  - Insert footnote: next free number, one undo step.
  - `render-inline.ts`: wiki and Markdown links route through link-activation, no raw HTML.
  - `marked` extension: output and sanitisation, in both renderers.
  - Shim: `footnotes` and `footnoteDefinition` sections.
  - Rust index: a wiki link inside a definition is a body link.
  - Lint: MD066 findings.
- **Docs**:
  - `SPECs/footnotes-spec.md` (the spec);
  - `docs/editor.md`, if a new widget pattern appears;
  - `docs/keyboard-shortcuts.md` (the command);
  - a dated "More Information" note on ADR 2026-11-13 that footnotes are now rendered.

## Verification

- [ ] `[^1]`, `[^smith-2020]` and `^[inline]` render as superscript numbers in first-use order, and a reused label shows the same number.
- [ ] Definitions are collapsed; putting the caret or a Find hit inside one shows its raw lines.
- [ ] The end Footnotes section lists every footnote with rendered text, one ↩ per reference, and unused definitions marked.
- [ ] Clicking a reference scrolls to its entry, ↩ returns to that reference, and clicking an entry's text edits its definition, all without a viewport jump.
- [ ] Hovering a reference shows the rendered text; a `[[wiki link]]` in it opens like any link (Cmd/Ctrl+click opens a background tab).
- [ ] A `[[wiki link]]` inside a definition appears in backlinks and the graph, and renaming its target rewrites it.
- [ ] Insert footnote adds the next free number and its definition at the end in one undo step.
- [ ] MD066 flags a reference with no definition and an unused definition.
- [ ] Plugin-rendered and agent-pane Markdown show footnotes with a sanitised footnotes section.
- [ ] `vp check`, `vp test run`, `cargo test`, `cargo clippy` and `cargo fmt --check` pass.

## More Information

- Related: callouts ADR [2026-11-16](2026-11-16-callouts-in-editor.md), plugin Markdown ADR [2026-11-13](2026-11-13-render-plugin-markdown-with-marked-and-dompurify.md), link activation ADR [2026-11-17](2026-11-17-open-every-link-like-a-browser-link-through-one-link-activation-module.md), file-name links ADR [2026-11-16](2026-11-16-links-resolve-by-file-name-and-rename-rewrites-links-through-one-rust-function.md), lint ADR [2026-11-19](2026-11-19-lint-markdown-with-rumdl-in-a-built-in-lint-feature.md).
- Revisit if Obsidian changes its footnote syntax, or if a second surface (export, print, embeds in the editor) needs inline Markdown rendering: that would be the time to decide on one inline renderer for all of them.

Superseded in part by [`2026-12-15-new-tab-link-opens-activate-and-navigate-back-returns-to-the-opener`](2026-12-15-new-tab-link-opens-activate-and-navigate-back-returns-to-the-opener.md) (2026-12-15): middle click and `Cmd`/`Ctrl`+click now open a new tab and show it, instead of a background tab.
