// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => undefined) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("@tauri-apps/plugin-store", () => ({
  load: vi.fn(async () => ({ get: async () => undefined, set: async () => {} })),
}));

import { invoke } from "@tauri-apps/api/core";
import { loadAgentChats, saveAgentChats } from "@/lib/session";
import {
  buildNote,
  markDelivered,
  newNoteState,
  recordSend,
} from "@features/agent/web/lib/chat-persist";
import type { ChatHistoryClient } from "@features/agent/web/lib/chat-history-client";
import type { ChatSummary } from "@features/agent/web/lib/events";
import { createMockAgentClient, type Goldens } from "@features/agent/web/lib/mock-client";
import type { AgentChatsSession } from "@/lib/session";
import {
  configureAgentRuntimeForTests,
  configureChatPersistenceForTests,
  useAgentStore,
} from "@features/agent/web/stores/agent-store";
import { AGENT_PANE_DEFAULT_WIDTH, usePaneStore } from "@features/agent/web/stores/pane-store";
import { useSettingsStore } from "@/stores/settings-store";
import { useWorkspaceStore } from "@/stores/workspace-store";
import { goldens } from "@features/agent/tests/helpers/agent-goldens";
import {
  agentRemoteChatContributions,
  type AgentRemoteChat,
  type RemoteFollowHandlers,
} from "@/lib/features/remote-chats";
import { resetRemoteChatsForTests } from "@features/agent/web/stores/remote-chat";

const g = goldens as unknown as Goldens;
const get = () => useAgentStore.getState();
const ROOT = "/vault";

function noteMarkdown(chatId: string, text: string, sessionId: string | null) {
  const note = markDelivered(
    recordSend(newNoteState(chatId, null, 0), {
      messageId: `${chatId}-u`,
      text,
      context: [],
      ts: 1,
    }),
    `${chatId}-u`,
  );
  return buildNote(
    { chatId, title: text, projectPath: null, session: null, resumeSessionId: sessionId },
    note,
    2,
  ).markdown;
}

const summaryOf = (chatId: string): ChatSummary => ({
  chatId,
  path: `.chats/${chatId}.md`,
  title: chatId,
  projectPath: null,
  sessionId: null,
  createdAt: 1,
  updatedAt: 2,
  turnCount: 1,
  archived: false,
  pinned: false,
  titleSource: "none",
});

/** Chat notes that "exist on disk" by id. */
function fakeHistory(notes: Record<string, string>) {
  const client = {
    load: vi.fn(async (chatId: string) => {
      const markdown = notes[chatId];
      if (!markdown) throw new Error("chat not found");
      return { summary: summaryOf(chatId), markdown };
    }),
    save: vi.fn(async (a: { chatId: string }) => summaryOf(a.chatId)),
    list: vi.fn(async () => []),
  } as unknown as ChatHistoryClient;
  return client;
}

function fakeIo(initial: AgentChatsSession | null = null) {
  let stored = initial;
  const io = {
    load: vi.fn(async () => stored),
    save: vi.fn(async (_root: string, s: AgentChatsSession) => {
      stored = s;
    }),
  };
  return { io, saved: () => stored };
}

function resetStore() {
  usePaneStore.setState({ open: false, width: AGENT_PANE_DEFAULT_WIDTH });
  useAgentStore.setState({
    chats: {},
    order: [],
    activeChatId: null,
    drafts: {},
    queued: {},
    modes: {},
    chatModels: {},
    notes: {},
    resuming: {},
    view: "chat",
    backend: "tauri",
    currentProjectPath: null,
  });
}

let mock: ReturnType<typeof createMockAgentClient>;
beforeEach(() => {
  mock = createMockAgentClient({ goldens: g });
  configureAgentRuntimeForTests(mock);
  resetStore();
  useWorkspaceStore.setState({ root: ROOT } as never);
  useSettingsStore.setState({ settings: { "agent.restore-chats": true } } as never);
});

