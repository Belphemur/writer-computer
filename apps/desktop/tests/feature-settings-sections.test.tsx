// @vitest-environment jsdom
// Feature pages in the Settings sidebar: contributed through the registry (the Agent), generated
// for a feature with settings or secrets and no page of its own, absent for one with neither.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

// the commands the Agent page asks for, each answering the shape its binding declares (the
// component is not made to tolerate anything else)
const AGENT_ANSWERS: Record<string, unknown> = {
  "plugin:agent|agent_detect_binary": {
    found: false,
    path: null,
    version: null,
    source: null,
    searched: [],
    authenticated: null,
  },
  "plugin:agent|agent_mcp_servers": null,
  "plugin:agent|agent_list_skills": [],
  "plugin:agent|agent_memory_list": {
    vault: { scope: "vault", path: "/synthetic-vault/.writer/memory", exists: false, files: [] },
    project: null,
  },
  skills_migration: null,
};
vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(async (command: string) => {
    if (!(command in AGENT_ANSWERS)) throw new Error(`unexpected command ${command}`);
    return AGENT_ANSWERS[command];
  }),
}));
vi.mock("../src/lib/preferences", () => ({
  getPreference: vi.fn(async (_k: string, fallback: unknown) => fallback),
  setPreference: vi.fn(async () => {}),
}));

const { WITH_SECRET_ID, PLAIN_ID, HOST_ONLY_ID } = vi.hoisted(() => ({
  WITH_SECRET_ID: "fixture-secrets",
  PLAIN_ID: "plain-fixture",
  HOST_ONLY_ID: "fixture-host-only",
}));
vi.mock("../src/lib/features/manifests", async (importOriginal) => {
  const real = await importOriginal<typeof import("../src/lib/features/manifests")>();
  const fixture = (
    await import("../src-tauri/tests/fixtures/features/fixture-secrets/feature.json")
  ).default;
  const plain = { id: "plain-fixture", name: "Plain fixture", version: "0.0.0", description: "-" };
  const hostOnly = {
    id: HOST_ONLY_ID,
    name: "Host only fixture",
    version: "0.0.0",
    description: "-",
    enabledByDefault: true,
    host: true,
    hostOnly: true,
  };
  return {
    ...real,
    FEATURE_MANIFESTS: [...real.FEATURE_MANIFESTS, fixture, plain, hostOnly],
    DESKTOP_MANIFESTS: [...real.DESKTOP_MANIFESTS, fixture, plain],
  };
});
vi.mock("../src/lib/settings-schema", async (importOriginal) => {
  const real = await importOriginal<typeof import("../src/lib/settings-schema")>();
  const def = {
    key: "fixture-secrets.greeting",
    label: "Fixture greeting",
    description: "Test row.",
    category: "Features",
    type: "string",
    default: "hello",
  };
  const hostOnlyDef = {
    key: `${HOST_ONLY_ID}.mode`,
    label: "Host only mode",
    description: "Test row.",
    category: "Features",
    type: "string",
    default: "off",
  };
  return {
    ...real,
    FEATURE_SETTINGS: {
      ...real.FEATURE_SETTINGS,
      [WITH_SECRET_ID]: [def],
      [HOST_ONLY_ID]: [hostOnlyDef],
    },
  };
});

import agentFeature from "../features/agent/web/index";
import { SettingsPanel } from "../src/components/settings-panel";
import { FeaturesSection } from "../src/components/settings-panel/features-section";
import { featureHost } from "../src/lib/features/registry";
import { setFeatureSecretsClient } from "../src/stores/feature-secrets-store";
import { useFeatureHealth } from "../src/stores/feature-health-store";
import { useSettingsStore } from "../src/stores/settings-store";
import { useUIStore } from "../src/stores/ui-store";
import { useWorkspaceStore } from "../src/stores/workspace-store";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLElement;
let root: Root;
const flush = () => act(async () => {});

