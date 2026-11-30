// The heading-colors feature as a built-in plugin: registered and activated through the real
// loader (Settings sync), the kill switch removes every surface and leaves the DOM clean, the
// ramp attribute and the six inline overrides follow the settings, a failing activation is
// contained, and core has no import of the feature. jsdom cannot resolve `color-mix`, so the
// ramp is asserted as data (the CSS text, the attribute, the inline vars) — never as a color.
// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { readFileSync } from "node:fs";
import { join, relative } from "node:path";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), convertFileSrc: (p: string) => p }));

import { featureHost as host } from "@/lib/features/registry";
// The app's own loader: importing it syncs the built-ins against the settings store, as at startup.
import "@/lib/features/builtin";
import { isFeatureEnabled } from "@/lib/features/builtin";
import { settingsSectionContributions } from "@/lib/features/settings-sections";
import { useSettingsStore } from "@/stores/settings-store";
import {
  DESKTOP,
  importsOf,
  resolveSpec,
  sourceFiles,
  staticGraph,
} from "@tests/helpers/import-graph";
import schema from "@shared/settings.schema.json";
import manifest from "../feature.json";
import fragment from "../settings.schema.json";
import headingColors from "../web/index";
import { apply, AUTO, ATTRIBUTE } from "../web/apply";
import { HeadingColorsSection } from "../web/components/heading-colors-section";

const OFF = { "features.heading-colors.enabled": false };

const rootEl = () => document.documentElement;
const varOf = (level: number) => rootEl().style.getPropertyValue(`--heading-color-${level}`);
const inlineVars = () => [1, 2, 3, 4, 5, 6].map(varOf);
const ownSections = () =>
  settingsSectionContributions
    .list()
    .filter((s: { owner: string }) => s.owner === "builtin:heading-colors").length;
const setSettings = (settings: Record<string, unknown>) =>
  useSettingsStore.setState({ settings } as never);

beforeEach(async () => {
  // A clean slate whatever the previous test left: draining the unregister also drains a
  // pending activation (deactivate awaits it).
  await host.unregister("heading-colors");
  rootEl().removeAttribute(ATTRIBUTE);
  for (const level of [1, 2, 3, 4, 5, 6]) rootEl().style.removeProperty(`--heading-color-${level}`);
});
afterEach(async () => {
  await host.unregister("heading-colors");
  rootEl().removeAttribute(ATTRIBUTE);
  for (const level of [1, 2, 3, 4, 5, 6]) rootEl().style.removeProperty(`--heading-color-${level}`);
});

describe("heading-colors feature registration", () => {
  it("registers through the loader, is on by default, and unregisters to zero", async () => {
    expect(isFeatureEnabled(manifest, {})).toBe(true);
    setSettings({});
    await vi.waitFor(() => expect(host.state("heading-colors")).toBe("active"));
    expect(ownSections()).toBe(1);
    expect(rootEl().hasAttribute(ATTRIBUTE)).toBe(true);

    setSettings(OFF);
    await vi.waitFor(() => expect(host.state("heading-colors")).toBeUndefined());
    expect(ownSections()).toBe(0);
    expect(rootEl().hasAttribute(ATTRIBUTE)).toBe(false);
    expect(inlineVars()).toEqual(["", "", "", "", "", ""]);
  });
});