describe("restoring the pane's open chats", () => {
  it("round trip: open, switch and close chats are saved, then a new window gets them back", async () => {
    const history = fakeHistory({
      a: noteMarkdown("a", "first", "sess-a"),
      b: noteMarkdown("b", "second", "sess-b"),
    });
    const first = fakeIo();
    configureChatPersistenceForTests({ history, delayMs: 2, chatsIo: first.io });
    await get().restoreChats(ROOT);
    await get().openSavedChat("a");
    await get().openSavedChat("b");
    get().selectChat("a");
    await vi.waitFor(() =>
      expect(first.saved()).toEqual({
        chats: [
          { chatId: "a", sessionId: "sess-a" },
          { chatId: "b", sessionId: "sess-b" },
        ],
        activeChatId: "a",
      }),
    );

    // relaunch
    resetStore();
    configureChatPersistenceForTests({ history, delayMs: 2, chatsIo: fakeIo(first.saved()).io });
    await get().restoreChats(ROOT);
    expect(get().order).toEqual(["a", "b"]);
    expect(get().activeChatId).toBe("a");
    expect(get().chats.a!.turns[0]!.user?.text).toBe("first");
    expect(get().chats.a!.resumeSessionId).toBe("sess-a");
    expect(get().chats.a!.state).toBe("idle");
    expect(get().chats.a!.pendingPermissions).toEqual([]);
  });

  it("drops a chat whose note is gone and rewrites the saved list; the active one is kept", async () => {
    const history = fakeHistory({
      a: noteMarkdown("a", "first", null),
      c: noteMarkdown("c", "third", null),
    });
    const { io, saved } = fakeIo({
      chats: [
        { chatId: "a", sessionId: null },
        { chatId: "gone", sessionId: "s" },
        { chatId: "c", sessionId: null },
      ],
      activeChatId: "a",
    });
    configureChatPersistenceForTests({ history, delayMs: 2, chatsIo: io });
    await get().restoreChats(ROOT);
    expect(get().order).toEqual(["a", "c"]);
    expect(get().activeChatId).toBe("a");
    await vi.waitFor(() => expect(saved()!.chats.map((c) => c.chatId)).toEqual(["a", "c"]));
    expect(saved()!.activeChatId).toBe("a");
  });

  it("falls back to the last chat when the active one is gone", async () => {
    const history = fakeHistory({
      a: noteMarkdown("a", "first", null),
      c: noteMarkdown("c", "third", null),
    });
    const { io } = fakeIo({
      chats: [
        { chatId: "a", sessionId: null },
        { chatId: "c", sessionId: null },
      ],
      activeChatId: "gone",
    });
    configureChatPersistenceForTests({ history, delayMs: 2, chatsIo: io });
    await get().restoreChats(ROOT);
    expect(get().activeChatId).toBe("c");
  });

  it("restores nothing with agent.restore-chats off", async () => {
    useSettingsStore.setState({ settings: { "agent.restore-chats": false } } as never);
    const history = fakeHistory({ a: noteMarkdown("a", "first", null) });
    // the real session helpers honour the setting; the fake mimics them
    const io = {
      load: vi.fn(async () =>
        useSettingsStore.getState().settings["agent.restore-chats"] === false
          ? null
          : { chats: [{ chatId: "a", sessionId: null }], activeChatId: "a" },
      ),
      save: vi.fn(async () => {}),
    };
    configureChatPersistenceForTests({ history, delayMs: 2, chatsIo: io });
    await get().restoreChats(ROOT);
    expect(get().order).toEqual([]);
    expect(history.load).not.toHaveBeenCalled();
  });

  it("restores an explicit Agent default choice, not the agent.model setting", async () => {
    useSettingsStore.setState({
      settings: { "agent.restore-chats": true, "agent.model": "opus", "agent.effort": "high" },
    } as never);
    const note = markDelivered(
      recordSend(newNoteState("a", null, 0), {
        messageId: "a-u",
        text: "first",
        context: [],
        ts: 1,
      }),
      "a-u",
    );
    const markdown = buildNote(
      {
        chatId: "a",
        title: "first",
        projectPath: null,
        session: null,
        resumeSessionId: null,
        reportedModel: "claude-sonnet-5-5",
      },
      note,
      2,
      null,
    ).markdown;
    const history = fakeHistory({ a: markdown });
    const { io } = fakeIo({ chats: [{ chatId: "a", sessionId: null }], activeChatId: "a" });
    configureChatPersistenceForTests({ history, delayMs: 2, chatsIo: io });
    await get().restoreChats(ROOT);
    expect(get().chatModels.a).toEqual({ model: null, effort: "high" });
  });

  it("spawns no CLI process; the first send resumes the saved session", async () => {
    const history = fakeHistory({ a: noteMarkdown("a", "first", "sess-a") });
    const { io } = fakeIo({ chats: [{ chatId: "a", sessionId: "sess-a" }], activeChatId: "a" });
    configureChatPersistenceForTests({ history, delayMs: 2, chatsIo: io });
    const start = vi.spyOn(mock, "start");
    const subscribe = vi.spyOn(mock, "subscribe");
    await get().restoreChats(ROOT);
    expect(start).not.toHaveBeenCalled();
    expect(subscribe).not.toHaveBeenCalled();
    await get().sendMessage("again");
    expect(start.mock.calls[0]![0]).toMatchObject({ chatId: "a", resumeSessionId: "sess-a" });
  });

  it("an empty fresh tab makes room, and the pane keeps its chats across close and reopen", async () => {
    const history = fakeHistory({ a: noteMarkdown("a", "first", null) });
    const { io } = fakeIo({ chats: [{ chatId: "a", sessionId: null }], activeChatId: "a" });
    configureChatPersistenceForTests({ history, delayMs: 2, chatsIo: io });
    get().openPane();
    const fresh = get().activeChatId!;
    await get().restoreChats(ROOT);
    expect(get().order).toEqual(["a"]);
    expect(get().chats[fresh]).toBeUndefined();
    get().closePane();
    get().openPane();
    expect(get().order).toEqual(["a"]);
    expect(get().activeChatId).toBe("a");
    // restoring again for the same vault does nothing
    await get().restoreChats(ROOT);
    expect(history.load).toHaveBeenCalledTimes(1);
  });

  it("a chat the user opens while the restore still reads it is one tab", async () => {
    const note = noteMarkdown("a", "first", "sess-a");
    let gate!: () => void;
    const held = new Promise<void>((r) => (gate = r));
    let reads = 0;
    const history = {
      load: vi.fn(async (chatId: string) => {
        // the restore's read is the first, and waits; the click's read is the second
        if (++reads === 1) await held;
        return { summary: summaryOf(chatId), markdown: note };
      }),
      save: vi.fn(async (a: { chatId: string }) => summaryOf(a.chatId)),
      list: vi.fn(async () => []),
    } as unknown as ChatHistoryClient;
    const { io } = fakeIo({ chats: [{ chatId: "a", sessionId: "sess-a" }], activeChatId: "a" });
    configureChatPersistenceForTests({ history, delayMs: 2, chatsIo: io });
    const restoring = get().restoreChats(ROOT);
    await vi.waitFor(() => expect(history.load).toHaveBeenCalledTimes(1));
    await get().openSavedChat("a");
    gate();
    await restoring;
    expect(get().order).toEqual(["a"]);
    expect(get().activeChatId).toBe("a");
    expect(get().chats["a"]!.opening).toBeFalsy();
  });

  it("restores a host-owned tab read-only and attaches its live follow", async () => {
    const chatId = "hosted-1";
    const OWNER = "host-device";
    const markdown = `---
writer-chat-id: ${chatId}
writer-chat-title: Hosted chat
writer-chat-backend: claude
writer-chat-owner: ${OWNER}
writer-chat-owner-epoch: 2
writer-chat-owner-at: 1000
writer-chat-created: 1000
writer-chat-updated: 1000
writer-chat-turns: 1
---

## user · 2026-11-17 09:12
<!-- writer:msg {"id":"m1","at":1000} -->

hello there
`;
    let handlers: RemoteFollowHandlers<Record<string, unknown>> | null = null;
    const follow = vi.fn(
      async (_opts: unknown, h: RemoteFollowHandlers<Record<string, unknown>>) => {
        handlers = h;
        return () => {};
      },
    );
    const target: AgentRemoteChat<Record<string, unknown>> = {
      ownerDeviceId: OWNER,
      ownerName: "Studio Host",
      hostName: "Studio Host",
      state: "remote-online",
      follow,
      viewCard: vi.fn(async () => null),
      answerCard: vi.fn(async () => ({ state: "taken" as const })),
      enterSecret: vi.fn(async () => {}),
      send: vi.fn(async () => ({ state: "taken" as const })),
      cancelSend: vi.fn(async () => true),
      fileStamps: vi.fn(async () => []),
      picture: vi.fn(async () => "data:image/png;base64,AA=="),
      read: vi.fn(async () => ({ markdown, summary: {} })),
      action: vi.fn(async () => ({})),
      takeOver: vi.fn(async () => ({ markdown, epoch: 3 })),
      cancelTakeOver: vi.fn(async () => true),
      moveToServer: vi.fn(async () => ({ markdown, epoch: 1 })),
    };
    const remove = agentRemoteChatContributions.add("test.remote-chats", {
      owner: "test",
      id: "test.remote-chats",
      remoteChat: () => target,
    });
    try {
      const history = {
        load: vi.fn(async () => ({
          summary: { ...summaryOf(chatId), owner: OWNER },
          markdown,
          readOnly: true,
        })),
        save: vi.fn(async () => summaryOf(chatId)),
        list: vi.fn(async () => []),
      } as unknown as ChatHistoryClient;
      const { io } = fakeIo({ chats: [{ chatId, sessionId: null }], activeChatId: chatId });
      configureChatPersistenceForTests({ history, delayMs: 2, chatsIo: io });
      await get().restoreChats(ROOT);
      await vi.waitFor(() => expect(follow).toHaveBeenCalledTimes(1));
      const chat = get().chats[chatId]!;
      expect(chat.ownershipRefused).toBe(true);
      expect(chat.remoteInfo).toMatchObject({ ownerDeviceId: OWNER, state: "remote-online" });
      handlers!.onSnapshot({
        chatId,
        ownerDeviceId: OWNER,
        ownerEpoch: 2,
        state: "running",
        afterSeq: 0,
        events: [],
        resync: false,
      });
      await vi.waitFor(() => expect(target.read).toHaveBeenCalledTimes(1));
      await new Promise((r) => setTimeout(r, 0));
      expect(get().chats[chatId]!.saveError ?? null).toBeNull();
      handlers!.onEvent({
        chatId,
        seq: 1,
        event: { type: "text-delta", messageId: "m1", blockIndex: 0, text: "live from host" },
      });
      expect(JSON.stringify(get().chats[chatId]!.turns)).toContain("live from host");
      // opening the known read-only tab again re-attaches when no follow is active
      resetRemoteChatsForTests();
      await get().openSavedChat(chatId);
      await vi.waitFor(() => expect(follow).toHaveBeenCalledTimes(2));
    } finally {
      remove();
      resetRemoteChatsForTests();
    }
  });

  it("the restored tabs of one server ask for it once", async () => {
    const remoteChat = vi.fn(
      () => ({ ownerDeviceId: "host-device", state: "remote-offline" }) as never,
    );
    const remove = agentRemoteChatContributions.add("test.remote-chats", {
      owner: "test",
      id: "test.remote-chats",
      remoteChat,
    });
    try {
      const history = {
        load: vi.fn(async (chatId: string) => ({
          summary: { ...summaryOf(chatId), owner: "host-device" },
          markdown: noteMarkdown(chatId, chatId, null),
          readOnly: true,
        })),
        save: vi.fn(),
        list: vi.fn(async () => []),
      } as unknown as ChatHistoryClient;
      const ids = ["a", "b", "c"];
      const { io } = fakeIo({
        chats: ids.map((chatId) => ({ chatId, sessionId: null })),
        activeChatId: "a",
      });
      configureChatPersistenceForTests({ history, delayMs: 2, chatsIo: io });
      await get().restoreChats(ROOT);
      await vi.waitFor(() =>
        expect(ids.map((id) => get().chats[id]!.remoteInfo?.state)).toEqual(
          ids.map(() => "remote-offline"),
        ),
      );
      expect(remoteChat).toHaveBeenCalledTimes(1);
    } finally {
      remove();
      resetRemoteChatsForTests();
    }
  });

  it("never saves before the restore ran, so a fresh empty chat cannot wipe the saved list", async () => {
    const history = fakeHistory({});
    const { io } = fakeIo({ chats: [{ chatId: "a", sessionId: null }], activeChatId: "a" });
    configureChatPersistenceForTests({ history, delayMs: 2, chatsIo: io });
    get().openPane();
    await new Promise((r) => setTimeout(r, 10));
    expect(io.save).not.toHaveBeenCalled();
  });
});

