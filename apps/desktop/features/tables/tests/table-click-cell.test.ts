// @vitest-environment jsdom
// Clicking a cell of a table whose markdown is not aligned (the usual state of a pasted or
// hand-written table) must keep the caret in that cell: the editor selection that mirrors it is
// resolved against the real document text, not against the aligned layout.
import { history } from "@codemirror/commands";
import { markdown } from "@codemirror/lang-markdown";
import { ensureSyntaxTree } from "@codemirror/language";
import { EditorSelection, EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { GFM } from "@lezer/markdown";
import { afterEach, describe, expect, test } from "vite-plus/test";

import { tableDecorations } from "../web/table-decorations";
import {
  cellEndInDoc,
  prepareTableContextMenu,
  tableContextAt,
  tableContextAtPos,
  runTableCommand,
  tableEditing,
  toggleTableSourceAt,
} from "../web/table-editing";

const T = [
  "| Bidder | Technical | Economic offer |",
  "| --- | --- | --- |",
  "| PBSC/Serveo | 26.89 | €21,200,627.82 |",
  "| Cooltra | 19.47 |",
  "| Bixi | 25.1 | €9.5 |",
  "| Lime | 24 | €1 |",
  "| Dott | 3 | €2 |",
].join("\n");
const DOC = `before\n\n${T}\n\nafter`;
const tableFrom = DOC.indexOf("| Bidder");

const views: EditorView[] = [];
function make(): EditorView {
  const parent = document.createElement("div");
  document.body.appendChild(parent);
  const view = new EditorView({
    parent,
    state: EditorState.create({
      doc: DOC,
      selection: EditorSelection.cursor(0),
      extensions: [markdown({ extensions: [GFM] }), history(), tableDecorations(), tableEditing()],
    }),
  });
  ensureSyntaxTree(view.state, DOC.length, 1000);
  view.dispatch({ selection: view.state.selection });
  views.push(view);
  return view;
}

afterEach(() => {
  for (const v of views.splice(0)) v.destroy();
  document.body.innerHTML = "";
});

const textOf = (v: EditorView, row: number, col: number) =>
  v.contentDOM.querySelector<HTMLElement>(
    `[data-row="${row}"][data-col="${col}"] .cm-table-cell-text`,
  )!;

/** A click on a cell: the browser focuses it, which fires focusin. */
function click(t: HTMLElement) {
  t.focus();
  t.dispatchEvent(new FocusEvent("focusin", { bubbles: true }));
}

describe("clicking a cell of an unaligned table", () => {
  for (const [row, col] of [
    [0, 0],
    [1, 1],
    [2, 2],
    [3, 0],
  ] as const) {
    test(`row ${row} col ${col} keeps the caret in that cell`, async () => {
      const v = make();
      v.focus();
      const t = textOf(v, row, col);
      click(t);
      await Promise.resolve(); // the editing plugin's redirect runs in a microtask
      await Promise.resolve();
      expect(v.state.selection.main.head).toBeGreaterThan(tableFrom);
      expect(tableContextAt(v.state)?.cursor).toEqual({ row, col });
      expect(document.activeElement).toBe(t);
    });
  }
});

describe("the other caret placements use the document as written", () => {
  test("right-clicking a rendered cell puts the caret at the end of that cell", () => {
    const v = make();
    for (const [row, col] of [
      [1, 1],
      [3, 0],
    ] as const) {
      v.posAtCoords = () => tableFrom + 2; // any position inside the table
      const td = v.contentDOM.querySelector<HTMLElement>(
        `td[data-row="${row}"][data-col="${col}"]`,
      )!;
      const event = new MouseEvent("contextmenu", { bubbles: true });
      Object.defineProperty(event, "target", { value: td });
      expect(prepareTableContextMenu(v, event)).toBe(true);
      expect(tableContextAt(v.state)?.cursor).toEqual({ row, col });
      const line = v.state.doc.lineAt(v.state.selection.main.head);
      expect(v.state.selection.main.head).toBe(
        line.from +
          line.text.split("|")[col + 1].trimEnd().length +
          line.text
            .split("|")
            .slice(0, col + 1)
            .join("|").length +
          1,
      );
    }
  });

  test("toggleTableSourceAt puts the caret at the end of the header's first cell", () => {
    const v = make();
    toggleTableSourceAt(v, tableFrom);
    expect(v.state.selection.main.head).toBe(tableFrom + "| Bidder".length);
    expect(tableContextAt(v.state)?.cursor).toEqual({ row: -1, col: 0 });
  });

  test("cellEndInDoc on a line with no cells is the end of the line", () => {
    const v = make();
    const ctx = tableContextAtPos(v.state, tableFrom)!;
    const line = v.state.doc.line(v.state.doc.lineAt(ctx.from).number + 2);
    v.dispatch({ changes: { from: line.from, to: line.to, insert: "" } });
    const edited = v.state.doc.line(line.number);
    expect(cellEndInDoc(v.state, ctx, 0, 1)).toEqual({ pos: edited.to, written: false });
  });
});

describe("an empty trailing cell of a short row", () => {
  test("clicking it keeps focus and the selection's cursor on that cell", async () => {
    const v = make();
    v.focus();
    const t = textOf(v, 1, 2);
    click(t);
    await Promise.resolve();
    await Promise.resolve();
    expect(tableContextAt(v.state)?.cursor).toEqual({ row: 1, col: 2 });
    expect(document.activeElement).toBe(t);
  });

  test("right-click then Delete column removes that column, not its neighbour", () => {
    const v = make();
    v.posAtCoords = () => tableFrom + 2;
    const td = v.contentDOM.querySelector<HTMLElement>('td[data-row="1"][data-col="2"]')!;
    const event = new MouseEvent("contextmenu", { bubbles: true });
    Object.defineProperty(event, "target", { value: td });
    expect(prepareTableContextMenu(v, event)).toBe(true);
    expect(tableContextAt(v.state)?.cursor).toEqual({ row: 1, col: 2 });
    runTableCommand(v, "table.deleteColumn");
    const header = v.state.doc.lineAt(tableFrom).text;
    expect(header).toContain("Technical");
    expect(header).not.toContain("Economic offer");
  });
});
