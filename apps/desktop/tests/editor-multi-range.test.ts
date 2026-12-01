// @vitest-environment jsdom
// Several ranges in one note: Cmd (macOS) / Ctrl (elsewhere) adds a range, the platform modifier
// the links use; a press on a link still opens the link and adds no range (link-activation spec).
import { markdown } from "@codemirror/lang-markdown";
import { EditorSelection, EditorState } from "@codemirror/state";
import { GFM } from "@lezer/markdown";
import { EditorView, drawSelection } from "@codemirror/view";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

const h = vi.hoisted(() => ({ newTab: vi.fn(), navigate: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), convertFileSrc: (p: string) => p }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("@/hooks/editor-api", async (orig) => ({
  ...(await orig<typeof import("@/hooks/editor-api")>()),
  openFileFromLink: h.newTab,
  navigateToFile: h.navigate,
}));

import { dragFreezeExtensions } from "@/components/editor-area/drag-selection-gate";
import { multiRangeSelection } from "@/components/editor-area/editor-extensions";
import { linkActivationExtension } from "@/lib/link-activation";
import { listExtension } from "@/lib/prosemark-core/list";
import { withFullParse } from "@tests/helpers/parsed-state";
import { dispatchMouse } from "@tests/helpers/events";

const views: EditorView[] = [];
afterEach(() => {
  for (const v of views.splice(0)) v.destroy();
  vi.restoreAllMocks();
  h.newTab.mockClear();
  document.body.replaceChildren();
});

function mount() {
  const parent = document.createElement("div");
  document.body.appendChild(parent);
  const view = new EditorView({
    parent,
    state: EditorState.create({
      doc: "alpha beta",
      extensions: [
        multiRangeSelection,
        linkActivationExtension((e) =>
          e.target instanceof Element && e.target.id === "link"
            ? { kind: "note", path: "Notes/B.md" }
            : null,
        ),
      ],
    }),
  });
  views.push(view);
  const link = document.createElement("span");
  link.id = "link";
  view.contentDOM.appendChild(link);
  return { view, link, parent };
}

const adds = (view: EditorView, init: MouseEventInit) =>
  view.state
    .facet(EditorView.clickAddsSelectionRange)
    .some((f) => f(new MouseEvent("mousedown", init)));

describe("adding a range", () => {
  it("allows several ranges, and Ctrl adds one off macOS", () => {
    const { view } = mount();
    expect(view.state.facet(EditorState.allowMultipleSelections)).toBe(true);
    expect(adds(view, { ctrlKey: true })).toBe(true);
    expect(adds(view, { metaKey: true })).toBe(false);
    expect(adds(view, {})).toBe(false);
  });

  it("Cmd adds one on macOS (Ctrl is the context menu there)", () => {
    vi.spyOn(navigator, "userAgent", "get").mockReturnValue("Macintosh; Intel Mac OS X");
    const { view } = mount();
    expect(adds(view, { metaKey: true })).toBe(true);
    expect(adds(view, { ctrlKey: true })).toBe(false);
  });

  it("a Cmd/Ctrl press on a link is the link's (claimed, no range), elsewhere it reaches CodeMirror", () => {
    const { view, link, parent } = mount();
    const seen: string[] = [];
    parent.addEventListener("mousedown", () => seen.push("mousedown"));
    dispatchMouse(link, "mousedown", { button: 0, ctrlKey: true });
    expect(seen).toEqual([]); // claimed: CodeMirror never starts a selection from it
    expect(view.state.selection.ranges).toHaveLength(1); // no range added
    dispatchMouse(link, "click", { button: 0, ctrlKey: true });
    expect(h.newTab).toHaveBeenCalledTimes(1); // and the link opens in a new tab
    dispatchMouse(view.contentDOM, "mousedown", { button: 0, ctrlKey: true });
    expect(seen).toEqual(["mousedown"]); // not a link: CodeMirror adds the range
    dispatchMouse(view.contentDOM, "click", { button: 0, ctrlKey: true });
    expect(h.newTab).toHaveBeenCalledTimes(1);
  });
});

describe("a click on a list marker", () => {
  function listView() {
    const parent = document.createElement("div");
    document.body.appendChild(parent);
    const view = new EditorView({
      parent,
      state: withFullParse(
        EditorState.create({
          doc: "- item\ntext here",
          selection: EditorSelection.range(7, 11), // "text"
          extensions: [markdown({ extensions: [GFM] }), listExtension, multiRangeSelection],
        }),
      ),
    });
    views.push(view);
    return view;
  }
  const prefix = (view: EditorView) => view.contentDOM.querySelector(".cm-list-prefix")!;

  it("adds a caret with Cmd/Ctrl and collapses to one caret on a plain click", () => {
    const view = listView();
    expect(prefix(view)).not.toBeNull();
    dispatchMouse(prefix(view), "mousedown", { button: 0, ctrlKey: true });
    expect(view.state.selection.ranges).toHaveLength(2);
    expect(view.state.selection.ranges.some((r) => r.from === 7 && r.to === 11)).toBe(true);

    const plain = listView();
    dispatchMouse(prefix(plain), "mousedown", { button: 0 });
    expect(plain.state.selection.ranges).toHaveLength(1);
  });
});

describe("a press inside a selection starts the native drag (dragging selected text out)", () => {
  // CodeMirror leaves a press inside the selection to the browser, which starts the drag after a
  // few pixels (`dragstart`); it only claims (preventDefault) and moves the selection for a press
  // outside it. A handler of ours that claimed or moved the selection would leave the writer
  // "stuck selecting" with no drag, so the note editor's pointer stack is pinned here.
  function selected(anchor?: number) {
    const parent = document.createElement("div");
    document.body.appendChild(parent);
    const view = new EditorView({
      parent,
      state: EditorState.create({
        doc: "alpha beta gamma",
        selection:
          anchor === undefined ? EditorSelection.range(0, 10) : EditorSelection.cursor(anchor),
        extensions: [
          multiRangeSelection,
          dragFreezeExtensions,
          drawSelection(),
          linkActivationExtension(() => null),
        ],
      }),
    });
    views.push(view);
    return view;
  }
  // jsdom has no layout: every client rect is empty, so no point is ever "inside" the selection.
  // The selection covers the whole page here.
  beforeEach(() => {
    const everywhere = { left: -1e6, right: 1e6, top: -1e6, bottom: 1e6 };
    Range.prototype.getClientRects = (() => [everywhere]) as never;
  });
  const press = (view: EditorView, init: MouseEventInit = {}) => {
    const pointer = new MouseEvent("pointerdown", { bubbles: true, button: 0, ...init });
    Object.defineProperty(pointer, "isPrimary", { value: true });
    view.contentDOM.dispatchEvent(pointer);
    return dispatchMouse(view.contentDOM, "mousedown", { button: 0, detail: 1, ...init });
  };

  it("is left to the browser, and the selection stays", () => {
    const view = selected();
    expect(press(view).defaultPrevented).toBe(false);
    expect(view.state.selection.main.from).toBe(0);
    expect(view.state.selection.main.to).toBe(10);
  });

  it("a press with no selection is claimed (control: the check can fail)", () => {
    expect(press(selected(3)).defaultPrevented).toBe(true);
  });
});