function setSettings(values: Record<string, unknown>) {
  useSettingsStore.setState({ settings: values, isLoaded: true } as never);
}
async function mount(section: string) {
  useUIStore.setState({ settingsSection: section });
  await act(async () => root.render(<SettingsPanel isActive />));
  await flush();
}
const tabs = () =>
  [...container.querySelectorAll<HTMLElement>('[role="tab"]')].map((t) => t.textContent);
const q = (sel: string) => container.querySelector<HTMLElement>(sel);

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
  setFeatureSecretsClient({
    keysSet: async () => [],
    delete: async () => {},
    openEntry: async () => {},
  });
  setSettings({});
  useFeatureHealth.setState({ safeMode: false, sessionOff: {} } as never);
  useWorkspaceStore.setState({ root: "/synthetic-vault" });
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  await featureHost.unregister("agent");
});

describe("the Agent page", () => {
  it("is in the sidebar only while the agent feature is on, and is the one place for its settings", async () => {
    setSettings({ "features.agent.enabled": false });
    await mount("editor");
    expect(tabs()).not.toContain("Agent");

    // switched on: the feature registers (`syncBuiltinFeatures`) and its page appears
    setSettings({});
    featureHost.register(agentFeature);
    await flush();
    expect(tabs().filter((t) => t === "Agent")).toHaveLength(1);
    // its own page, not a generated one
    expect(q("#settings-tab-agent")).not.toBeNull();
    expect(q("[id='settings-tab-feature:agent']")).toBeNull();
    // grouped after every core page, behind the divider and the "Features" label
    expect(tabs().indexOf("Agent")).toBe(tabs().indexOf("Logs") + 1);
    const group = q("[data-nav-group='features']")!;
    expect(group.previousElementSibling).not.toBeNull();
    expect(group.textContent).toMatch(/^FeaturesAgent/);

    await mount("agent");
    await vi.waitFor(() => expect(q("[data-agent-status]")).not.toBeNull());
    expect(container.querySelectorAll("[data-agent-status]")).toHaveLength(1);

    setSettings({ "features.agent.enabled": false });
    await act(async () => featureHost.unregister("agent"));
    await flush();
    expect(tabs()).not.toContain("Agent");
    // the remembered selection falls back to a page that exists, nothing broken is shown
    expect(q("[data-agent-status]")).toBeNull();
    expect(q('[role="tab"][aria-selected="true"]')).not.toBeNull();
  });

  it("is not duplicated on the Features page", async () => {
    featureHost.register(agentFeature);
    await mount("features");
    expect(container.textContent).not.toContain("Claude binary");
    expect(q("[data-agent-status]")).toBeNull();
    expect(q("[data-feature='agent']")).not.toBeNull();
  });
});

describe("a feature without a page of its own", () => {
  it("gets a generated page with its settings rows and a Secrets group", async () => {
    await mount("editor");
    expect(tabs()).toContain("Fixture secrets");
    await mount(`feature:${WITH_SECRET_ID}`);
    await vi.waitFor(() => expect(q("[data-feature-secrets]")).not.toBeNull());
    expect(container.textContent).toContain("Fixture greeting");
    const secrets = q("[data-feature-secrets]")!;
    expect(secrets.textContent).toContain("Secrets");
    expect(secrets.textContent).toContain("API token");
    expect(secrets.textContent).toContain("Not set");
  });

  it("has no page when its feature is off, and none at all with neither settings nor secrets", async () => {
    setSettings({ [`features.${WITH_SECRET_ID}.enabled`]: false });
    await mount("editor");
    expect(tabs()).not.toContain("Fixture secrets");
    setSettings({});
    await flush();
    expect(tabs()).toContain("Fixture secrets");
    // the plain fixture and Tables have neither: no sidebar item
    expect(tabs()).not.toContain("Plain fixture");
    expect(tabs()).not.toContain("Tables");
    // a feature that failed this session shows nothing broken either
    useFeatureHealth.setState({ sessionOff: { [WITH_SECRET_ID]: true } } as never);
    await flush();
    expect(tabs()).not.toContain("Fixture secrets");
  });

  it("has no Settings section and no Features row for a hostOnly manifest even with its switch on", async () => {
    setSettings({ [`features.${HOST_ONLY_ID}.enabled`]: true });
    await mount("editor");
    expect(tabs()).not.toContain("Host only fixture");
    await act(async () => root.render(<FeaturesSection />));
    expect(q(`[data-feature="${HOST_ONLY_ID}"]`)).toBeNull();
  });

  it("is never shown on the Features page", async () => {
    await act(async () => root.render(<FeaturesSection />));
    const row = q(`[data-feature="${WITH_SECRET_ID}"]`)!;
    expect(row).not.toBeNull();
    expect(row.querySelector("[aria-expanded]")).toBeNull();
    expect(row.textContent).not.toContain("Fixture greeting");
    expect(row.textContent).not.toContain("API token");
    expect(q(`[data-feature="${PLAIN_ID}"]`)).not.toBeNull();
  });
});

