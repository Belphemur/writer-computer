import { beforeEach, describe, expect, test, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(),
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(() => Promise.resolve(() => {})),
}));

vi.mock("@/lib/theme", () => ({
  applyTheme: vi.fn(),
  applyCssVarBindings: vi.fn(),
}));

import { MENU_EVENT_HANDLERS } from "../src/hooks/use-menu-events";
import { workspaceListeners } from "../src/lib/features/workspace-events";
import { SECRET_ENTRY_DONE, tauriSecretsClient } from "../src/lib/secrets-client";
import { setSecretsClient, useSecretsStore } from "../src/stores/secrets-store";
import { useEditorStore } from "../src/stores/editor-store";
import { useWorkspaceStore } from "../src/stores/workspace-store";

beforeEach(() => {
  vi.clearAllMocks();
  useWorkspaceStore.setState({ chromeMode: "workspace" });
  useEditorStore.setState({
    openFiles: new Map(),
    tabs: [],
    activeTabId: null,
    activeFilePath: null,
  });
});

describe("menu-events", () => {
  test("menu:open-preferences opens a settings tab", () => {
    const handler = MENU_EVENT_HANDLERS["menu:open-preferences"];
    expect(handler).toBeDefined();

    handler!();

    const tabs = useEditorStore.getState().tabs;
    expect(tabs).toHaveLength(1);
    expect(tabs[0]!.location.kind).toBe("settings");
    expect(useEditorStore.getState().activeTabId).toBe(tabs[0]!.id);
  });

  test("menu:open-preferences focuses the existing settings tab instead of duplicating", () => {
    const handler = MENU_EVENT_HANDLERS["menu:open-preferences"]!;

    handler();
    const firstId = useEditorStore.getState().activeTabId;
    handler();
    const secondId = useEditorStore.getState().activeTabId;

    const settingsTabs = useEditorStore
      .getState()
      .tabs.filter((tab) => tab.location.kind === "settings");
    expect(settingsTabs).toHaveLength(1);
    expect(secondId).toBe(firstId);
  });

  // Settings > Secrets is not mounted here: the window stored something after the user left it.
  test("a finished secret entry reaches running plugins and the list with Settings closed", async () => {
    const entry = { id: "JIRA_TOKEN", consumers: ["plugins"] };
    setSecretsClient({
      ...tauriSecretsClient,
      listEntries: async () => ({ entries: [entry], consumers: [] }),
    });
    const onSecretsChanged = vi.fn();
    const off = workspaceListeners.add("t.secrets", {
      owner: "t",
      id: "t.secrets",
      onSecretsChanged,
    });
    try {
      for (const payload of [
        { name: "JIRA_TOKEN", replaced: true },
        { added: [], replaced: ["JIRA_TOKEN"] },
      ]) {
        onSecretsChanged.mockClear();
        useSecretsStore.setState({ ids: [] });
        MENU_EVENT_HANDLERS[SECRET_ENTRY_DONE]!(payload);
        await vi.waitFor(() => expect(useSecretsStore.getState().ids).toEqual(["JIRA_TOKEN"]));
        expect(onSecretsChanged).toHaveBeenCalledTimes(1);
      }
    } finally {
      off();
      setSecretsClient(tauriSecretsClient);
    }
  });

  test("menu:open-preferences is ignored in compact file mode", () => {
    useWorkspaceStore.setState({ chromeMode: "compact-file" });

    MENU_EVENT_HANDLERS["menu:open-preferences"]!();

    expect(useEditorStore.getState().tabs).toEqual([]);
  });
});
