// @vitest-environment jsdom
// Footnotes in the live editor (ADR 2026-12-07, SPECs/footnotes-spec.md): the Lezer nodes, the one
// StateField (superscripts, collapsed definitions, the Footnotes section), reveal, Find, the jumps,
// the hover card and Insert footnote. Real `EditorView`s, the production extension pieces.
import { afterEach, describe, expect, test, vi } from "vite-plus/test";
import { EditorSelection, EditorState } from "@codemirror/state";
import { markdown } from "@codemirror/lang-markdown";
import { ensureSyntaxTree, syntaxTree } from "@codemirror/language";
import { history, undo } from "@codemirror/commands";
import { EditorView } from "@codemirror/view";
import { GFM, parser } from "@lezer/markdown";
import {
  defaultHideExtensions,
  prosemarkMarkdownSyntaxExtensions,
} from "../src/lib/prosemark-core/main";
import { calloutField } from "../src/components/editor-area/callout-decorations";
import {
  footnoteDecorations,
  footnoteField,
} from "../src/components/editor-area/footnote-decorations";
import {
  __testFootnoteNavigation,
  footnoteNavigation,
} from "../src/components/editor-area/footnote-navigation";
import { editorSearchExtensions } from "../src/components/editor-area/editor-search-extensions";
import {
  applyEditorSearchQuery,
  findNextMatch,
} from "../src/components/editor-area/editor-search-store";
import {
  insertFootnote,
  runEditorCommand,
} from "../src/components/editor-area/markdown-formatting";
import { insertFootnoteSpec } from "../src/lib/footnotes/insert";
import { footnoteMarkdownSyntaxExtension } from "../src/lib/prosemark-core/markdown/footnotes";
import { scanFootnotes } from "../src/lib/footnotes/scan";
import { katexLibrary } from "../src/components/editor-area/katex-loader";
import { withFullParse } from "./helpers/parsed-state";

const scroll = vi.hoisted(() => ({ into: vi.fn(), safeTop: vi.fn() }));
vi.mock("../src/lib/scroll-into", async (orig) => ({
  ...(await orig<typeof import("../src/lib/scroll-into")>()),
  scrollIntoScroller: scroll.into,
}));
vi.mock("../src/components/editor-area/editor-scroll", async (orig) => ({
  ...(await orig<typeof import("../src/components/editor-area/editor-scroll")>()),
  scrollPosToSafeTop: scroll.safeTop,
}));

const views: EditorView[] = [];
afterEach(() => {
  for (const v of views.splice(0)) v.destroy();
  document.body.innerHTML = "";
  scroll.into.mockClear();
  scroll.safeTop.mockClear();
});

const NOTE = "/v/note.md";

/** `marked` with `|` as the caret (none: 0), mounted in a scrolling box so jumps find a scroller. */
function mount(marked: string, extra: readonly import("@codemirror/state").Extension[] = []) {
  const caret = Math.max(0, marked.indexOf("|"));
  const state = withFullParse(
    EditorState.create({
      doc: marked.replace("|", ""),
      selection: EditorSelection.single(caret),
      extensions: [
        markdown({ extensions: [GFM, prosemarkMarkdownSyntaxExtensions] }),
        defaultHideExtensions,
        history(),
        footnoteDecorations(),
        footnoteNavigation(),
        ...extra,
      ],
    }),
  );
  const box = document.createElement("div");
  box.style.overflowY = "auto";
  document.body.append(box);
  const view = new EditorView({ state, parent: box });
  views.push(view);
  return view;
}

const select = (view: EditorView, anchor: number, head = anchor) =>
  view.dispatch({ selection: EditorSelection.single(anchor, head) });
const at = (view: EditorView, needle: string, off = 0) =>
  view.state.doc.toString().indexOf(needle) + off;
const sups = (view: EditorView) =>
  [...view.dom.querySelectorAll<HTMLElement>("sup.cm-footnote-ref")].map((e) => e.textContent);
const section = (view: EditorView) => view.dom.querySelector<HTMLElement>("section.cm-footnotes");
/** An entry's text without its back arrows. */
const textOf = (el: Element | null | undefined) =>
  el?.textContent?.replace(/\u21a9( [a-z]+)?/g, "") ?? null;
