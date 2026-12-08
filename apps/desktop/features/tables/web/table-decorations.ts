import { type EditorState, type Range } from "@codemirror/state";
import type { SyntaxNode, SyntaxNodeRef } from "@lezer/common";
import { Decoration, EditorView, WidgetType } from "@codemirror/view";
import { foldableSyntaxFacet } from "@/lib/prosemark-core/main";
import { SETTINGS_SCHEMA } from "@/lib/settings-schema";
import { calloutHeaderOf } from "@/lib/callouts/tree";
import { buildTableDOM, inlineTableHost, syncTableDOM, type RenderTable } from "./table-cells";
import { parseTable, splitPrefix } from "./markdown-table";
import { tableNodeLines } from "./table-editing";
import { openTableFullscreen } from "./table-fullscreen";
import { isTableSource, tableSourceField } from "./table-state";
import { LINK_SELECTOR } from "@/lib/link-dom";

export { parseTableCellInlineMarkdown, type TableCellInlineNode } from "./table-inline";

const fallbackMonospaceCodeFont =
  "ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, 'Liberation Mono', 'Courier New', monospace";
const codeFontFamily = `var(--pm-code-font, ${fallbackMonospaceCodeFont})`;

const tableCellLineHeight = 1.4;
const tableCellVerticalPaddingEm = 1;
const tableWidgetVerticalPaddingEm = 0.5;
const tableBorderWidthPx = 1;

function numericSettingDefault(key: string, fallback: number): number {
  const def = SETTINGS_SCHEMA.find((entry) => entry.key === key);
  return typeof def?.default === "number" ? def.default : fallback;
}

const defaultEditorFontSizePx = numericSettingDefault("editor.font-size", 16);

/** The rendered table of a `Table` node's lines: the one parser the editing code uses, so a quote
 *  or list prefix on a line is understood the same way here and when a cell is written back. */
function renderTableOf(lines: readonly string[], headerStart: number): RenderTable | undefined {
  const table = parseTable(lines, headerStart);
  if (!table) return undefined;
  return {
    headers: table.header,
    alignments: table.align.map((a) => a ?? undefined),
    rows: table.rows,
  };
}

function estimateTableWidgetHeight(table: RenderTable): number {
  const visualRows = 1 + table.rows.length;
  const rowHeight = defaultEditorFontSizePx * (tableCellLineHeight + tableCellVerticalPaddingEm);
  const wrapperPadding = defaultEditorFontSizePx * tableWidgetVerticalPaddingEm;
  const horizontalBorders = Math.max(0, visualRows + 1) * tableBorderWidthPx;

  const addRowFooter = defaultEditorFontSizePx * 1.4;

  return Math.ceil(wrapperPadding + visualRows * rowHeight + horizontalBorders + addRowFooter);
}

function tableSourceLineClass(isFirst: boolean, isLast: boolean): string {
  let className = "cm-table-source-line";
  if (isFirst) className += " cm-table-source-line-first";
  if (isLast) className += " cm-table-source-line-last";
  return className;
}

function buildTableSourceLineDecorations(
  state: EditorState,
  node: { from: number; to: number },
): Range<Decoration>[] {
  const decorations: Range<Decoration>[] = [];
  const firstLine = state.doc.lineAt(node.from);

  for (let pos = firstLine.from; pos <= node.to;) {
    const line = state.doc.lineAt(pos);
    const isFirst = line.from === firstLine.from;
    const isLast = line.to >= node.to;

    decorations.push(
      Decoration.line({ class: tableSourceLineClass(isFirst, isLast) }).range(line.from),
    );

    if (isLast) break;
    pos = line.to + 1;
  }

  return decorations;
}

// --- Quote context ---

/**
 * A table inside a blockquote or callout is drawn by the widget instead of the quote's own lines, so
 * the widget wears the classes those lines wear: the quote bar, and for a callout its tint and bar
 * (`callouts.css`, keyed by `data-callout`).
 */
interface QuoteStyle {
  /** The innermost callout's type, or null in a plain quote. */
  callout: string | null;
}

function quoteStyleOf(state: EditorState, node: SyntaxNodeRef): QuoteStyle | null {
  let quoted = false;
  let callout: string | null = null;
  for (let p: SyntaxNode | null = node.node.parent; p; p = p.parent) {
    if (p.name !== "Blockquote") continue;
    quoted = true;
    // The editor does not decorate a callout that sits inside a list item (callouts-spec), so the
    // table takes the next callout out, if any; a list inside the callout is no reason to skip it.
    if (callout === null && !hasAncestor(p, "ListItem")) {
      callout = calloutHeaderOf(state, p)?.type ?? null;
    }
  }
  return quoted ? { callout } : null;
}

