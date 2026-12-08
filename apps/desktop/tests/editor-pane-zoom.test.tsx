// The EditorPane's zoom wiring: Cmd+wheel on the active note's scroller zooms and is claimed; on
// an inactive pane's scroller it is left alone.
// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), convertFileSrc: (p: string) => p }));
vi.mock("@/lib/theme", () => ({ applyTheme: vi.fn(), applyCssVarBindings: vi.fn() }));
vi.mock("../src/components/editor-area/prosemark-editor", () => ({ ProseMarkEditor: () => null }));
vi.mock("../src/components/editor-area/properties-panel", () => ({ PropertiesPanel: () => null }));
vi.mock("../src/components/editor-area/section-rail", () => ({ SectionRail: () => null }));
vi.mock("../src/components/editor-area/editor-search-overview", () => ({
  EditorSearchOverview: () => null,
}));
vi.mock("../src/components/editor-area/use-close-editor-search-when-inactive", () => ({
  useCloseEditorSearchWhenInactive: () => {},
}));
vi.mock("../src/hooks/editor-api", () => ({ nonEmptyRanges: () => [], updateSelections: vi.fn() }));
vi.mock("../src/hooks/use-tabs", () => ({ useIsFileLoading: () => false }));

import { EditorPane } from "../src/components/editor-area/editor-pane";
import { commitZoom } from "../src/hooks/zoom-api";
import { useSettingsStore } from "../src/stores/settings-store";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let root: Root;
let container: HTMLElement;

beforeEach(() => {
  useSettingsStore.setState({ settings: { "editor.zoom": 100 }, isLoaded: true });
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(async () => {
  act(() => root.unmount());
  await commitZoom(); // zoom-api keeps its pending commit between tests
  container.remove();
});

const cmdWheel = () => new WheelEvent("wheel", { metaKey: true, deltaY: -20, cancelable: true });

async function wheelOver(isActive: boolean, firstActive = isActive) {
  await act(async () => root.render(<EditorPane path="/v/n.md" isActive={firstActive} />));
  if (firstActive !== isActive) {
    await act(async () => root.render(<EditorPane path="/v/n.md" isActive={isActive} />));
  }
  const scroller = container.querySelector<HTMLElement>(".overflow-y-auto")!;
  const event = cmdWheel();
  act(() => void scroller.dispatchEvent(event));
  return event;
}

describe("EditorPane zoom gestures", () => {
  it("the active note's scroller zooms on Cmd+wheel and claims the wheel", async () => {
    const event = await wheelOver(true);
    expect(event.defaultPrevented).toBe(true);
    expect(useSettingsStore.getState().settings["editor.zoom"]).toBeGreaterThan(100);
  });

  it("a pane that stops being active is left alone", async () => {
    const event = await wheelOver(false, true);
    expect(event.defaultPrevented).toBe(false);
    expect(useSettingsStore.getState().settings["editor.zoom"]).toBe(100);
  });

  it("an inactive pane's scroller is left alone", async () => {
    const event = await wheelOver(false);
    expect(event.defaultPrevented).toBe(false);
  });
});
