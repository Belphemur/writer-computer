// @vitest-environment jsdom
// Settings > Agent > OpenCode: the tab the `agent.backends` point adds, its status card, the models
// table (provider tabs, chips, search, the Enabled switch writing `agent.opencode.disabled-models`), the saved
// permission rules, and the kill switch taking all of it away.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";
import { memoryOverview } from "@features/agent/tests/memory-fixture";
import { mcpMenu } from "@features/agent/tests/mcp-fixture";
import { MIN_VERSION, MODELS, STATUS_READY } from "./fixtures";
import {
  closeDropdown,
  dropdownOptions,
  dropdownTrigger,
  dropdownValues,
  openDropdown,
  pickDropdownValue,
  typeInDropdown,
} from "@tests/helpers/dropdown";

const invokeMock = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));
vi.mock("@/lib/preferences", () => ({
  getPreference: vi.fn(async (_k: string, fallback: unknown) => fallback),
  setPreference: vi.fn(async () => {}),
}));

import agentFeature from "@features/agent/web/index";
import opencodeFeature from "../web/index";
import { featureHost } from "@/lib/features/registry";
import {
  agentBackendContributions,
  invalidateBackendModels,
  resetBackendModelsForTests,
} from "@/lib/features/agent-backends";
import { featuresWithOwnPage } from "@/lib/features/settings-sections";
import { useFeatureSections } from "@/hooks/use-feature-sections";
import { SettingsPanel } from "@/components/settings-panel";
import { SETTINGS_SCHEMA } from "@/lib/settings-schema";
import { resetBackendUsabilityForTests } from "@features/agent/web/stores/backend-usability";
import { useSettingsStore } from "@/stores/settings-store";
import { useUIStore } from "@/stores/ui-store";
import { useWorkspaceStore } from "@/stores/workspace-store";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const DISABLED_KEY = "agent.opencode.disabled-models";
const PROVIDERS_KEY = "agent.opencode.disabled-providers";

