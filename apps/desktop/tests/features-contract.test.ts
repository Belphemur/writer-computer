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
import { FEATURE_SETTINGS, SETTINGS_SCHEMA, featureSettingsFor } from "../src/lib/settings-schema";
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

  it("DESKTOP_MANIFESTS excludes a hostOnly manifest even when its switch is on", () => {
    expect(desktopManifests([desktop, hostOnly]).map((m) => m.id)).toEqual(["agent"]);
    expect(DESKTOP_MANIFESTS.some((m) => m.hostOnly)).toBe(false);
  });

  it("a hostOnly fragment generates no desktop settings key while the host view keeps it", () => {
    const def = {
      key: "fixture-host-only.mode",
      label: "Mode",
      description: "Test row.",
      category: "Fixture",
      type: "string",
      scope: "global",
      default: "off",
    };
    const fragments = { "fixture-host-only": [def], agent: FEATURE_SETTINGS.agent };
    const desktopFragments = featureSettingsFor(
      fragments as never,
      desktopManifests([desktop, hostOnly]),
    );
    expect(Object.keys(desktopFragments)).toEqual(["agent"]);
    const hostFragments = featureSettingsFor(fragments as never, [desktop, hostOnly]);
    expect(Object.keys(hostFragments).sort()).toEqual(["agent", "fixture-host-only"]);
    expect(SETTINGS_SCHEMA.some((d) => d.key.startsWith("fixture-host-only."))).toBe(false);
    expect(FEATURE_SETTINGS["fixture-host-only"]).toBeUndefined();
  });

  it("leaves the real desktop settings schema unchanged (no shipped feature is hostOnly)", () => {
    expect(FEATURE_MANIFESTS.some((m) => m.hostOnly)).toBe(false);
    expect(DESKTOP_MANIFESTS.map((m) => m.id)).toEqual(FEATURE_MANIFESTS.map((m) => m.id));
    expect(FEATURE_SETTINGS.agent.length).toBeGreaterThan(0);
  });
});
