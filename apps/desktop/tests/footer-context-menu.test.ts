import { beforeEach, describe, expect, expectTypeOf, test, vi } from "vite-plus/test";

const showNativeContextMenu = vi.hoisted(() => vi.fn(async (_spec: unknown, _at?: unknown) => {}));
vi.mock("../src/components/editor-area/editor-context-menu", () => ({ showNativeContextMenu }));

import {
  buildFooterMenuItemsSpec,
  showFooterContextMenu,
  type FooterContextMenuState,
} from "../src/components/editor-area/footer-context-menu";
import {
  FOOTER_ITEMS,
  type FooterItemSettingKey,
} from "../src/components/editor-area/footer-items";

beforeEach(() => showNativeContextMenu.mockClear());

function makeState(
  visibility: Record<FooterItemSettingKey, boolean>,
): FooterContextMenuState & { toggles: Array<[FooterItemSettingKey, boolean]> } {
  const toggles: Array<[FooterItemSettingKey, boolean]> = [];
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
      "statusbar.show-zoom": true,
    });

    const spec = buildFooterMenuItemsSpec(state);

    expect(spec.map((entry) => [entry.id, entry.text, entry.checked])).toEqual([
      ["statusbar.show-words", "Words", true],
      ["statusbar.show-characters", "Characters", false],
      ["statusbar.show-paragraphs", "Paragraphs", true],
      ["statusbar.show-zoom", "Zoom", true],
    ]);
  });

  test("toggling a visible metric requests hiding it, and vice versa", () => {
    const state = makeState({
      "statusbar.show-words": true,
      "statusbar.show-characters": false,
      "statusbar.show-paragraphs": true,
      "statusbar.show-zoom": true,
    });

    const spec = buildFooterMenuItemsSpec(state);
    for (const entry of spec) entry.action();

    expect(state.toggles).toEqual([
      ["statusbar.show-words", false],
      ["statusbar.show-characters", true],
      ["statusbar.show-paragraphs", false],
      ["statusbar.show-zoom", false],
    ]);
  });

  test("opens at the click point, never the window centre on Wayland", async () => {
    await showFooterContextMenu(
      makeState({
        "statusbar.show-words": true,
        "statusbar.show-characters": true,
        "statusbar.show-paragraphs": true,
        "statusbar.show-zoom": true,
      }),
      { x: 640, y: 980 },
    );

    expect(showNativeContextMenu).toHaveBeenCalledWith(expect.any(Array), { x: 640, y: 980 });
  });

  test("the key type is exactly the union of the status bar keys", () => {
    expectTypeOf<FooterItemSettingKey>().toEqualTypeOf<
      | "statusbar.show-words"
      | "statusbar.show-characters"
      | "statusbar.show-paragraphs"
      | "statusbar.show-zoom"
    >();
  });

  test("the registry lists the counts, then the zoom", () => {
    expect(FOOTER_ITEMS.map((item) => item.settingKey)).toEqual([
      "statusbar.show-words",
      "statusbar.show-characters",
      "statusbar.show-paragraphs",
      "statusbar.show-zoom",
    ]);
  });
});