const entries = (view: EditorView) => [
  ...view.dom.querySelectorAll<HTMLElement>("li.cm-footnote-entry"),
];
const hidden = (view: EditorView) => {
  const out: { from: number; to: number }[] = [];
  view.state.field(footnoteField).atomic.between(0, view.state.doc.length, (from, to) => {
    out.push({ from, to });
  });
  return out;
};
const click = (el: Element, init: MouseEventInit = {}) =>
  el.dispatchEvent(
    new MouseEvent("click", { bubbles: true, cancelable: true, button: 0, ...init }),
  );

const DOC = "Claim[^1] and more[^note].\n\n[^1]: Smith 2020\n[^note]: A *note*";

describe("the parse", () => {
  test("references, inline footnotes and definitions are nodes", () => {
    const view = mount("a[^1] b ^[aside **x**] c\n\n[^1]: text\n\n    second");
    const names: string[] = [];
    syntaxTree(view.state).iterate({ enter: (n) => void names.push(n.name) });
    expect(names).toContain("FootnoteReference");
    expect(names).toContain("InlineFootnote");
    expect(names).toContain("FootnoteDefinition");
    expect(names).toContain("StrongEmphasis"); // inline Markdown inside `^[...]` is parsed
    const items = scanFootnotes(view.state);
    expect(items.map((i) => i.kind)).toEqual(["reference", "inline", "definition"]);
    const definition = items[2]!;
    // the continuation line belongs to the definition
    expect(view.state.sliceDoc(definition.from, definition.to)).toBe("[^1]: text\n\n    second");
  });

  test("a deeply nested inline footnote does not exhaust the stack and does not nest", () => {
    const depth = 10_000;
    const view = mount(`a ${"^[".repeat(depth)}x${"]".repeat(depth)}`);
    const items = scanFootnotes(view.state);
    expect(items.map((i) => i.kind)).toEqual(["inline"]);
    let inlines = 0;
    syntaxTree(view.state).iterate({
      enter: (n) => void (n.name === "InlineFootnote" && inlines++),
    });
    expect(inlines).toBe(1);
  });

  test("a paragraph of unfinished `^[` is parsed in linear time", () => {
    const started = performance.now();
    parser.configure([GFM, footnoteMarkdownSyntaxExtension]).parse("^[a ".repeat(20_000));
    // quadratic rescans took seconds; the margin is for a loaded runner
    expect(performance.now() - started).toBeLessThan(1000);
  });

  test("`[^1]` in code, math, a wiki link or with a space in the label is not a footnote", () => {
    const view = mount("`[^1]` and $[^1]$ and [[^x]] and [^two words] and \\[^1]");
    expect(scanFootnotes(view.state)).toEqual([]);
  });

  test("a reference in a table cell numbers its footnote; the table draws the cell, so no widget", () => {
    const view = mount(
      "| a | b |\n| - | - |\n| x[^t] | y |\n\nBody[^1].\n\n[^t]: in table\n[^1]: one",
    );
    const { model } = view.state.field(footnoteField);
    expect(model.refs.map((r) => r.entry)).toEqual([0, 1]);
    expect(model.unused).toEqual([]);
    expect(sups(view)).toEqual(["2"]); // only the body reference is drawn here
    expect(entries(view).map((e) => textOf(e.querySelector(".cm-footnote-text")))).toEqual([
      "in table",
      "one",
    ]);
  });

  test("an unindented line after a list item's text is not a definition, so one paragraph stays", () => {
    const view = mount("- item\n[^1]: x");
    const names: string[] = [];
    syntaxTree(view.state).iterate({ enter: (n) => void names.push(n.name) });
    expect(names).not.toContain("FootnoteDefinition");
    expect(names.filter((n) => n === "Paragraph")).toHaveLength(1);
  });

  test("a definition ends at the first unindented line; the next definition starts without a blank line", () => {
    const view = mount("[^1]: one\n[^2]: two\nlazy\n\nafter");
    const items = scanFootnotes(view.state);
    expect(items.map((i) => view.state.sliceDoc(i.from, i.to))).toEqual([
      "[^1]: one",
      "[^2]: two\nlazy",
    ]);
  });

  test("a definition inside a quote", () => {
    const view = mount("> [^1]: quoted\n\ntext[^1]");
    expect(scanFootnotes(view.state).map((i) => i.kind)).toEqual(["definition", "reference"]);
  });
});

