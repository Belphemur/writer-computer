// The canvas's silent failures, watched by `useCanvasHealth`: a container with no size (logged once
// after a second, cleared when it has size or the mount ends), a canvas that never draws, the
// first-frame line of the log and sigma errors thrown outside React.
// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

const log = vi.hoisted(() => ({ warn: vi.fn(), error: vi.fn(), info: vi.fn(), log: vi.fn() }));
vi.mock("@/lib/logger", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/logger")>()),
  logger: log,
}));

import { TILE, hasDrawnPixel } from "../web/canvas-diagnostics";
import {
  DRAW_WATCHDOG_MS,
  errorSource,
  guardRender,
  SIZE_GRACE_MS,
  useCanvasHealth,
  type CanvasHealth,
} from "../web/canvas-health";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let root: Root;
let host: HTMLElement;
let box: { width: number; height: number };
let draw: () => void;
let order = 4;
const sigma = {
  getContainer: () => host,
  getGraph: () => ({ order }),
  on: (_e: "afterRender", l: () => void) => void (draw = l),
  off: () => {},
};
const calls = { size: [] as boolean[], never: 0 };

function Probe(p: Partial<CanvasHealth>) {
  useCanvasHealth(sigma, {
    isActive: true,
    hasNotes: true,
    nodes: 4,
    onSizeProblem: (e) => calls.size.push(e),
    onNeverDrew: () => calls.never++,
    ...p,
  });
  return null;
}
const render = (p: Partial<CanvasHealth> = {}) => act(() => root.render(<Probe {...p} />));
const tick = (ms: number) => act(async () => void (await vi.advanceTimersByTimeAsync(ms)));

beforeEach(() => {
  vi.useFakeTimers();
  vi.clearAllMocks();
  calls.size = [];
  calls.never = 0;
  box = { width: 0, height: 0 };
  order = 4;
  host = document.createElement("div");
  host.getBoundingClientRect = () => ({ ...box }) as DOMRect;
  document.body.append(host);
  root = createRoot(document.createElement("div"));
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.useRealTimers();
});

