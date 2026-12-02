// @vitest-environment jsdom
// AnchoredPopover places itself from one rect read of its anchor (`usePopoverPlacement`): the same
// geometry for a fixed anchor as before, and a new one when the anchor moves or resizes.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";
import { AnchoredPopover } from "@/components/editor-area/anchored-popover";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let observers: Array<{ cb: () => void; disconnect: ReturnType<typeof vi.fn> }> = [];
let rect = { top: 300, bottom: 330, left: 40, right: 140 };
let root: Root;
let host: HTMLElement;

const fakeRect = () => ({
  ...rect,
  width: rect.right - rect.left,
  height: rect.bottom - rect.top,
  x: rect.left,
  y: rect.top,
  toJSON: () => ({}),
});

function Harness({ side }: { side?: "top" | "bottom" | "auto" }) {
  const ref = { current: document.getElementById("anchor") };
  return (
    <AnchoredPopover
      anchorRef={ref}
      width={200}
      maxHeight={200}
      side={side}
      role="menu"
      label="m"
      onDismiss={() => {}}
    >
      x
    </AnchoredPopover>
  );
}

beforeEach(() => {
  observers = [];
  rect = { top: 300, bottom: 330, left: 40, right: 140 };
  vi.stubGlobal(
    "ResizeObserver",
    class {
      disconnect = vi.fn();
      constructor(cb: () => void) {
        observers.push({ cb, disconnect: this.disconnect });
      }
      observe() {}
    },
  );
  host = document.createElement("div");
  host.innerHTML = '<button id="anchor"></button>';
  document.body.appendChild(host);
  vi.spyOn(host.firstElementChild!, "getBoundingClientRect").mockImplementation(fakeRect as never);
  root = createRoot(document.createElement("div"));
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

const menu = () => document.querySelector<HTMLElement>("[role=menu]")!;

describe("AnchoredPopover placement", () => {
  it("default side is bottom: 4px under a fixed anchor, aligned with it", () => {
    act(() => root.render(<Harness />));
    expect(menu().style.top).toBe("334px");
    expect(menu().style.bottom).toBe("");
    expect(menu().style.left).toBe("40px");
    expect(menu().style.width).toBe("200px");
    expect(menu().style.maxHeight).toBe("200px");
  });

  it("follows the anchor when it resizes or moves, and cleans up", () => {
    act(() => root.render(<Harness side="top" />));
    expect(menu().style.bottom).toBe(`${window.innerHeight - 300 + 4}px`);
    rect = { top: 420, bottom: 450, left: 60, right: 160 };
    act(() => observers.at(-1)!.cb());
    expect(menu().style.bottom).toBe(`${window.innerHeight - 420 + 4}px`);
    expect(menu().style.left).toBe("60px");
    rect = { top: 100, bottom: 130, left: 60, right: 160 };
    act(() => void document.dispatchEvent(new Event("scroll", { bubbles: false })));
    expect(menu().style.bottom).toBe(`${window.innerHeight - 100 + 4}px`);
    const last = observers.at(-1)!;
    act(() => root.unmount());
    expect(last.disconnect).toHaveBeenCalled();
    root = createRoot(document.createElement("div"));
  });
});
