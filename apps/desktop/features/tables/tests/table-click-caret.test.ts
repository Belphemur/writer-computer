// @vitest-environment jsdom
// A click in a cell puts the caret where it landed. The cell shows rendered markdown until it is
// focused, then its source: the point is read from the rendered text at the press and mapped to a
// source offset, because hidden syntax (`**`, a link target, an escape) takes no rendered character.
import { history } from "@codemirror/commands";
import { markdown } from "@codemirror/lang-markdown";
import { ensureSyntaxTree } from "@codemirror/language";
import { EditorSelection, EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { GFM } from "@lezer/markdown";
import { afterEach, describe, expect, test, vi } from "vite-plus/test";

import { tableDecorations } from "../web/table-decorations";
import { sourceOffsetForRendered } from "../web/table-inline";
import { tableEditing } from "../web/table-editing";

describe("sourceOffsetForRendered", () => {
  test("an unknown entity stays literal, one source offset per character", () => {
    // "a &zzz; z": the entity is not decoded, so rendered offset 4 is source offset 4
    expect(sourceOffsetForRendered("a &zzz; z", 4)).toBe(4);
  });
  test("plain text is the same offset", () => {
    expect(sourceOffsetForRendered("hello world", 0)).toBe(0);
    expect(sourceOffsetForRendered("hello world", 5)).toBe(5);
  });

  test("a bold run hides its markers", () => {
    // Rendered "401 rest": the caret before "r" (4) is after the closing `**`, before "4" is inside.
    const md = "**401** rest";
    expect(sourceOffsetForRendered(md, 0)).toBe(2);
    expect(sourceOffsetForRendered(md, 1)).toBe(3);
    expect(sourceOffsetForRendered(md, 3)).toBe(7);
    expect(sourceOffsetForRendered(md, 4)).toBe(8);
  });

  test("a link shows only its label", () => {
    const md = "see [docs](https://x.test/a) now";
    // Rendered "see docs now": "now" starts at 9.
    expect(sourceOffsetForRendered(md, 4)).toBe(5);
    expect(sourceOffsetForRendered(md, 9)).toBe(md.indexOf("now"));
  });

  test("an escape hides its backslash and a wiki alias its target", () => {
    expect(sourceOffsetForRendered("a\\|b", 2)).toBe(3);
    const md = "[[note|Alias]] x";
    expect(sourceOffsetForRendered(md, 1)).toBe(md.indexOf("lias"));
  });

  test("a wrapped long cell maps every offset past its first line too", () => {
    const md = `${"word ".repeat(30)}**401** end`;
    const rendered = md.replace(/\*\*/g, "");
    for (const at of [0, 40, 100, 150, 154, rendered.length - 1]) {
      const src = sourceOffsetForRendered(md, at);
      expect(md.replace(/\*\*/g, "").slice(at, at + 1)).toBe(md.slice(src, src + 1));
    }
  });

  test("past the end of the text is the end of the source", () => {
    expect(sourceOffsetForRendered("**a**", 1)).toBe(5);
    expect(sourceOffsetForRendered("**a**", 99)).toBe(5);
    expect(sourceOffsetForRendered("", 0)).toBe(0);
  });
});

const T = ["| A | B |", "| --- | --- |", "| plain text here | **401** then more |"].join("\n");
const DOC = `before\n\n${T}\n\nafter`;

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
  delete (document as { caretPositionFromPoint?: unknown }).caretPositionFromPoint;
});

const cellText = (v: EditorView, col: number) =>
  v.contentDOM.querySelector<HTMLElement>(`[data-row="0"][data-col="${col}"] .cm-table-cell-text`)!;

/** A press at a point whose caret position is (`node`, `offset`), then the focus it causes. */
function press(text: HTMLElement, hit: { node: Node; offset: number } | null) {
  (document as unknown as { caretPositionFromPoint: unknown }).caretPositionFromPoint = () =>
    hit && { offsetNode: hit.node, offset: hit.offset };
  text.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 0 }));
  text.focus();
  text.dispatchEvent(new FocusEvent("focusin", { bubbles: true }));
}

/** The browser moving the focus from the cell to the editor (jsdom does not do it by itself). */
function editorTakesFocus(view: EditorView, text: HTMLElement) {
  text.dispatchEvent(new FocusEvent("focusout", { bubbles: true, relatedTarget: view.contentDOM }));
  text.blur();
}

/** The caret as (text before it) of the focused cell. */
function caretIn(text: HTMLElement): number {
  const sel = document.getSelection()!;
  const before = document.createRange();
  before.selectNodeContents(text);
  before.setEnd(sel.getRangeAt(0).endContainer, sel.getRangeAt(0).endOffset);
  return before.toString().length;
}