describe("the ramp lifecycle", () => {
  it("activation sets the attribute and syncs the overrides from the settings", async () => {
    setSettings({});
    await vi.waitFor(() => expect(host.state("heading-colors")).toBe("active"));
    expect(inlineVars()).toEqual(["", "", "", "", "", ""]);

    // One hex override touches only its level; "auto" (the default) removes it again.
    setSettings({ "heading-colors.h3": "#AABBCC" });
    expect(varOf(3)).toMatch(/^#aabbcc$/i);
    expect(varOf(2)).toBe("");
    setSettings({ "heading-colors.h3": "auto" });
    expect(varOf(3)).toBe("");

    setSettings({ "heading-colors.h5": "#123456" });
    expect(varOf(5)).toMatch(/^#123456$/i);
    expect(varOf(3)).toBe("");
  });

  it("deactivation removes the attribute and every inline var, leaving plain headings", async () => {
    setSettings({ "heading-colors.h1": "#FFFFFF" });
    await vi.waitFor(() => expect(host.state("heading-colors")).toBe("active"));
    expect(varOf(1)).not.toBe("");
    await host.deactivate("heading-colors");
    expect(rootEl().hasAttribute(ATTRIBUTE)).toBe(false);
    expect(inlineVars()).toEqual(["", "", "", "", "", ""]);
  });

  it("is idempotent: activate runs again after a stop and works twice", async () => {
    setSettings({});
    await vi.waitFor(() => expect(host.state("heading-colors")).toBe("active"));
    await host.deactivate("heading-colors");
    await host.activate("heading-colors");
    expect(rootEl().hasAttribute(ATTRIBUTE)).toBe(true);
    setSettings({ "heading-colors.h6": "#0F0F0F" });
    expect(varOf(6)).toMatch(/^#0f0f0f$/i);
  });

  it("a failing activation is contained and leaves no attribute and no inline vars", async () => {
    host.register(headingColors);
    const realGetState = useSettingsStore.getState;
    useSettingsStore.getState = () => {
      throw new Error("boom");
    };
    try {
      await expect(host.activate("heading-colors")).rejects.toThrow("boom");
    } finally {
      useSettingsStore.getState = realGetState;
    }
    expect(host.state("heading-colors")).toBe("failed");
    expect(rootEl().hasAttribute(ATTRIBUTE)).toBe(false);
    expect(inlineVars()).toEqual(["", "", "", "", "", ""]);
    expect(ownSections()).toBe(0);
  });
});

describe("the schema contract", () => {
  it("has its kill switch in the shared settings schema, as the Rust contract test expects", () => {
    expect(schema.settings.find((e) => e.key === "features.heading-colors.enabled")).toEqual({
      key: "features.heading-colors.enabled",
      label: manifest.name,
      description: `Turns the ${manifest.name} feature on or off.`,
      category: "Features",
      type: "boolean",
      default: manifest.enabledByDefault,
      scope: "global",
    });
  });

  it("keeps only the kill switch in the shared file (the six entries live in the fragment)", () => {
    const shared = schema.settings
      .filter((e) => e.key.includes("heading-colors"))
      .map((e) => e.key);
    expect(shared).toEqual(["features.heading-colors.enabled"]);
  });

  it("declares six color entries with the auto sentinel, all prefixed and in the one category", () => {
    expect(fragment.settings.map((e) => e.key)).toEqual(
      [1, 2, 3, 4, 5, 6].map((l) => `heading-colors.h${l}`),
    );
    // The sentinel and the fragment default are the same knowledge: the apply module's constant
    // must follow the schema, or a change here has to fail there.
    expect(AUTO).toBe(fragment.settings[0]!.default);
    for (const entry of fragment.settings) {
      expect(entry.type).toBe("color");
      expect(entry.default).toBe("auto");
      expect(entry.category).toBe("Heading colors");
      expect(entry.scope).toBe("global");
      // No `cssVar` binding, ever: `applyCssVarBindings` would apply it while the feature is off
      // and break off-degrades (the off lifecycle owns its vars itself, `web/apply.ts`). Cast so
      // the assertion runs even while no entry carries the field (the inferred JSON type has none).
      expect((entry as { cssVar?: unknown }).cssVar).toBeUndefined();
      expect(JSON.stringify(entry.$comment)).toContain("auto");
    }
  });

  it("the manifest id is the folder and the definition, and the section is the only page", () => {
    expect(manifest.id).toBe("heading-colors");
    expect(headingColors.id).toBe(manifest.id);
    expect(headingColors.contributes?.settingsSection?.id).toBe("heading-colors.section");
    expect(headingColors.contributes?.settingsSection?.order).toBe(47);
  });
});

describe("the ramp has one source of truth", () => {
  const css = () =>
    readFileSync(join(DESKTOP, "features/heading-colors/web/heading-colors.css"), "utf8");

  it("the CSS is keyed to the attribute, defines the six vars and colors the six line classes", () => {
    const text = css();
    expect(text).toContain(":root[data-heading-colors]");
    const ramp: [number, string | null][] = [
      [1, null],
      [2, "85"],
      [3, "70"],
      [4, "55"],
      [5, "40"],
      [6, "25"],
    ];
    for (const [level, pct] of ramp) {
      expect(text).toContain(`--heading-color-${level}:`);
      if (pct) {
        expect(text).toContain(`color-mix(in srgb, var(--accent) ${pct}%, var(--fg-base))`);
      }
      expect(text).toContain(`.cm-editor .cm-heading-line-${level} `);
    }
  });

  it("the ramp vars appear nowhere outside the feature's own CSS", () => {
    const offenders: string[] = [];
    for (const file of sourceFiles(DESKTOP, (name) => /\.(css|tsx?)$/.test(name))) {
      if (relative(DESKTOP, file).startsWith("features/heading-colors/")) continue;
      if (/--heading-color-\d/.test(readFileSync(file, "utf8"))) {
        offenders.push(relative(DESKTOP, file));
      }
    }
    expect(offenders).toEqual([]);
  });
});

// ---- import graph: core must not know the feature, the entry must stay light ----

describe("core has no import of the feature", () => {
  it("no file of src/ imports it", () => {
    const offenders: string[] = [];
    for (const file of sourceFiles(join(DESKTOP, "src"))) {
      for (const { spec } of importsOf(file)) {
        const target = resolveSpec(file, spec);
        if (target && relative(DESKTOP, target).startsWith("features/heading-colors/")) {
          offenders.push(`${relative(DESKTOP, file)}: ${spec}`);
        }
      }
    }
    expect(offenders).toEqual([]);
  });

  it("the feature's index reaches no other module of the feature statically", () => {
    const reached = [...staticGraph(join(DESKTOP, "features/heading-colors/web/index.ts"))].map(
      (f) => relative(DESKTOP, f),
    );
    expect(reached.filter((f) => f.startsWith("features/heading-colors/"))).toEqual([
      "features/heading-colors/web/index.ts",
    ]);
  });
});

// ---- the Settings page ----

// jsdom resolves no `color-mix` and has no canvas: the preview is "" and the swatch falls back.
// Only a real webview shows the derived colors — the ADR's "check in a real window".
const ACT_ENV = globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean };
ACT_ENV.IS_REACT_ACT_ENVIRONMENT = true;

describe("the Settings page", () => {
  let container: HTMLElement;
  let reactRoot: Root;
  const flush = () => act(async () => {});

  beforeEach(() => {
    container = document.createElement("div");
    document.body.appendChild(container);
    reactRoot = createRoot(container);
  });
  afterEach(async () => {
    await act(async () => reactRoot.unmount());
    container.remove();
  });

  async function mount(settings: Record<string, unknown>) {
    const setSetting = vi.fn(async () => {});
    const resetSetting = vi.fn(async () => {});
    useSettingsStore.setState({ settings, setSetting, resetSetting } as never);
    await act(async () => reactRoot.render(<HeadingColorsSection />));
    await flush();
    return { setSetting, resetSetting };
  }

  const pills = () =>
    [...container.querySelectorAll("button")].filter((b) => b.textContent === "Auto");
  const hexInputs = () => [...container.querySelectorAll<HTMLInputElement>("input[type='text']")];

  it("renders one row per level with the one hint, and offers no reset while auto", async () => {
    await mount({});
    const labels = [...container.querySelectorAll("div")]
      .map((d) => d.textContent)
      .filter((t) => t !== null && /^H[1-6]$/.test(t));
    expect(labels).toEqual(["H1", "H2", "H3", "H4", "H5", "H6"]);
    expect(container.textContent).toContain("Headings use the accent");
    expect(pills()).toHaveLength(6);
    for (const pill of pills()) expect(pill.className).toContain("invisible");
    expect(hexInputs()).toHaveLength(6);
  });

  it("offers Auto on an overridden level, and it resets through the store", async () => {
    const { resetSetting, setSetting } = await mount({ "heading-colors.h2": "#AABBCC" });
    const rows = pills();
    expect(rows[1]!.className).not.toContain("invisible");
    expect(rows.filter((r) => !r.className.includes("invisible"))).toHaveLength(1);
    // The control shows the override.
    const shown = hexInputs().filter((i) => i.value === "#AABBCC");
    expect(shown).toHaveLength(1);
    await act(async () => rows[1]!.click());
    expect(resetSetting).toHaveBeenCalledWith("heading-colors.h2");
    expect(setSetting).not.toHaveBeenCalled();
  });

  it("committing a hex on a level writes that level and nothing else", async () => {
    const { setSetting } = await mount({});
    const inputs = hexInputs();
    expect(inputs).toHaveLength(6);
    await act(async () => {
      inputs[3]!.value = "#336699";
      inputs[3]!.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await act(async () => {
      inputs[3]!.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
    });
    await flush();
    expect(setSetting).toHaveBeenCalledTimes(1);
    expect(setSetting).toHaveBeenCalledWith("heading-colors.h4", "#336699");
  });
});

// The activation module applied by hand with a minimal ctx: pins the raw contract of the
// function the host runs (the tests above exercise it through the real host).
describe("apply", () => {
  it("works with a bare document and disposes through ctx", () => {
    const cleanups: (() => void)[] = [];
    const ctx = {
      onDispose(fn: () => void) {
        cleanups.push(fn);
        return () => {};
      },
      subscribe: () => () => {},
    } as never;
    apply(ctx);
    expect(rootEl().hasAttribute(ATTRIBUTE)).toBe(true);
    for (const fn of cleanups) fn();
    expect(rootEl().hasAttribute(ATTRIBUTE)).toBe(false);
  });
});
