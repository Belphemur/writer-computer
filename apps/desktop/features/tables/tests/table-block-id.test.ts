// @vitest-environment jsdom
// A table's block id (`^id`, SPECs/charts-spec.md "Block ids on tables") survives every edit the
// table editor makes: the commands, Tab and Enter, leaving the table, paste and format on leave.
// Written after a blank line (Obsidian's form) the id is outside the `Table` node and no rewrite
// reaches it. Written directly under the last row, GFM takes it for one more row; the editor's
// grammar (`blockIdAfterTableExtension`, in the editor's real list `prosemarkMarkdownSyntaxExtensions`
// used here) ends the table there instead, so it stays as written.
import { EditorSelection, EditorState } from "@codemirror/state";
import { markdown } from "@codemirror/lang-markdown";
import { EditorView } from "@codemirror/view";
import { ensureSyntaxTree } from "@codemirror/language";
import { GFM } from "@lezer/markdown";
import { afterEach, beforeEach, describe, expect, test } from "vite-plus/test";

import { prosemarkMarkdownSyntaxExtensions } from "@/lib/prosemark-core/markdown";
import { tableDecorations } from "../web/table-decorations";
import {
  exitTable,
  pasteIntoTable,
  runTableCommand,
  setTableYieldProbe,
  tableCommands,
  tableContextAt,
  tableEditing,
  type TableCommandId,
} from "../web/table-editing";

const views: EditorView[] = [];

function makeView(doc: string, cursorAt: string, grammar = true, rendered = false): EditorView {
  const parent = document.createElement("div");
  document.body.appendChild(parent);
  const extensions = grammar ? [GFM, prosemarkMarkdownSyntaxExtensions] : [GFM];
  const view = new EditorView({
    parent,
    state: EditorState.create({
      doc,
      selection: EditorSelection.cursor(doc.indexOf(cursorAt) + cursorAt.length),
      extensions: [
        markdown({ extensions }),
        tableEditing(),
        ...(rendered ? [tableDecorations()] : []),
      ],
    }),
  });
  ensureSyntaxTree(view.state, doc.length, 1000);
  view.dispatch({ selection: view.state.selection });
  views.push(view);
  return view;
}

function key(view: EditorView, k: string, mods: Partial<KeyboardEventInit> = {}) {
  view.contentDOM.dispatchEvent(
    new KeyboardEvent("keydown", { key: k, bubbles: true, cancelable: true, ...mods }),
  );
}

const text = (v: EditorView) => v.state.doc.toString();
const lines = (v: EditorView) => text(v).split("\n");

const TABLE = "| a   | b   |\n| --- | --- |\n| 1   | 2   |\n| 3   | 4   |";
/** Obsidian's form: the table, a blank line, the id, a blank line. */
const SPACED = `Intro\n\n${TABLE}\n\n^sales-q3\n\nAfter`;
/** The id directly under the last row. */
const DIRECT = `Intro\n\n${TABLE}\n^sales-q3\n\nAfter`;

/** The id line stays where it was relative to the end of the table, and the rest is untouched. */
function expectIdKept(v: EditorView, form: "spaced" | "direct", rest = ["", "After"]) {
  const all = lines(v);
  const id = all.indexOf("^sales-q3");
  expect(id, text(v)).toBeGreaterThan(0);
  expect(all.filter((l) => l.includes("sales-q3"))).toEqual(["^sales-q3"]);
  if (form === "spaced") {
    expect(all[id - 1]).toBe("");
    expect(all[id - 2]).toMatch(/^\|.*\|$/);
  } else {
    expect(all[id - 1]).toMatch(/^\|.*\|$/);
  }
  expect(all.slice(id + 1)).toEqual(rest);
  expect(all.slice(0, 2)).toEqual(["Intro", ""]);
}

beforeEach(() => setTableYieldProbe(() => false));
afterEach(() => {
  for (const v of views.splice(0)) v.destroy();
  document.body.innerHTML = "";
  setTableYieldProbe(null);
});

describe("before the grammar: GFM reads an id under the last row as a row", () => {
  test("the id line is in the table and a format turns it into a cell", () => {
    const v = makeView(DIRECT, "| 1", false);
    expect(tableContextAt(v.state)?.table.rows.map((r) => r[0])).toEqual(["1", "3", "^sales-q3"]);
    runTableCommand(v, "table.format");
    expect(lines(v)).toContain("| ^sales-q3 |     |");
  });
  test("after a blank line it was never part of the table", () => {
    const v = makeView(SPACED, "| 1", false);
    expect(tableContextAt(v.state)?.table.rows).toHaveLength(2);
  });
});

const EDITS: TableCommandId[] = (Object.keys(tableCommands) as TableCommandId[]).filter(
  (id) => id !== "table.delete" && id !== "table.toggleSource",
);

