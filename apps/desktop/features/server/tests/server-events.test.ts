// @vitest-environment jsdom
// What the server feature hears while it is on, and in which window: `chat-returned` is about one
// chat, so only the window it is sent to may act on it.
import { readFileSync, readdirSync } from "node:fs";
import { join, resolve } from "node:path";
import { beforeEach, expect, it, vi } from "vite-plus/test";

type Handler = (e: { payload: unknown }) => void;
const heard = vi.hoisted(() => ({
  global: new Map<string, unknown>(),
  here: new Map<string, unknown>(),
}));
const listenIn = vi.hoisted(
  () => (map: Map<string, unknown>) => async (name: string, fn: unknown) => {
    map.set(name, fn);
    return () => void map.delete(name);
  },
);
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), convertFileSrc: (p: string) => p }));
vi.mock("@tauri-apps/api/event", () => ({ listen: listenIn(heard.global) }));
vi.mock("@tauri-apps/api/webviewWindow", () => ({
  getCurrentWebviewWindow: () => ({ listen: listenIn(heard.here) }),
}));

import { useEditorNoticeStore } from "@/components/editor-area/editor-notice-store";
import { createFeatureHost } from "@/lib/features/registry";
import { onChatReturned } from "@/lib/features/remote-chats";
import server from "../web";

const settle = () => new Promise((r) => setTimeout(r, 0));

beforeEach(() => {
  heard.global.clear();
  heard.here.clear();
  useEditorNoticeStore.setState({ message: null });
});

it("a returned chat is heard by the window it is sent to, until the feature is off", async () => {
  const host = createFeatureHost();
  host.register(server);
  await host.activate("server");
  await settle();
  expect(heard.global.has("server:chat-returned")).toBe(false);
  const returned = heard.here.get("server:chat-returned") as Handler;
  const seen: string[] = [];
  const off = onChatReturned((chatId, message) => {
    seen.push(message === null ? `${chatId}, quietly` : chatId);
    return chatId === "open";
  });
  // another window on the vault says why: this one only takes the note in
  for (const chatId of ["open", "closed"])
    returned({ payload: { chatId, message: "The chat stays here.", quiet: true } });
  expect(useEditorNoticeStore.getState().message).toBeNull();
  returned({ payload: { chatId: "open", message: "The chat stays here." } });
  expect(useEditorNoticeStore.getState().message).toBeNull();
  returned({ payload: { chatId: "closed", message: "The chat stays here." } });
  expect(useEditorNoticeStore.getState().message).toBe("The chat stays here.");
  expect(seen).toEqual(["open, quietly", "closed, quietly", "open", "closed"]);
  off();
  await host.unregister("server");
  await settle();
  expect(heard.here.size).toBe(0);
});

it("every event the client offers is heard by a page", () => {
  const web = resolve("features/server/web");
  const read = (f: string) => readFileSync(join(web, f), "utf8");
  const others = (readdirSync(web, { recursive: true }) as string[])
    .filter((f) => /\.tsx?$/.test(f) && f !== "ipc.ts" && f !== "bindings.ts")
    .map(read)
    .join("\n");
  const listeners = [...read("ipc.ts").matchAll(/export const (listen\w+)/g)].map((m) => m[1]!);
  expect(listeners.length).toBeGreaterThan(0);
  expect(listeners.filter((name) => !others.includes(name))).toEqual([]);
});