describe("numbers, collapse and the Footnotes section", () => {
  test("superscripts in first-use order; the definitions are collapsed; the section lists the entries", () => {
    const view = mount(DOC);
    expect(sups(view)).toEqual(["1", "2"]);
    expect(view.dom.textContent).not.toContain("[^1]");
    // each definition is its own collapsed block
    expect(hidden(view)).toEqual([
      { from: at(view, "[^1]: "), to: at(view, "[^note]: ") - 1 },
      { from: at(view, "[^note]: "), to: view.state.doc.length },
    ]);
    expect(section(view)?.querySelector(".cm-footnotes-title")?.textContent).toBe("Footnotes");
    expect(entries(view).map((e) => textOf(e.querySelector(".cm-footnote-text")))).toEqual([
      "Smith 2020",
      "A note",
    ]);
    expect(entries(view)[1]!.querySelector("em")?.textContent).toBe("note"); // rendered, not raw
  });

  test("a label used twice shows the same number, and the entry has one back link per use", () => {
    const view = mount("A[^s] and B[^s].\n\n[^s]: Source");
    expect(sups(view)).toEqual(["1", "1"]);
    const back = [...view.dom.querySelectorAll(".cm-footnote-backref")];
    expect(back.map((b) => b.textContent)).toEqual(["↩ a", "↩ b"]);
    expect(back.map((b) => b.getAttribute("data-footnote-ref"))).toEqual(["0", "1"]);
  });

  test("one use gives a plain back arrow", () => {
    const view = mount("A[^1].\n\n[^1]: Source");
    expect(view.dom.querySelector(".cm-footnote-backref")?.textContent).toBe("↩");
  });

  test("textual labels are numbered by first use, matched case-insensitively", () => {
    const view = mount("A[^smith-2020] B[^Note].\n\n[^NOTE]: n\n[^Smith-2020]: s");
    expect(sups(view)).toEqual(["1", "2"]);
    expect(entries(view).map((e) => textOf(e.querySelector(".cm-footnote-text")))).toEqual([
      "s",
      "n",
    ]);
  });

  test("an inline footnote is a number; its entry renders the aside with a clickable wiki link", () => {
    const view = mount("A^[An aside with [[Other note]]] and B[^1].\n\n[^1]: x");
    expect(sups(view)).toEqual(["1", "2"]);
    const link = entries(view)[0]!.querySelector<HTMLElement>(".cm-wiki-link");
    expect(link?.dataset.wikiTarget).toBe("Other note");
    expect(link?.textContent).toBe("Other note");
  });

  test("a reference with no definition stays as written, styled as broken", () => {
    const view = mount("A[^x] b.");
    expect(sups(view)).toEqual([]);
    expect(view.dom.querySelector(".cm-footnote-broken")?.textContent).toBe("[^x]");
    expect(section(view)).toBeNull();
  });

  test("a definition no one references is listed after the numbered entries, unnumbered, marked unused", () => {
    const view = mount("A[^1].\n\n[^1]: used\n[^u]: lonely");
    const all = entries(view);
    expect(all.map((e) => e.classList.contains("cm-footnote-unused"))).toEqual([false, true]);
    expect(all[1]!.textContent).toContain("lonely");
    expect(all[1]!.querySelector(".cm-footnote-label")?.textContent).toBe("[^u]");
    expect(sups(view)).toEqual(["1"]);
  });

  test("a note with only unused definitions still gets the section", () => {
    const view = mount("text\n\n[^u]: lonely");
    expect(section(view)).not.toBeNull();
    expect(entries(view)).toHaveLength(1);
  });

  test("a label defined twice shows the first definition", () => {
    const view = mount("A[^1].\n\n[^1]: first\n[^1]: second");
    expect(entries(view).map((e) => textOf(e.querySelector(".cm-footnote-text")))).toEqual([
      "first",
      "second",
    ]);
    expect(hidden(view)).toHaveLength(2); // the shadowed one collapses too
    // ...and is listed after the numbered entries, marked, so its text is visible somewhere
    const duplicate = entries(view)[1]!;
    expect(duplicate.classList.contains("cm-footnote-duplicate")).toBe(true);
    expect(duplicate.textContent).toContain("second");
    expect(duplicate.textContent).toContain("duplicate");
    click(duplicate.querySelector(".cm-footnote-text")!);
    expect(view.state.selection.main.head).toBe(at(view, "second"));
  });

  test("a multi-paragraph definition collapses as one and renders paragraph by paragraph", () => {
    const view = mount("A[^1].\n\n[^1]: One\n\n    Two with `code`\n\nafter");
    expect(hidden(view)).toEqual([
      { from: at(view, "[^1]: "), to: at(view, "Two with") + "Two with `code`".length },
    ]);
    const paragraphs = [...entries(view)[0]!.querySelectorAll("p")];
    expect(paragraphs.map((p) => p.textContent?.replace(/↩/g, ""))).toEqual([
      "One",
      "Two with code",
    ]);
    expect(paragraphs[1]!.querySelector("code")?.textContent).toBe("code");
  });

  test("blank lines between definitions collapse with them, so a run leaves no gaps", () => {
    const view = mount("A[^1] B[^2].\n\n[^1]: one\n\n\n[^2]: two");
    const [a, b] = hidden(view);
    expect(a).toEqual({ from: at(view, "[^1]: "), to: at(view, "[^2]: ") - 1 });
    expect(b).toEqual({ from: at(view, "[^2]: "), to: view.state.doc.length });
  });

  test("quote marks alone between quoted definitions collapse with them: no uncovered line", () => {
    const view = mount("A[^1] B[^2].\n\n> [^1]: one\n>\n> [^2]: two");
    const [a, b] = hidden(view);
    expect(a).toEqual({ from: at(view, "> [^1]"), to: at(view, "> [^2]") - 1 });
    expect(b!.to).toBe(view.state.doc.length);
  });

  test("a footnote's own text shows nested footnotes as written", () => {
    const view = mount("A[^1].\n\n[^1]: see [^2] and ^[x]\n[^2]: two");
    expect(entries(view)[0]!.querySelector(".cm-footnote-text")?.textContent).toContain("[^2]");
    expect(sups(view)).toEqual(["1"]);
  });

  test("the section's estimated height follows its entry count", () => {
    const small = mount("A[^1].\n\n[^1]: x");
    const big = mount("A[^1][^2][^3].\n\n[^1]: x\n[^2]: y\n[^3]: z");
    const height = (v: EditorView) => {
      let h = 0;
      v.state.field(footnoteField).decorations.between(0, v.state.doc.length, (_f, _t, d) => {
        const w = d.spec.widget as { estimatedHeight?: number } | undefined;
        if (w?.estimatedHeight) h = w.estimatedHeight;
      });
      return h;
    };
    expect(height(big)).toBeGreaterThan(height(small));
  });

  test("a reference in a heading is a number", () => {
    const view = mount("# Title[^1]\n\n[^1]: x");
    expect(sups(view)).toEqual(["1"]);
  });
});

