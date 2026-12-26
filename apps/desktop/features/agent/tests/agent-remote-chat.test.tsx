// @vitest-environment jsdom
// Desktop live follow and handoff (`SPECs/server-mode-spec.md` §3.4, §3.6): the contribution
// point resolves a remote owner, follow snapshots/events fold into the transcript reducer
// read-only, resync reads the note and resumes from afterSeq, Take over/Move to server use one
// pending label with duplicate no-op and cancel, and chat actions route to the owner (offline
// disables with a one-line reason).
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => undefined) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: vi.fn() }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ ask: vi.fn(async () => true), open: vi.fn() }));
vi.mock("@tauri-apps/plugin-clipboard-manager", () => ({ writeText: vi.fn() }));
vi.mock("@tauri-apps/plugin-store", () => ({
  load: vi.fn(async () => ({ get: async () => undefined, set: async () => {} })),
}));

import type {
  AgentRemoteChat,
  AgentRemoteChatContribution,
  RemoteFollowHandlers,
  RemoteFollowSnapshot,
} from "@/lib/features/remote-chats";
import { createFeatureHost, defineFeature } from "@/lib/features/registry";
import { createChat } from "@features/agent/web/lib/reduce";
import type { AgentEvent, ChatSummary } from "@features/agent/web/lib/events";
import {
  notifyChatMovedToServer,
  notifyChatReturned,
  notifyRemoteHostsChanged,
} from "@/lib/features/remote-chats";
import {
  configureChatPersistenceForTests,
  flushAgentChats,
  useAgentStore,
} from "@features/agent/web/stores/agent-store";
import { noteStateFromDoc } from "@features/agent/web/lib/chat-persist";
import { parseChatNote } from "@features/agent/web/lib/chat-note";
import type { ChatHistoryClient } from "@features/agent/web/lib/chat-history-client";
import {
  attachRemoteChat,
  cancelPendingRemote,
  moveRemoteChatToServer,
  moveStateOf,
  resetRemoteChatsForTests,
  resolveRemoteTarget,
  routeRemoteChatAction,
  startFollow,
  takeOverRemoteChat,
} from "@features/agent/web/stores/remote-chat";
import { chatFromNote } from "@features/agent/web/lib/chat-from-note";
import { RemoteChatBar } from "@features/agent/web/components/remote-chat-bar";
import { QuestionCard } from "@features/agent/web/components/question-card";
import { placeholder } from "@features/agent/web/components/composer";
import type { Chat } from "@features/agent/web/lib/transcript";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const host = createFeatureHost({ onError: () => {}, listen: (async () => () => {}) as never });
const RID = "5328964b-5fe4-4e06-8843-5cf92bdc9e7c";
const OWNER = "host-device-id";
const NOTE = `---
writer-chat-id: ${RID}
writer-chat-title: Remote chat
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

const sessionStarted: AgentEvent = {
  type: "session-started",
  sessionId: "s1",
  model: null,
  cwd: "/vault",
  permissionMode: null,
  tools: [],
  slashCommands: [],
  skills: [],
  mcpServers: [],
  cliVersion: null,
};

const delta = (text: string): AgentEvent => ({
  type: "text-delta",
  messageId: "m1",
  blockIndex: 0,
  text,
});

const snapshot = (
  over: Partial<RemoteFollowSnapshot<AgentEvent>> = {},
): RemoteFollowSnapshot<AgentEvent> => ({
  chatId: RID,
  ownerDeviceId: OWNER,
  ownerEpoch: 2,
  state: "running",
  afterSeq: 0,
  events: [],
  resync: false,
  ...over,
});

type Handlers = RemoteFollowHandlers<AgentEvent>;

function makeTarget(over: Partial<AgentRemoteChat<AgentEvent>> = {}) {
  let handlers: Handlers | null = null;
  const stops: ReturnType<typeof vi.fn>[] = [];
  const target: AgentRemoteChat<AgentEvent> = {
    ownerDeviceId: OWNER,
    ownerName: "Studio Linux",
    hostName: "Studio Host",
    state: "remote-online",
    follow: vi.fn(async (_opts, h) => {
      handlers = h;
      const stop = vi.fn();
      stops.push(stop);
      return stop;
    }),
    read: vi.fn(async () => ({ markdown: NOTE, summary: {} })),
    action: vi.fn(async () => ({ summary: { chatId: RID, title: "Renamed" } })),
    takeOver: vi.fn(async () => ({ markdown: NOTE, epoch: 3 })),
    cancelTakeOver: vi.fn(async () => true),
    moveToServer: vi.fn(async () => ({ markdown: NOTE, epoch: 1 })),
    ...over,
  };
  return {
    target,
    handlers: () => handlers,
    stops,
    emitSnapshot: (overSnapshot: Partial<RemoteFollowSnapshot<AgentEvent>> = {}) =>
      handlers?.onSnapshot(snapshot(overSnapshot)),
    emitEvent: (seq: number, event: AgentEvent) => handlers?.onEvent({ chatId: RID, seq, event }),
    emitResync: (overSnapshot: Partial<RemoteFollowSnapshot<AgentEvent>> = {}) =>
      handlers?.onResync(snapshot(overSnapshot)),
  };
}

function register(contribution: Omit<AgentRemoteChatContribution<AgentEvent>, "id">) {
  host.register(
    defineFeature({
      id: "fixture-remote",
      contributes: {
        agentRemoteChats: [{ id: "fixture-remote.remote", ...contribution }],
      },
    }),
  );
}

function seedChat(over: Partial<Chat> = {}): Chat {
  const chat: Chat = {
    ...createChat(RID, { projectPath: null }),
    title: "Remote chat",
    ownershipRefused: true,
    state: "ended",
    ...over,
  };
  useAgentStore.setState({
    chats: { [RID]: chat },
    order: [RID],
    activeChatId: RID,
    notes: {},
    drafts: {},
  });
  return chat;
}

let container: HTMLDivElement;
let root: Root;
beforeEach(() => {
  resetRemoteChatsForTests();
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  useAgentStore.setState({
    chats: {},
    order: [],
    activeChatId: null,
    notes: {},
    drafts: {},
  });
});
afterEach(async () => {
  act(() => root.unmount());
  container.remove();
  resetRemoteChatsForTests();
  for (const id of host.list()) await host.unregister(id);
});

describe("agent remote chats: resolution and follow", () => {
  it("with no contributor the pane stays local-only", async () => {
    seedChat({ ownershipRefused: false, state: "idle" });
    expect(await resolveRemoteTarget(RID, OWNER)).toBeNull();
    expect(await attachRemoteChat(RID, OWNER)).toBeNull();
    const chat = useAgentStore.getState().chats[RID]!;
    expect(chat.remoteInfo).toBeUndefined();
    act(() => root.render(<RemoteChatBar chat={chat} />));
    expect(container.querySelector("[data-agent-ownership-chip]")).toBeNull();
  });

  it("an offline owner starts no follow subscription and no error, and re-probes online", async () => {
    const made = makeTarget({ state: "remote-offline" });
    register({ remoteChat: ({ ownerDeviceId }) => (ownerDeviceId === OWNER ? made.target : null) });
    seedChat();
    await attachRemoteChat(RID, OWNER);
    expect(made.target.follow).not.toHaveBeenCalled();
    const chat = useAgentStore.getState().chats[RID]!;
    expect(chat.remoteInfo).toMatchObject({ ownerDeviceId: OWNER, state: "remote-offline" });
    expect(chat.remoteError ?? null).toBeNull();
    // the host coming online re-probes the offline chat and subscribes live follow
    made.target.state = "remote-online";
    act(() => notifyRemoteHostsChanged());
    await vi.waitFor(() => expect(made.target.follow).toHaveBeenCalledTimes(1));
    expect(useAgentStore.getState().chats[RID]!.remoteInfo?.state).toBe("remote-online");
  });

  it("a throwing contributor is contained and a test contributor resolves", async () => {
    register({
      remoteChat: () => {
        throw new Error("boom");
      },
    });
    seedChat();
    expect(await resolveRemoteTarget(RID, OWNER)).toBeNull();
    await host.unregister("fixture-remote");
    const made = makeTarget();
    register({ remoteChat: ({ ownerDeviceId }) => (ownerDeviceId === OWNER ? made.target : null) });
    const target = await resolveRemoteTarget(RID, OWNER);
    expect(target?.ownerDeviceId).toBe(OWNER);
  });

  it("follow snapshot/events fold into the transcript read-only and never write the note", async () => {
    const made = makeTarget();
    register({ remoteChat: () => made.target });
    seedChat();
    const target = await attachRemoteChat(RID, OWNER);
    expect(target).not.toBeNull();
    expect(made.target.follow).toHaveBeenCalledWith(
      { chatId: RID },
      expect.objectContaining({
        onSnapshot: expect.any(Function),
        onEvent: expect.any(Function),
        onResync: expect.any(Function),
      }),
    );
    act(() => made.emitSnapshot({ afterSeq: 0 }));
    act(() => made.emitEvent(1, sessionStarted));
    act(() => made.emitEvent(2, delta("hello from the host")));
    const chat = useAgentStore.getState().chats[RID]!;
    expect(chat.remoteInfo).toMatchObject({ ownerDeviceId: OWNER, state: "remote-online" });
    expect(chat.remoteFollowing).toBe(true);
    expect(chat.ownershipRefused).toBe(true);
    expect(JSON.stringify(chat.turns)).toContain("hello from the host");
    expect(useAgentStore.getState().notes[RID]).toBeUndefined();
    expect(placeholder(chat, false)).toBe("Follow only — Take over to reply");
  });

  it("opening a note-derived chat does not replay the host ring onto its transcript", async () => {
    const note = `---
