// @vitest-environment jsdom
// Settings > Features: generated from the manifests; a feature's settings come from its fragment.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

import { FeaturesSection } from "../src/components/settings-panel/features-section";
import { DESKTOP_MANIFESTS } from "../src/lib/features/manifests";
import { FEATURE_SETTINGS, SETTINGS_SCHEMA } from "../src/lib/settings-schema";
import { useSettingsStore } from "../src/stores/settings-store";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLElement;
let root: Root;
const setSetting = vi.fn(async () => {});
beforeEach(async () => {
  setSetting.mockClear();
  useSettingsStore.setState({ settings: {}, setSetting } as never);
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => root.render(<FeaturesSection />));
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

const row = (id: string) => container.querySelector<HTMLElement>(`[data-feature="${id}"]`)!;

describe("the merged settings schema", () => {
  it("holds the agent's settings from its fragment, not from the shared file", () => {
    const own = FEATURE_SETTINGS.agent;
    expect(own.length).toBeGreaterThan(0);
    for (const def of own) {
      expect(def.key.startsWith("agent.")).toBe(true);
      expect(SETTINGS_SCHEMA.filter((d) => d.key === def.key)).toHaveLength(1);
    }
    expect(new Set(SETTINGS_SCHEMA.map((d) => d.key)).size).toBe(SETTINGS_SCHEMA.length);
  });
});

describe("Settings > Features", () => {
  it("has a row per manifest", () => {
    for (const m of DESKTOP_MANIFESTS) expect(row(m.id)).toBeTruthy();
  });

  it("shows no setting rows and no expander for any feature, the agent included", () => {
    for (const m of DESKTOP_MANIFESTS) {
      expect(row(m.id).querySelector("[aria-expanded]"), m.id).toBeNull();
      expect(row(m.id).querySelector("[data-setting-key]"), m.id).toBeNull();
    }
    expect(row("agent").textContent).not.toContain("Claude binary");
    expect(row("agent").textContent).not.toContain("Secrets");
    // what is left: name, version, description, memory note and the toggle
    expect(row("agent").textContent).toContain("Memory:");
    expect(row("agent").querySelector("[role='switch']")).toBeTruthy();
  });

  it("renders no row for the host-only gateway even with its switch on", async () => {
    useSettingsStore.setState({
      settings: { "features.gateway.enabled": true },
      setSetting,
    } as never);
    await act(async () => root.render(<FeaturesSection />));
    expect(row("gateway")).toBeNull();
  });

  it("renders no row for a hostOnly manifest even with its switch on", async () => {
    const hostOnly = {
      id: "fixture-host-only",
      name: "Host only fixture",
      version: "0.0.0",
      description: "Test-only host-only feature. Never shipped.",
      enabledByDefault: true,
      host: true,
      hostOnly: true,
    };
    useSettingsStore.setState({
      settings: { "features.fixture-host-only.enabled": true },
      setSetting,
    } as never);
    await act(async () => root.render(<FeaturesSection manifests={[hostOnly]} />));
    expect(container.querySelector('[data-feature="fixture-host-only"]')).toBeNull();
  });

  it("writes the kill switch", async () => {
    const toggle = row("agent").querySelector<HTMLButtonElement>("[role='switch']")!;
    expect(toggle.getAttribute("aria-checked")).toBe("true");
    await act(async () => toggle.click());
    expect(setSetting).toHaveBeenCalledWith("features.agent.enabled", false);
  });
});

describe("nested features (ADR 2026-12-02)", () => {
  it("lists Python sandbox right after the Agent, indented, with its own switch", () => {
    const rows = [...container.querySelectorAll<HTMLElement>("[data-feature]")];
    const ids = rows.map((r) => r.dataset.feature);
    expect(ids.indexOf("python")).toBe(ids.indexOf("agent") + 1);
    expect(rows[ids.indexOf("python")].dataset.featureDepth).toBe("1");
  });

  it("writes the child's own switch and hides the child while the parent is off", async () => {
    const toggle = row("python").querySelector<HTMLButtonElement>("[role='switch']")!;
    await act(async () => toggle.click());
    expect(setSetting).toHaveBeenCalledWith("features.python.enabled", false);

    useSettingsStore.setState({ settings: { "features.agent.enabled": false } } as never);
    await act(async () => root.render(<FeaturesSection />));
    expect(row("agent")).toBeTruthy();
    expect(container.querySelector('[data-feature="python"]')).toBeNull();
  });
});