describe("agent chats in the editor session file", () => {
  it("go through the session commands, and are skipped entirely when the setting is off", async () => {
    vi.mocked(invoke).mockClear();
    vi.mocked(invoke).mockResolvedValueOnce({
      tabs: [],
      agent_chats: { chats: [{ chat_id: "a", session_id: "s" }], active_chat_id: "a" },
    });
    expect(await loadAgentChats(ROOT)).toEqual({
      chats: [{ chatId: "a", sessionId: "s" }],
      activeChatId: "a",
    });
    await saveAgentChats(ROOT, { chats: [{ chatId: "a", sessionId: "s" }], activeChatId: "a" });
    expect(invoke).toHaveBeenLastCalledWith("save_agent_chats", {
      workspaceRoot: ROOT,
      chats: [{ chat_id: "a", session_id: "s" }],
      activeChatId: "a",
    });
    vi.mocked(invoke).mockClear();
    useSettingsStore.setState({ settings: { "agent.restore-chats": false } } as never);
    expect(await loadAgentChats(ROOT)).toBeNull();
    await saveAgentChats(ROOT, { chats: [], activeChatId: null });
    expect(invoke).not.toHaveBeenCalled();
  });

  it("a chat opened by a click while the restore reads its notes keeps its tab and is filled", async () => {
    const notes = { y: noteMarkdown("y", "restored", null), x: noteMarkdown("x", "clicked", null) };
    const gates: Record<string, () => void> = {};
    const held = (id: keyof typeof notes) =>
      new Promise<void>((resolve) => {
        gates[id] = resolve;
      });
    const waits = { y: held("y"), x: held("x") };
    const history = {
      load: vi.fn(async (chatId: keyof typeof notes) => {
        await waits[chatId];
        return { summary: summaryOf(chatId), markdown: notes[chatId] };
      }),
      save: vi.fn(async (a: { chatId: string }) => summaryOf(a.chatId)),
      list: vi.fn(async () => []),
    } as unknown as ChatHistoryClient;
    const io = fakeIo({ chats: [{ chatId: "y", sessionId: null }], activeChatId: "y" });
    configureChatPersistenceForTests({ history, delayMs: 2, chatsIo: io.io });
    const restoring = get().restoreChats(ROOT);
    await vi.waitFor(() => expect(history.load).toHaveBeenCalledWith("y"));
    const opening = get().openSavedChat("x");
    expect(get().chats.x?.opening).toBe(true);
    gates.y!();
    await restoring;
    expect(get().chats.x?.opening).toBe(true);
    gates.x!();
    await opening;
    expect(get().chats.x?.opening).toBeUndefined();
    expect(get().chats.x?.turns.length).toBeGreaterThan(0);
    expect(get().activeChatId).toBe("x");
  });
});
