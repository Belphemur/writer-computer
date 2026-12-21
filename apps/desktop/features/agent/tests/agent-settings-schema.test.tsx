// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";
import {
  closeDropdown,
  dropdownOptions,
  dropdownText,
  dropdownTrigger,
  dropdownValues,
  openDropdown,
  pickDropdownValue,
  typeInDropdown,
} from "@tests/helpers/dropdown";
import { memoryOverview } from "@features/agent/tests/memory-fixture";
import { mcpMenu } from "@features/agent/tests/mcp-fixture";
import { CLAUDE_ROWS, LIST_MODELS } from "@features/agent/tests/helpers/claude-models";
import { resetBackendModelsForTests } from "@/lib/features/agent-backends";
import { backendById } from "@features/agent/web/lib/backends";
import { resolveStartModel } from "@features/agent/web/lib/live-models";

const invokeMock = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));
vi.mock("@/lib/preferences", () => ({
  getPreference: vi.fn(async (_k: string, fallback: unknown) => fallback),
  setPreference: vi.fn(async () => {}),
}));

import agentFeature from "@features/agent/web/index";
import { featureHost } from "@/lib/features/registry";
import { SettingsPanel } from "@/components/settings-panel";
import { AGENT_TIERS, claudeTierSettingKey } from "@features/agent/web/lib/agent-roles";
import { agentSettingsFrom } from "@features/agent/web/lib/agent-settings";
import { SETTINGS_SCHEMA } from "@/lib/settings-schema";
import { useSettingsStore } from "@/stores/settings-store";
import { useUIStore } from "@/stores/ui-store";
import { useWorkspaceStore } from "@/stores/workspace-store";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

/** Read-only `writer` commands only; Rust test `default_allowed_tools_are_read_only_registered_commands` checks the names. */
const DEFAULT_ALLOWED = [
  "Bash(writer search *)",
  "Bash(writer search:context *)",
  "Bash(writer graph:backlinks *)",
  "Bash(writer graph:neighbors *)",
  "Bash(writer properties *)",
  "Bash(writer property:read *)",
  "Bash(writer bases)",
  "Bash(writer base:views *)",
  "Bash(writer base:query *)",
  "Bash(writer version)",
];

// the OpenCode, Python sandbox and Skills features' keys (`agent.opencode.*`, `agent.python.*`,
// `agent.skills.*`) are their own fragments and tests
const agent = SETTINGS_SCHEMA.filter(
  (d) =>
    d.key.startsWith("agent.") &&
    !d.key.startsWith("agent.opencode.") &&
    !d.key.startsWith("agent.python.") &&
    !d.key.startsWith("agent.skills."),
);
const byKey = (k: string) => agent.find((d) => d.key === k)!;

