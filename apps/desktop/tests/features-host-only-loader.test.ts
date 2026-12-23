// A `hostOnly` manifest never loads on the desktop even with its switch on: `isFeatureActive`
// reports false and the loader registers nothing (SPECs/server-mode-spec.md 2.2).
// @vitest-environment jsdom
import { describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), convertFileSrc: (p: string) => p }));

const { hostOnly } = vi.hoisted(() => ({
  hostOnly: {
    id: "fixture-host-only",
    name: "Fixture host only",
    version: "0.0.0",
    description: "Test-only host-only feature. Never shipped.",
    enabledByDefault: true,
    host: true,
    hostOnly: true,
  },
}));

vi.mock("../src/lib/features/manifests", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../src/lib/features/manifests")>();
  const all = [...actual.FEATURE_MANIFESTS, hostOnly];
  return {
    ...actual,
    FEATURE_MANIFESTS: all,
    DESKTOP_MANIFESTS: actual.desktopManifests(all),
  };
});

import { isFeatureActive } from "../src/lib/features/active";
import { syncBuiltinFeatures } from "../src/lib/features/builtin";
import { createFeatureHost, defineFeature } from "../src/lib/features/registry";
import { useSettingsStore } from "../src/stores/settings-store";

describe("hostOnly manifests on the desktop loader", () => {
  it("stays inactive and unregistered even with its switch on", () => {
    const settings = { "features.fixture-host-only.enabled": true };
    useSettingsStore.setState({ settings } as never);
    expect(isFeatureActive("fixture-host-only")).toBe(false);

    const host = createFeatureHost({
      onError: () => {},
      listen: (async () => () => {}) as never,
    });
    const definition = defineFeature({ id: "fixture-host-only" });
    syncBuiltinFeatures(host, [{ manifest: hostOnly, definition }], settings);
    expect(host.list()).toEqual([]);
  });
});
