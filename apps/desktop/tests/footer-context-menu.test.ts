import { beforeEach, describe, expect, test, vi } from "vite-plus/test";

const showNativeContextMenu = vi.hoisted(() => vi.fn(async (_spec: unknown, _at?: unknown) => {}));
vi.mock("../src/components/editor-area/editor-context-menu", () => ({ showNativeContextMenu }));

import {
  buildFooterMenuItemsSpec,
  FOOTER_METRICS,
  showFooterContextMenu,
  type FooterContextMenuState,
  type FooterMetricSettingKey,
} from "../src/components/editor-area/footer-context-menu";

beforeEach(() => showNativeContextMenu.mockClear());

function makeState(
  visibility: Record<FooterMetricSettingKey, boolean>,
): FooterContextMenuState & { toggles: Array<[FooterMetricSettingKey, boolean]> } {
  const toggles: Array<[FooterMetricSettingKey, boolean]> = [];
  return {
    toggles,
    visibility,
    onToggle: (key, visible) => toggles.push([key, visible]),
  };
}

describe("buildFooterMenuItemsSpec", () => {
  test("lists every metric even when hidden, with checked reflecting visibility", () => {
    const state = makeState({
      "statusbar.show-words": true,
      "statusbar.show-characters": false,
      "statusbar.show-paragraphs": true,
    });

    const spec = buildFooterMenuItemsSpec(state);

    expect(spec.map((entry) => [entry.id, entry.text, entry.checked])).toEqual([
      ["statusbar.show-words", "Words", true],
      ["statusbar.show-characters", "Characters", false],
      ["statusbar.show-paragraphs", "Paragraphs", true],
    ]);
  });

  test("toggling a visible metric requests hiding it, and vice versa", () => {
    const state = makeState({
      "statusbar.show-words": true,
      "statusbar.show-characters": false,
      "statusbar.show-paragraphs": true,
    });

    const spec = buildFooterMenuItemsSpec(state);
    for (const entry of spec) entry.action();

    expect(state.toggles).toEqual([
      ["statusbar.show-words", false],
      ["statusbar.show-characters", true],
      ["statusbar.show-paragraphs", false],
    ]);
  });

  test("opens at the click point, never the window centre on Wayland", async () => {
    await showFooterContextMenu(
      makeState({
        "statusbar.show-words": true,
        "statusbar.show-characters": true,
        "statusbar.show-paragraphs": true,
      }),
      { x: 640, y: 980 },
    );

    expect(showNativeContextMenu).toHaveBeenCalledWith(expect.any(Array), { x: 640, y: 980 });
  });

  test("registry stat keys stay aligned with the DocumentStats shape", () => {
    expect(FOOTER_METRICS.map((metric) => metric.statKey)).toEqual([
      "words",
      "characters",
      "paragraphs",
    ]);
  });
});