describe("canvas health", () => {
  it("sigma is told to allow an empty container, so the size watcher is the one path", async () => {
    // sigma's rendering module reads WebGL2 constants when it loads; jsdom has none.
    vi.stubGlobal("WebGL2RenderingContext", new Proxy({}, { get: () => 1 }));
    try {
      const { SIGMA_SETTINGS } = await import("../web/sigma-options");
      expect(SIGMA_SETTINGS.allowInvalidContainer).toBe(true);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("a 0x0 container logs one warning after a second and reports it", async () => {
    render();
    await tick(SIZE_GRACE_MS - 1);
    expect(log.warn).not.toHaveBeenCalled();
    await tick(1);
    expect(log.warn).toHaveBeenCalledTimes(1);
    expect(log.warn).toHaveBeenCalledWith("app", "graph canvas area has no size");
    expect(calls.size).toEqual([true]);
    await tick(5000);
    expect(log.warn).toHaveBeenCalledTimes(1);
  });

  it("the report is withdrawn when the tab goes inactive, then active again", async () => {
    render();
    await tick(SIZE_GRACE_MS + 1);
    expect(calls.size).toEqual([true]);
    render({ isActive: false });
    expect(calls.size).toEqual([true, false]);
    render({ isActive: true });
    await tick(SIZE_GRACE_MS + 1);
    expect(calls.size).toEqual([true, false, true]);
  });

  it("a container that gets a size never reports", async () => {
    render();
    box = { width: 300, height: 200 };
    await tick(SIZE_GRACE_MS + 1);
    expect(calls.size).toEqual([]);
  });

  it("a sized canvas that never draws warns once after the watchdog and reports it", async () => {
    box = { width: 300, height: 200 };
    render();
    await tick(DRAW_WATCHDOG_MS - 1);
    expect(calls.never).toBe(0);
    await tick(1);
    expect(calls.never).toBe(1);
    expect(log.warn).toHaveBeenCalledWith("app", "graph canvas never drew");
  });

  it("a drawn canvas logs the first frame (nodes and time) and is not reported", async () => {
    box = { width: 300, height: 200 };
    render();
    await tick(40);
    act(() => draw());
    expect(log.log).toHaveBeenCalledWith(
      "info",
      "app",
      expect.stringMatching(/^graph first frame drawn: 4 nodes after \d+ ms/),
    );
    await tick(DRAW_WATCHDOG_MS + 1);
    expect(calls.never).toBe(0);
  });

  it("an empty first frame proves nothing: the watchdog still fires and the line logs once with notes", async () => {
    box = { width: 300, height: 200 };
    order = 0;
    render();
    act(() => draw());
    expect(log.log).not.toHaveBeenCalled();
    await tick(DRAW_WATCHDOG_MS);
    expect(calls.never).toBe(1);
    order = 4;
    act(() => draw());
    act(() => draw());
    const lines = log.log.mock.calls.filter((c) => String(c[2]).startsWith("graph first frame"));
    expect(lines).toHaveLength(1);
    expect(String(lines[0]![2])).toContain("4 nodes");
  });

  it("an error event from another library's chunk (mermaid's gitGraph) does nothing", () => {
    render();
    act(() => {
      window.dispatchEvent(
        new ErrorEvent("error", {
          filename: "tauri://localhost/assets/gitGraphDiagram-X.js",
          message: "x",
        }),
      );
    });
    expect(calls.never).toBe(0);
    expect(log.error).not.toHaveBeenCalled();
  });
});

describe("render errors are owned by their canvas, without the message", () => {
  const instance = (fail: boolean) => ({
    render: vi.fn(() => {
      if (fail) throw new Error('node "a/b.md" not found');
    }),
  });

  it("an error in one tab's sigma fails only that tab", () => {
    const a = instance(true);
    const b = instance(false);
    const onA = vi.fn();
    const onB = vi.fn();
    guardRender(a, onA);
    guardRender(b, onB);
    a.render();
    b.render();
    expect(onA).toHaveBeenCalledTimes(1);
    expect(onB).not.toHaveBeenCalled();
  });

  it("logs the class and top frame, never the message (it can hold a note path)", () => {
    const a = instance(true);
    guardRender(a, () => {});
    a.render();
    const logged = JSON.stringify(log.error.mock.calls);
    expect(logged).toContain("graph render error: Error");
    expect(logged).not.toContain("b.md");
    expect(errorSource(new Error("secret/Note.md"))).not.toContain("Note.md");
  });

  it("the cleanup restores the original render", () => {
    const a = instance(false);
    const original = a.render;
    const undo = guardRender(a, () => {});
    expect(a.render).not.toBe(original);
    undo();
    expect(a.render).toBe(original);
  });
});

describe("first-frame readback", () => {
  const fakeGl = (w: number, h: number, paint: (x: number, y: number) => boolean) => {
    const reads: { w: number; h: number }[] = [];
    const gl = {
      FRAMEBUFFER: 1,
      FRAMEBUFFER_BINDING: 2,
      RGBA: 3,
      UNSIGNED_BYTE: 4,
      drawingBufferWidth: w,
      drawingBufferHeight: h,
      getParameter: () => null,
      bindFramebuffer: () => {},
      readPixels: (
        x: number,
        y: number,
        rw: number,
        rh: number,
        _f: number,
        _t: number,
        buf: Uint8Array,
      ) => {
        reads.push({ w: rw, h: rh });
        buf.fill(0);
        for (let j = 0; j < rh; j++)
          for (let i = 0; i < rw; i++) if (paint(x + i, y + j)) buf[(j * rw + i) * 4 + 3] = 255;
      },
    };
    return { gl: gl as unknown as WebGL2RenderingContext, reads };
  };

  it("reads at most 64 x 64 at a time, whatever the canvas size", () => {
    const { gl, reads } = fakeGl(3000, 2000, () => false);
    expect(hasDrawnPixel(gl)).toBeNull(); // too many tiles: the scan is capped, the answer unknown
    expect(reads.length).toBe(400);
    expect(hasDrawnPixel(fakeGl(800, 600, () => false).gl)).toBe(false);
    for (const r of reads) {
      expect(r.w).toBeLessThanOrEqual(TILE);
      expect(r.h).toBeLessThanOrEqual(TILE);
    }
  });

  it("stops at the first drawn pixel", () => {
    const { gl, reads } = fakeGl(1200, 800, (x, y) => x === 600 && y === 400);
    expect(hasDrawnPixel(gl)).toBe(true);
    expect(reads.length).toBeLessThan(5);
  });

  it("an empty frame with notes in view warns; with none in view it does not", async () => {
    box = { width: 300, height: 200 };
    const { gl } = fakeGl(300, 200, () => false);
    const withGl = { ...sigma, getWebGLContext: () => gl };
    const run = (inView: boolean) => {
      vi.clearAllMocks();
      let handler: () => void = () => {};
      const s = { ...withGl, on: (_e: "afterRender", l: () => void) => void (handler = l) };
      function P() {
        useCanvasHealth(s, {
          isActive: true,
          hasNotes: true,
          nodes: 4,
          inView: () => inView,
          onSizeProblem: () => {},
          onNeverDrew: () => {},
        });
        return null;
      }
      act(() => root.render(<P />));
      act(() => handler());
      return log.warn.mock.calls.map((c) => c[1]);
    };
    expect(run(true)).toContain("graph first frame produced no pixels (WebGL drew nothing)");
    expect(run(false)).toEqual([]);
  });
});