// `spaced` without the grammar is what the editor did before it: the blank line alone kept the id.
describe.each([
  ["spaced", true],
  ["spaced", false],
  ["direct", true],
] as const)("an id %s (grammar %s) keeps its line", (form, grammar) => {
  const doc = form === "spaced" ? SPACED : DIRECT;
  const make = (d: string, at: string) => makeView(d, at, grammar);

  test("the id is no row of the table", () => {
    const v = make(doc, "| 1");
    expect(tableContextAt(v.state)?.table.rows).toEqual([
      ["1", "2"],
      ["3", "4"],
    ]);
  });

  test.each(EDITS)("%s, from the first and the last row", (id) => {
    for (const at of ["| 1", "| 3"]) {
      const v = make(doc, at);
      expect(runTableCommand(v, id)).toBe(true);
      expectIdKept(v, form);
    }
  });

  test("Tab in the last cell appends the row above the id", () => {
    const v = make(doc, "| 4");
    key(v, "Tab");
    expect(tableContextAt(v.state)?.table.rows).toHaveLength(3);
    expectIdKept(v, form);
  });

  test("Enter on the last row appends a row; on an empty last row it leaves the table", () => {
    const v = make(doc, "| 3");
    key(v, "Enter");
    expect(tableContextAt(v.state)?.table.rows).toHaveLength(3);
    expectIdKept(v, form);
    key(v, "Enter"); // the new row is empty: it goes and the caret leaves the table, below the id
    expectIdKept(v, form, ["", "", "After"]);
    expect(tableContextAt(v.state)).toBeNull();
  });

  test("leaving the table puts the caret below the id, never between the table and it", () => {
    const v = make(doc, "| 3");
    const ctx = tableContextAt(v.state)!;
    v.dispatch(v.state.update(exitTable(v.state, ctx, ctx.table)));
    expectIdKept(v, form, ["", "", "After"]);
    const caretLine = v.state.doc.lineAt(v.state.selection.main.head).number;
    expect(caretLine).toBeGreaterThan(lines(v).indexOf("^sales-q3") + 1);
  });

  test("a pasted grid that grows the table keeps the id under it", () => {
    const v = make(doc, "| 3");
    const ctx = tableContextAt(v.state)!;
    v.dispatch(
      v.state.update(
        pasteIntoTable(v.state, ctx, [
          ["x", "y", "z"],
          ["q", "r", "s"],
        ]),
      ),
    );
    expect(tableContextAt(v.state)?.table.rows).toHaveLength(3);
    expectIdKept(v, form);
  });

  test("format on leave keeps the id", async () => {
    const v = make(doc.replace("| 1   |", "| 1 |"), "| 1");
    v.dispatch({ changes: { from: v.state.selection.main.head, insert: "x" } });
    v.dispatch({ selection: { anchor: text(v).length } });
    await Promise.resolve();
    expect(lines(v)).toContain("| 1x  | 2   |");
    expectIdKept(v, form);
  });

  test("deleting the table takes its id with it", () => {
    const v = make(doc, "| 1");
    runTableCommand(v, "table.delete");
    expect(text(v)).toBe("Intro\n\n\nAfter");
  });
});

describe("an id that names something else is left alone", () => {
  test.each([
    ["a quoted table", "> Callout\n> | a |\n> | - |\n> | 1 |\n\n^callout-id\n\nAfter"],
    ["a table in a list item", "- item\n\n  | a |\n  | - |\n  | 1 |\n\n^list-id\n\nAfter"],
    // The id sits inside the item, right after the table: only a top-level table is named.
    [
      "a table with an id in its list item",
      "- item\n\n  | a |\n  | - |\n  | 1 |\n\n  ^in-item\n\nAfter",
    ],
  ])("deleting %s keeps the id of its container", (_name, doc) => {
    const v = makeView(doc, "| 1");
    expect(tableContextAt(v.state)).not.toBeNull();
    const id = lines(v).find((l) => l.trim().startsWith("^"))!;
    runTableCommand(v, "table.delete");
    expect(lines(v)).toContain(id);
    expect(text(v)).not.toContain("| a");
  });
});

describe("a code fence right after the id", () => {
  const FENCED = "Intro\n\n| a |\n| - |\n| 1 |\n\n^t\n```\ncode\n```";
  test("the id still names the table: delete takes it, leaving puts the caret below it", () => {
    const d = makeView(FENCED, "| 1");
    runTableCommand(d, "table.delete");
    expect(text(d)).toBe("Intro\n\n```\ncode\n```");
    const e = makeView(FENCED, "| 1");
    const ctx = tableContextAt(e.state)!;
    e.dispatch(e.state.update(exitTable(e.state, ctx, ctx.table)));
    const caret = e.state.doc.lineAt(e.state.selection.main.head).number;
    expect(caret).toBeGreaterThan(lines(e).indexOf("^t") + 1);
    expect(lines(e)).toContain("^t");
  });
});

describe("the grammar cuts a table only at an id that stands alone", () => {
  test("an id glued between rows stays a row", () => {
    const v = makeView("| a |\n| - |\n^abc\n| 2 |\n\nAfter", "| 2");
    expect(tableContextAt(v.state)?.table.rows.map((r) => r[0])).toEqual(["^abc", "2"]);
  });
  test("a paragraph with a delimiter-like line is not cut", () => {
    const v = makeView("text\n|---|---|\n^abc\n\nAfter", "text");
    expect(tableContextAt(v.state)).toBeNull();
  });
});

describe("leaving the rendered table below", () => {
  test("steps past an id written directly under the last row", () => {
    const v = makeView(DIRECT, "Intro", true, true);
    const widget = v.contentDOM.querySelector<HTMLElement>(".cm-table-widget")!;
    const last = widget.querySelector<HTMLElement>(
      '[data-row="1"][data-col="0"] .cm-table-cell-text',
    )!;
    last.focus();
    last.dispatchEvent(new FocusEvent("focusin", { bubbles: true }));
    last.dispatchEvent(
      new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true, cancelable: true }),
    );
    const line = v.state.doc.lineAt(v.state.selection.main.head);
    expect(line.number).toBeGreaterThan(lines(v).indexOf("^sales-q3") + 1);
    expectIdKept(v, "direct");
  });
});
