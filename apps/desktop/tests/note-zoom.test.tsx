// The note text zoom: pinch and Cmd+scroll preview the value and save it once, a plain wheel
// scrolls, a key or button steps to the next stop, the reading position holds, and the status
// bar item shows on note pages only (docs/decisions/2026-12-08-zoom-note-text-...).
// @vitest-environment jsdom
import { act, createElement, useRef } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), convertFileSrc: (p: string) => p }));
vi.mock("@/lib/theme", () => ({ applyTheme: vi.fn(), applyCssVarBindings: vi.fn() }));
vi.mock("../src/hooks/use-tabs", () => ({
  useFileStats: () => ({ words: 1, characters: 1, paragraphs: 1 }),
}));
vi.mock("../src/components/editor-area/editor-context-menu", () => ({
  showNativeContextMenu: vi.fn(),
  menuPointFromEvent: vi.fn(),
}));

import { invoke } from "@tauri-apps/api/core";
import { useZoomGestures } from "../src/hooks/use-zoom-gestures";
import {
  ZOOM_COMMIT_DELAY_MS,
  commitZoom,
  noteZoomGestures,
  previewZoom,
  resetZoom,
  zoomIn,
} from "../src/hooks/zoom-api";
import { registerEditorView } from "../src/lib/editor-views";
import { EDITOR_SAFE_SCROLL_MARGIN } from "../src/components/editor-area/editor-scroll-container";
import { runBeforeWindowClose } from "../src/lib/features/before-window-close";
import { DocumentFooter } from "../src/components/editor-area/document-footer";
import { pageKindView } from "../src/components/editor-area/page-kinds/views";
import { useSettingsStore } from "../src/stores/settings-store";
import { wheelFactor } from "../src/lib/viewer-zoom";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const mockedInvoke = vi.mocked(invoke);
const KEY = "editor.zoom";
const zoom = () => useSettingsStore.getState().settings[KEY];
const writes = () => mockedInvoke.mock.calls.filter(([command]) => command === "set_setting");

let root: Root;
let container: HTMLElement;

beforeEach(() => {
  vi.useFakeTimers();
  vi.clearAllMocks();
  mockedInvoke.mockImplementation((command, args) =>
    Promise.resolve(
      command === "get_settings" ? {} : ((args as { value?: unknown } | undefined)?.value ?? null),
    ),
  );
  useSettingsStore.getState().hydrateFromBackend({ settings: { [KEY]: 100 } }); // drops drafts
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.useRealTimers();
});

function mountScroller(): HTMLDivElement {
  let el: HTMLDivElement | null = null;
  function Harness() {
    const ref = useRef<HTMLDivElement | null>(null);
    useZoomGestures(ref, noteZoomGestures);
    return createElement("div", {
      ref: (node: HTMLDivElement | null) => {
        ref.current = node;
        el = node;
      },
    });
  }
  act(() => root.render(createElement(Harness)));
  return el!;
}

const flushIpc = () =>
  act(async () => {
    for (let i = 0; i < 10; i++) await Promise.resolve();
  });

const settle = async () => {
  await act(async () => {
    vi.advanceTimersByTime(ZOOM_COMMIT_DELAY_MS + 1);
  });
};

