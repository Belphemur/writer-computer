# LaTeX Math Rendering

## Problem

Writer already parses TeX-style math delimiters — `$...$` (inline) and `$$...$$` (display) — into `Math` / `MathMark` / `MathFormula` syntax nodes (`apps/desktop/src/lib/prosemark-core/markdown/mathMarkdown.ts`), but nothing consumes them: formulas show as raw source with no highlighting and no rendering. Obsidian-vault users expect math to render.

## Goal

Render math with KaTeX in the editor using the existing fold pattern: rendered widget when the selection is outside the node, editable raw source when the selection touches it.

## Design

### Parser hardening (mathMarkdown.ts)

The current single-`$` parser accepts any `$...$` span, so prose like "I paid $5 and $10 more" turns into math. Adopt Pandoc's guards for inline math:

- content must be non-empty and must not start or end with whitespace
- the closing `$` must not be immediately followed by a digit

Display `$$...$$` stays lenient (matches Pandoc), but blank content renders nothing.

### Rendering (`math-renderer.ts`, editor-area)

Mirror `mermaid-renderer.ts`: synchronous, LRU-cached (`limit 200`, key = mode + formula) wrapper around `katex.renderToString` returning `{ html } | { error }`. KaTeX options: `displayMode` per delimiter kind, `throwOnError: false` (soft errors render the source in error color), `trust: false` (default — no raw HTML/URL injection from documents), `output: "html"` (skip MathML duplication). Hard parse errors are caught and surfaced as `{ error }`.

### Decorations (`math-decorations.ts`, editor-area)

`foldableSyntaxFacet.of({ nodePath: "Math", buildDecorations })`:

- selection touches node → no decoration (fold core default): raw source, editable.
- otherwise → `Decoration.replace` over the node with an inline `MathWidget` that paints synchronously in `toDOM` (cache-backed, per docs/editor.md).
- widget classes: `cm-math-widget`, plus `cm-math-display` for `$$`. KaTeX's own `katex-display` CSS provides block centering for display math.
- render error → widget shows the raw source styled as an error with the message in `title`, instead of silently showing nothing.
- clicking a widget range-selects the node via `selectAllDecorationsOnSelectExtension("cm-math-widget")`, flipping it into source mode (same as images).

### Source highlighting

Style `mathDelimiterTag` (muted, like other marks) and `mathFormulaTag` (code font) in `prosemark-core/syntaxHighlighting.ts` so unfolded source reads as math source.

### Styling

`katex/dist/katex.min.css`, imported next to `katex` in `katex-loader.ts` (Vite bundles the fonts; `vite-katex-fonts.ts` drops the woff and ttf copies, the webviews read woff2). Small `math-widget.css` for widget-frame styling (error state, display-math margins).

### Lazy loading

KaTeX and its stylesheet are not in the startup chunk: `katex-loader.ts` (over `lib/lazy-library.ts`) imports them on the first formula a note shows, once per session. `renderMath` stays synchronous and returns `null` until the library is in; `renderMathAsync` loads it first (a failed load is logged and returns `{ error }`). Until then a widget shows its source dimmed (`cm-math-pending`), then swaps the render in place and calls `view.requestMeasure()` because the height changes. Both libraries are also fetched once the app is idle after first paint (`warm-libraries.ts`, called from `main.tsx`), and a scroll restore on a note with display math (`$$`) waits for KaTeX first, because display math changes height when it lands and CodeMirror's scroll anchoring only runs with focus or a recent wheel. A formula whose load failed shows the error; the load retries when its widget is rebuilt. `tests/lazy-render.test.ts` pins that the startup graph reaches neither `katex` nor `pele`.

## Non-goals

- Multi-line block math grammar (`$$` fences spanning paragraphs). The inline parser already spans soft line breaks within one paragraph; a dedicated block parser can come later.
- `\(...\)` / `\[...\]` delimiters.
- mhchem/extension packages.

## Validation

- Unit tests (`tests/math.test.ts`): parser guards (currency false-positives, escaped `\$`, empty content), renderer cache + error path, decoration fold/unfold against `foldExtension` (mermaid.test.ts pattern).
- `vp check`, `vp test`.
