// @vitest-environment jsdom
// Several ranges in one note: Cmd (macOS) / Ctrl (elsewhere) adds a range, the platform modifier
// the links use; a press on a link still opens the link and adds no range (link-activation spec).
import { markdown } from "@codemirror/lang-markdown";
import { EditorSelection, EditorState } from "@codemirror/state";
import { GFM } from "@lezer/markdown";
import { EditorView } from "@codemirror/view";
import { afterEach, describe, expect, it, vi } from "vite-plus/test";

const h = vi.hoisted(() => ({ newTab: vi.fn(), navigate: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), convertFileSrc: (p: string) => p }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn() }));
vi.mock("@/hooks/editor-api", async (orig) => ({
  ...(await orig<typeof import("@/hooks/editor-api")>()),
  openFileFromLink: h.newTab,
  navigateToFile: h.navigate,
}));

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
