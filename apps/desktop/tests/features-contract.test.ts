// The TypeScript half of the manifest contract (SPECs/builtin-plugins-spec.md section 11): for
// every built-in feature, and for the test-only sidebar fixture, the ids `feature.json` lists for
// a contribution point are exactly the ids its `defineFeature` call registers there. The Rust
// contract test checks the prefix and uniqueness of the same lists.
// @vitest-environment jsdom
import { describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), convertFileSrc: (p: string) => p }));

import { BUILTIN_FEATURES } from "../src/lib/features/builtin";
import {
  DESKTOP_MANIFESTS,
  FEATURE_MANIFESTS,
  desktopManifests,
} from "../src/lib/features/manifests";
import {
  ALL_FEATURE_SETTINGS,
  FEATURE_SETTINGS,
  SETTINGS_SCHEMA,
  desktopFeatureSettings,
  desktopSettingsView,
} from "../src/lib/settings-schema";
import type { FeatureDefinition, FeatureManifest } from "../src/lib/features/types";
import {
  fixtureSidebarFeature,
  manifest as fixtureManifest,
} from "./fixtures/features/fixture-sidebar";

type Ids = Record<string, string[]>;

/** Point name (as in `feature.json`) to the ids the definition registers there. */
function definedIds(def: FeatureDefinition): Ids {
  const c = def.contributes ?? {};
  const ids = (xs?: readonly { id: string }[]) => (xs ?? []).map((x) => x.id).sort();
  return {
    docks: ids(c.docks),
    sidebarPanels: ids(c.sidebarPanels),
    sidebarActions: ids(c.sidebarActions),
    statusItems: ids(c.statusItems),
    overlays: ids(c.overlays),
    fileTreeDecorations: ids(c.fileTreeDecorations),
    beforeSave: ids(c.beforeSave),
    agentBackends: ids(c.agentBackends),
    agentToolCards: ids(c.agentToolCards),
    agentRemoteChats: ids(c.agentRemoteChats),
    ...Object.fromEntries(Object.entries(c.menus ?? {}).map(([s, m]) => [`menus.${s}`, ids(m)])),
  };
}

function declaredIds(manifest: FeatureManifest): Ids {
  const c = manifest.contributes ?? {};
  const list = (xs?: string[]) => [...(xs ?? [])].sort();
  return {
    docks: list(c.docks),
    sidebarPanels: list(c.sidebarPanels),
    sidebarActions: list(c.sidebarActions),
    statusItems: list(c.statusItems),
    overlays: list(c.overlays),
    fileTreeDecorations: list(c.fileTreeDecorations),
    beforeSave: list(c.beforeSave),
    agentBackends: list(c.agentBackends),
    agentToolCards: list(c.agentToolCards),
    agentRemoteChats: list(c.agentRemoteChats),
    ...Object.fromEntries(Object.entries(c.menus ?? {}).map(([s, m]) => [`menus.${s}`, list(m)])),
  };
}

const nonEmpty = (ids: Ids) => Object.fromEntries(Object.entries(ids).filter(([, v]) => v.length));

describe("feature.json lists the ids the feature registers", () => {
  const cases = [
    ...BUILTIN_FEATURES.map((f) => [f.manifest.id, f.manifest, f.definition] as const),
    [fixtureManifest.id, fixtureManifest as FeatureManifest, fixtureSidebarFeature()] as const,
  ];

  it.each(cases)("%s", (_id, manifest, definition) => {
    expect(nonEmpty(declaredIds(manifest))).toEqual(nonEmpty(definedIds(definition)));
  });

  it("covers the shipped features and the fixture", () => {
    expect(cases.map((c) => c[0])).toEqual(
      expect.arrayContaining(["agent", "tables", "fixture-sidebar"]),
    );
  });

  it("the fixture declares every new point", () => {
    expect(Object.keys(nonEmpty(declaredIds(fixtureManifest as FeatureManifest))).sort()).toEqual([
      "menus.sidebar-bulk",
      "menus.sidebar-file",
      "menus.sidebar-folder",
      "sidebarActions",
      "sidebarPanels",
      "statusItems",
    ]);
  });
});