describe("agent.* settings contract", () => {
  it("defines exactly the documented keys with the spec defaults", () => {
    expect(Object.fromEntries(agent.map((d) => [d.key, d.default]))).toEqual({
      "agent.binary-path": "",
      "agent.default-backend": "claude",
      "agent.model": "",
      "agent.effort": "default",
      "agent.claude.disabled-models": [],
      "agent.claude.custom-models": [],
      "agent.permission-mode": "manual",
      "agent.allowed-tools": DEFAULT_ALLOWED,
      "agent.disallowed-tools": [],
      "agent.claude.disabled-mcp-servers": [],
      "agent.attach-active-note": true,
      "agent.attach-selection": true,
      "agent.share-open-tabs": true,
      "agent.show-turn-changes": true,
      "agent.inject-agents-md": "auto",
      "agent.max-concurrent-chats": 4,
      "agent.chats-keep-days": 0,
      "agent.auto-title-chats": true,
      "agent.show-thinking": true,
      "agent.auto-reload": true,
      "agent.memory": "vault",
      "agent.orchestrate": true,
      "agent.claude.model-cheap": "haiku",
      "agent.claude.model-standard": "sonnet",
      "agent.claude.model-strong": "default",
      "agent.restore-chats": true,
      "agent.copy-on-select": true,
      "agent.pane-width": 420,
      "agent.pane-open": false,
    });
  });

  it("is global-only and in the Agent category (a vault's own config cannot choose the program)", () => {
    for (const d of agent) {
      expect(d.scope, d.key).toBe("global");
      expect(d.category, d.key).toBe("Agent");
    }
  });

  it("has the documented option lists", () => {
    expect(byKey("agent.permission-mode").options).toEqual([
      "manual",
      "acceptEdits",
      "plan",
      "auto",
      "dontAsk",
    ]);
    expect(byKey("agent.inject-agents-md").options).toEqual(["auto", "always", "never"]);
    expect(byKey("agent.effort").options).toEqual([
      "default",
      "low",
      "medium",
      "high",
      "xhigh",
      "max",
    ]);
    expect(byKey("agent.permission-mode").options).not.toContain("bypassPermissions");
    expect(byKey("agent.memory").options).toEqual(["vault", "default", "off"]);
  });

  it("reads agent.memory, and a value that is not an option falls back to the schema default", () => {
    expect(agentSettingsFrom({ "agent.memory": "default" }).memory).toBe("default");
    expect(agentSettingsFrom({ "agent.memory": "elsewhere" }).memory).toBe("vault");
  });

  it("trims the free-text keys", () => {
    expect(byKey("agent.binary-path").normalize).toBe("trim");
    expect(byKey("agent.model").normalize).toBe("trim");
    for (const tier of AGENT_TIERS) {
      expect(byKey(claudeTierSettingKey(tier)).normalize).toBe("trim");
    }
  });

  it("maps to StartSessionRequest settings through agentSettingsFrom", () => {
    const defaults = Object.fromEntries(SETTINGS_SCHEMA.map((d) => [d.key, d.default]));
    expect(agentSettingsFrom(defaults)).toEqual({
      binaryPath: null,
      model: null,
      effort: null,
      permissionMode: "manual",
      allowedTools: DEFAULT_ALLOWED,
      disallowedTools: [],
      orchestrate: true,
      showThinking: true,
      autoReload: true,
      memory: "vault",
      tierModels: { cheap: "haiku", standard: "sonnet", strong: "default" },
    });
    expect(
      agentSettingsFrom({
        ...defaults,
        "agent.orchestrate": false,
        "agent.show-thinking": false,
        "agent.auto-reload": false,
        "agent.memory": "off",
        "agent.claude.model-cheap": "  ",
        "agent.effort": "high",
        "agent.permission-mode": "acceptEdits",
        "agent.allowed-tools": ["Bash(git status)"],
      }),
    ).toMatchObject({
      effort: "high",
      permissionMode: "acceptEdits",
      allowedTools: ["Bash(git status)"],
      orchestrate: false,
      showThinking: false,
      autoReload: false,
      memory: "off",
      tierModels: { cheap: null, standard: "sonnet", strong: "default" },
    });
  });
});

