// @vitest-environment jsdom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(() => Promise.resolve(() => {})) }));

import { SettingRows } from "../src/components/settings-panel/setting-rows";
import { SETTINGS_SCHEMA } from "../src/lib/settings-schema";
import { NOTE_TIMESTAMPS_SETTING } from "../src/lib/note-timestamps";
import { useSettingsStore } from "../src/stores/settings-store";
import { useWorkspaceStore } from "../src/stores/workspace-store";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const defs = SETTINGS_SCHEMA.filter((d) => d.key === NOTE_TIMESTAMPS_SETTING);

async function render(root: string | null) {
  useWorkspaceStore.setState({ root });
  useSettingsStore.setState({ settings: {}, isLoaded: true });
  const host = document.createElement("div");
  const r = createRoot(host);
  await act(async () => r.render(<SettingRows defs={defs} />));
  return { host, r };
}

afterEach(() => useWorkspaceStore.setState({ root: null }));

describe("a row that writes the vault's own config", () => {
  it("is not offered while no vault is open, and is once one is", async () => {
    expect(defs.length).toBe(1);
    const none = await render(null);
    expect(none.host.textContent).not.toContain(defs[0].label);
    await act(async () => none.r.unmount());
    const open = await render("/vault");
    expect(open.host.textContent).toContain(defs[0].label);
    await act(async () => open.r.unmount());
  });
});