describe("host and hostOnly manifest flags (SPECs/server-mode-spec.md 2.2)", () => {
  const hostOnly: FeatureManifest = {
    id: "fixture-host-only",
    name: "Fixture host only",
    version: "0.0.0",
    description: "Test-only host-only feature. Never shipped.",
    enabledByDefault: true,
    host: true,
    hostOnly: true,
  };
  const desktop: FeatureManifest = FEATURE_MANIFESTS.find((m) => m.id === "agent")!;

  it("DESKTOP_MANIFESTS excludes a hostOnly manifest", () => {
    expect(desktopManifests([desktop, hostOnly]).map((m) => m.id)).toEqual(["agent"]);
    expect(DESKTOP_MANIFESTS.some((m) => m.hostOnly)).toBe(false);
  });

  it("a hostOnly fragment generates no desktop settings key", () => {
    expect(SETTINGS_SCHEMA.some((d) => d.key.startsWith("fixture-host-only."))).toBe(false);
    expect(FEATURE_SETTINGS["fixture-host-only"]).toBeUndefined();
  });

  it("desktopSettingsView drops a hostOnly fragment and a hostOnly parent's child fragment", () => {
    const def = (key: string) => ({
      key,
      label: "Fixture",
      description: "Test only",
      category: "Fixture",
      type: "string" as const,
      default: "off",
    });
    const plain: FeatureManifest = {
      id: "fixture-plain",
      name: "Fixture plain",
      version: "0.0.0",
      description: "Test-only desktop feature. Never shipped.",
      enabledByDefault: true,
    };
    const parent: FeatureManifest = {
      id: "fixture-host-only-parent",
      name: "Fixture host only parent",
      version: "0.0.0",
      description: "Test-only host-only parent. Never shipped.",
      enabledByDefault: true,
      host: true,
      hostOnly: true,
    };
    const child: FeatureManifest = {
      id: "fixture-desktop-child",
      name: "Fixture desktop child",
      version: "0.0.0",
      description: "Test-only desktop child of a host-only parent. Never shipped.",
      enabledByDefault: true,
      parent: "fixture-host-only-parent",
    };
    const all = {
      [plain.id]: [def("fixture-plain.one")],
      [hostOnly.id]: [def("fixture-host-only.mode")],
      [child.id]: [def("fixture-desktop-child.mode")],
    };
    const view = desktopSettingsView([def("core.one")], all, [parent, child, plain, hostOnly]);
    const keys = view.schema.map((d) => d.key);
    expect(keys).toContain("core.one");
    expect(keys).toContain("fixture-plain.one");
    expect(keys).not.toContain("fixture-host-only.mode");
    expect(keys).not.toContain("fixture-desktop-child.mode");
    expect(view.featureSettings[plain.id]).toEqual(all[plain.id]);
    expect(view.featureSettings[hostOnly.id]).toBeUndefined();
    expect(view.featureSettings[child.id]).toBeUndefined();
  });

  it("SETTINGS_SCHEMA has no key from a fragment outside DESKTOP_MANIFESTS", () => {
    const desktopIds = new Set(DESKTOP_MANIFESTS.map((m) => m.id));
    const excludedKeys = Object.entries(ALL_FEATURE_SETTINGS)
      .filter(([id]) => !desktopIds.has(id))
      .flatMap(([, defs]) => defs.map((d) => d.key));
    for (const key of excludedKeys) {
      expect(SETTINGS_SCHEMA.some((d) => d.key === key)).toBe(false);
    }
  });

  it("desktopFeatureSettings drops a hostOnly fragment and keeps a desktop manifest's", () => {
    const fragment = [
      {
        key: "fixture-host-only.mode",
        label: "Mode",
        description: "Test only",
        category: "Fixture",
        scope: "global",
        type: "string",
        default: "off",
      },
    ] as const;
    const all = { ...ALL_FEATURE_SETTINGS, [hostOnly.id]: fragment };
    const kept = desktopFeatureSettings(all, desktopManifests([desktop, hostOnly]));
    expect(kept[hostOnly.id]).toBeUndefined();
    expect(kept[desktop.id]).toBe(ALL_FEATURE_SETTINGS[desktop.id]);
    expect(Object.keys(kept)).toEqual([desktop.id]);
  });

  it("FEATURE_SETTINGS is the desktop manifests' intersection with the fragments", () => {
    const desktopIds = new Set(DESKTOP_MANIFESTS.map((m) => m.id));
    expect(Object.keys(FEATURE_SETTINGS).sort()).toEqual(
      Object.keys(ALL_FEATURE_SETTINGS)
        .filter((id) => desktopIds.has(id))
        .sort(),
    );
    for (const id of Object.keys(FEATURE_SETTINGS)) {
      expect(desktopIds.has(id)).toBe(true);
    }
  });

  it("DESKTOP_MANIFESTS is FEATURE_MANIFESTS minus hostOnly manifests", () => {
    expect(DESKTOP_MANIFESTS.map((m) => m.id)).toEqual(
      FEATURE_MANIFESTS.filter((m) => !m.hostOnly).map((m) => m.id),
    );
    expect(FEATURE_SETTINGS.agent.length).toBeGreaterThan(0);
  });

  it("desktopManifests drops a desktop child of a hostOnly parent, like Rust runs_feature", () => {
    // the same shapes as the Rust fixture pair (fixture.rs FixtureHostOnlyParent /
    // FixtureDesktopChild, contract_tests.rs)
    const parent: FeatureManifest = {
      id: "fixture-host-only-parent",
      name: "Fixture host only parent",
      version: "0.0.0",
      description: "Test-only host-only parent. Never shipped.",
      enabledByDefault: true,
      host: true,
      hostOnly: true,
    };
    const child: FeatureManifest = {
      id: "fixture-desktop-child",
      name: "Fixture desktop child",
      version: "0.0.0",
      description: "Test-only desktop child of a host-only parent. Never shipped.",
      enabledByDefault: true,
      parent: "fixture-host-only-parent",
    };
    const plain: FeatureManifest = {
      id: "fixture-desktop",
      name: "Fixture desktop",
      version: "0.0.0",
      description: "Test-only desktop feature. Never shipped.",
      enabledByDefault: true,
    };
    for (const input of [
      [parent, child, plain],
      [child, parent, plain],
    ]) {
      expect(desktopManifests(input).map((m) => m.id)).toEqual(["fixture-desktop"]);
    }
  });
});

describe("gateway host-only feature (SPECs/server-mode-spec.md 6.1, 7)", () => {
  it("has no desktop manifest, schema keys or settings section", () => {
    expect(FEATURE_MANIFESTS.some((m) => m.id === "gateway" && m.hostOnly && m.host)).toBe(true);
    expect(DESKTOP_MANIFESTS.some((m) => m.id === "gateway")).toBe(false);
    expect(SETTINGS_SCHEMA.some((d) => d.key.startsWith("gateway."))).toBe(false);
    expect(FEATURE_SETTINGS.gateway).toBeUndefined();
  });

  it("keeps its kill switch in the shared schema with a false default", async () => {
    const { default: shared } = await import("../shared/settings.schema.json");
    const entry = shared.settings.find((s) => s.key === "features.gateway.enabled");
    expect(entry?.default).toBe(false);
    expect(entry?.category).toBe("Features");
  });
});