writer-chat-id: ${RID}
writer-chat-title: Remote chat
writer-chat-backend: claude
writer-chat-owner: ${OWNER}
writer-chat-owner-epoch: 2
writer-chat-owner-at: 1000
writer-chat-created: 1000
writer-chat-updated: 1000
writer-chat-turns: 1
---

## user · 2026-11-17 09:12
<!-- writer:msg {"id":"m-user-1","at":1000} -->

hello there

## assistant · 2026-11-17 09:13
<!-- writer:msg {"id":"m-asst-1","at":2000,"reason":"completed"} -->

The final answer.
`;
    const base = chatFromNote(parseChatNote(note), { projectPath: null });
    useAgentStore.setState({
      chats: {
        [RID]: {
          ...base,
          title: "Remote chat",
          ownershipRefused: true,
          state: "ended",
        },
      },
      order: [RID],
      activeChatId: RID,
      notes: {},
      drafts: {},
    });
    const made = makeTarget();
    register({ remoteChat: () => made.target });
    await attachRemoteChat(RID, OWNER);
    const before = useAgentStore.getState().chats[RID]!;
    const turnIds = before.turns.map((t) => t.id);
    const blockIds = before.turns.flatMap((t) => t.blocks.map((b) => b.id));
    const ring: AgentEvent[] = [
      {
        type: "tool-call-started",
        messageId: "m-asst-1",
        toolCallId: "tool-1",
        tool: "Bash",
        parentToolCallId: null,
      },
      {
        type: "tool-call-finished",
        toolCallId: "tool-1",
        outcome: "ok",
        output: null,
        truncated: false,
      },
      delta("The final answer."),
      {
        type: "text",
        messageId: "m-asst-1",
        blockIndex: 0,
        text: "The final answer.",
      },
      {
        type: "usage",
        scope: "turn",
        inputTokens: 10,
        outputTokens: 5,
        cacheReadTokens: 0,
        cacheCreationTokens: 0,
        costUsd: 0.01,
        contextWindow: 200000,
        model: null,
      },
      {
        type: "turn-finished",
        reason: "completed",
        durationMs: 10,
        numTurns: 1,
        isError: false,
        result: null,
        sessionId: "s1",
        errors: [],
        turnId: null,
      },
    ] as unknown as AgentEvent[];
    act(() =>
      made.emitSnapshot({
        afterSeq: ring.length,
        events: ring.map((event, i) => ({ chatId: RID, seq: i + 1, event })),
      }),
    );
    const after = useAgentStore.getState().chats[RID]!;
    expect(after.turns.length).toBe(1);
    expect(after.turns.map((t) => t.id)).toEqual(turnIds);
    expect(after.turns.flatMap((t) => t.blocks.map((b) => b.id))).toEqual(blockIds);
    const texts = after.turns.flatMap((t) => t.blocks.filter((b) => b.kind === "text"));
    expect(texts).toHaveLength(1);
    if (texts[0]?.kind === "text") expect(texts[0].text).toBe("The final answer.");
  });

  it("a seq gap or resync reads the note, replaces the transcript and resumes from afterSeq", async () => {
    const resyncMd = NOTE.replace("hello there", "fresh from the note");
    const made = makeTarget({ read: vi.fn(async () => ({ markdown: resyncMd, summary: {} })) });
    register({ remoteChat: () => made.target });
    seedChat();
    await attachRemoteChat(RID, OWNER);
    act(() => made.emitSnapshot({ afterSeq: 1 }));
    act(() => made.emitEvent(2, delta("before gap")));
    // seq 4 skips 3: resync from the note and resubscribe from the last applied seq
    act(() => made.emitEvent(4, delta("skipped")));
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(made.target.read).toHaveBeenCalledWith(RID);
    expect(JSON.stringify(useAgentStore.getState().chats[RID]!.turns)).toContain(
      "fresh from the note",
    );
    expect(made.target.follow).toHaveBeenLastCalledWith(
      { chatId: RID, afterSeq: 2 },
      expect.anything(),
    );
    // host-reported resync also reads the note
    const before = (made.target.read as ReturnType<typeof vi.fn>).mock.calls.length;
    act(() => made.emitResync({ resync: true, afterSeq: 5 }));
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    expect((made.target.read as ReturnType<typeof vi.fn>).mock.calls.length).toBe(before + 1);
  });

  it("a mid-turn resync re-reads the note when the turn finishes", async () => {
    const updated = NOTE.replace(
      "hello there\n",
      `hello there\n\n## assistant · 2026-11-17 09:13\n<!-- writer:msg {"id":"m-asst-1","at":2000,"reason":"completed"} -->\n\nThe pending answer.\n`,
    );
    const read = vi
      .fn<() => Promise<{ markdown: string; summary: Record<string, never> }>>()
      .mockResolvedValueOnce({ markdown: NOTE, summary: {} })
      .mockResolvedValueOnce({ markdown: updated, summary: {} });
    const made = makeTarget({ read });
    register({ remoteChat: () => made.target });
    seedChat();
    await attachRemoteChat(RID, OWNER);
    act(() => made.emitSnapshot({ resync: true, afterSeq: 5 }));
    await act(async () => {
      for (let i = 0; i < 8; i++) await Promise.resolve();
    });
    expect(read).toHaveBeenCalledTimes(1);
    // mid-turn: the note on disk has no assistant turn yet
    expect(JSON.stringify(useAgentStore.getState().chats[RID]!.turns)).not.toContain(
      "The pending answer.",
    );
    const finished: AgentEvent = {
      type: "turn-finished",
      reason: "completed",
      durationMs: 10,
      numTurns: 1,
      isError: false,
      result: null,
      sessionId: "s1",
      errors: [],
      turnId: null,
    };
    act(() => made.emitEvent(6, finished));
    await act(async () => {
      for (let i = 0; i < 12; i++) await Promise.resolve();
    });
    expect(read).toHaveBeenCalledTimes(2);
    expect(JSON.stringify(useAgentStore.getState().chats[RID]!.turns)).toContain(
      "The pending answer.",
    );
  });

  it("a resync snapshot with afterSeq 0 folds the next event seq 1 without another read", async () => {
    const made = makeTarget();
    register({ remoteChat: () => made.target });
    seedChat();
    await attachRemoteChat(RID, OWNER);
    act(() => made.emitSnapshot({ resync: true, afterSeq: 0 }));
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
    });
    const reads = (made.target.read as ReturnType<typeof vi.fn>).mock.calls.length;
    expect(reads).toBe(1);
    act(() => made.emitEvent(1, delta("live after resync")));
    expect(JSON.stringify(useAgentStore.getState().chats[RID]!.turns)).toContain(
      "live after resync",
    );
    expect((made.target.read as ReturnType<typeof vi.fn>).mock.calls.length).toBe(reads);
  });

  it("a dropped subscription resync notice reads the note and resubscribes from afterSeq", async () => {
    const made = makeTarget();
    register({ remoteChat: () => made.target });
    seedChat();
    await attachRemoteChat(RID, OWNER);
    act(() => made.emitSnapshot({ afterSeq: 1 }));
    act(() => made.emitResync({ resync: true, afterSeq: 7 }));
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(made.target.read).toHaveBeenCalledWith(RID);
    expect(made.target.follow).toHaveBeenLastCalledWith(
      { chatId: RID, afterSeq: 7 },
      expect.anything(),
    );
  });

  it("a Moved to server notice marks the open chat read-only with the notice", () => {
    seedChat({ ownershipRefused: false, state: "idle" });
    act(() => notifyChatMovedToServer(RID));
    const chat = useAgentStore.getState().chats[RID]!;
    expect(chat.ownershipRefused).toBe(true);
    expect(chat.state).toBe("ended");
    expect(chat.localNotice).toBe("Moved to server.");
  });

  it("a chat the server did not take is editable again, with the reason", async () => {
    const note = NOTE.replace(OWNER, "this-device").replace("owner-epoch: 2", "owner-epoch: 3");
    const load = vi.fn(async () => ({ markdown: note, summary: {}, readOnly: false }));
    configureChatPersistenceForTests({ history: { load } as unknown as ChatHistoryClient });
    expect(notifyChatReturned(RID, "Back.")).toBe(false);
    expect(load).not.toHaveBeenCalled();
    seedChat({ ownershipRefused: false, state: "idle" });
    act(() => notifyChatMovedToServer(RID));
    expect(notifyChatReturned(RID, "The server did not take the chat.")).toBe(true);
    await vi.waitFor(() =>
      expect(useAgentStore.getState().chats[RID]!.localNotice).toBe(
        "The server did not take the chat.",
      ),
    );
    const { chats, notes } = useAgentStore.getState();
    expect(chats[RID]).toMatchObject({
      ownershipRefused: false,
      state: "idle",
      saveError: null,
    });
    // the next save names the owner the note on disk has
    expect(notes[RID]!.meta).toMatchObject({ owner: "this-device", ownerEpoch: 3 });
    configureChatPersistenceForTests({});
  });

  it("a followed chat's pending question is muted with no answer controls", async () => {
    const made = makeTarget();
    register({ remoteChat: () => made.target });
    seedChat();
    await attachRemoteChat(RID, OWNER);
    const questions = [
      {
        question: "Color?",
        header: "Color",
        multiSelect: false,
        options: [
          { label: "Red", description: "warm" },
          { label: "Blue", description: "cool" },
        ],
      },
    ];
    const started = {
      type: "tool-call-started",
      messageId: "m",
      toolCallId: "t1",
      tool: "AskUserQuestion",
      parentToolCallId: null,
    } as unknown as AgentEvent;
    const request = {
      type: "question-request",
      requestId: "q1",
      toolCallId: "t1",
      questions,
    } as unknown as AgentEvent;
    act(() => made.emitSnapshot({ afterSeq: 0 }));
    act(() => made.emitEvent(1, started));
    act(() => made.emitEvent(2, request));
    const chat = useAgentStore.getState().chats[RID]!;
    const block = chat.turns
      .flatMap((t) => t.blocks)
      .find((b) => b.kind === "tool" && b.id === "t1");
    expect(block?.kind).toBe("tool");
    if (block?.kind !== "tool") return;
    expect(block.question?.status).toBe("cancelled");
    expect(block.status).toBe("interrupted");
    act(() => root.render(<QuestionCard block={block} />));
    expect(
      container.querySelector("[data-agent-question]")?.getAttribute("data-agent-question"),
    ).toBe("cancelled");
    expect(container.querySelectorAll("input").length).toBe(0);
    expect(container.querySelectorAll("button").length).toBe(0);
  });

  it("deleting a followed chat stops its follow subscription", async () => {
    const made = makeTarget();
    register({ remoteChat: () => made.target });
    seedChat();
    await attachRemoteChat(RID, OWNER);
    await act(async () => {
      useAgentStore.getState().discardDeletedChat(RID);
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(made.stops[0]).toHaveBeenCalled();
  });

  it("moving a chat whose tab closed does not start a follow subscription", async () => {
    let resolveMove: (v: { markdown: string; epoch: number }) => void = () => {};
    const made = makeTarget({
      moveToServer: vi.fn(
        () =>
          new Promise<{ markdown: string; epoch: number }>((resolve) => {
            resolveMove = resolve;
          }),
      ),
    });
    register({ remoteChat: () => made.target, moveTarget: () => made.target });
    seedChat({ ownershipRefused: false, state: "idle" });
    void moveRemoteChatToServer(RID);
    useAgentStore.setState({ chats: {}, order: [], activeChatId: null });
    await act(async () => {
      resolveMove({ markdown: NOTE, epoch: 1 });
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(made.target.follow).not.toHaveBeenCalled();
  });

  it("ownership chip states and follow action rendering", async () => {
    const base = seedChat();
    act(() =>
      root.render(
        <RemoteChatBar
          chat={{
            ...base,
            remoteInfo: {
              ownerDeviceId: OWNER,
              ownerName: "Studio Linux",
              hostName: "Studio Host",
              state: "remote-online",
            },
            remoteFollowing: true,
          }}
        />,
      ),
    );
    expect(container.textContent).toContain("On Studio Host");
    expect(container.querySelector("[data-agent-live-dot]")).not.toBeNull();
    expect(container.querySelector("[data-test=ownership-take-over]")).not.toBeNull();
    act(() =>
      root.render(
        <RemoteChatBar
          chat={{
            ...base,
            remoteInfo: {
              ownerDeviceId: OWNER,
              ownerName: "Studio Linux",
              state: "remote-offline",
            },
          }}
        />,
      ),
    );
    expect(container.textContent).toContain("Owned by Studio Linux");
    expect(container.querySelector("[data-test=ownership-take-over]")).toBeNull();
    expect(
      placeholder(
        { ...base, remoteInfo: { ownerDeviceId: OWNER, state: "remote-offline" } },
        false,
      ),
    ).toBe("Owned by host-device-id");
  });
});

describe("agent remote chats: handoff and action routing", () => {
  it("take over has one pending label, duplicate clicks no-op, and cancel asks the host before clearing", async () => {
    let resolveTake: (v: { markdown: string; epoch: number }) => void = () => {};
    let resolveCancel: (v: boolean) => void = () => {};
    const takeOver = vi.fn(
      (_chatId: string, _requestId: string) =>
        new Promise<{ markdown: string; epoch: number }>((resolve) => {
          resolveTake = resolve;
        }),
    );
    const cancelTakeOver = vi.fn(
      (_chatId: string, _requestId: string) =>
        new Promise<boolean>((resolve) => {
          resolveCancel = resolve;
        }),
    );
    const made = makeTarget({ takeOver, cancelTakeOver });
    register({ remoteChat: () => made.target });
    seedChat();
    await attachRemoteChat(RID, OWNER);
    act(() => made.emitSnapshot({ afterSeq: 0 }));
    await act(async () => {
      void takeOverRemoteChat(RID);
      void takeOverRemoteChat(RID);
      await Promise.resolve();
    });
    expect(made.target.takeOver).toHaveBeenCalledTimes(1);
    const requestId = takeOver.mock.calls[0]![1];
    expect(typeof requestId).toBe("string");
    expect(useAgentStore.getState().chats[RID]!.remotePending).toBe("taking-over");
    await act(async () => {
      root.render(<RemoteChatBar chat={useAgentStore.getState().chats[RID]!} />);
    });
    expect(container.textContent).toContain("Taking over…");
    // cancel asks the host and the button stays busy until the host acknowledges
    await act(async () => {
      void cancelPendingRemote(RID);
      await Promise.resolve();
    });
    expect(cancelTakeOver).toHaveBeenCalledTimes(1);
    expect(cancelTakeOver).toHaveBeenCalledWith(RID, requestId);
    expect(useAgentStore.getState().chats[RID]!.remotePending).toBe("cancelling-take-over");
    await act(async () => {
      root.render(<RemoteChatBar chat={useAgentStore.getState().chats[RID]!} />);
    });
    expect(
      container.querySelector<HTMLButtonElement>("[data-test=ownership-cancel]")!.disabled,
    ).toBe(true);
    await act(async () => {
      resolveCancel(true);
      await Promise.resolve();
      await Promise.resolve();
    });
    const cancelled = useAgentStore.getState().chats[RID]!;
    expect(cancelled.remotePending).toBeUndefined();
    expect(cancelled.ownershipRefused).toBe(true);
    expect(cancelled.remoteInfo?.ownerDeviceId).toBe(OWNER);
    expect(cancelled.remoteError ?? null).toBeNull();
    // a late take reply after the cancel acknowledgement is never adopted
    await act(async () => {
      resolveTake({ markdown: NOTE, epoch: 3 });
      await Promise.resolve();
      await Promise.resolve();
    });
    const after = useAgentStore.getState().chats[RID]!;
    expect(after.remotePending).toBeUndefined();
    expect(after.ownershipRefused).toBe(true);
    expect(after.remoteInfo?.ownerDeviceId).toBe(OWNER);
    expect(made.stops[0]).not.toHaveBeenCalled();
  });

  it("take over success makes the chat editable, adopts the owner keys into the note and saves without the host session id", async () => {
    const DESKTOP = "desktop-device-id";
    const STALE = NOTE.replace(
      "writer-chat-backend: claude",
      "writer-chat-backend: claude\nwriter-chat-session-id: host-session-id",
    );
    const TAKEN = NOTE.replace(`writer-chat-owner: ${OWNER}`, `writer-chat-owner: ${DESKTOP}`)
      .replace("writer-chat-owner-epoch: 2", "writer-chat-owner-epoch: 3")
      .replace(
        "writer-chat-backend: claude",
        "writer-chat-backend: claude\nwriter-chat-model: adopted-model",
      );
    const made = makeTarget({ takeOver: vi.fn(async () => ({ markdown: TAKEN, epoch: 3 })) });
    register({ remoteChat: () => made.target });
    seedChat();
    // the pane loaded this chat while the host owned it: stale owner/epoch and the host session id
    useAgentStore.setState({
      notes: { [RID]: noteStateFromDoc(parseChatNote(STALE)) },
      chatModels: { [RID]: { model: "old-model", effort: null } },
    });
    await attachRemoteChat(RID, OWNER);
    await act(async () => {
      await takeOverRemoteChat(RID);
    });
    const chat = useAgentStore.getState().chats[RID]!;
    expect(chat.ownershipRefused).toBe(false);
    expect(chat.remoteInfo).toBeUndefined();
    expect(chat.remotePending).toBeUndefined();
    expect(chat.session).toBeNull();
    expect(chat.turns.length).toBeGreaterThan(0);
    const note = useAgentStore.getState().notes[RID]!;
    expect(note.meta.owner).toBe(DESKTOP);
    expect(note.meta.ownerEpoch).toBe(3);
    expect(note.meta.sessionId ?? null).toBeNull();
    expect(useAgentStore.getState().chatModels[RID]?.model).toBe("adopted-model");
    // the next save carries the adopted owner/epoch and succeeds
    const saves: { owner?: string | null; epoch?: number | null; markdown: string }[] = [];
    const history = {
      save: vi.fn(async (a: { markdown: string; owner?: string | null; epoch?: number | null }) => {
        saves.push(a);
        return {
          chatId: RID,
          path: "chats/remote.md",
          title: "Remote chat",
          projectPath: null,
          sessionId: null,
          createdAt: 1000,
          updatedAt: 1000,
          turnCount: 1,
          archived: false,
          pinned: false,
          titleSource: "none",
          owner: a.owner ?? null,
          ownerEpoch: a.epoch ?? null,
        };
      }),
      load: vi.fn(async () => ({ summary: {}, markdown: TAKEN, readOnly: false })),
    } as unknown as ChatHistoryClient;
    configureChatPersistenceForTests({ history, delayMs: 1, reload: async () => false });
    await act(async () => {
      await useAgentStore.getState().setChatModel(null, null);
      await flushAgentChats();
    });
    expect(saves.length).toBeGreaterThanOrEqual(1);
    expect(saves[0]!.owner).toBe(DESKTOP);
    expect(saves[0]!.epoch).toBe(3);
    expect(saves[0]!.markdown).not.toContain("writer-chat-session-id");
    const saved = useAgentStore.getState().chats[RID]!;
    expect(saved.ownershipRefused).toBe(false);
    expect(saved.saveError).toBeNull();
  });

  it("move to server hands the chat to the configured host and switches to following", async () => {
    let resolveMove: (v: { markdown: string; epoch: number }) => void = () => {};
    const made = makeTarget({
      moveToServer: vi.fn(
        () =>
          new Promise<{ markdown: string; epoch: number }>((resolve) => {
            resolveMove = resolve;
          }),
      ),
    });
    register({
      remoteChat: () => made.target,
      moveTarget: () => made.target,
    });
    seedChat({ ownershipRefused: false, state: "idle" });
    await act(async () => {
      void moveRemoteChatToServer(RID);
      void moveRemoteChatToServer(RID);
      await Promise.resolve();
    });
    expect(made.target.moveToServer).toHaveBeenCalledTimes(1);
    expect(useAgentStore.getState().chats[RID]!.remotePending).toBe("moving-to-server");
    await act(async () => {
      resolveMove({ markdown: NOTE, epoch: 1 });
      await Promise.resolve();
      await Promise.resolve();
    });
    const chat = useAgentStore.getState().chats[RID]!;
    expect(chat.remotePending).toBeUndefined();
    expect(chat.ownershipRefused).toBe(true);
    expect(chat.remoteInfo).toMatchObject({ ownerDeviceId: OWNER, state: "remote-online" });
    expect(made.target.follow).toHaveBeenCalled();
    // the move attach subscribes from now: ring events never replay onto the handoff note
    const turnsBefore = chat.turns.length;
    act(() =>
      made.emitSnapshot({
        afterSeq: 1,
        events: [{ chatId: RID, seq: 1, event: delta("stale replay") }],
      }),
    );
    const after = useAgentStore.getState().chats[RID]!;
    expect(after.turns.length).toBe(turnsBefore);
    expect(JSON.stringify(after.turns)).not.toContain("stale replay");
  });

  it("moves a chat from the history list while its tab is not open", async () => {
    let resolveMove: (v: { markdown: string; epoch: number }) => void = () => {};
    const moveToServer = vi.fn(
      () =>
        new Promise<{ markdown: string; epoch: number }>((resolve) => {
          resolveMove = resolve;
        }),
    );
    const made = makeTarget({ moveToServer });
    register({ remoteChat: () => made.target, moveTarget: () => made.target });
    // no tab open: useAgentStore.chats is empty
    expect(useAgentStore.getState().chats[RID]).toBeUndefined();
    const pending = moveRemoteChatToServer(RID);
    expect(moveStateOf(RID)).toEqual({ pending: true, error: null });
    await act(async () => {
      await Promise.resolve();
    });
    expect(moveToServer).toHaveBeenCalledWith(RID);
    await act(async () => {
      resolveMove({ markdown: NOTE, epoch: 1 });
      await pending;
    });
    expect(moveStateOf(RID)).toEqual({ pending: false, error: null });
    expect(made.target.follow).not.toHaveBeenCalled();
    // a failed move surfaces its error per chat
    moveToServer.mockRejectedValueOnce(new Error("host refused"));
    const failed = await moveRemoteChatToServer(RID);
    expect(failed).toEqual({ ok: false, error: "host refused" });
    expect(moveStateOf(RID)).toEqual({ pending: false, error: "host refused" });
  });

  it("actions route to a reachable owner and are disabled with a one-line reason when offline", async () => {
    const summary: Pick<ChatSummary, "chatId" | "owner"> = { chatId: RID, owner: OWNER };
    // no contributor: local path
    expect((await routeRemoteChatAction(summary, "rename", "x")).handled).toBe(false);
    const made = makeTarget();
    register({ remoteChat: () => made.target });
    const online = await routeRemoteChatAction(summary, "rename", "Renamed");
    expect(online).toEqual({ handled: true, summary: { chatId: RID, title: "Renamed" } });
    expect(made.target.action).toHaveBeenCalledWith(RID, "rename", "Renamed");
    await host.unregister("fixture-remote");
    const offline = makeTarget({ state: "remote-offline" });
    register({ remoteChat: () => offline.target });
    const refused = await routeRemoteChatAction(summary, "archive");
    expect(refused).toEqual({
      handled: true,
      reason: "Owner is offline — actions are unavailable.",
    });
    expect(offline.target.action).not.toHaveBeenCalled();
  });

  it("stop follow calls the target disposer", async () => {
    const made = makeTarget();
    register({ remoteChat: () => made.target });
    seedChat();
    await attachRemoteChat(RID, OWNER);
    // re-attaching stops the previous subscription
    startFollow(RID, made.target, 3);
    await act(async () => {
      await Promise.resolve();
    });
    expect(made.stops[0]).toHaveBeenCalled();
  });
});