describe("reveal", () => {
  test("the caret in a definition shows its raw lines, styled; moving away collapses it again", () => {
    const view = mount(DOC);
    select(view, at(view, "Smith"));
    // only the definition the caret is in shows
    expect(hidden(view).map((r) => r.from)).toEqual([at(view, "[^note]: ")]);
    expect(view.dom.textContent).toContain("[^1]: Smith 2020");
    expect(view.dom.querySelectorAll(".cm-footnote-def-line").length).toBeGreaterThan(0);
    select(view, 0);
    expect(hidden(view)).toHaveLength(2);
  });

  test("a selection touching a reference shows its source; the others stay numbers", () => {
    const view = mount("A[^1] B[^2].\n\n[^1]: a\n[^2]: b");
    select(view, at(view, "[^1]", 2));
    expect(sups(view)).toEqual(["2"]);
    expect(view.dom.textContent).toContain("[^1]");
  });

  test("a Find hit inside a collapsed definition reveals it", () => {
    const view = mount(DOC, [editorSearchExtensions]);
    expect(hidden(view)).toHaveLength(2);
    applyEditorSearchQuery(view, "Smith", "");
    findNextMatch(view);
    expect(view.state.sliceDoc(view.state.selection.main.from, view.state.selection.main.to)).toBe(
      "Smith",
    );
    expect(hidden(view).map((r) => r.from)).toEqual([at(view, "[^note]: ")]);
    expect(view.dom.textContent).toContain("[^1]: Smith 2020");
  });

  test("a definition on a line that holds something else (a list item) is never collapsed", () => {
    const view = mount("A[^1].\n\n- [^1]: in a list");
    // not a definition at all (it sits in a list item): the text stays, the reference is broken
    expect(hidden(view)).toEqual([]);
    expect(view.dom.textContent).toContain("in a list");
  });
});

