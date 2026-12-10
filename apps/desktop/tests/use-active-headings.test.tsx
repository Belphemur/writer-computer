// The active heading is read in CodeMirror's measure phase, never inside a scroll listener, so a
// scroll forces no layout. One measure request is pending at a time.
// @vitest-environment jsdom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { describe, expect, it, vi } from "vite-plus/test";
import type { EditorView } from "@codemirror/view";
import { useActiveHeadings } from "@/components/editor-area/use-active-headings";

function fakeView() {
  const measures: { read: () => unknown; write: (v: never) => void }[] = [];
  const documentTop = vi.fn(() => 0);
  const view = {
    state: { doc: { length: 100 } },
    lineBlockAt: (pos: number) => ({ top: pos * 10 }),
    requestMeasure: (m: (typeof measures)[number]) => measures.push(m),
  } as unknown as EditorView;
  Object.defineProperty(view, "documentTop", { get: documentTop });
  return { view, measures, documentTop };
}

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

describe("useActiveHeadings", () => {
  it("reads on the measure phase, one request at a time, and applies the answer", () => {
    const { view, measures, documentTop } = fakeView();
    const scroller = document.createElement("div");
    const rect = vi.spyOn(scroller, "getBoundingClientRect");
    const headings = [
      { pos: 0, level: 1, text: "a" },
      { pos: 50, level: 2, text: "b" },
    ] as never;
    let active: number | null = null;
    const Probe = () => {
      active = useActiveHeadings(view, { current: scroller }, headings).activeIndex;
      return null;
    };
    const root = createRoot(document.createElement("div"));
    act(() => root.render(<Probe />));
    expect(measures).toHaveLength(1);
    for (let i = 0; i < 10; i++) scroller.dispatchEvent(new Event("scroll"));
    expect(measures).toHaveLength(1);
    expect(documentTop).not.toHaveBeenCalled();
    expect(rect).not.toHaveBeenCalled();

    act(() => {
      const m = measures.shift()!;
      m.write(m.read() as never);
    });
    expect(documentTop).toHaveBeenCalled();
    // the second heading sits at y=500, below the 144px threshold: the first is active
    expect(active).toBe(0);
    scroller.dispatchEvent(new Event("scroll"));
    expect(measures).toHaveLength(1);
    act(() => root.unmount());
  });
});
