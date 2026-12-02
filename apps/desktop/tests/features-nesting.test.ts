// ADR 2026-12-02: a feature nested under a parent (`parent` in its manifest). The web twin of
// Rust's `features::off_reason`, and the manifests' own shape (the Rust contract test holds the
// same rule for the shipped files).
import { describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

import { syncBuiltinFeatures } from "../src/lib/features/builtin";
import {
  FEATURE_MANIFESTS,
  isFeatureEnabled,
  isOffWithParent,
  nestUnderParent,
  ownSwitch,
} from "../src/lib/features/manifests";

const mother = { id: "mother", enabledByDefault: true };
const daughter = { id: "daughter", enabledByDefault: true, parent: "mother" };
const all = [mother, daughter];

describe("the manifests", () => {
  it("expose the parent, which exists and is itself a top-level feature", () => {
    const python = FEATURE_MANIFESTS.find((m) => m.id === "python")!;
    expect(python.parent).toBe("agent");
    for (const m of FEATURE_MANIFESTS) {
      if (!m.parent) continue;
      const parent = FEATURE_MANIFESTS.find((p) => p.id === m.parent);
      expect(parent, `${m.id}: parent ${m.parent}`).toBeDefined();
      expect(parent?.parent, `${m.id}: one level deep`).toBeUndefined();
    }
  });
});

describe("isFeatureEnabled", () => {
  it("needs the child's own switch and the parent's", () => {
    expect(isFeatureEnabled(daughter, {}, all)).toBe(true);
    expect(isFeatureEnabled(daughter, { "features.daughter.enabled": false }, all)).toBe(false);
    expect(isFeatureEnabled(daughter, { "features.mother.enabled": false }, all)).toBe(false);
    // the parent is not changed by its child
    expect(isFeatureEnabled(mother, { "features.daughter.enabled": false }, all)).toBe(true);
    // a child's own switch is its own, whatever the parent says
    expect(ownSwitch(daughter, { "features.mother.enabled": false })).toBe(true);
  });

  it("holds the real Python sandbox with the real Agent", () => {
    const python = FEATURE_MANIFESTS.find((m) => m.id === "python")!;
    expect(isFeatureEnabled(python, {})).toBe(true);
    expect(isFeatureEnabled(python, { "features.agent.enabled": false })).toBe(false);
  });

  it("makes the loader unregister the child with the parent and register it with the parent", () => {
    const python = FEATURE_MANIFESTS.find((m) => m.id === "python")!;
    const registered = new Set<string>();
    const host = {
      list: () => [...registered],
      register: (d: { id: string }) => void registered.add(d.id),
      unregister: async (id: string) => void registered.delete(id),
      activate: async () => {},
      state: () => "registered",
    };
    const feature = [{ manifest: python as never, definition: { id: "python" } as never }];
    syncBuiltinFeatures(host as never, feature, {});
    expect(registered.has("python")).toBe(true);
    syncBuiltinFeatures(host as never, feature, { "features.agent.enabled": false });
    expect(registered.has("python")).toBe(false);
    syncBuiltinFeatures(host as never, feature, {});
    expect(registered.has("python")).toBe(true);
  });
});

describe("nestUnderParent", () => {
  const nest = (items: { id: string; parent?: string }[]) =>
    nestUnderParent(
      items,
      (i) => i.id,
      (i) => i.parent,
    ).map((r) => [r.item.id, r.depth]);

  it("lists each parent followed by its children, never a child at the top level", () => {
    expect(
      nest([
        { id: "a" },
        { id: "kid", parent: "b" },
        { id: "b" },
        { id: "c" },
        { id: "kid2", parent: "b" },
      ]),
    ).toEqual([
      ["a", 0],
      ["b", 0],
      ["kid", 1],
      ["kid2", 1],
      ["c", 0],
    ]);
  });

  it("drops an orphan", () => {
    expect(nest([{ id: "a" }, { id: "kid", parent: "gone" }])).toEqual([["a", 0]]);
  });
});

describe("isOffWithParent", () => {
  it("is off for the session with its own failure or its parent's", () => {
    const off = (ids: string[]) => (id: string) => ids.includes(id);
    expect(isOffWithParent(daughter, off([]))).toBe(false);
    expect(isOffWithParent(daughter, off(["daughter"]))).toBe(true);
    expect(isOffWithParent(daughter, off(["mother"]))).toBe(true);
    expect(isOffWithParent(mother, off(["daughter"]))).toBe(false);
  });

  it("makes the loader unregister Python when the Agent failed for the session", () => {
    const python = FEATURE_MANIFESTS.find((m) => m.id === "python")!;
    const registered = new Set<string>(["python"]);
    const host = {
      list: () => [...registered],
      register: (d: { id: string }) => void registered.add(d.id),
      unregister: async (id: string) => void registered.delete(id),
      activate: async () => {},
      state: () => "registered",
    };
    const feature = [{ manifest: python as never, definition: { id: "python" } as never }];
    syncBuiltinFeatures(host as never, feature, {}, (id) => id === "agent");
    expect(registered.has("python")).toBe(false);
  });
});