describe("a definition inside a callout", () => {
  test("collapses with its quote prefix and the callout field and the footnote field coexist", () => {
    const view = mount("A[^1]\n\n> [!note] Title\n> body\n> [^1]: in the callout\n\nafter", [
      calloutField(() => NOTE),
    ]);
    expect(hidden(view)).toEqual([
      { from: at(view, "> [^1]"), to: at(view, "callout\n") + "callout".length },
    ]);
    expect(view.dom.textContent).not.toContain("in the callout\n");
    expect(entries(view)[0]!.querySelector(".cm-footnote-text")?.textContent).toContain(
      "in the callout",
    );
    select(view, at(view, "in the callout"));
    expect(hidden(view)).toEqual([]);
  });
});

describe("jumping", () => {
  test("clicking a reference scrolls to its entry", () => {
    const view = mount(DOC);
    click(view.dom.querySelector("sup.cm-footnote-ref")!);
    expect(scroll.into).toHaveBeenCalledTimes(1);
    const [el] = scroll.into.mock.calls[0]!;
    expect((el as HTMLElement).getAttribute("data-footnote-entry")).toBe("0");
  });

  test("a middle click and Cmd/Ctrl+click do the same as a plain click, in the same note", () => {
    const view = mount(DOC);
    const sup = view.dom.querySelectorAll("sup.cm-footnote-ref")[1]!;
    sup.dispatchEvent(new MouseEvent("auxclick", { bubbles: true, cancelable: true, button: 1 }));
    click(sup, { metaKey: true, ctrlKey: true });
    expect(scroll.into).toHaveBeenCalledTimes(2);
    for (const [el] of scroll.into.mock.calls) {
      expect((el as HTMLElement).getAttribute("data-footnote-entry")).toBe("1");
    }
  });

  test("a back arrow goes to its own reference", () => {
    const view = mount("A[^s] and B[^s].\n\n[^s]: Source");
    const back = view.dom.querySelectorAll(".cm-footnote-backref");
    click(back[1]!);
    expect(scroll.safeTop).toHaveBeenCalledTimes(1);
    expect(scroll.safeTop.mock.calls[0]![2]).toBe(at(view, "[^s]", 0) + "[^s] and B".length);
  });

  test("clicking an entry's text puts the caret at the start of its definition's text", () => {
    const view = mount(DOC);
    click(entries(view)[1]!.querySelector(".cm-footnote-text")!);
    expect(view.state.selection.main.head).toBe(at(view, "A *note*"));
    // revealed for editing; the other definition stays collapsed
    expect(hidden(view).map((r) => r.from)).toEqual([at(view, "[^1]: ")]);
  });

  test("clicking an unused entry edits its definition too", () => {
    const view = mount("text\n\n[^u]: lonely");
    click(entries(view)[0]!.querySelector(".cm-footnote-text")!);
    expect(view.state.selection.main.head).toBe(at(view, "lonely"));
  });

  test("a link inside an entry is left to the editor's link handlers: no caret move", () => {
    const view = mount("A[^1].\n\n[^1]: see [[Other]]");
    select(view, 0);
    click(entries(view)[0]!.querySelector(".cm-wiki-link")!);
    expect(view.state.selection.main.head).toBe(0);
  });
});

