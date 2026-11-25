// @vitest-environment jsdom
// Settings > Agent: the harness tabs are the only harness picker. The page opens on the default
// harness's tab, that tab carries a "Default" mark, another usable tab offers "Make default"
// (writes `agent.default-backend`, the mark follows), and with one usable harness there are no
// default controls. The old "Default agent" dropdown is gone.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";
import { memoryOverview } from "@features/agent/tests/memory-fixture";
import { mcpMenu } from "@features/agent/tests/mcp-fixture";

const invokeMock = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn(), ask: vi.fn() }));
vi.mock("@/lib/preferences", () => ({
  getPreference: vi.fn(async (_k: string, fallback: unknown) => fallback),
  setPreference: vi.fn(async () => {}),
}));

import { AgentSection } from "@features/agent/web/agent-section";
import { resetBackendUsabilityForTests } from "@features/agent/web/stores/backend-usability";
import { SETTINGS_SCHEMA } from "@/lib/settings-schema";
import { useSettingsStore } from "@/stores/settings-store";
import { FIXTURE_ID, registerFixtureBackend } from "./helpers/fixture-backend";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

describe("the default harness in Settings > Agent", () => {
  let container: HTMLElement;
  let root: Root;
  let unregister: (() => void) | null;
  let fixtureFound: boolean;
  const writes: [string, unknown][] = [];
  const q = (sel: string) => container.querySelector<HTMLElement>(sel);
  const marked = () =>
    [...container.querySelectorAll("[data-agent-default-mark]")].map((m) =>
      m.closest("[role=tab]")?.getAttribute("data-agent-backend-tab"),
    );
  const selectedTab = () =>
    q("[role=tab][aria-selected=true]")?.getAttribute("data-agent-backend-tab");
  const mount = async (settings: Record<string, unknown> = {}) => {
    useSettingsStore.setState({
      settings: {
        ...Object.fromEntries(SETTINGS_SCHEMA.map((d) => [d.key, d.default])),
        ...settings,
      },
      isLoaded: true,
    });
    await act(async () => root.render(<AgentSection />));
    await act(async () => new Promise((r) => setTimeout(r, 30)));
  };

  beforeEach(() => {
    window.matchMedia ??= ((query: string) => ({
      matches: false,
      media: query,
      addEventListener() {},
      removeEventListener() {},
      addListener() {},
      removeListener() {},
      onchange: null,
      dispatchEvent: () => false,
    })) as unknown as typeof window.matchMedia;
    fixtureFound = true;
    writes.length = 0;
    invokeMock.mockReset();
    invokeMock.mockImplementation(async (cmd: string, args: Record<string, unknown>) => {
      if (cmd === "plugin:agent|agent_detect_binary")
        return { found: true, path: "/synthetic/bin/claude", version: "2.1.325", source: "path" };
      if (cmd === "plugin:agent|agent_memory_list") return memoryOverview({ vaultFiles: [] });
      if (cmd === "plugin:agent|agent_mcp_servers") return mcpMenu();
      if (cmd === "set_setting") {
        writes.push([String(args.key), args.value]);
        useSettingsStore.setState((s) => ({
          settings: { ...s.settings, [String(args.key)]: args.value },
        }));
        return args.value;
      }
      return [];
    });
    resetBackendUsabilityForTests();
    unregister = null;
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });
  afterEach(() => {
    act(() => root.unmount());
    container.remove();
    unregister?.();
  });

  const withFixture = () => {
    unregister = registerFixtureBackend({
      detect: async () => ({ found: fixtureFound, path: "/synthetic/bin/f", version: "1.0.0" }),
    });
  };

  it("opens on the default harness's tab, marked Default, with no dropdown", async () => {
    withFixture();
    await mount({ "agent.default-backend": FIXTURE_ID });
    expect(selectedTab()).toBe(FIXTURE_ID);
    expect(marked()).toEqual([FIXTURE_ID]);
    expect(q("[data-agent-make-default]")).toBeNull();
    expect(q("select[aria-label='Default agent']")).toBeNull();
  });

  it("Make default writes the setting and moves the mark", async () => {
    withFixture();
    await mount();
    expect(selectedTab()).toBe("claude");
    expect(marked()).toEqual(["claude"]);
    await act(async () => q(`[data-agent-backend-tab=${FIXTURE_ID}]`)!.click());
    expect(selectedTab()).toBe(FIXTURE_ID);
    expect(marked()).toEqual(["claude"]);
    await act(async () => q("[data-agent-make-default]")!.click());
    expect(writes).toContainEqual(["agent.default-backend", FIXTURE_ID]);
    expect(marked()).toEqual([FIXTURE_ID]);
    expect(q("[data-agent-make-default]")).toBeNull();
  });

  it("with one usable harness there are no marks and no Make default", async () => {
    fixtureFound = false;
    withFixture();
    await mount();
    await act(async () => q(`[data-agent-backend-tab=${FIXTURE_ID}]`)!.click());
    expect(marked()).toEqual([]);
    expect(q("[data-agent-make-default]")).toBeNull();
  });
});
