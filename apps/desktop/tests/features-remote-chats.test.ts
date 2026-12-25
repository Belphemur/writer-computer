// @vitest-environment jsdom
// The `agentRemoteChats` contribution point (SPECs/server-mode-spec.md §3.6): one OwnedRegistry
// wired by the feature host; register/unregister counts return to zero, a feature switch-off
// removes its entries, ids stay in the feature's namespace, and core imports no feature.
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { afterEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), convertFileSrc: (p: string) => p }));

import {
  agentRemoteChatContributions,
  type AgentRemoteChatContribution,
} from "../src/lib/features/remote-chats";
import { createFeatureHost, defineFeature } from "../src/lib/features/registry";

const host = createFeatureHost({ onError: () => {}, listen: (async () => () => {}) as never });

const contribution = (id: string): AgentRemoteChatContribution => ({
  id,
  remoteChat: async () => null,
});

const feature = (id = "fixture-live", ids: string[] = [`${id}.remote`]) =>
  defineFeature({
    id,
    contributes: { agentRemoteChats: ids.map(contribution) },
  });

afterEach(async () => {
  for (const id of host.list()) await host.unregister(id);
});

describe("agentRemoteChats point", () => {
  it("registers while the feature is registered and unregisters to zero", async () => {
    expect(agentRemoteChatContributions.size).toBe(0);
    host.register(feature());
    expect(agentRemoteChatContributions.list().map((c) => [c.id, c.owner])).toEqual([
      ["fixture-live.remote", "builtin:fixture-live"],
    ]);
    await host.unregister("fixture-live");
    expect(agentRemoteChatContributions.size).toBe(0);
  });

  it("off removes only the owner's entries when two features contribute", async () => {
    host.register(feature("one"));
    host.register(feature("two"));
    expect(agentRemoteChatContributions.size).toBe(2);
    await host.unregister("one");
    expect(agentRemoteChatContributions.list().map((c) => c.owner)).toEqual(["builtin:two"]);
    await host.unregister("two");
    expect(agentRemoteChatContributions.size).toBe(0);
  });

  it("refuses an id outside the feature's namespace and registers nothing", () => {
    expect(() => feature("fixture-live", ["other.remote"])).toThrow(/must start with/);
    expect(agentRemoteChatContributions.size).toBe(0);
  });

  it("notifies subscribers on add and remove and stays contained around a throwing reader", async () => {
    const seen = vi.fn();
    const off = agentRemoteChatContributions.subscribe(seen);
    host.register(feature());
    host.register(
      defineFeature({
        id: "fixture-throw",
        contributes: {
          agentRemoteChats: [
            {
              id: "fixture-throw.remote",
              remoteChat: () => {
                throw new Error("contributor boom");
              },
            },
          ],
        },
      }),
    );
    await host.unregister("fixture-live");
    await host.unregister("fixture-throw");
    off();
    expect(seen).toHaveBeenCalledTimes(4);
    expect(agentRemoteChatContributions.size).toBe(0);
  });

  it("core imports no feature module from remote-chats.ts", () => {
    const source = readFileSync(resolve("src/lib/features/remote-chats.ts"), "utf8");
    expect(source).not.toMatch(/@features\//);
    expect(source).not.toMatch(/from "\.\.\/\.\.\/\.\.\/features/);
  });
});
