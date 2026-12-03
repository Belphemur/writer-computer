// @vitest-environment jsdom
// A feature's secrets: the set / not set rows (the "Secrets" group of its Settings page) and the
// scoped `ctx.secrets` (keys, the entry window and delete; never a value). The IPC is faked with the same scope rule Rust enforces.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("../src/lib/tauri", () => ({ confirmAction: vi.fn(async () => true) }));

import { FeatureSecretRows } from "../src/components/settings-panel/feature-secret-rows";
import fixtureManifest from "../src-tauri/tests/fixtures/features/fixture-secrets/feature.json";
import type { FeatureManifest } from "../src/lib/features/types";
import { createFeatureHost } from "../src/lib/features/registry";
import { confirmAction } from "../src/lib/tauri";
import {
  featureSecrets,
  setFeatureSecretsClient,
  useFeatureSecretsStore,
} from "../src/stores/feature-secrets-store";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const WITH_SECRET = fixtureManifest as FeatureManifest;
const KEY = "features.fixture-secrets.api-token";
const VALUE = "synthetic-ui-secret-98765";

let stored: Map<string, string>;
const calls: string[] = [];
let container: HTMLElement;
let root: Root;

/** Mirrors `features::secrets`: a feature reaches only the keys its own manifest declares. */
function declares(id: string, key: string): boolean {
  return id === WITH_SECRET.id && key === KEY;
}
function guard(id: string, key: string) {
  if (!declares(id, key)) throw new Error(`EINVAL: feature ${id} declares no secret ${key}`);
}

beforeEach(async () => {
  stored = new Map();
  calls.length = 0;
  setFeatureSecretsClient({
    keysSet: async (id: string) => [...stored.keys()].filter((k) => declares(id, k)),
    delete: async (id: string, key: string) => {
      guard(id, key);
      calls.push(`delete ${key}`);
      stored.delete(key);
    },
    // the entry window: Rust opens it for a declared key and refuses any other
    openEntry: async (id: string, key: string) => {
      guard(id, key);
      calls.push(`open ${key}`);
    },
  });
  useFeatureSecretsStore.setState({ keysSet: {}, errors: {}, busy: false });
  vi.mocked(confirmAction).mockResolvedValue(true);
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () =>
    root.render(
      <FeatureSecretRows featureId={WITH_SECRET.id} secrets={WITH_SECRET.contributes!.secrets!} />,
    ),
  );
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

const refresh = () => act(() => useFeatureSecretsStore.getState().refresh(WITH_SECRET.id));
const button = (label: string) =>
  container.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`);
const status = () => container.querySelector("[data-secret-status]")!.textContent;

describe("a secret row", () => {
  it("Set opens the entry window for the key and has no field; the row reads set once the window stored it", async () => {
    expect(status()).toBe("Not set");
    expect(button("Clear API token")).toBeNull();

    await act(async () => button("Set API token")!.click());
    expect(calls).toEqual([`open ${KEY}`]);
    // nothing to type here: the page has no field and never holds a value
    expect(container.querySelector("input")).toBeNull();

    // the entry window stored it (Rust), told this window, and the row reads the keys again
    stored.set(KEY, VALUE);
    await refresh();
    expect(status()).toBe("Set");
    expect(container.innerHTML).not.toContain(VALUE);
    expect(button("Replace API token")).toBeTruthy();
  });

  it("says why when the window could not be opened", async () => {
    await act(async () =>
      useFeatureSecretsStore
        .getState()
        .enter("other-feature", "features.x.y")
        .then(() => {}),
    );
    expect(useFeatureSecretsStore.getState().errors["other-feature"]).toMatch(/declares no secret/);
  });

  it("clears a set secret after confirming", async () => {
    stored.set(KEY, VALUE);
    await refresh();
    expect(status()).toBe("Set");
    await act(async () => button("Clear API token")!.click());
    expect(confirmAction).toHaveBeenCalled();
    expect(calls).toContain(`delete ${KEY}`);
    expect(stored.has(KEY)).toBe(false);
    expect(status()).toBe("Not set");
  });

  it("keeps the secret when the clear is not confirmed", async () => {
    stored.set(KEY, VALUE);
    await refresh();
    vi.mocked(confirmAction).mockResolvedValue(false);
    await act(async () => button("Clear API token")!.click());
    expect(stored.has(KEY)).toBe(true);
    expect(status()).toBe("Set");
  });
});

describe("ctx.secrets", () => {
  it("lists the set keys, opens the entry window and deletes the feature's own key, and has no read or write of a value", async () => {
    const secrets = featureSecrets(WITH_SECRET.id);
    expect(Object.keys(secrets).sort()).toEqual(["delete", "keysSet", "openEntry"]);
    expect(await secrets.keysSet()).toEqual([]);
    await secrets.openEntry(KEY);
    expect(calls).toEqual([`open ${KEY}`]);
    stored.set(KEY, VALUE);
    expect(await secrets.keysSet()).toEqual([KEY]);
    await secrets.delete(KEY);
    expect(await secrets.keysSet()).toEqual([]);
  });

  it("rejects another feature's key and an undeclared one", async () => {
    stored.set(KEY, VALUE);
    const other = featureSecrets("other-feature");
    await expect(other.openEntry(KEY)).rejects.toThrow(/declares no secret/);
    await expect(other.delete(KEY)).rejects.toThrow(/declares no secret/);
    const own = featureSecrets(WITH_SECRET.id);
    await expect(own.openEntry("features.fixture-secrets.undeclared")).rejects.toThrow();
    await expect(own.delete("features.fixture-secrets.undeclared")).rejects.toThrow();
    expect(stored.get(KEY)).toBe(VALUE);
  });

  it("is on the context the host hands a feature, scoped to its id", async () => {
    const host = createFeatureHost({ onError: () => {}, onFailure: () => {} });
    let seen: { secrets: { keysSet(): Promise<string[]> } } | undefined;
    host.register({
      id: WITH_SECRET.id,
      activate: (ctx) => {
        seen = ctx;
      },
    });
    await host.activate(WITH_SECRET.id);
    stored.set(KEY, VALUE);
    expect(await seen!.secrets.keysSet()).toEqual([KEY]);
  });
});