function hasAncestor(node: SyntaxNode, name: string): boolean {
  for (let p: SyntaxNode | null = node.parent; p; p = p.parent) if (p.name === name) return true;
  return false;
}

const sameQuote = (a: QuoteStyle | null, b: QuoteStyle | null) =>
  a?.callout === b?.callout && (a === null) === (b === null);

function applyQuoteStyle(dom: HTMLElement, quote: QuoteStyle | null) {
  dom.classList.toggle("cm-blockquote-line", quote !== null);
  dom.classList.toggle("cm-callout-line", quote?.callout != null);
  dom.classList.toggle("callout", quote?.callout != null);
  if (quote?.callout != null) dom.dataset.callout = quote.callout;
  else delete dom.dataset.callout;
}

/** Where a table's block starts: its first line's start when only quote markers precede it, so the
 *  widget replaces whole lines (a block replace is solid on whole lines), else the node's start. */
function widgetFrom(state: EditorState, nodeFrom: number): number {
  const line = state.doc.lineAt(nodeFrom);
  const before = line.text.slice(0, nodeFrom - line.from);
  return before.includes(">") && splitPrefix(before).length === before.length
    ? line.from
    : nodeFrom;
}

// --- Widget ---

class TableWidget extends WidgetType {
  constructor(
    readonly table: RenderTable,
    readonly rawText: string,
    private readonly heightEstimate: number,
    private readonly quote: QuoteStyle | null,
  ) {
    super();
  }

  eq(other: TableWidget): boolean {
    return this.rawText === other.rawText && sameQuote(this.quote, other.quote);
  }

  // Cells and handles handle their own events. Links keep going to the editor so a click on one
  // still follows it.
  ignoreEvent(event: Event): boolean {
    return !(event.target instanceof Element && event.target.closest(LINK_SELECTOR));
  }

  get estimatedHeight(): number {
    return this.heightEstimate;
  }

  toDOM(view: EditorView): HTMLElement {
    const dom = buildTableDOM(this.table, (wrapper) =>
      inlineTableHost(view, wrapper, (from) => openTableFullscreen(view, from)),
    );
    applyQuoteStyle(dom, this.quote);
    return dom;
  }

  updateDOM(dom: HTMLElement): boolean {
    applyQuoteStyle(dom, this.quote);
    return syncTableDOM(dom, this.table);
  }
}

// --- Extensions ---

const tableFoldExtension = foldableSyntaxFacet.of({
  nodePath: "Table",
  keepDecorationOnUnfold: true,
  // A rendered table stays rendered whatever the selection does (cells are edited in place); only
  // the explicit "Edit source" toggle shows its markdown.
  buildDecorations: (state, node) => {
    // Whole lines, so a quote's `> ` markers on them are read like the editing code reads them.
    const first = state.doc.lineAt(node.from);
    const { lines, headerStart } = tableNodeLines(state, node);
    const parsed = renderTableOf(lines, headerStart);
    if (!parsed) return undefined;

    if (isTableSource(state, first.from)) {
      return buildTableSourceLineDecorations(state, node);
    }

    const text = state.doc.sliceString(node.from, node.to);
    return Decoration.replace({
      widget: new TableWidget(
        parsed,
        text,
        estimateTableWidgetHeight(parsed),
        quoteStyleOf(state, node),
      ),
      block: true,
      inclusiveStart: true,
    }).range(widgetFrom(state, node.from), node.to);
  },
});

const tableTheme = EditorView.baseTheme({
  ".cm-table-source-line": {
    display: "block",
    marginLeft: "0",
    paddingLeft: "12px",
    paddingRight: "12px",
    backgroundColor: "var(--pm-code-background-color)",
    fontFamily: codeFontFamily,
    fontVariantLigatures: "none",
    fontFeatureSettings: '"calt" 0',
    fontKerning: "none",
  },
  ".cm-activeLine.cm-table-source-line": {
    backgroundColor: "var(--pm-code-background-color)",
  },
  ".cm-table-source-line-first": {
    borderTopLeftRadius: "0.4rem",
    borderTopRightRadius: "0.4rem",
  },
  ".cm-table-source-line-last": {
    borderBottomLeftRadius: "0.4rem",
    borderBottomRightRadius: "0.4rem",
  },
});

export function tableDecorations() {
  return [tableSourceField, tableFoldExtension, tableTheme];
}
