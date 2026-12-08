// @vitest-environment jsdom
// A table inside a blockquote or a callout is the same rendered table: the quote's `> ` markers on
// its lines are part of the row prefix the one scanner and layout already understand, so cells and
// structural edits write every row back with its markers.
import { history } from "@codemirror/commands";
import { markdown } from "@codemirror/lang-markdown";
import { ensureSyntaxTree } from "@codemirror/language";
import { EditorSelection, EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { GFM } from "@lezer/markdown";
import { afterEach, describe, expect, test } from "vite-plus/test";

import { calloutDecorations } from "@/components/editor-area/callout-decorations";
import {
  defaultHideExtensions,
  prosemarkMarkdownSyntaxExtensions,
} from "@/lib/prosemark-core/main";
import { commitCell } from "../web/table-cells";
import { inlineTableHost } from "../web/table-cells";
import { tableDecorations } from "../web/table-decorations";
import { runTableCommand, tableContextAtPos, tableEditing } from "../web/table-editing";
import { toggleTableSource } from "../web/table-state";

const views: EditorView[] = [];
function make(doc: string, extra = false): EditorView {
  const parent = document.createElement("div");
  document.body.appendChild(parent);
  const view = new EditorView({
    parent,
    state: EditorState.create({
      doc,
      selection: EditorSelection.cursor(0),
      extensions: [
        markdown({ extensions: [GFM, ...(extra ? [prosemarkMarkdownSyntaxExtensions] : [])] }),
        history(),
        ...(extra ? [defaultHideExtensions, calloutDecorations(() => "a.md")] : []),
        tableDecorations(),
        tableEditing(),
      ],
    }),
  });
  ensureSyntaxTree(view.state, doc.length, 1000);
  view.dispatch({ selection: view.state.selection });
  views.push(view);
  return view;
}

afterEach(() => {
  for (const v of views.splice(0)) v.destroy();
  document.body.innerHTML = "";
});

const widget = (v: EditorView) => v.contentDOM.querySelector<HTMLElement>(".cm-table-widget");
const cell = (v: EditorView, row: number, col: number) =>
  v.contentDOM.querySelector<HTMLElement>(`[data-row="${row}"][data-col="${col}"]`)!;
const text = (v: EditorView) => v.state.doc.toString();

/** Types `value` into a rendered cell and leaves it (the commit a blur makes). */
function typeInto(v: EditorView, row: number, col: number, value: string) {
  const td = cell(v, row, col);
  const t = td.querySelector<HTMLElement>(".cm-table-cell-text")!;
  td.dataset.editing = "1";
  t.textContent = value;
  const w = widget(v)!;
  commitCell(
    inlineTableHost(v, w, () => {}),
    td,
  );
}

const PLAIN = ["> | A | B |", "> | --- | --- |", "> | 1 | 2 |", "> | 3 | 4 |"].join("\n");
const CALLOUT = `> [!success] KTLO created\n${PLAIN}`;
const NESTED = ["> > | A | B |", "> > | --- | --- |", "> > | 1 | 2 |"].join("\n");

describe("a table in a blockquote renders as the table widget", () => {
  test("plain quote", () => {
    const v = make(`${PLAIN}\n\nafter`);
    const w = widget(v)!;
    expect(w).not.toBeNull();
    expect(w.classList.contains("cm-blockquote-line")).toBe(true);
    expect(w.classList.contains("callout")).toBe(false);
    expect(w.querySelectorAll("tbody tr")).toHaveLength(2);
    expect(cell(v, -1, 1).dataset.raw).toBe("B");
    expect(cell(v, 1, 0).dataset.raw).toBe("3");
  });

  test("callout (with the editor's hide and callout extensions on)", () => {
    const v = make(`${CALLOUT}\n\nafter`, true);
    const w = widget(v)!;
    expect(w).not.toBeNull();
    expect(w.dataset.callout).toBe("success");
    expect(w.classList.contains("cm-callout-line")).toBe(true);
    expect(cell(v, 0, 1).dataset.raw).toBe("2");
  });

  test("nested quote", () => {
    const v = make(`${NESTED}\n\nafter`);
    expect(widget(v)).not.toBeNull();
    expect(cell(v, 0, 0).dataset.raw).toBe("1");
  });

  test("a table outside any quote has no quote class", () => {
    const v = make("| A |\n| --- |\n| 1 |\n");
    expect(widget(v)!.classList.contains("cm-blockquote-line")).toBe(false);
  });

  test("the source toggle shows the quoted lines", () => {
    const v = make(`${CALLOUT}\n\nafter`, true);
    const from = v.state.doc.line(2).from;
    // The toggle comes with a selection move (`toggleTableSourceAt`), which rebuilds the decorations.
    v.dispatch({
      effects: toggleTableSource.of(from),
      selection: EditorSelection.cursor(from + 4),
    });
    expect(widget(v)).toBeNull();
    expect(v.contentDOM.querySelectorAll(".cm-table-source-line")).toHaveLength(4);
  });
});

describe("editing a quoted table keeps every `> `", () => {
  test("a cell edit", () => {
    const v = make(`${CALLOUT}\n\nafter`, true);
    typeInto(v, 1, 1, "four");
    expect(text(v)).toBe(
      [
        "> [!success] KTLO created",
        "> | A   | B    |",
        "> | --- | ---- |",
        "> | 1   | 2    |",
        "> | 3   | four |",
        "",
        "after",
      ].join("\n"),
    );
  });

  test("a cell edit in a nested quote", () => {
    const v = make(`${NESTED}\n\nafter`);
    typeInto(v, 0, 0, "one");
    expect(text(v).split("\n").slice(0, 3)).toEqual([
      "> > | A   | B   |",
      "> > | --- | --- |",
      "> > | one | 2   |",
    ]);
  });

  test("a row add", () => {
    const v = make(`${CALLOUT}\n\nafter`, true);
    const ctx = tableContextAtPos(v.state, v.state.doc.line(5).from)!;
    expect(ctx.table.prefix).toBe("> ");
    v.dispatch({ selection: EditorSelection.cursor(v.state.doc.line(5).from + 4) });
    runTableCommand(v, "table.addRowBelow");
    expect(text(v).split("\n").slice(0, 7)).toEqual([
      "> [!success] KTLO created",
      "> | A   | B   |",
      "> | --- | --- |",
      "> | 1   | 2   |",
      "> | 3   | 4   |",
      "> |     |     |",
      "",
    ]);
  });

  test("a column delete", () => {
    const v = make(`${PLAIN}\n\nafter`);
    v.dispatch({ selection: EditorSelection.cursor(v.state.doc.line(3).from + 4) });
    runTableCommand(v, "table.deleteColumn");
    expect(text(v).split("\n").slice(0, 4)).toEqual([
      "> | B   |",
      "> | --- |",
      "> | 2   |",
      "> | 4   |",
    ]);
  });
});

describe("a row without `> `", () => {
  // The editor's parser (lezer) continues a quoted table over a row that lost its marker, like a
  // lazy paragraph line, so the row renders with the table and is written back with the marker.
  test("directly under the table is read as a row and gets its marker on a write", () => {
    const v = make(`${PLAIN}\n| 5 | 6 |\n\nafter`);
    expect(widget(v)!.querySelectorAll("tbody tr")).toHaveLength(3);
    typeInto(v, 2, 0, "five");
    expect(text(v).split("\n")[4]).toBe("> | five | 6   |");
  });
});

describe("a line without `> ` is not part of the quote", () => {
  test("the quoted rows render, the unquoted line after a blank line stays text", () => {
    const v = make(`${PLAIN}\n\n| 5 | 6 |\n\nafter`);
    expect(widget(v)!.querySelectorAll("tbody tr")).toHaveLength(2);
    expect(text(v)).toContain("\n\n| 5 | 6 |\n");
  });
});

describe("rendering and editing agree where a table ends", () => {
  test("a quoted heading with a pipe under a quoted table is not a row", () => {
    const v = make("> | A | B |\n> | --- | --- |\n> | 1 | 2 |\n> # Notes | Follow-up\n\nafter");
    expect(widget(v)!.querySelectorAll("tbody tr")).toHaveLength(1);
    typeInto(v, 0, 0, "one");
    expect(text(v).split("\n")[3]).toBe("> # Notes | Follow-up");
    expect(tableContextAtPos(v.state, v.state.doc.line(4).from + 2)).toBeNull();
  });

  test("a nested table right after an outer one stays its own table", () => {
    const v = make(
      "> | A | B |\n> | --- | --- |\n> | 1 | 2 |\n> > | C | D |\n> > | --- | --- |\n> > | 3 | 4 |\n\nafter",
    );
    const outer = tableContextAtPos(v.state, v.state.doc.line(1).from + 3)!;
    expect(outer.table.rows).toEqual([["1", "2"]]);
    const inner = tableContextAtPos(v.state, v.state.doc.line(4).from + 6)!;
    expect(inner.table.prefix).toBe("> > ");
    expect(inner.table.rows).toEqual([["3", "4"]]);
    typeInto(v, 0, 0, "one");
    expect(text(v).split("\n").slice(3)).toEqual([
      "> > | C | D |",
      "> > | --- | --- |",
      "> > | 3 | 4 |",
      "",
      "after",
    ]);
  });
});

describe("a list table whose marker and delimiter indent differ in width", () => {
  test("extra delimiter indentation still renders and edits", () => {
    const v = make("- | A | B |\n   | --- | --- |\n   | 1 | 2 |\n\nafter");
    expect(widget(v)).not.toBeNull();
    typeInto(v, 0, 1, "two");
    expect(text(v).split("\n")[0]).toBe("- | A   | B   |");
    expect(text(v).split("\n")[2]).toBe("   | 1   | two |");
  });

  test("a tab after the marker", () => {
    const v = make("-\t| A | B |\n    | --- | --- |\n    | 1 | 2 |\n\nafter");
    expect(widget(v)).not.toBeNull();
    expect(tableContextAtPos(v.state, v.state.doc.line(3).from + 6)?.table.firstPrefix).toBe("-\t");
  });
});

describe("a callout around a list table", () => {
  test("the table keeps the callout's tint", () => {
    const v = make("> [!note]\n> - | A | B |\n>   | --- | --- |\n>   | 1 | 2 |\n\nafter", true);
    const w = widget(v)!;
    expect(w.dataset.callout).toBe("note");
  });
});
