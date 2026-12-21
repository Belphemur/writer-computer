// @vitest-environment jsdom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(() => Promise.resolve(() => {})) }));

import { useNoteTimestampsKept } from "../src/hooks/use-note-timestamps-kept";
import { SETTINGS_SCHEMA } from "../src/lib/settings-schema";
import { NOTE_TIMESTAMPS_SETTING } from "../src/lib/note-timestamps";
import { useSettingsStore } from "../src/stores/settings-store";
import { useWorkspaceStore } from "../src/stores/workspace-store";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

afterEach(() => useWorkspaceStore.setState({ root: null }));

async function kept(root: string | null, settings: Record<string, unknown>, path: string) {
  useWorkspaceStore.setState({ root });
  useSettingsStore.setState({ settings, isLoaded: true });
  let out: boolean | null = null;
  function Probe() {
    out = useNoteTimestampsKept(path);
    return null;
  }
  const r = createRoot(document.createElement("div"));
  await act(async () => r.render(<Probe />));
  await act(async () => r.unmount());
  return out;
}

describe("the web reader of the note-timestamps switch", () => {
  it("takes its default from the schema: on, with nothing stored", async () => {
    const def = SETTINGS_SCHEMA.find((d) => d.key === NOTE_TIMESTAMPS_SETTING);
    expect(def?.default).toBe(true);
    expect(await kept("/vault", {}, "/vault/a.md")).toBe(true);
  });

  it("follows a vault that says off, a note that is not eligible and no vault at all", async () => {
    expect(await kept("/vault", { [NOTE_TIMESTAMPS_SETTING]: false }, "/vault/a.md")).toBe(false);
    expect(await kept("/vault", {}, "/vault/.obsidian/a.md")).toBe(false);
    expect(await kept(null, {}, "/vault/a.md")).toBe(false);
  });
});