describe("note zoom gestures", () => {
  it("previews every Cmd+wheel notch and writes once after the burst", async () => {
    const el = mountScroller();
    for (let i = 0; i < 5; i++) {
      const wheel = new WheelEvent("wheel", { metaKey: true, deltaY: -10, cancelable: true });
      act(() => void el.dispatchEvent(wheel));
      expect(wheel.defaultPrevented).toBe(true);
      await act(async () => {
        vi.advanceTimersByTime(50);
      });
    }
    const expected = Math.round(100 * wheelFactor(-10) ** 5);
    expect(Math.abs((zoom() as number) - expected)).toBeLessThanOrEqual(2);
    expect(zoom()).toBeGreaterThan(100);
    expect(writes()).toHaveLength(0);
    await settle();
    expect(writes()).toEqual([["set_setting", { key: KEY, value: zoom(), scope: "global" }]]);
  });

  it("a pinch sequence lands on start times scale and writes once", async () => {
    const el = mountScroller();
    const gesture = (type: string, scale: number) =>
      Object.assign(new Event(type, { cancelable: true }), { scale, clientX: 5, clientY: 5 });
    act(() => void el.dispatchEvent(gesture("gesturestart", 1)));
    for (const scale of [1.1, 1.3, 1.5]) {
      act(() => void el.dispatchEvent(gesture("gesturechange", scale)));
    }
    expect(zoom()).toBe(150);
    expect(writes()).toHaveLength(0);
    await settle();
    expect(writes()).toEqual([["set_setting", { key: KEY, value: 150, scope: "global" }]]);
  });

  it("does not claim a plain wheel and does not zoom", async () => {
    const el = mountScroller();
    const wheel = new WheelEvent("wheel", { deltaY: 40, cancelable: true });
    act(() => void el.dispatchEvent(wheel));
    expect(wheel.defaultPrevented).toBe(false);
    await settle();
    expect(zoom()).toBe(100);
    expect(writes()).toHaveLength(0);
  });

  it("a key press during a pending gesture commits its own value and no second write", async () => {
    const el = mountScroller();
    act(() => void el.dispatchEvent(new WheelEvent("wheel", { ctrlKey: true, deltaY: -20 })));
    zoomIn();
    await settle();
    expect(writes()).toHaveLength(1);
    expect(zoom()).toBe(125);
  });
});

describe("write path", () => {
  const diskValues = () => writes().map(([, args]) => (args as { value: unknown }).value);
  const pinch = (from: number, to: number) => {
    noteZoomGestures.pinchStart();
    noteZoomGestures.pinchTo(to / from, { x: 0, y: 0 });
  };

  it("a pinch back to 100 then Cmd+0 within the delay still writes 100", async () => {
    useSettingsStore.setState({ settings: { [KEY]: 150 }, isLoaded: true });
    pinch(150, 100);
    resetZoom();
    await settle();
    expect(diskValues()).toEqual([100]);
  });

  it("a pinch to the maximum then Cmd+= still writes the maximum", async () => {
    pinch(100, 300);
    zoomIn();
    await settle();
    expect(diskValues()).toEqual([300]);
  });

  it("a pinch that ends where it started writes nothing", async () => {
    noteZoomGestures.pinchStart();
    noteZoomGestures.pinchTo(1.2, { x: 0, y: 0 });
    noteZoomGestures.pinchTo(1, { x: 0, y: 0 });
    await settle();
    expect(zoom()).toBe(100);
    expect(writes()).toHaveLength(0);
  });

  it("slow wheel notches add up instead of stalling at the rounded value", async () => {
    for (let i = 0; i < 50; i++) noteZoomGestures.zoomBy(wheelFactor(-0.4), { x: 0, y: 0 });
    expect(zoom()).toBe(122);
    await settle();
    expect(diskValues()).toEqual([122]);
    // A new burst starts from the saved value.
    noteZoomGestures.zoomBy(wheelFactor(-10), { x: 0, y: 0 });
    expect(zoom()).toBeGreaterThan(122);
  });

  it("a burst starts over when the shown value changed under it", async () => {
    noteZoomGestures.zoomBy(wheelFactor(-0.4), { x: 0, y: 0 });
    useSettingsStore.setState({ settings: { [KEY]: 200 }, isLoaded: true }); // Preferences
    noteZoomGestures.zoomBy(wheelFactor(-10), { x: 0, y: 0 });
    expect(zoom()).toBeGreaterThan(200);
    expect(zoom()).toBeLessThan(230);
  });

  it("a close within the delay saves the preview, once", async () => {
    previewZoom(140);
    expect(writes()).toHaveLength(0);
    await runBeforeWindowClose();
    expect(diskValues()).toEqual([140]);
    await settle();
    expect(diskValues()).toEqual([140]);
  });

  it("a Preferences write during the delay is not re-saved by the gesture's commit", async () => {
    previewZoom(140);
    await useSettingsStore.getState().setSetting(KEY, 120);
    mockedInvoke.mockClear();
    await settle();
    expect(writes()).toHaveLength(0);
    expect(zoom()).toBe(120);
  });

  it("a Preferences reset during the delay is not undone by the gesture's commit", async () => {
    previewZoom(140);
    await useSettingsStore.getState().resetSetting(KEY);
    mockedInvoke.mockClear();
    await settle();
    expect(writes()).toHaveLength(0);
  });

  it("a close waits for a gesture write queued behind an earlier zoom write", async () => {
    let release!: (value: unknown) => void;
    mockedInvoke.mockImplementationOnce(() => new Promise((resolve) => (release = resolve)));
    zoomIn(); // 110, its write is held open
    await flushIpc();
    noteZoomGestures.pinchStart();
    noteZoomGestures.pinchTo(1.3, { x: 0, y: 0 });
    await settle(); // the debounce fired: the gesture's write is queued behind the held one
    let closed = false;
    const closing = runBeforeWindowClose().then(() => (closed = true));
    await act(async () => {});
    expect(closed).toBe(false);
    release(110);
    await act(async () => {
      await closing;
    });
    expect(closed).toBe(true);
    expect(diskValues()).toEqual([110, 143]);
  });

  it("a zoom made while a save is in flight keeps its final value", async () => {
    let release!: (value: unknown) => void;
    mockedInvoke.mockImplementationOnce(() => new Promise((resolve) => (release = resolve)));
    zoomIn(); // 110 in flight
    await flushIpc();
    noteZoomGestures.pinchStart();
    noteZoomGestures.pinchTo(1.5, { x: 0, y: 0 }); // 165
    release(110);
    await settle();
    expect(zoom()).toBe(165);
    expect(diskValues()).toEqual([110, 165]);
  });

  it("commitZoom resolves after the write", async () => {
    previewZoom(140);
    await commitZoom();
    expect(writes()).toHaveLength(1);
  });
});