// Each test mounts the lazily loaded Agent page; the first import can be slow on a busy machine.
describe("Settings > Agent", { timeout: 30_000 }, () => {
  let container: HTMLElement;
  let root: Root;
  const setCalls: [string, unknown][] = [];
  let detect: Record<string, unknown>;
  /** What the CLI's model list answers (one call per ask); a function to hold or fail it. */
  let listAnswer: () => Promise<unknown>;
  let listCalls: number;

  const flush = () => act(async () => {});
  async function mount() {
    await act(async () => {
      root.render(<SettingsPanel isActive />);
    });
    // the Agent page is the agent feature's contribution: a lazy chunk, loaded when it opens (a cold
    // import under load outlasts waitFor's 1 s default), then the binary detection settles
    await vi.waitFor(
      () => {
        expect(q("[data-agent-status]")).not.toBeNull();
        expect(q("[data-agent-status]")?.dataset.agentStatus).not.toBe("checking");
      },
      { timeout: 20_000 },
    );
    await flush();
  }
  /** The model rows have loaded (the list answers after the page opened). */
  const listed = () => vi.waitFor(() => expect(q('[data-agent-model="opus"]')).not.toBeNull());
  const q = <T extends HTMLElement = HTMLElement>(sel: string) => container.querySelector<T>(sel);
  const buttonByText = (text: string, within: ParentNode = container) =>
    [...within.querySelectorAll("button")].find((b) => b.textContent?.trim() === text);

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
    setCalls.length = 0;
    detect = { found: true, path: "/synthetic/bin/claude", version: "2.1.325", source: "path" };
    invokeMock.mockReset();
    resetBackendModelsForTests();
    listCalls = 0;
    listAnswer = async () => CLAUDE_ROWS;
    invokeMock.mockImplementation(async (cmd: string, args: Record<string, unknown>) => {
      if (cmd === LIST_MODELS) {
        listCalls++;
        return listAnswer();
      }
      if (cmd === "plugin:agent|agent_detect_binary") return detect;
      if (cmd === "plugin:agent|agent_memory_list") return memoryOverview({ vaultFiles: [] });
      if (cmd === "plugin:agent|agent_mcp_servers") return mcpMenu();
      if (cmd === "plugin:agent|agent_permission_rules")
        return { allow: ["Bash(ls)"], deny: ["Bash(rm)"] };
      if (cmd === "plugin:agent|agent_shell_rules")
        return [
          { project: "", rule: "git status:*" },
          { project: "Projects/A", rule: "make build:*" },
        ];
      if (cmd === "set_setting") {
        setCalls.push([String(args.key), args.value]);
        return args.value;
      }
      return [];
    });
    featureHost.register(agentFeature);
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
    await featureHost.unregister("agent");
  });

  it("shows Claude active and the others as disabled coming-soon pills", async () => {
    await mount();
    const tabs = [...container.querySelectorAll<HTMLButtonElement>("[data-agent-backend-tab]")];
    expect(tabs.map((t) => t.dataset.agentBackendTab)).toEqual(["claude", "codex"]);
    expect(tabs.filter((t) => t.getAttribute("aria-selected") === "true")).toHaveLength(1);
    for (const t of tabs.filter((t) => t.dataset.agentBackendTab !== "claude")) {
      expect(t.disabled).toBe(true);
      expect(t.title).toMatch(/Coming soon/);
    }
  });

  it("header: Ready with the version in the badge and the detected path below", async () => {
    await mount();
    expect(q("[data-agent-status]")?.dataset.agentStatus).toBe("ready");
    expect(q("[data-agent-status]")?.textContent).toBe("✓ Ready · 2.1.325");
    expect(q("[data-agent-binary-status]")?.textContent).toBe("/synthetic/bin/claude");
  });

  it("header: not found offers Install instructions and Locate", async () => {
    detect = { found: false, path: null, version: null, source: null };
    await mount();
    expect(q("[data-agent-status]")?.dataset.agentStatus).toBe("not-found");
    expect(buttonByText("Install instructions")).toBeTruthy();
    expect(buttonByText("Locate…")).toBeTruthy();
  });

  it("header: an older CLI warns, a signed-out one asks to sign in", async () => {
    detect = { found: true, path: "/synthetic/bin/claude", version: "2.0.1", source: "path" };
    await mount();
    expect(q("[data-agent-status]")?.dataset.agentStatus).toBe("unsupported-version");
    expect(q("[data-agent-binary-status]")?.textContent).toMatch(/2\.1\.325 and later/);
    expect(q("[data-agent-binary-status]")?.textContent).toMatch(/may still work/);
    act(() => root.unmount());
    root = createRoot(container);
    detect = {
      found: true,
      path: "/x/claude",
      version: "2.1.325",
      source: "path",
      authenticated: false,
    };
    await mount();
    expect(q("[data-agent-status]")?.dataset.agentStatus).toBe("needs-sign-in");
  });

  it("Re-detect asks the backend again", async () => {
    await mount();
    const before = invokeMock.mock.calls.filter(
      (c) => c[0] === "plugin:agent|agent_detect_binary",
    ).length;
    await act(async () => buttonByText("Re-detect")!.click());
    await flush();
    expect(
      invokeMock.mock.calls.filter((c) => c[0] === "plugin:agent|agent_detect_binary").length,
    ).toBe(before + 1);
  });

  it("Configure opens a dialog with the path override and the saved rules", async () => {
    await mount();
    await act(async () => buttonByText("Configure")!.click());
    await flush();
    const dialog = q('[role="dialog"]')!;
    expect(dialog.textContent).toContain("Configure Claude");
    expect(dialog.querySelector('input[aria-label="Claude program path"]')).not.toBeNull();
    const rules = dialog.querySelector("[data-agent-rules]")!;
    expect(rules.textContent).toContain("Bash(ls)");
    expect(rules.textContent).toContain("Bash(rm)");
    await act(async () => buttonByText("Remove", rules)!.click());
    expect(invokeMock).toHaveBeenCalledWith("plugin:agent|agent_remove_permission_rule", {
      projectPath: null,
      rule: "Bash(ls)",
    });
    await act(async () => buttonByText("Done")!.click());
    expect(q('[role="dialog"]')).toBeNull();
  });

  it("lists Writer's saved shell rules, with the project, and Remove goes to Writer's store", async () => {
    await mount();
    const list = q("[data-agent-shell-rules]")!;
    const rows = [...list.querySelectorAll<HTMLElement>("[data-agent-shell-rule]")];
    expect(rows.map((r) => r.textContent)).toEqual([
      "git status:*Remove",
      "Projects/Amake build:*Remove",
    ]);
    await act(async () => buttonByText("Remove", rows[1])!.click());
    expect(invokeMock).toHaveBeenCalledWith("plugin:agent|agent_remove_shell_rule", {
      project: "Projects/A",
      rule: "make build:*",
    });
  });

  it("lists the CLI's models, all on, and switching one off writes the switched-off list", async () => {
    await mount();
    await listed();
    expect(q("[data-agent-models-count]")?.textContent).toBe("6");
    const rows = [...container.querySelectorAll<HTMLElement>("[data-agent-model]")].map(
      (r) => r.dataset.agentModel,
    );
    expect(rows).toEqual([
      "default",
      "opus",
      "sonnet",
      "fable",
      "haiku",
      "claude-haiku-4-5-20251001",
    ]);
    // the CLI's own name and line
    expect(q('[data-agent-model="fable"]')!.textContent).toContain("Fable 5.2");
    expect(q('[data-agent-model="fable"]')!.textContent).toContain(
      "For your toughest challenges \u00b7 Org default",
    );
    // the default cannot be switched off
    expect(q<HTMLButtonElement>('[data-agent-model="default"] [role="switch"]')!.disabled).toBe(
      true,
    );
    const sw = q('[data-agent-model="fable"] [role="switch"]')!;
    expect(sw.getAttribute("aria-checked")).toBe("true");
    await act(async () => sw.click());
    await flush();
    expect(useSettingsStore.getState().settings["agent.claude.disabled-models"]).toEqual(["fable"]);
    expect(q("[data-agent-models-count]")?.textContent).toBe("5");
  });

  it("filters models by search and adds a custom model to its own list", async () => {
    await mount();
    await listed();
    const search = q('input[aria-label="Search Claude models"]') as HTMLInputElement;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(
        search,
        "haiku",
      );
      search.dispatchEvent(new Event("input", { bubbles: true }));
    });
    expect(
      [...container.querySelectorAll<HTMLElement>("[data-agent-model]")].map(
        (r) => r.dataset.agentModel,
      ),
    ).toEqual(["haiku", "claude-haiku-4-5-20251001"]);
    const add = q('input[aria-label="Add custom model"]') as HTMLInputElement;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(add, "--bad");
      add.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await act(async () =>
      add.form!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })),
    );
    expect(q('[role="alert"]')?.textContent).toMatch(/letters, digits/);
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(
        add,
        "my-org/model:1",
      );
      add.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await act(async () =>
      add.form!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })),
    );
    await flush();
    expect(useSettingsStore.getState().settings["agent.claude.custom-models"]).toEqual([
      "my-org/model:1",
    ]);
    // the allowlist the old page wrote is gone
    expect(useSettingsStore.getState().settings["agent.enabled-models"]).toBeUndefined();
    // it is a row, with Remove, and the list it removes from is the custom one
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(search, "");
      search.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await act(async () =>
      buttonByText("Remove", q('[data-agent-model="my-org/model:1"]')!)!.click(),
    );
    await flush();
    expect(useSettingsStore.getState().settings["agent.claude.custom-models"]).toEqual([]);
  });

  it("removing a custom model also takes it out of the switched-off list", async () => {
    useSettingsStore.setState({
      settings: {
        ...useSettingsStore.getState().settings,
        "agent.claude.custom-models": ["my-org/x"],
        "agent.claude.disabled-models": ["my-org/x", "fable"],
      },
    });
    await mount();
    await listed();
    await act(async () => buttonByText("Remove", q('[data-agent-model="my-org/x"]')!)!.click());
    await flush();
    const settings = useSettingsStore.getState().settings;
    expect(settings["agent.claude.custom-models"]).toEqual([]);
    expect(settings["agent.claude.disabled-models"]).toEqual(["fable"]);
  });

  it("greys the effort select out for a model the CLI gives no effort levels", async () => {
    useSettingsStore.setState({
      settings: {
        ...useSettingsStore.getState().settings,
        "agent.model": "claude-haiku-4-5-20251001",
      },
    });
    await mount();
    await listed();
    expect(dropdownTrigger("Default effort")!.disabled).toBe(true);
    expect(dropdownText("Default model")).toBe("Haiku 4.5");
  });

  it("offers the effort levels of the chosen model, from the CLI's list", async () => {
    await mount();
    await listed();
    // the default model's row names low to xhigh: no Max
    openDropdown(dropdownTrigger("Default effort")!);
    expect(dropdownValues()).toEqual(["default", "low", "medium", "high", "xhigh"]);
    closeDropdown();
  });

  it("shows Default for a stored effort the model does not list, as a start sends it", async () => {
    // `max` is stored; the default model's row names low to xhigh, so a start sends none
    useSettingsStore.setState({
      settings: { ...useSettingsStore.getState().settings, "agent.effort": "max" },
    });
    await mount();
    await listed();
    expect(dropdownText("Default effort")).toBe("Agent default");
    const claude = backendById("claude")!;
    expect(await resolveStartModel(claude, { model: null, effort: "max" })).toEqual({
      model: null,
      effort: null,
    });
    // a level it does list shows as itself
    useSettingsStore.setState({
      settings: { ...useSettingsStore.getState().settings, "agent.effort": "high" },
    });
    await flush();
    expect(dropdownText("Default effort")).toBe("High");
    expect(await resolveStartModel(claude, { model: null, effort: "high" })).toEqual({
      model: null,
      effort: "high",
    });
  });

  it("Default model and Default effort write the same values the selects wrote", async () => {
    await mount();
    await listed();
    expect(dropdownText("Default model")).toBe("Agent default");
    pickDropdownValue("Default model", "opus");
    await act(async () => {});
    expect(setCalls.at(-1)).toEqual(["agent.model", "opus"]);
    pickDropdownValue("Default model", "default"); // the default model is stored as empty
    await act(async () => {});
    expect(setCalls.at(-1)).toEqual(["agent.model", ""]);
    pickDropdownValue("Default effort", "high");
    await act(async () => {});
    expect(setCalls.at(-1)).toEqual(["agent.effort", "high"]);
  });

  it("offers a model switched off nowhere but Settings, and keeps the stored one shown", async () => {
    useSettingsStore.setState({
      settings: {
        ...useSettingsStore.getState().settings,
        "agent.model": "opus",
        "agent.claude.disabled-models": ["opus", "fable"],
      },
    });
    await mount();
    await listed();
    openDropdown(dropdownTrigger("Default model")!);
    // the models that are on, the default, and the stored one though it is off
    expect(dropdownValues()).toEqual([
      "default",
      "sonnet",
      "haiku",
      "claude-haiku-4-5-20251001",
      "opus",
    ]);
    closeDropdown();
  });

  it("asks the CLI for its models when the page opens and shows the last list meanwhile", async () => {
    await mount();
    await listed();
    expect(listCalls).toBe(1); // the load and the refresh are one ask
    act(() => root.unmount());
    // the second opening: the last list is on screen at once, the new answer is awaited
    let answer!: (rows: unknown) => void;
    listAnswer = () => new Promise((r) => (answer = r));
    root = createRoot(container);
    await act(async () => {
      root.render(<SettingsPanel isActive />);
    });
    await vi.waitFor(() => expect(q("[data-agent-models-loading]")).not.toBeNull(), {
      timeout: 20_000,
    });
    expect(listCalls).toBe(2);
    expect(q('[data-agent-model="fable"]')).not.toBeNull();
    // a click on Re-detect while it runs starts no second ask
    await act(async () => buttonByText("Re-detect")!.click());
    expect(listCalls).toBe(2);
    await act(async () =>
      answer([
        ...CLAUDE_ROWS,
        {
          id: "future",
          label: "Future 6",
          supportsEffort: false,
          effortLevels: [],
        },
      ]),
    );
    await flush();
    expect(q("[data-agent-models-loading]")).toBeNull();
    // a model the CLI newly lists is on without a visit to Settings
    expect(q('[data-agent-model="future"] [role="switch"]')?.getAttribute("aria-checked")).toBe(
      "true",
    );
    // Re-detect asks again once nothing runs
    await act(async () => buttonByText("Re-detect")!.click());
    await flush();
    expect(listCalls).toBe(3);
  });

  it("keeps the last list and says why when the refresh fails", async () => {
    await mount();
    await listed();
    act(() => root.unmount());
    listAnswer = async () => {
      throw new Error("it did not answer");
    };
    root = createRoot(container);
    await act(async () => {
      root.render(<SettingsPanel isActive />);
    });
    await vi.waitFor(() => expect(q("[data-agent-models-error]")).not.toBeNull(), {
      timeout: 20_000,
    });
    expect(q("[data-agent-models-error]")!.textContent).toContain("it did not answer");
    // the rows are still the last list, never a baked-in one
    expect(q('[data-agent-model="fable"]')).not.toBeNull();
    expect(q("[data-agent-models-count]")?.textContent).toBe("6");
    // Retry asks again, and a good answer clears the line
    listAnswer = async () => CLAUDE_ROWS;
    await act(async () => buttonByText("Retry")!.click());
    await flush();
    expect(q("[data-agent-models-error]")).toBeNull();
  });

  it("with no list ever loaded offers only Default and the custom names, and says why", async () => {
    listAnswer = async () => {
      throw new Error("this version does not list its models");
    };
    useSettingsStore.setState({
      settings: {
        ...useSettingsStore.getState().settings,
        "agent.claude.custom-models": ["my-org/x"],
      },
    });
    await mount();
    await vi.waitFor(() => expect(q("[data-agent-models-error]")).not.toBeNull(), {
      timeout: 20_000,
    });
    expect(q("[data-agent-models-error]")!.textContent).toContain(
      "this version does not list its models",
    );
    expect(
      [...container.querySelectorAll<HTMLElement>("[data-agent-model]")].map(
        (r) => r.dataset.agentModel,
      ),
    ).toEqual(["default", "my-org/x"]);
  });

  it("explains auto mode and edits the rule lists; bypass is not offered", async () => {
    await mount();
    expect(container.textContent).toContain("Auto mode permissions");
    expect(container.textContent).toMatch(/never offers a mode that skips permission/);
    expect(container.textContent).toContain("Always-allowed tools");
    expect(container.textContent).toContain("Never-allowed tools");
    expect(container.textContent).not.toContain("bypassPermissions (");
  });

  it("shows one dropdown per tier, fed by the CLI's list, with a custom entry", async () => {
    await mount();
    await listed();
    const trigger = (tier: string) =>
      q(`[data-agent-tier-model="${tier}"] button[data-dropdown-trigger]`)!;
    expect(AGENT_TIERS.map((t) => trigger(t).textContent)).toEqual([
      "Haiku 5.5",
      "Sonnet 5.5",
      "Chat's own model",
    ]);
    openDropdown(trigger("cheap"));
    const ids = dropdownValues();
    // "Chat's own model" is pinned above the list
    expect(ids).toEqual([
      "default",
      "opus",
      "sonnet",
      "fable",
      "haiku",
      "claude-haiku-4-5-20251001",
    ]);
    // no bare text field and no Custom row until a name is typed
    expect(q('[data-agent-tier-model="cheap"] input')).toBeNull();
    expect(dropdownOptions().some((o) => o.textContent?.startsWith("Custom"))).toBe(false);
    closeDropdown();

    pickDropdownValue(trigger("cheap"), "claude-haiku-4-5-20251001");
    await act(async () => {});
    expect(setCalls.at(-1)).toEqual(["agent.claude.model-cheap", "claude-haiku-4-5-20251001"]);

    openDropdown(trigger("standard"));
    typeInDropdown("--bad");
    expect(document.querySelector("[data-dropdown-popup] [role=alert]")?.textContent).toMatch(
      /letters, digits/,
    );
    const free = () => document.querySelector<HTMLElement>("[data-dropdown-free]")!;
    expect(free().getAttribute("aria-disabled")).toBe("true");
    act(() => free().click());
    expect(setCalls.at(-1)).toEqual(["agent.claude.model-cheap", "claude-haiku-4-5-20251001"]);
    typeInDropdown("my-org/model:1");
    expect(free().textContent).toBe('Use "my-org/model:1"');
    act(() => free().click());
    await act(async () => {});
    expect(setCalls.at(-1)).toEqual(["agent.claude.model-standard", "my-org/model:1"]);
  });

  it("shows a stored custom model as itself on the trigger", async () => {
    useSettingsStore.setState({
      settings: {
        ...useSettingsStore.getState().settings,
        "agent.claude.model-cheap": "my-org/model:1",
      },
    });
    await mount();
    const cheap = q('[data-agent-tier-model="cheap"] button[data-dropdown-trigger]')!;
    expect(cheap.textContent).toBe("my-org/model:1");
  });

  it("no longer has the two old vendor-model settings", () => {
    expect(SETTINGS_SCHEMA.some((d) => d.key === "agent.subagent-model")).toBe(false);
    expect(SETTINGS_SCHEMA.some((d) => d.key === "agent.title-model")).toBe(false);
  });

  it("keeps the remaining agent rows (chats and context)", async () => {
    await mount();
    for (const label of [
      "Attach the open note",
      "Attach the selected text",
      "Inject AGENTS.md",
      "Chats running at once",
      "Keep chat history for (days)",
      "Agent pane width",
    ]) {
      expect(container.textContent, label).toContain(label);
    }
  });
});