describe("the hover card", () => {
  const card = (view: EditorView, pos: number, side: -1 | 1 = 1) => {
    const tooltip = __testFootnoteNavigation.footnoteTooltip(view, pos, side);
    return tooltip && { tooltip, view: tooltip.create(view) };
  };

  test("shows the rendered text of the footnote under a reference", () => {
    const view = mount("A[^1].\n\n[^1]: **Bold** and `code` and [site](https://example.com)");
    const hit = card(view, at(view, "[^1]", 2))!;
    expect(hit.tooltip.pos).toBe(1);
    const dom = hit.view.dom;
    expect(dom.className).toContain("cm-tooltip-footnote");
    expect(dom.querySelector("strong")?.textContent).toBe("Bold");
    expect(dom.querySelector("code")?.textContent).toBe("code");
    expect(dom.querySelector<HTMLElement>(".cm-rendered-link")?.dataset.href).toBe(
      "https://example.com",
    );
  });

  test("none over a reference with no definition or over plain text", () => {
    const view = mount("A[^x] and text");
    expect(card(view, 2)).toBeNull();
    expect(card(view, 10)).toBeNull();
  });

  test("between two adjacent references the side decides", () => {
    const view = mount("A[^1][^2].\n\n[^1]: one\n[^2]: two");
    const between = at(view, "[^2]");
    expect(card(view, between, -1)!.view.dom.textContent).toBe("one");
    expect(card(view, between, 1)!.view.dom.textContent).toBe("two");
  });
});

describe("footnote text", () => {
  test("raw HTML in a footnote is text, never markup", () => {
    const view = mount('A[^1].\n\n[^1]: <img src=x onerror="alert(1)"> and <b>bold</b>');
    const text = entries(view)[0]!.querySelector(".cm-footnote-text")!;
    expect(text.querySelector("img, b")).toBeNull();
    expect(text.textContent).toContain('<img src=x onerror="alert(1)">');
  });

  test("a Markdown link carries its href, a #tag is a pill, an escape shows the character", () => {
    const view = mount("A[^1].\n\n[^1]: [a](dir/Note.md) #idea \\*star\\*");
    const text = entries(view)[0]!.querySelector(".cm-footnote-text")!;
    expect(text.querySelector<HTMLElement>(".cm-rendered-link")?.dataset.href).toBe("dir/Note.md");
    expect(text.querySelector<HTMLElement>(".cm-tag-pill")?.dataset.tag).toBe("idea");
    expect(text.textContent).toContain("*star*");
  });

  test("an entity shows the character it stands for", () => {
    const view = mount("A[^1].\n\n[^1]: a &amp; b &lt;i&gt; &#x41; &copy;");
    const text = entries(view)[0]!.querySelector(".cm-footnote-text")!;
    expect(text.textContent).toContain("a & b <i> A &copy;"); // an unknown name stays as written
    expect(text.querySelector("i")).toBeNull();
  });

  test("math shows its source until KaTeX is in, then the render", async () => {
    const view = mount("A[^1].\n\n[^1]: area $x^2$");
    const math = entries(view)[0]!.querySelector<HTMLElement>(".cm-footnote-math")!;
    await katexLibrary.load();
    await vi.waitFor(() => expect(math.querySelector(".katex")).not.toBeNull());
    expect(math.classList.contains("cm-math-pending")).toBe(false);
  });
});

describe("the Footnotes section after an edit", () => {
  test("an aside turned into a definition with the same text is rendered as the definition", () => {
    const view = mount("A^[1. item]");
    expect(entries(view)[0]!.querySelector(".cm-footnote-raw")).toBeNull();
    view.dispatch({
      changes: { from: 0, to: view.state.doc.length, insert: "A[^1]\n\n[^1]: 1. item" },
    });
    // the definition's list is shown as its source text (a raw block), not the aside's inline text
    expect(entries(view)[0]!.querySelector(".cm-footnote-raw")).not.toBeNull();
  });
});