describe("reading position", () => {
  const tick = () => act(async () => {});

  // A scroller at top 100 (left 20, width 600) scrolled 500px; the note is one block, which the
  // test grows when the zoom is applied (`grow`).
  function liveEditor(opts: { shown?: boolean; pos?: number | null } = {}) {
    const scroller = document.createElement("div");
    scroller.style.overflowY = "auto";
    const slot = document.createElement("div");
    slot.setAttribute("data-page-kind", "file");
    slot.setAttribute("data-active", String(opts.shown ?? true));
    const dom = document.createElement("div");
    slot.appendChild(dom);
    scroller.appendChild(slot);
    document.body.appendChild(scroller);
    const scrollTo = vi.fn();
    const geometry = { scrollTop: 500, scrollHeight: 5000, clientHeight: 800 };
    for (const [name, value] of Object.entries(geometry)) {
      Object.defineProperty(scroller, name, { value, configurable: true });
    }
    Object.assign(scroller, {
      scrollTo,
      getBoundingClientRect: () => ({ top: 100, left: 20, width: 600 }),
    });
    const block = { from: 42, top: 300, height: 1000 };
    const view = {
      dom,
      documentTop: -400, // scrollTop 500 under a scroller at top 100
      state: { doc: { length: 1_000_000 } },
      posAtCoords: vi.fn(() => (opts.pos === undefined ? null : opts.pos)),
      coordsAtPos: vi.fn(),
      lineBlockAtHeight: vi.fn(() => ({ ...block })),
      lineBlockAt: vi.fn(() => ({ ...block })),
      requestMeasure: vi.fn((spec: { write: () => void }) => spec.write()),
    };
    const unregister = registerEditorView(view as never, () => "/v/n.md");
    return { scrollTo, view, block, cleanup: () => (unregister(), scroller.remove()) };
  }

  // The zoom reflows the text: `grow` runs inside the store's preview, as the CSS change would.
  function pinchWith(grow: () => void, anchor = { x: 30, y: 200 }) {
    const original = useSettingsStore.getState().previewSetting;
    useSettingsStore.setState({ previewSetting: (key, value) => (original(key, value), grow()) });
    noteZoomGestures.pinchStart();
    noteZoomGestures.pinchTo(1.5, anchor);
    useSettingsStore.setState({ previewSetting: original });
  }

  it("puts the line under the pointer back at its screen offset, after the measure", async () => {
    const { scrollTo, view, cleanup } = liveEditor({ pos: 77 });
    // The pointer's line sat at client y 500; after the rewrap it is at 700: scroll down 200.
    view.coordsAtPos.mockReturnValueOnce({ top: 500 }).mockReturnValueOnce({ top: 700 });
    pinchWith(() => {});
    expect(view.posAtCoords).toHaveBeenCalledWith({ x: 20 + 30, y: 100 + 200 }, false);
    expect(scrollTo).not.toHaveBeenCalled(); // not inside CodeMirror's measure cycle
    await tick();
    expect(scrollTo).toHaveBeenCalledWith({ top: 700, behavior: "auto" });
    cleanup();
  });

  it("falls back to the block fraction when the position has no line box", async () => {
    const { scrollTo, block, cleanup } = liveEditor({ pos: null });
    // 40% into a 1000px block that grows to 1500px: doc y 900, so scroll down 200 to hold offset 200.
    pinchWith(() => (block.height = 1500));
    await tick();
    expect(scrollTo).toHaveBeenCalledWith({ top: 700, behavior: "auto" });
    cleanup();
  });

  it("falls back too when the position left the rendered viewport", async () => {
    const { scrollTo, view, block, cleanup } = liveEditor({ pos: 77 });
    view.coordsAtPos.mockReturnValueOnce({ top: 500 }).mockReturnValueOnce(null);
    pinchWith(() => (block.height = 1500));
    await tick();
    expect(scrollTo).toHaveBeenCalledWith({ top: 700, behavior: "auto" });
    cleanup();
  });

  it("holds the first visible line for a key press, through the registered editor", async () => {
    const { scrollTo, view, cleanup } = liveEditor({ pos: null });
    zoomIn();
    expect(zoom()).toBe(110);
    expect(view.posAtCoords).toHaveBeenCalledWith(
      { x: 20 + 300, y: 100 + EDITOR_SAFE_SCROLL_MARGIN },
      false,
    );
    await tick();
    expect(scrollTo).toHaveBeenCalledTimes(1);
    cleanup();
  });

  it("two zooms in one frame settle from the first capture", async () => {
    const { scrollTo, view, cleanup } = liveEditor({ pos: 77 });
    // Only the first call sees the corrected layout: coordsAtPos is read once before, once after.
    view.coordsAtPos.mockReturnValueOnce({ top: 500 }).mockReturnValue({ top: 700 });
    let run: Array<() => void> = [];
    view.requestMeasure.mockImplementation(
      (spec: { write: () => void }) => void run.push(spec.write),
    );
    zoomIn();
    zoomIn();
    expect(view.posAtCoords).toHaveBeenCalledTimes(1);
    run.forEach((write) => write());
    await tick();
    expect(scrollTo).toHaveBeenCalledTimes(1);
    expect(scrollTo).toHaveBeenCalledWith({ top: 700, behavior: "auto" });
    // After the settle a new run captures afresh.
    run = [];
    zoomIn();
    expect(view.posAtCoords).toHaveBeenCalledTimes(2);
    cleanup();
  });

  it("a document that shrank before the settle does not throw", async () => {
    const { scrollTo, view, cleanup } = liveEditor({ pos: 77 });
    view.coordsAtPos.mockReturnValueOnce({ top: 500 }).mockReturnValueOnce({ top: 500 });
    view.requestMeasure.mockImplementation((spec: { write: () => void }) => {
      view.state.doc.length = 10;
      spec.write();
    });
    zoomIn();
    await tick();
    expect(view.coordsAtPos).toHaveBeenLastCalledWith(10);
    expect(scrollTo).toHaveBeenCalledTimes(1);
    cleanup();
  });

  it("only the newest zoom settles, an older one is dropped", async () => {
    const { scrollTo, cleanup } = liveEditor({ pos: null });
    zoomIn();
    zoomIn();
    await tick();
    expect(scrollTo).toHaveBeenCalledTimes(1);
    cleanup();
  });

  it("does not touch an editor whose pane is not shown", async () => {
    const { scrollTo, cleanup } = liveEditor({ shown: false });
    zoomIn();
    await tick();
    expect(zoom()).toBe(110);
    expect(scrollTo).not.toHaveBeenCalled();
    cleanup();
  });
});