describe("a nested feature (ADR 2026-12-02: Python sandbox under the Agent)", () => {
  it("is listed once, indented right under the Agent, and not among the top-level features", async () => {
    featureHost.register(agentFeature);
    await mount("editor");
    const names = tabs();
    expect(names.indexOf("Python sandbox")).toBe(names.indexOf("Agent") + 1);
    expect(q("[id='settings-tab-feature:python']")!.getAttribute("data-nav-depth")).toBe("1");
    expect(q("#settings-tab-agent")!.getAttribute("data-nav-depth")).toBe("0");
    // the Features page lists it after its parent, indented, with its own switch
    await act(async () => root.render(<FeaturesSection />));
    const rows = [...container.querySelectorAll<HTMLElement>("[data-feature]")];
    const ids = rows.map((r) => r.dataset.feature);
    expect(ids.indexOf("python")).toBe(ids.indexOf("agent") + 1);
    expect(rows[ids.indexOf("python")].dataset.featureDepth).toBe("1");
    expect(rows[ids.indexOf("agent")].dataset.featureDepth).toBe("0");
    expect(rows[ids.indexOf("python")].querySelector("[role='switch']")).not.toBeNull();
  });

  it("is hidden, in the sidebar and on the Features page, while the Agent is off", async () => {
    featureHost.register(agentFeature);
    await mount("editor");
    expect(tabs()).toContain("Python sandbox");
    // the Agent's switch off: its own page goes (the host unregisters it) and the child's with it
    setSettings({ "features.agent.enabled": false });
    await act(async () => featureHost.unregister("agent"));
    await flush();
    expect(tabs()).not.toContain("Agent");
    expect(tabs()).not.toContain("Python sandbox");
    await act(async () => root.render(<FeaturesSection />));
    expect(q('[data-feature="agent"]')).not.toBeNull();
    expect(q('[data-feature="python"]')).toBeNull();
    // back on: the child's own switch (still on) shows it again
    setSettings({});
    featureHost.register(agentFeature);
    await act(async () => root.render(<FeaturesSection />));
    expect(q('[data-feature="python"]')).not.toBeNull();
    // its own switch off hides only its page, and the row stays to turn it back on
    setSettings({ "features.python.enabled": false });
    await mount("editor");
    expect(tabs()).not.toContain("Python sandbox");
    await act(async () => root.render(<FeaturesSection />));
    const toggle = q('[data-feature="python"] [role="switch"]')!;
    expect(toggle.getAttribute("aria-checked")).toBe("false");
  });

  it("is hidden with its parent when the Agent failed for the session", async () => {
    featureHost.register(agentFeature);
    await mount("editor");
    expect(tabs()).toContain("Python sandbox");
    useFeatureHealth.setState({ sessionOff: { agent: true } } as never);
    await act(async () => featureHost.unregister("agent"));
    await flush();
    expect(tabs()).not.toContain("Agent");
    expect(tabs()).not.toContain("Python sandbox");
  });
});
