// The armed press (macOS WebKit only drags selected text after a hold, so a press that is a drag
// of the selection makes the content element draggable): CodeMirror's verdict decides, every press
// re-decides, and release, a buttonless move, blur and the drag's end clear it.
// @vitest-environment jsdom
import { EditorSelection, EditorState } from "@codemirror/state";
import { Decoration, EditorView, WidgetType } from "@codemirror/view";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), convertFileSrc: (p: string) => p }));

import {
  editorSelectionDragExtension,
  pressArmsSelectionDrag,
} from "@/components/editor-area/editor-selection-drag";

const views: EditorView[] = [];
afterEach(() => {
  for (const v of views.splice(0)) v.destroy();
  vi.useRealTimers();
});

function mount(platform: "macos" | "linux", selection = EditorSelection.single(2, 8)): EditorView {
  const parent = document.createElement("div");
  document.body.appendChild(parent);
  const view = new EditorView({
    parent,
    state: EditorState.create({
      doc: "hello world, a line",
      selection,
      extensions: editorSelectionDragExtension(platform),
    }),
  });
  views.push(view);
  return view;
}

// CodeMirror counts a press near the last one, soon after, as a double click (module state), so
// every press lands somewhere new.
let pressX = 0;

/** A press CodeMirror's own handler did not claim (or did, with `prevented`). */
function press(view: EditorView, init: MouseEventInit = {}, prevented = false, target?: Element) {
  const event = new MouseEvent("mousedown", {
    button: 0,
    detail: 1,
    bubbles: true,
    cancelable: true,
    clientX: (pressX += 50),
    ...init,
  });
  // CodeMirror's handler runs on the content element; stand in for its verdict there.
  const el = target ?? view.contentDOM.querySelector(".cm-line")!;
  const claim = (e: Event) => prevented && e.preventDefault();
  view.contentDOM.addEventListener("mousedown", claim);
  el.dispatchEvent(event);
  view.contentDOM.removeEventListener("mousedown", claim);
  return event;
}

describe("pressArmsSelectionDrag", () => {
  it("arms a plain single press CodeMirror left alone, inside the editor, with a selection", () => {
    const view = mount("linux");
    const event = new MouseEvent("mousedown", { button: 0, detail: 1 });
    Object.defineProperty(event, "target", { value: view.contentDOM.querySelector(".cm-line") });
    expect(pressArmsSelectionDrag(view, event)).toBe(true);
  });

  it("never arms a press CodeMirror claimed, another button, a double click or a modifier", () => {
    const view = mount("linux");
    const line = view.contentDOM.querySelector(".cm-line")!;
    const cases: Array<[MouseEventInit, boolean]> = [
      [{}, true],
      [{ button: 2 }, false],
      [{ detail: 2 }, false],
      [{ shiftKey: true }, false],
      [{ metaKey: true }, false],
      [{ ctrlKey: true }, false],
    ];
    for (const [init, prevent] of cases) {
      const event = new MouseEvent("mousedown", {
        button: 0,
        detail: 1,
        cancelable: true,
        ...init,
      });
      if (prevent) event.preventDefault();
      Object.defineProperty(event, "target", { value: line });
      expect(pressArmsSelectionDrag(view, event)).toBe(false);
    }
  });

  it("never arms with no selection, outside the content or on a draggable widget", () => {
    const empty = mount("linux", EditorSelection.single(4));
    const e1 = new MouseEvent("mousedown", { button: 0, detail: 1 });
    Object.defineProperty(e1, "target", { value: empty.contentDOM.querySelector(".cm-line") });
    expect(pressArmsSelectionDrag(empty, e1)).toBe(false);

    const view = mount("linux");
    const outside = new MouseEvent("mousedown", { button: 0, detail: 1 });
    Object.defineProperty(outside, "target", { value: document.body });
    expect(pressArmsSelectionDrag(view, outside)).toBe(false);

    const widget = document.createElement("img");
    widget.setAttribute("draggable", "true");
    view.contentDOM.querySelector(".cm-line")!.appendChild(widget);
    const onWidget = new MouseEvent("mousedown", { button: 0, detail: 1 });
    Object.defineProperty(onWidget, "target", { value: widget });
    expect(pressArmsSelectionDrag(view, onWidget)).toBe(false);
  });
});

describe("the armed press on macOS", () => {
  // jsdom lays nothing out: CodeMirror's in-selection test reads the DOM selection's rects, so give
  // it one covering the press (a press inside the selection).
  beforeEach(() => {
    const everywhere = { left: -1e6, right: 1e6, top: -1e6, bottom: 1e6 } as DOMRect;
    vi.spyOn(Range.prototype, "getClientRects").mockReturnValue([everywhere] as never);
  });
  afterEach(() => vi.restoreAllMocks());

  it("arms on a drag press, and the next press CodeMirror claims disarms", () => {
    const view = mount("macos");
    press(view);
    expect(view.contentDOM.draggable).toBe(true);
    press(view, {}, true);
    expect(view.contentDOM.draggable).toBe(false);
  });

  it("clears on release, on a move with no button, on blur and at the drag's end", () => {
    const view = mount("macos");
    const clear: Array<() => void> = [
      () => window.dispatchEvent(new MouseEvent("mouseup")),
      () => {
        const move = new MouseEvent("pointermove", { buttons: 0 });
        window.dispatchEvent(move);
      },
      () => view.contentDOM.dispatchEvent(new FocusEvent("blur")),
      () => view.contentDOM.dispatchEvent(new Event("dragend", { bubbles: true })),
    ];
    for (const run of clear) {
      // A plain release places the caret (CodeMirror's click); select again for the next press.
      view.dispatch({ selection: EditorSelection.single(2, 8) });
      press(view);
      expect(view.contentDOM.draggable).toBe(true);
      run();
      expect(view.contentDOM.draggable).toBe(false);
    }
  });

  it("an armed drag shows the selected text as its image, removed after the snapshot", () => {
    vi.useFakeTimers();
    const view = mount("macos");
    press(view);
    const setDragImage = vi.fn();
    const event = new Event("dragstart", { bubbles: true });
    Object.defineProperty(event, "dataTransfer", {
      value: { setData: vi.fn(), setDragImage, effectAllowed: "" },
    });
    view.contentDOM.dispatchEvent(event);
    const image = setDragImage.mock.calls[0]?.[0] as HTMLElement;
    expect(image.textContent).toBe("llo wo");
    expect(image.parentElement).toBe(document.body);
    vi.runAllTimers();
    expect(image.isConnected).toBe(false);
  });

  it("never arms a press inside a widget CodeMirror ignores (a table cell, a React block)", () => {
    class Ignoring extends WidgetType {
      toDOM() {
        const el = document.createElement("div");
        el.className = "ignoring";
        el.textContent = "cell";
        return el;
      }
    }
    const parent = document.createElement("div");
    document.body.appendChild(parent);
    const view = new EditorView({
      parent,
      state: EditorState.create({
        doc: "hello world\nwidget line",
        selection: EditorSelection.single(0, 5),
        extensions: [
          editorSelectionDragExtension("macos"),
          EditorView.decorations.of(
            Decoration.set(
              Decoration.replace({ widget: new Ignoring(), block: true }).range(12, 23),
            ),
          ),
        ],
      }),
    });
    views.push(view);
    press(view, {}, false, view.contentDOM.querySelector(".ignoring")!);
    expect(view.contentDOM.draggable).toBe(false);
  });

  it("is not installed elsewhere", () => {
    const view = mount("linux");
    press(view);
    expect(view.contentDOM.draggable).toBe(false);
  });
});