describe("status bar zoom item", () => {
  const click = (id: string) =>
    act(() =>
      container
        .querySelector<HTMLElement>(`[data-testid=note-zoom-${id}]`)!
        .dispatchEvent(new MouseEvent("click", { bubbles: true })),
    );

  it("shows the percent and steps, resets and zooms through the one write path", async () => {
    useSettingsStore.setState({ settings: { [KEY]: 113 }, isLoaded: true });
    await act(async () => root.render(createElement(DocumentFooter, { filePath: "/v/n.md" })));
    const middle = container.querySelector("[data-testid=note-zoom-reset]")!;
    expect(middle.textContent).toBe("113%");
    expect(middle.getAttribute("title")).toBe("Reset zoom");

    click("in");
    expect(zoom()).toBe(125);
    click("out");
    click("out");
    expect(zoom()).toBe(100);
    click("in");
    click("reset");
    expect(zoom()).toBe(100);
    expect(container.querySelector("[data-testid=note-zoom-reset]")!.textContent).toBe("100%");
  });

  it("is toggled by statusbar.show-zoom, and the footer is empty when every item is off", async () => {
    const off = {
      "statusbar.show-words": false,
      "statusbar.show-characters": false,
      "statusbar.show-paragraphs": false,
    };
    useSettingsStore.setState({ settings: { [KEY]: 100, ...off }, isLoaded: true });
    await act(async () => root.render(createElement(DocumentFooter, { filePath: "/v/n.md" })));
    expect(container.querySelector("[data-testid=note-zoom-reset]")).not.toBeNull();

    useSettingsStore.setState({
      settings: { [KEY]: 100, ...off, "statusbar.show-zoom": false },
      isLoaded: true,
    });
    await act(async () => root.render(createElement(DocumentFooter, { filePath: "/v/n.md" })));
    expect(container.querySelector("[data-document-footer]")).toBeNull();
  });

  it("shows only the zoom when every other item is off", async () => {
    useSettingsStore.setState({
      settings: {
        [KEY]: 100,
        "statusbar.show-words": false,
        "statusbar.show-characters": false,
        "statusbar.show-paragraphs": false,
      },
      isLoaded: true,
    });
    await act(async () => root.render(createElement(DocumentFooter, { filePath: "/v/n.md" })));
    const footer = container.querySelector("[data-document-footer]")!;
    expect(footer.textContent).not.toMatch(/words|characters|paragraphs/);
    expect(footer.querySelector("[data-testid=note-zoom-reset]")).not.toBeNull();
  });

  it("belongs to the note page's footer, not the image or PDF page", () => {
    expect(pageKindView({ kind: "file", path: "/v/n.md" } as never).renderFooter).toBeDefined();
    expect(pageKindView({ kind: "image", path: "/v/a.png" } as never).renderFooter).toBeUndefined();
    expect(pageKindView({ kind: "pdf", path: "/v/a.pdf" } as never).renderFooter).toBeUndefined();
  });
});
