// The plugin API's opens (`openLinkText`, `leaf.openFile`) onto Writer's link rule: `newLeaf` is a
// new tab, and Obsidian's own `OpenViewState.active: false` is the one background open left
// (SPECs/link-activation-spec.md, 2026-12-15).
import { describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

import { pluginOpenMode } from "../web/stores/plugins-store";

describe("pluginOpenMode", () => {
  it.each([
    [false, undefined, "current", false],
    [false, true, "current", false],
    [false, false, "current", false], // no new leaf: `active` has nothing to keep behind
    [true, undefined, "new-tab-active", false],
    [true, true, "new-tab-active", false],
    [true, false, "new-tab-active", true],
  ] as const)("newLeaf %s, active %s", (newLeaf, active, intent, background) => {
    expect(pluginOpenMode(newLeaf, active)).toEqual({ intent, background });
  });
});