describe("Insert footnote", () => {
  test("writes the next free number at the caret and its definition at the end, caret inside it", () => {
    const view = mount("Some |text.\n\n[^1]: one\n[^3]: three");
    runEditorCommand(view, "insert.footnote");
    expect(view.state.doc.toString()).toBe("Some [^2]text.\n\n[^1]: one\n[^3]: three\n[^2]: ");
    expect(view.state.selection.main.head).toBe(view.state.doc.length);
  });

  test("after a blank line when the note does not end with definitions", () => {
    const view = mount("Body|");
    runEditorCommand(view, "insert.footnote");
    expect(view.state.doc.toString()).toBe("Body[^1]\n\n[^1]: ");
    const trailing = mount("Body|\n");
    runEditorCommand(trailing, "insert.footnote");
    expect(trailing.state.doc.toString()).toBe("Body[^1]\n\n[^1]: ");
    const blank = mount("Body|\n\n");
    runEditorCommand(blank, "insert.footnote");
    expect(blank.state.doc.toString()).toBe("Body[^1]\n\n[^1]: ");
  });

  test("a number used only as a definition or a text label is skipped", () => {
    const view = mount("a|\n\n[^1]: x\n");
    runEditorCommand(view, "insert.footnote");
    expect(view.state.doc.toString()).toContain("[^2]: ");
  });

  test("with a selection the reference goes after it", () => {
    const view = mount("Say hello now");
    select(view, 4, 9);
    runEditorCommand(view, "insert.footnote");
    expect(view.state.doc.toString().startsWith("Say hello[^1] now")).toBe(true);
  });

  test("is one undo step", () => {
    const view = mount("Body|");
    const before = view.state.doc.toString();
    insertFootnote({ state: view.state, dispatch: (tr) => view.dispatch(tr) });
    expect(view.state.doc.toString()).not.toBe(before);
    undo(view);
    expect(view.state.doc.toString()).toBe(before);
  });

  test("the new definition is revealed (the caret is in it) and the note stays valid", () => {
    const view = mount("Body|");
    runEditorCommand(view, "insert.footnote");
    expect(hidden(view)).toEqual([]);
    expect(sups(view)).toEqual(["1"]);
  });
});

describe("a note that is only partly parsed", () => {
  const big = () => {
    const filler = "Lorem ipsum dolor sit amet, consectetur.\n\n".repeat(50_000);
    return `Start[^1] and [^2] here.\n\n${filler}[^2]: second\n`;
  };
  const longState = (extra: readonly import("@codemirror/state").Extension[] = []) =>
    EditorState.create({
      doc: big(),
      extensions: [
        markdown({ extensions: [GFM, prosemarkMarkdownSyntaxExtensions] }),
        defaultHideExtensions,
        ...extra,
      ],
    });

  test("Insert footnote reads the text when the tree does not reach the end, so no label is reused", () => {
    const state = longState();
    expect(syntaxTree(state).length).toBeLessThan(state.doc.length); // the case under test
    const spec = insertFootnoteSpec(state) as unknown as { changes: { insert: string }[] };
    // `[^1]` and `[^2]` are written (the second only past the parsed part)
    expect(spec.changes[0]!.insert).toBe("[^3]");
    expect(spec.changes[1]!.insert).toContain("[^3]: ");
  });

  test("Insert footnote uses the tree that finished in time, not the state's partial one", () => {
    const state = longState();
    expect(syntaxTree(state).length).toBeLessThan(state.doc.length);
    // the parse completes (in the parse context) but the state keeps its partial tree
    ensureSyntaxTree(state, state.doc.length, 60_000);
    expect(syntaxTree(state).length).toBeLessThan(state.doc.length);
    const spec = insertFootnoteSpec(state) as unknown as { changes: { insert: string }[] };
    expect(spec.changes[0]!.insert).toBe("[^3]");
    // the note ends with a definition (on its own line), so no blank line is added before the new one
    expect(spec.changes[1]!.insert).toBe("[^3]: ");
  });

  test("a reference whose definition may be in the unparsed part is pending, not broken", () => {
    const state = longState([footnoteDecorations()]);
    expect(syntaxTree(state).length).toBeLessThan(state.doc.length);
    const classes: string[] = [];
    state.field(footnoteField).decorations.between(0, 40, (_f, _t, d) => {
      const cls = (d.spec as { class?: string }).class;
      if (cls) classes.push(cls);
    });
    expect(classes.some((c) => c.includes("cm-footnote-pending"))).toBe(true);
    expect(classes.some((c) => c.includes("cm-footnote-broken"))).toBe(false);
  });
});