describe("Settings > Agent > OpenCode", { timeout: 30_000 }, () => {
  let container: HTMLElement;
  let root: Root;
  let status: unknown;
  let models: () => Promise<unknown>;
  let rules: { id: string; action: string; resource: string }[];
  let projectScoped: boolean;
  let removeError: Error | null;
  let providers: { id: string; name: string; off: boolean }[];
  let reconfigureError: Error | null;
  const writes: [string, unknown][] = [];
  const calls: [string, unknown][] = [];
  const q = (sel: string) => container.querySelector<HTMLElement>(sel);
  const qa = (sel: string) => [...container.querySelectorAll<HTMLElement>(sel)];
  const flush = () => act(async () => {});
  const button = (text: string) =>
    [...container.querySelectorAll("button")].find((b) => b.textContent?.trim() === text);
  const rows = () => qa("[data-opencode-model]").map((r) => r.dataset.opencodeModel);

  async function openTab() {
    await act(async () => root.render(<SettingsPanel isActive />));
    await vi.waitFor(() => expect(q("[data-agent-backend-tab=opencode]")).not.toBeNull(), {
      timeout: 20_000,
    });
    await act(async () => q("[data-agent-backend-tab=opencode]")!.click());
    // every wait has the same generous deadline: the first render pulls a lazy chunk, and a loaded
    // machine takes seconds for it (the default one second made this flaky)
    await vi.waitFor(
      () => expect(q("[data-agent-status]")?.dataset.agentStatus).not.toBe("checking"),
      { timeout: 20_000 },
    );
    // the panel is a lazy chunk of the feature
    await vi.waitFor(() => expect(q("[data-opencode-panel]")).not.toBeNull(), { timeout: 20_000 });
    await flush();
  }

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
    writes.length = 0;
    calls.length = 0;
    resetBackendUsabilityForTests();
    resetBackendModelsForTests();
    status = STATUS_READY;
    models = async () => MODELS;
    rules = [{ id: "psv_fake1", action: "bash", resource: "git status" }];
    projectScoped = true;
    removeError = null;
    reconfigureError = null;
    providers = [
      { id: "acme", name: "Acme AI", off: false },
      { id: "zed", name: "Zed Labs", off: false },
    ];
    invokeMock.mockReset();
    invokeMock.mockImplementation(async (cmd: string, args: Record<string, unknown>) => {
      calls.push([cmd, args]);
      if (cmd === "plugin:agent|agent_detect_binary")
        return { found: true, path: "/synthetic/bin/claude", version: "2.1.325", source: "path" };
      if (cmd === "plugin:agent|agent_memory_list") return memoryOverview({ vaultFiles: [] });
      if (cmd === "plugin:agent|agent_mcp_servers") return mcpMenu();
      if (cmd === "plugin:opencode|opencode_status") {
        if (status instanceof Error) throw status;
        return status;
      }
      if (cmd === "plugin:opencode|opencode_models") return models();
      if (cmd === "plugin:opencode|opencode_providers") return providers;
      if (cmd === "plugin:opencode|opencode_reconfigure") {
        if (reconfigureError) throw reconfigureError;
        return null;
      }
      if (cmd === "plugin:opencode|opencode_saved_rules") return { rules, projectScoped };
      if (cmd === "plugin:opencode|opencode_remove_saved_rule") {
        if (removeError) throw removeError;
        rules = rules.filter((r) => r.id !== args.id);
        return null;
      }
      if (cmd === "set_setting") {
        writes.push([String(args.key), args.value]);
        return args.value;
      }
      return [];
    });
    featureHost.register(agentFeature);
    featureHost.register(opencodeFeature);
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
    useSettingsStore.setState({
      settings: Object.fromEntries(SETTINGS_SCHEMA.map((d) => [d.key, d.default])),
      isLoaded: true,
    });
    useUIStore.setState({ settingsSection: "agent" });
    useWorkspaceStore.setState({ root: "/synthetic-vault" });
  });

  afterEach(async () => {
    act(() => root.unmount());
    container.remove();
    await featureHost.unregister("opencode");
    await featureHost.unregister("agent");
  });

  it("adds a tab next to Claude, enabled, and Codex stays coming soon", async () => {
    await openTab();
    const tab = (id: string) => q(`[data-agent-backend-tab=${id}]`);
    await vi.waitFor(
      () => {
        expect(qa("[data-agent-backend-tab]").map((t) => t.dataset.agentBackendTab)).toEqual([
          "claude",
          "opencode",
          "codex",
        ]);
        expect(tab("opencode")?.hasAttribute("disabled")).toBe(false);
        expect(tab("opencode")?.getAttribute("aria-selected")).toBe("true");
      },
      { timeout: 20_000 },
    );
    const note = q("[data-opencode-panel]")?.textContent ?? "";
    expect(note).toContain("Your global OpenCode config, plugins and instructions apply.");
    expect(note).toContain("MCP servers stay off until you switch them on below");
    expect(note).toContain("Global permission allows do not apply");
    expect(note).not.toContain("does not apply.");
    expect(q("[data-opencode-config-skipped]")).toBeNull();
  });

  it("says why the global config is not loaded when the server reports an MCP policy", async () => {
    status = { ...STATUS_READY, globalConfig: "skipped-mcp-policy" };
    await openTab();
    await vi.waitFor(() =>
      expect(q("[data-opencode-config-skipped]")?.textContent).toBe(
        "Your OpenCode config sets an MCP policy, so Writer uses its own config only.",
      ),
    );
  });

  describe("status card", () => {
    it("Ready: the version in the badge, the path below", async () => {
      await openTab();
      expect(q("[data-agent-status]")?.dataset.agentStatus).toBe("ready");
      expect(q("[data-agent-status]")?.textContent).toBe(`✓ Ready · ${MIN_VERSION}`);
      expect(q("[data-agent-binary-status]")?.textContent).toContain("/synthetic/bin/opencode");
    });

    it("Not found: Install instructions and Locate, in OpenCode's own words", async () => {
      status = { ...STATUS_READY, found: false, path: null, version: null };
      await openTab();
      expect(q("[data-agent-status]")?.dataset.agentStatus).toBe("not-found");
      expect(q("[data-agent-binary-status]")?.textContent).toContain("OpenCode was not found");
      expect(q("[data-agent-binary-status]")?.textContent).not.toMatch(/claude/i);
      expect(button("Install instructions")).toBeTruthy();
      expect(button("Locate…")).toBeTruthy();
    });

    it("Unsupported version", async () => {
      status = { ...STATUS_READY, version: "2.0.0", supported: false };
      await openTab();
      expect(q("[data-agent-status]")?.dataset.agentStatus).toBe("unsupported-version");
      expect(q("[data-agent-binary-status]")?.textContent).toContain(MIN_VERSION);
    });

    it("a refused version names itself and says to update, never that it may work", async () => {
      status = { ...STATUS_READY, version: "2.0.0", supported: false, versionIssue: "tooOld" };
      await openTab();
      const text = q("[data-agent-binary-status]")?.textContent ?? "";
      expect(text).toContain("2.0.0");
      expect(text).toContain(`update to ${MIN_VERSION} or newer`);
      expect(text).not.toMatch(/may still work|Tested with/);
    });

    it("a pre-release of the minimum shows its own version, not the release it is before", async () => {
      const pre = `${MIN_VERSION}-beta.1`;
      status = { ...STATUS_READY, version: pre, supported: false, versionIssue: "tooOld" };
      await openTab();
      const text = q("[data-agent-binary-status]")?.textContent ?? "";
      expect(text).toContain(`${pre}.`);
      expect(text).toContain(`update to ${MIN_VERSION} or newer`);
    });

    it("a newer major is not supported yet, and is never told to update", async () => {
      status = { ...STATUS_READY, version: "3.0.0", supported: false, versionIssue: "newerMajor" };
      await openTab();
      const text = q("[data-agent-binary-status]")?.textContent ?? "";
      const major = MIN_VERSION.split(".")[0];
      expect(text).toContain("3.0.0");
      expect(text).toContain(
        `Not supported yet: Writer supports OpenCode ${major}.x from ${MIN_VERSION}`,
      );
      expect(text).not.toMatch(/update to|may still work/);
    });

    it("a version the backend calls unsupported is Unsupported, whatever the number", async () => {
      status = { ...STATUS_READY, version: "3.0.0", supported: false, versionIssue: "newerMajor" };
      await openTab();
      expect(q("[data-agent-status]")?.dataset.agentStatus).toBe("unsupported-version");
      expect(q("[data-agent-binary-status]")?.textContent).toContain("3.0.0");
      expect(q("[data-agent-binary-status]")?.textContent).toContain(MIN_VERSION);
    });

    it("a version the backend calls supported is Ready, with no minimum of Writer's own", async () => {
      status = { ...STATUS_READY, version: "2.0.1", supported: true, minVersion: "1.0.0" };
      await openTab();
      expect(q("[data-agent-status]")?.dataset.agentStatus).toBe("ready");
    });

    it("Could not check", async () => {
      status = new Error("probe failed");
      await openTab();
      expect(q("[data-agent-status]")?.dataset.agentStatus).toBe("error");
      expect(q("[data-agent-binary-status]")?.textContent).toContain("probe failed");
    });

    it("Re-detect asks again", async () => {
      await openTab();
      const before = calls.filter(([c]) => c === "plugin:opencode|opencode_status").length;
      await act(async () => button("Re-detect")!.click());
      await flush();
      expect(calls.filter(([c]) => c === "plugin:opencode|opencode_status").length).toBe(
        before + 1,
      );
    });
  });

  describe("models table", () => {
    it("shows a loading line, then every model with provider, marks, window and cost", async () => {
      let release!: () => void;
      models = () => new Promise((r) => (release = () => r(MODELS)));
      await openTab();
      expect(q("[data-opencode-loading]")).not.toBeNull();
      expect(q("[data-opencode-models]")).toBeNull();
      await act(async () => release());
      await flush();
      expect(rows()).toEqual(["acme/big-1", "acme/small-1", "zed/free-1", "zed/retired-1"]);
      const big = q("[data-opencode-model='acme/big-1']")!;
      expect(big.textContent).toContain("Big One");
      expect(big.textContent).toContain("Acme AI");
      expect(big.textContent).toContain("1M");
      expect(big.textContent).toContain("$0.30 / $2.50");
      expect(big.querySelector("[aria-label='Reasoning']")).not.toBeNull();
      expect(big.querySelector("[aria-label='PDF input']")).not.toBeNull();
      expect(q("[data-opencode-model='zed/free-1']")?.textContent).toContain("Free");
      expect(q("[data-opencode-model='zed/retired-1']")?.textContent).toContain("-");
    });

    it("shows the error and Retry when the list cannot be read", async () => {
      models = async () => {
        throw new Error("server did not start");
      };
      await openTab();
      expect(q("[data-opencode-error]")?.textContent).toContain("server did not start");
      models = async () => MODELS;
      await act(async () => button("Retry")!.click());
      await flush();
      expect(q("[data-opencode-error]")).toBeNull();
      expect(rows()).toHaveLength(4);
    });

    it("Re-detect asks the server for its models again, and a failed ask keeps the rows with a Retry", async () => {
      await openTab();
      const asked = () => calls.filter(([c]) => c === "plugin:opencode|opencode_models").length;
      const before = asked();
      expect(rows()).toHaveLength(4);
      models = async () => {
        throw new Error("server went away");
      };
      await act(async () => button("Re-detect")!.click());
      await flush();
      expect(asked()).toBe(before + 1);
      // the last list stays, and the reason and Retry show beside it
      expect(rows()).toHaveLength(4);
      expect(q("[data-opencode-error]")?.textContent).toContain("server went away");
      models = async () => MODELS;
      await act(async () => button("Retry")!.click());
      await flush();
      expect(asked()).toBe(before + 2);
      expect(q("[data-opencode-error]")).toBeNull();
      expect(rows()).toHaveLength(4);
    });

    const tab = (name: string) => q(`[data-opencode-tab='${name}']`) as HTMLButtonElement;
    const chip = (id: string) => q(`[data-opencode-chip=${id}]`) as HTMLButtonElement;
    const type = async (value: string) => {
      const search = q("input[aria-label='Search models']") as HTMLInputElement;
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(
          search,
          value,
        );
        search.dispatchEvent(new Event("input", { bubbles: true }));
      });
    };

    it("has All first, then a tab per provider from the list", async () => {
      await openTab();
      expect(qa("[data-opencode-tab]").map((t) => t.textContent)).toEqual([
        "All",
        "Acme AI",
        "Zed Labs",
      ]);
      expect(tab("all").getAttribute("aria-selected")).toBe("true");
      await act(async () => tab("provider:Zed Labs").click());
      expect(rows()).toEqual(["zed/free-1", "zed/retired-1"]);
      expect(tab("provider:Zed Labs").getAttribute("aria-selected")).toBe("true");
    });

    it("the provider tabs are a roving tablist: ArrowRight moves to the next tab and selects it", async () => {
      await openTab();
      expect(tab("all").tabIndex).toBe(0);
      expect(tab("provider:Acme AI").tabIndex).toBe(-1);
      const arrow = async (key: string) =>
        act(async () => {
          document.activeElement!.dispatchEvent(
            new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true }),
          );
        });
      tab("all").focus();
      await arrow("ArrowRight");
      expect(tab("provider:Acme AI").getAttribute("aria-selected")).toBe("true");
      expect(document.activeElement).toBe(tab("provider:Acme AI"));
      expect(rows()).toEqual(["acme/big-1", "acme/small-1"]);
      await arrow("ArrowRight");
      await arrow("ArrowRight");
      // wraps back to All
      expect(tab("all").getAttribute("aria-selected")).toBe("true");
      await arrow("ArrowLeft");
      expect(tab("provider:Zed Labs").getAttribute("aria-selected")).toBe("true");
    });

    it("the Enabled and Free chips combine with the tab and the search", async () => {
      await openTab();
      await act(async () => chip("free").click());
      expect(chip("free").getAttribute("aria-pressed")).toBe("true");
      expect(rows()).toEqual(["zed/free-1"]);
      await act(async () => chip("free").click());
      await act(async () => chip("enabled").click());
      // the retired model is not enabled
      expect(rows()).toEqual(["acme/big-1", "acme/small-1", "zed/free-1"]);
      await act(async () => tab("provider:Acme AI").click());
      expect(rows()).toEqual(["acme/big-1", "acme/small-1"]);
      await type("small");
      expect(rows()).toEqual(["acme/small-1"]);
      await act(async () => chip("free").click());
      expect(q("[data-opencode-models]")?.textContent).toContain("No models match.");
    });

    it("searches over name and provider", async () => {
      await openTab();
      await type("zed");
      expect(rows()).toEqual(["zed/free-1", "zed/retired-1"]);
      await type("nothing");
      expect(q("[data-opencode-models]")?.textContent).toContain("No models match.");
    });

    it("falls back to All when the selected provider leaves a refreshed list", async () => {
      await openTab();
      await act(async () => tab("provider:Zed Labs").click());
      expect(rows()).toEqual(["zed/free-1", "zed/retired-1"]);
      models = async () => MODELS.filter((m) => m.providerId === "acme");
      providers = providers.filter((p) => p.id === "acme");
      await act(async () => {
        invalidateBackendModels("opencode");
      });
      await flush();
      expect(qa("[data-opencode-tab]").map((t) => t.textContent)).toEqual(["All", "Acme AI"]);
      expect(tab("all").getAttribute("aria-selected")).toBe("true");
      expect(rows()).toEqual(["acme/big-1", "acme/small-1"]);
    });

    it("the Enabled switch writes agent.opencode.disabled-models and the Enabled chip follows", async () => {
      await openTab();
      const sw = () =>
        q("[data-opencode-model='acme/small-1'] button[role=switch]") as HTMLButtonElement;
      expect(sw().getAttribute("aria-checked")).toBe("true");
      await act(async () => sw().click());
      await flush();
      expect(writes).toContainEqual([DISABLED_KEY, ["acme/small-1"]]);
      expect(sw().getAttribute("aria-checked")).toBe("false");
      await act(async () => chip("enabled").click());
      expect(rows()).toEqual(["acme/big-1", "zed/free-1"]);
      // and back on
      await act(async () => chip("enabled").click());
      await act(async () => sw().click());
      await flush();
      expect(writes.at(-1)).toEqual([DISABLED_KEY, []]);
    });

    it("a model the server turned off is dimmed and its switch cannot be used", async () => {
      await openTab();
      const row = q("[data-opencode-model='zed/retired-1']")!;
      expect(row.dataset.unavailable).toBe("true");
      expect(row.querySelector<HTMLButtonElement>("button[role=switch]")!.disabled).toBe(true);
    });

    it("only 50 rows are drawn until Show more", async () => {
      models = async () =>
        Array.from({ length: 120 }, (_, i) => ({ ...MODELS[1]!, id: `p/m${i}`, name: `M${i}` }));
      await openTab();
      expect(rows()).toHaveLength(50);
      await act(async () => q("[data-opencode-more]")!.click());
      expect(rows()).toHaveLength(100);
    });
  });

  describe("matching models menu", () => {
    const tab = (name: string) => q(`[data-opencode-tab='${name}']`) as HTMLButtonElement;
    const chip = (id: string) => q(`[data-opencode-chip=${id}]`) as HTMLButtonElement;
    const type = async (value: string) => {
      const search = q("input[aria-label='Search models']") as HTMLInputElement;
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(
          search,
          value,
        );
        search.dispatchEvent(new Event("input", { bubbles: true }));
      });
    };
    const openMenu = async () => {
      await act(async () => q("[data-opencode-bulk]")!.click());
    };
    const item = (name: string) =>
      [...document.querySelectorAll<HTMLButtonElement>("[role=menuitem]")].find((b) =>
        b.textContent?.startsWith(name),
      )!;
    const pick = async (name: string) => {
      await act(async () => item(name).click());
      await flush();
    };
    const listWrites = () => writes.filter(([k]) => k === DISABLED_KEY);

    it("Disable all switches off exactly the rows shown, in one write", async () => {
      await openTab();
      await act(async () => tab("provider:Acme AI").click());
      await type("one");
      expect(rows()).toEqual(["acme/big-1", "acme/small-1"]);
      await openMenu();
      expect(document.querySelector("[role=menu]")?.textContent).toContain("Matching models");
      await pick("Disable all");
      expect(listWrites()).toEqual([[DISABLED_KEY, ["acme/big-1", "acme/small-1"]]]);
      // the rest of the list is untouched
      await type("");
      await act(async () => tab("all").click());
      const on = (id: string) =>
        q(`[data-opencode-model='${id}'] button[role=switch]`)!.getAttribute("aria-checked");
      expect(on("acme/big-1")).toBe("false");
      expect(on("zed/free-1")).toBe("true");
    });

    it("Enable all leaves the models of a switched-off provider alone", async () => {
      useSettingsStore.setState((s) => ({
        settings: {
          ...s.settings,
          [DISABLED_KEY]: ["acme/big-1", "zed/free-1"],
          [PROVIDERS_KEY]: ["zed"],
        },
      }));
      await openTab();
      await openMenu();
      expect(item("Enable all").textContent).toBe("Enable all (1)");
      await pick("Enable all");
      expect(listWrites()).toEqual([[DISABLED_KEY, ["zed/free-1"]]]);
    });

    it("counts what would change and disables an item that would change nothing", async () => {
      await openTab();
      await openMenu();
      // retired-1 is the server's own off: never counted
      expect(item("Enable all").textContent).toBe("Enable all (0)");
      expect(item("Enable all").disabled).toBe(true);
      expect(item("Disable all").textContent).toBe("Disable all (3)");
      expect(item("Disable all").disabled).toBe(false);
      await act(async () => item("Enable all").click());
      expect(listWrites()).toEqual([]);
    });

    it("applies to the whole tab with an empty filter and follows the Enabled chip", async () => {
      await openTab();
      await act(async () => tab("provider:Zed Labs").click());
      await openMenu();
      expect(item("Disable all").textContent).toBe("Disable all (1)");
      await pick("Disable all");
      expect(listWrites().at(-1)).toEqual([DISABLED_KEY, ["zed/free-1"]]);
      // the Enabled chip now hides the model that was switched off
      await act(async () => chip("enabled").click());
      expect(rows()).toEqual([]);
      await act(async () => tab("all").click());
      expect(rows()).toEqual(["acme/big-1", "acme/small-1"]);
      // with the chip on, the menu acts on the two rows left
      await openMenu();
      expect(item("Disable all").textContent).toBe("Disable all (2)");
      expect(item("Enable all").textContent).toBe("Enable all (0)");
    });
  });

  describe("provider switches", () => {
    const tab = (name: string) => q(`[data-opencode-tab='${name}']`) as HTMLButtonElement;
    const sw = (id: string) =>
      q(`[data-opencode-provider='${id}'] button[role=switch]`) as HTMLButtonElement | null;
    const count = (cmd: string) => calls.filter(([c]) => c === cmd).length;

    it("offers one switch on a provider's tab, none on All", async () => {
      await openTab();
      expect(q("[data-opencode-provider]")).toBeNull();
      await act(async () => tab("provider:Zed Labs").click());
      expect(sw("zed")?.getAttribute("aria-checked")).toBe("true");
      expect(sw("acme")).toBeNull();
      expect(sw("zed")?.getAttribute("aria-label")).toBe("Enable provider Zed Labs");
    });

    it("a switch writes the list through the shared rule, then reconfigures the server", async () => {
      useSettingsStore.setState((s) => ({
        settings: { ...s.settings, [PROVIDERS_KEY]: ["other"] },
      }));
      await openTab();
      await act(async () => tab("provider:Zed Labs").click());
      const before = count("plugin:opencode|opencode_reconfigure");
      await act(async () => sw("zed")!.click());
      await flush();
      expect(writes).toContainEqual([PROVIDERS_KEY, ["other", "zed"]]);
      expect(count("plugin:opencode|opencode_reconfigure")).toBe(before + 1);
      // the write came first
      const order = calls.map(([c]) => c);
      expect(order.lastIndexOf("set_setting")).toBeLessThan(
        order.lastIndexOf("plugin:opencode|opencode_reconfigure"),
      );
      expect(sw("zed")?.getAttribute("aria-checked")).toBe("false");
      // and back on removes only its own entry
      await act(async () => sw("zed")!.click());
      await flush();
      expect(writes.at(-1)).toEqual([PROVIDERS_KEY, ["other"]]);
    });

    it("an off provider keeps its tab; the server lists no models for it, so the tab says so", async () => {
      useSettingsStore.setState((s) => ({
        settings: { ...s.settings, [PROVIDERS_KEY]: ["zed"] },
      }));
      // as the real command answers after a restart: the id stands in for the name
      models = async () => MODELS.filter((m) => m.providerId === "acme");
      providers = [
        { id: "acme", name: "Acme AI", off: false },
        { id: "zed", name: "zed", off: true },
      ];
      await openTab();
      expect(qa("[data-opencode-tab]").map((t) => t.textContent)).toEqual([
        "All",
        "Acme AI",
        "zed",
      ]);
      expect(tab("provider:zed").dataset.off).toBe("true");
      await act(async () => tab("provider:zed").click());
      expect(rows()).toEqual([]);
      expect(sw("zed")?.getAttribute("aria-checked")).toBe("false");
      expect(q("[data-opencode-models]")?.textContent).toContain("Provider off");
    });

    it("the tab stays selected after its switch, and the models and providers are read once", async () => {
      await openTab();
      await act(async () => tab("provider:Zed Labs").click());
      const read = (cmd: string) => count(`plugin:opencode|opencode_${cmd}`);
      const [p0, m0] = [read("providers"), read("models")];
      models = async () => MODELS.filter((m) => m.providerId === "acme");
      providers = [
        { id: "acme", name: "Acme AI", off: false },
        { id: "zed", name: "Zed Labs", off: true },
      ];
      await act(async () => sw("zed")!.click());
      await flush();
      expect(tab("provider:Zed Labs").getAttribute("aria-selected")).toBe("true");
      expect(sw("zed")?.getAttribute("aria-checked")).toBe("false");
      expect(read("providers") - p0).toBe(1);
      expect(read("models") - m0).toBe(1);
    });

    it("shows the reason when the server cannot apply the switch", async () => {
      reconfigureError = new Error("server did not reload");
      await openTab();
      await act(async () => tab("provider:Acme AI").click());
      await act(async () => sw("acme")!.click());
      await flush();
      expect(q("[data-opencode-provider-error]")?.textContent).toContain("server did not reload");
    });
  });

  describe("model and tier selects", () => {
    it("offer the enabled models only and write the chosen slug", async () => {
      useSettingsStore.setState((s) => ({
        settings: { ...s.settings, [DISABLED_KEY]: ["acme/small-1"] },
      }));
      await openTab();
      openDropdown("Default model");
      expect(dropdownValues()).toEqual(["", "acme/big-1", "zed/free-1"]);
      closeDropdown();
      pickDropdownValue("Default model", "zed/free-1");
      await flush();
      expect(writes).toContainEqual(["agent.opencode.model", "zed/free-1"]);
    });

    it("group the models under one header per provider, with no provider suffix on a row", async () => {
      await openTab();
      openDropdown("Default model");
      const headers = [...document.querySelectorAll("[data-dropdown-header]")].map(
        (h) => h.textContent,
      );
      expect(headers.length).toBeGreaterThan(1);
      expect(headers).toEqual([...headers].sort((a, b) => a!.localeCompare(b!)));
      expect(new Set(headers).size).toBe(headers.length);
      for (const row of dropdownOptions()) expect(row.textContent).not.toContain("(");
      // the "First enabled" entry stays pinned above the headers, outside the filter
      expect(dropdownOptions()[0]!.textContent).toBe("First enabled");
      typeInDropdown("zed");
      expect(dropdownOptions()[0]!.textContent).toBe("First enabled");
      expect(dropdownValues().filter(Boolean).length).toBeGreaterThan(0);
      closeDropdown();
    });

    it("the effort select offers the model's selectable levels and is off without any", async () => {
      useSettingsStore.setState((s) => ({
        settings: { ...s.settings, "agent.opencode.model": "acme/big-1" },
      }));
      await openTab();
      openDropdown("Default effort");
      expect(dropdownValues()).toEqual(["default", "low", "high", "max"]);
      closeDropdown();
      useSettingsStore.setState((s) => ({
        settings: { ...s.settings, "agent.opencode.model": "acme/small-1" },
      }));
      await flush();
      expect(dropdownTrigger("Default effort")!.disabled).toBe(true);
    });

    it("three tier rows write agent.opencode.model-<tier>", async () => {
      await openTab();
      const tiers = qa("[data-opencode-tier]").map((t) => t.dataset.opencodeTier);
      expect(tiers).toEqual(["cheap", "standard", "strong"]);
      pickDropdownValue(
        q("[data-opencode-tier=cheap] button[data-dropdown-trigger]"),
        "acme/big-1",
      );
      await flush();
      expect(writes).toContainEqual(["agent.opencode.model-cheap", "acme/big-1"]);
    });
  });

  describe("tier selects and provider tabs (issue 2)", () => {
    it("tier selects offer only the server's models of providers that are on", async () => {
      useSettingsStore.setState((s) => ({
        settings: { ...s.settings, [PROVIDERS_KEY]: ["zed"] },
      }));
      providers = [
        { id: "acme", name: "Acme AI", off: false },
        { id: "zed", name: "Zed Labs", off: true },
      ];
      await openTab();
      for (const tier of ["cheap", "standard", "strong"]) {
        openDropdown(q(`[data-opencode-tier=${tier}] button[data-dropdown-trigger]`));
        const offered = dropdownValues().filter(Boolean);
        closeDropdown();
        expect(offered.length).toBeGreaterThan(0);
        expect(offered.every((v) => v.startsWith("acme/"))).toBe(true);
      }
    });

    it("the provider tabs are the server's list and wrap: no sideways scroll", async () => {
      await openTab();
      const list = q("[role=tablist][aria-label=Providers]")!;
      expect(list.className).toContain("flex-wrap");
      expect(list.className).not.toMatch(/overflow-x/);
      expect(qa("[data-opencode-tab]").map((t) => t.textContent)).toEqual([
        "All",
        "Acme AI",
        "Zed Labs",
      ]);
    });
  });

  describe("saved permission rules", () => {
    it("lists the rules, says nothing about the account, and removes one by id", async () => {
      await openTab();
      expect(q("[data-opencode-rule=psv_fake1]")?.textContent).toContain("git status");
      // no sentence under the heading: the list is the vault's project's
      expect(q("[data-opencode-rules]")?.textContent).not.toMatch(/account/i);
      await act(async () => q("[data-opencode-rule=psv_fake1] button")!.click());
      await flush();
      expect(calls).toContainEqual([
        "plugin:opencode|opencode_remove_saved_rule",
        { id: "psv_fake1" },
      ]);
      expect(q("[data-opencode-rule=psv_fake1]")).toBeNull();
      expect(q("[data-opencode-rules]")?.textContent).toContain("No saved rules.");
    });
  });

  describe("saved permission rules, scope", () => {
    it("this project's rules can be removed; a refusal of the backend shows and the row stays", async () => {
      rules = [
        { id: "psv_mine", action: "bash", resource: "ls" },
        { id: "psv_other", action: "bash", resource: "rm" },
      ];
      removeError = new Error("that rule is not in this vault's list");
      await openTab();
      expect(q("[data-opencode-rules-scope]")).toBeNull();
      await act(async () => q("[data-opencode-rule=psv_other] button")!.click());
      await flush();
      expect(q("[data-opencode-rules]")?.textContent).toContain("not in this vault's list");
      expect(q("[data-opencode-rule=psv_other]")).not.toBeNull();
      removeError = null;
      await act(async () => q("[data-opencode-rule=psv_mine] button")!.click());
      await flush();
      expect(q("[data-opencode-rule=psv_mine]")).toBeNull();
    });

    it("while the project is not known the list says All projects and cannot be changed", async () => {
      projectScoped = false;
      await openTab();
      expect(q("[data-opencode-rules-scope]")?.textContent).toBe("All projects");
      expect(q("[data-opencode-rule=psv_fake1]")?.textContent).toContain("git status");
      expect(q("[data-opencode-rule=psv_fake1] button")).toBeNull();
    });
  });

  describe("one model loader", () => {
    const modelCalls = () => calls.filter(([c]) => c === "plugin:opencode|opencode_models").length;

    it("Retry forgets the list and asks again", async () => {
      models = async () => {
        throw new Error("server did not start");
      };
      await openTab();
      expect(modelCalls()).toBe(1);
      models = async () => MODELS;
      await act(async () => button("Retry")!.click());
      await flush();
      expect(modelCalls()).toBe(2);
      expect(rows()).toHaveLength(4);
    });

    it("an empty answer (the server still settling) is not kept", async () => {
      models = async () => [];
      await openTab();
      expect(modelCalls()).toBe(1);
      models = async () => MODELS;
      invalidateBackendModels("opencode");
      await flush();
      expect(rows()).toHaveLength(4);
      expect(modelCalls()).toBe(2);
    });
  });

  describe("the Settings sidebar", () => {
    it("has no generated page for a feature whose tab is part of Settings > Agent", async () => {
      const Probe = () => (
        <pre data-ids>
          {useFeatureSections()
            .map((s) => s.id)
            .join(",")}
        </pre>
      );
      await act(async () => root.render(<Probe />));
      expect(q("[data-ids]")?.textContent).not.toContain("feature:opencode");
      expect(
        featuresWithOwnPage([{ owner: "builtin:agent" }], [{ owner: "builtin:opencode" }]),
      ).toEqual(new Set(["agent", "opencode"]));
    });
  });

  describe("the default agent", () => {
    it("Make default on the OpenCode tab writes agent.default-backend (no dropdown)", async () => {
      await openTab();
      await vi.waitFor(() => expect(q("[data-agent-make-default]")).not.toBeNull(), {
        timeout: 20_000,
      });
      expect(q("select[aria-label='Default agent']")).toBeNull();
      await act(async () => q("[data-agent-make-default]")!.click());
      expect(writes).toContainEqual(["agent.default-backend", "opencode"]);
    });

    it("has no default controls while OpenCode is not found", async () => {
      status = { ...STATUS_READY, found: false, path: null, version: null };
      await openTab();
      await flush();
      expect(q("[data-agent-make-default]")).toBeNull();
      expect(q("[data-agent-default-mark]")).toBeNull();
    });
  });

  describe("kill switch", () => {
    it("turning the feature off removes the backend and its tab", async () => {
      await openTab();
      expect(agentBackendContributions.list().map((b) => b.backendId)).toEqual(["opencode"]);
      await act(async () => {
        await featureHost.unregister("opencode");
      });
      await flush();
      expect(agentBackendContributions.size).toBe(0);
      expect(q("[data-agent-backend-tab=opencode]")).toBeNull();
      // the page falls back to Claude's tab
      expect(q("[data-agent-backend-tab=claude]")?.getAttribute("aria-selected")).toBe("true");
      // and a second registration brings it back
      featureHost.register(opencodeFeature);
      await flush();
      expect(agentBackendContributions.size).toBe(1);
    });
  });
});