describe("clicking a cell", () => {
  test("in the middle of plain text puts the caret there", () => {
    const v = make();
    const text = cellText(v, 0);
    press(text, { node: text.firstChild!, offset: 6 });
    expect(text.textContent).toBe("plain text here");
    expect(caretIn(text)).toBe(6);
  });

  test("after a bold run counts the hidden markers", () => {
    const v = make();
    const text = cellText(v, 1);
    // Rendered "401 then more": between "401" and " then" is rendered offset 3, source offset 7.
    const strong = text.querySelector("strong")!;
    press(text, { node: strong.firstChild!, offset: 3 });
    expect(text.textContent).toBe("**401** then more");
    expect(caretIn(text)).toBe(7);
  });

  test("on the text after the bold run maps through the rendered offset", () => {
    const v = make();
    const text = cellText(v, 1);
    const tail = text.lastChild!; // " then more"
    press(text, { node: tail, offset: 6 }); // rendered 3 + 6 = 9: before "more"
    expect(caretIn(text)).toBe(text.textContent!.indexOf("more"));
  });

  test("the editor taking the focus and handing it back later keeps the caret", async () => {
    // Syncing the editor's selection to the cell moves the DOM focus to the editor; the table
    // plugin gives it back to the cell some 12 ms later, after the press is over. In a real
    // browser the second entry is the one that stays, so it must land where the press did (seen
    // in Chrome: the caret went to the end of the cell).
    const v = make();
    const text = cellText(v, 0);
    press(text, { node: text.firstChild!, offset: 6 });
    editorTakesFocus(v, text);
    await new Promise((resolve) => setTimeout(resolve, 15));
    text.focus();
    text.dispatchEvent(new FocusEvent("focusin", { bubbles: true }));
    expect(text.textContent).toBe("plain text here");
    expect(caretIn(text)).toBe(6);
  });

  test("a cell entered long after the editor took the focus starts at its end", async () => {
    const v = make();
    const text = cellText(v, 0);
    press(text, { node: text.firstChild!, offset: 6 });
    editorTakesFocus(v, text);
    await new Promise((resolve) => setTimeout(resolve, 350));
    text.focus();
    text.dispatchEvent(new FocusEvent("focusin", { bubbles: true }));
    expect(caretIn(text)).toBe("plain text here".length);
  });

  test("a caret that moved inside the cell is what the focus bounce hands back", async () => {
    // The press that enters the cell syncs the editor, the editor takes the focus and the plugin
    // hands it back. A click inside the cell in between moved the caret: it must not snap back to
    // the entry offset.
    const v = make();
    const text = cellText(v, 0);
    press(text, { node: text.firstChild!, offset: 12 });
    const sel = document.getSelection()!;
    sel.collapse(text.firstChild!, 3);
    document.dispatchEvent(new Event("selectionchange"));
    editorTakesFocus(v, text);
    await new Promise((resolve) => setTimeout(resolve, 15));
    text.focus();
    text.dispatchEvent(new FocusEvent("focusin", { bubbles: true }));
    expect(caretIn(text)).toBe(3);
  });

  test("in empty space (no text under the point) goes to the end", () => {
    const v = make();
    const text = cellText(v, 0);
    press(text, null);
    expect(caretIn(text)).toBe("plain text here".length);
  });

  test("a point outside the cell's text goes to the end", () => {
    const v = make();
    const text = cellText(v, 1);
    press(text, { node: document.body, offset: 0 });
    expect(caretIn(text)).toBe("**401** then more".length);
  });

  test("a keyboard focus after a cancelled press (no mouseup) does not reuse it", async () => {
    const v = make();
    const text = cellText(v, 0);
    (document as unknown as { caretPositionFromPoint: unknown }).caretPositionFromPoint = () => ({
      offsetNode: text.firstChild,
      offset: 3,
    });
    // The press happens but the focus it would cause is cancelled; no mouseup arrives.
    text.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 0 }));
    await new Promise((resolve) => setTimeout(resolve, 5));
    text.focus();
    text.dispatchEvent(new FocusEvent("focusin", { bubbles: true }));
    expect(caretIn(text)).toBe("plain text here".length);
  });

  test("a long run of text maps without spreading it into a call", () => {
    const md = `\\*${"a".repeat(200_000)}`;
    expect(sourceOffsetForRendered(md, 5)).toBe(6);
    expect(sourceOffsetForRendered(md, 200_000)).toBe(200_001);
  });
});

describe("clicking in a cell's padding", () => {
  // One text line, 40..58 vertically, in a cell whose padding reaches 30..68.
  const LINE = { top: 40, bottom: 58, left: 10, right: 110, width: 100, height: 18 };

  /** Presses at (x, y); returns the y the browser was asked about. */
  function pressAt(text: HTMLElement, y: number, rects: object[] = [LINE]): number {
    vi.spyOn(Range.prototype, "getClientRects").mockReturnValue(rects as never);
    let asked = NaN;
    (document as unknown as { caretPositionFromPoint: unknown }).caretPositionFromPoint = (
      _x: number,
      py: number,
    ) => {
      asked = py;
      return { offsetNode: text.firstChild, offset: 6 };
    };
    text.dispatchEvent(
      new MouseEvent("mousedown", { bubbles: true, button: 0, clientX: 50, clientY: y }),
    );
    return asked;
  }

  afterEach(() => vi.restoreAllMocks());

  test("a press below the last line asks the browser about that line", () => {
    const text = cellText(make(), 0);
    const asked = pressAt(text, 62);
    expect(asked).toBeGreaterThanOrEqual(LINE.top);
    expect(asked).toBeLessThanOrEqual(LINE.bottom);
  });

  test("a press above the first line asks the browser about that line", () => {
    const text = cellText(make(), 0);
    const asked = pressAt(text, 34);
    expect(asked).toBeGreaterThanOrEqual(LINE.top);
    expect(asked).toBeLessThanOrEqual(LINE.bottom);
  });

  test("the nearest line of a wrapped cell: first above it, last below it", () => {
    const lines = [LINE, { ...LINE, top: 58, bottom: 76 }];
    const text = cellText(make(), 0);
    expect(pressAt(text, 30, lines)).toBeLessThanOrEqual(58);
    expect(pressAt(text, 90, lines)).toBeGreaterThanOrEqual(58);
  });

  test("a press on the text, or with no text rects, is asked as it is", () => {
    const text = cellText(make(), 0);
    expect(pressAt(text, 50)).toBe(50);
    expect(pressAt(text, 62, [])).toBe(62);
  });

  test("the caret lands on the character the browser found, not the end of the cell", () => {
    const v = make();
    const text = cellText(v, 0);
    pressAt(text, 62);
    text.focus();
    text.dispatchEvent(new FocusEvent("focusin", { bubbles: true }));
    expect(caretIn(text)).toBe(6);
  });
});
