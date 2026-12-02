// An inactive plugin-file tab is `display: none` (Obsidian parity: the plugin's view sees 0x0 and
// pauses), and `onResize` nudges the view when its tab comes back. Host behaviour, not page
// visibility (`PageSlot`).
// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@/hooks/editor-api", async (importOriginal) => ({
  ...(await importOriginal<object>()),
  replaceTabLocation: vi.fn(),
}));

import { PluginFileTab } from "../web/components/plugin-file-tab";
import { usePluginsStore } from "../web/stores/plugins-store";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const location = { kind: "plugin-file", path: "/v/a.board", viewType: "board" } as never;
let host: HTMLElement;
let root: Root;
const onResize = vi.fn();

beforeEach(() => {
  onResize.mockClear();
  const leaf = { containerEl: document.createElement("div"), onResize } as never;
  usePluginsStore.setState({
    fileViewsReady: true,
    ensureFileLeaf: vi.fn(async () => {}),
    fileLeaves: new Map([["t1", { leaf, status: "ready" }]]),
  } as never);
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
});

const render = (isActive: boolean) =>
  act(() => root.render(<PluginFileTab location={location} isActive={isActive} tabId="t1" />));

describe("PluginFileTab", () => {
  it("sits under display:none while inactive and resizes the view when it becomes active", () => {
    render(false);
    const tab = () => host.querySelector<HTMLElement>("[data-plugin-file-tab]")!;
    expect(tab().closest(".hidden")).not.toBeNull();
    onResize.mockClear();
    render(true);
    expect(tab().closest(".hidden")).toBeNull();
    expect(onResize).toHaveBeenCalledTimes(1);
  });
});
