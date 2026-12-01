// @vitest-environment jsdom
import { describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => undefined) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("@tauri-apps/plugin-store", () => ({
  load: vi.fn(async () => ({ get: async () => undefined, set: async () => {} })),
}));

import type { ChatHistoryClient } from "@features/agent/web/lib/chat-history-client";
import { chatDiskSyncListener } from "@features/agent/web/chat-disk-sync";
import {
  emptyMeta,
  serializeChatNote,
  type ChatNoteMessage,
} from "@features/agent/web/lib/chat-note";
import type { ChatSummary } from "@features/agent/web/lib/events";
import { createChat } from "@features/agent/web/lib/reduce";
import {
  configureChatPersistenceForTests,
  syncOpenChatFromDisk,
  useAgentStore,
} from "@features/agent/web/stores/agent-store";
import { useChatFamilyStore } from "@features/agent/web/stores/chat-family-store";
import { useWorkspaceStore } from "@/stores/workspace-store";

const REL = ".writer/chats/2026-12-01-0912-plan-abc12345.md";
const SUMMARY: ChatSummary = {
  chatId: "c",
  path: REL,
  title: "Plan",
  projectPath: null,
  sessionId: null,
  createdAt: 1,
  updatedAt: 2,
  turnCount: 1,
  archived: false,
  pinned: false,
  titleSource: "none",
};
const user = (text: string): ChatNoteMessage => ({ role: "user", id: "u1", at: 1, text });

type MockedHistory = ChatHistoryClient & {
  load: ReturnType<typeof vi.fn>;
  peek: ReturnType<typeof vi.fn>;
  adopt: ReturnType<typeof vi.fn>;
};

function setup(diskText: string) {
  const read = async () => ({
    summary: SUMMARY,
    markdown: serializeChatNote({
      meta: emptyMeta("c", 1),
      trimmed: 0,
      extraFrontmatter: "",
      messages: [user(diskText)],
    }),
  });
  const history = {
    load: vi.fn(read),
    peek: vi.fn(read),
    adopt: vi.fn(async () => {}),
  } as unknown as MockedHistory;
  configureChatPersistenceForTests({ history, delayMs: 2, reload: async () => false });
  useWorkspaceStore.setState({ root: "/vault" });
  useChatFamilyStore.setState({ byId: { c: SUMMARY } });
  const chat = createChat("c", {});
  useAgentStore.setState({
    chats: { c: chat },
    order: ["c"],
    activeChatId: "c",
    notes: {
      c: {
        meta: emptyMeta("c", 1),
        messages: [user("see [[Old]]")],
        trimmed: 0,
        extraFrontmatter: "",
        pending: [],
      },
    },
  });
  return history;
}

describe("an open chat whose note was rewritten on disk", () => {
  it("takes the rewritten message, so its next save does not put the old link back", async () => {
    setup("see [[New]]");
    expect(await syncOpenChatFromDisk(`/vault/${REL}`)).toBe(true);
    expect(useAgentStore.getState().notes.c!.messages[0]).toMatchObject({ text: "see [[New]]" });
  });

  it("peeks, takes the text, then tells Rust what the pane holds", async () => {
    const history = setup("see [[New]]");
    expect(await syncOpenChatFromDisk(`/vault/${REL}`)).toBe(true);
    expect(history.peek).toHaveBeenCalledWith("c");
    expect(history.load).not.toHaveBeenCalled();
    expect(history.adopt).toHaveBeenCalledTimes(1);
    expect(history.adopt.mock.calls[0]![1]).toContain("see [[New]]");
    // a note that says nothing new is only peeked at
    const unchanged = setup("see [[Old]]");
    expect(await syncOpenChatFromDisk(`/vault/${REL}`)).toBe(false);
    expect(unchanged.adopt).not.toHaveBeenCalled();
  });

  it("leaves a chat whose turn started while the note was read, and adopts nothing", async () => {
    const history = setup("see [[New]]");
    let release!: () => void;
    const real = history.peek.getMockImplementation() as () => Promise<unknown>;
    history.peek.mockImplementation(async () => {
      await new Promise<void>((r) => (release = r));
      return real();
    });
    const pending = syncOpenChatFromDisk(`/vault/${REL}`);
    useAgentStore.setState((s) => ({ chats: { c: { ...s.chats.c!, state: "running" } } }));
    release();
    expect(await pending).toBe(false);
    expect(useAgentStore.getState().notes.c!.messages[0]).toMatchObject({ text: "see [[Old]]" });
    expect(history.adopt).not.toHaveBeenCalled();
  });

  it("leaves a chat that is running (Rust keeps the rewrite when it saves), a change that is not its note, and an unchanged note", async () => {
    const history = setup("see [[New]]");
    useAgentStore.setState((s) => ({ chats: { c: { ...s.chats.c!, state: "running" } } }));
    expect(await syncOpenChatFromDisk(`/vault/${REL}`)).toBe(false);
    expect(history.load).not.toHaveBeenCalled();
    useAgentStore.setState((s) => ({ chats: { c: { ...s.chats.c!, state: "idle" } } }));
    expect(await syncOpenChatFromDisk("/vault/Other.md")).toBe(false);
    setup("see [[Old]]");
    expect(await syncOpenChatFromDisk(`/vault/${REL}`)).toBe(false);
  });

  it("is reached by the watcher's file-changed event, and ignores a delete", () => {
    expect(chatDiskSyncListener.onFileChanged!("modify", "/vault/Notes/a.md")).toBeInstanceOf(
      Promise,
    );
    expect(chatDiskSyncListener.onFileChanged!("delete", "/vault/P/.chats/x.md")).toBeUndefined();
  });
});
