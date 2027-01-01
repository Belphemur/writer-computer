// @vitest-environment jsdom
// Desktop live follow and handoff (`SPECs/server-mode-spec.md` §3.4, §3.6): the contribution
// point resolves a remote owner, follow snapshots/events fold into the transcript reducer
// read-only on top of the host's note, Take over/Move to server use one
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
import { createChat, isComposerDisabled, reduceEvent } from "@features/agent/web/lib/reduce";
import type { AgentEvent, ChatSummary } from "@features/agent/web/lib/events";
import {
  notifyChatMovedToServer,
  notifyChatReturned,
  notifyRemoteHostDisconnected,
  notifyRemoteHostsChanged,
} from "@/lib/features/remote-chats";
import {
  configureChatPersistenceForTests,
  flushAgentChats,
  useAgentStore,
} from "@features/agent/web/stores/agent-store";
import { newNoteState, noteStateFromDoc } from "@features/agent/web/lib/chat-persist";
import { parseChatNote } from "@features/agent/web/lib/chat-note";
import type { ChatHistoryClient } from "@features/agent/web/lib/chat-history-client";
import { CHAT_OWNERSHIP_REFUSED } from "@features/agent/web/stores/agent-store";
import {
  attachRemoteChat,
  cancelPendingRemote,
  moveRemoteChatToServer,
  resetRemoteChatsForTests,
  resolveRemoteTarget,
  routeRemoteChatAction,
  startFollow,
  stopFollow,
  takeOverRemoteChat,
} from "@features/agent/web/stores/remote-chat";
import { chatFromNote } from "@features/agent/web/lib/chat-from-note";
import { RemoteChatBar } from "@features/agent/web/components/remote-chat-bar";
import { SkillsChip } from "@features/agent/web/components/skills-chip";
import { QuestionCard } from "@features/agent/web/components/question-card";
import { placeholder } from "@features/agent/web/components/composer";
import type { Chat } from "@features/agent/web/lib/transcript";
import { useFeatureHealth } from "@/stores/feature-health-store";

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

const finishedEvent = {
  type: "turn-finished",
  reason: "completed",
  durationMs: 10,
  numTurns: 1,
  isError: false,
  result: null,
  sessionId: "s1",
  errors: [],
  turnId: null,
} as unknown as AgentEvent;

/** The note with the agent's reply to its message. */
const answered = (reply: string) =>
  NOTE.replace(
    "hello there\n",
    `hello there\n\n## assistant · 2026-11-17 09:13\n<!-- writer:msg {"id":"m-asst-1","at":2000,"reason":"completed"} -->\n\n${reply}\n`,
  );
const settle = () => act(async () => void (await new Promise((r) => setTimeout(r, 30))));
const current = () => useAgentStore.getState().chats[RID]!;
const shown = () => JSON.stringify(current().turns);

const snapshot = (
  over: Partial<RemoteFollowSnapshot<AgentEvent>> = {},
): RemoteFollowSnapshot<AgentEvent> => ({
  chatId: RID,
  ownerDeviceId: OWNER,
  ownerEpoch: 2,
  state: "running",
  afterSeq: 0,
  stream: "run-1",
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
    viewCard: vi.fn(async () => null),
    answerCard: vi.fn(async () => ({ state: "taken" as const })),
    enterSecret: vi.fn(async () => {}),
    send: vi.fn(async () => ({ state: "taken" as const })),
    cancelSend: vi.fn(async () => true),
    fileStamps: vi.fn(async () => []),
    picture: vi.fn(async () => "data:image/png;base64,AA=="),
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

describe("the MCP servers of a followed chat", () => {
  const mcpServers = [
    { name: "notes", status: "connected" as const },
    { name: "web", status: "needs-auth" as const },
  ];
  const chip = async (over: Partial<AgentRemoteChat<AgentEvent>>, remoteFollowing = true) => {
    const { session } = reduceEvent(createChat(RID), {
      type: "session-started",
      sessionId: "s",
      model: null,
      cwd: "/v",
      permissionMode: null,
      tools: [],
      slashCommands: [],
      skills: [],
      mcpServers,
      cliVersion: null,
    });
    const chat = seedChat({ session, remoteFollowing });
    if (remoteFollowing) startFollow(RID, makeTarget(over).target);
    await act(async () => root.render(<SkillsChip chat={chat} />));
    act(() => document.querySelector<HTMLElement>("[data-agent-skills-chip]")!.click());
    return [...document.querySelectorAll<HTMLElement>("[data-agent-mcp-sign-in]")];
  };

  it("offers the sign-in where the server that runs it can show one", async () => {
    const signInToMcp = vi.fn();
    const buttons = await chip({ signInToMcp });
    expect(buttons.map((b) => b.getAttribute("aria-label"))).toEqual(["Sign in to web"]);
    act(() => buttons[0]!.click());
    expect(signInToMcp).toHaveBeenCalledTimes(1);
    expect(document.querySelector("[data-agent-skills-popover]")).toBeNull();
  });

  it("offers none for a server that cannot, or a chat of this computer", async () => {
    expect(await chip({})).toEqual([]);
    act(() => root.render(null));
    stopFollow(RID);
    expect(await chip({}, false)).toEqual([]);
  });
});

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
    expect(await resolveRemoteTarget(RID, OWNER)).toMatchObject({ ownerDeviceId: OWNER });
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
    await settle();
    act(() => made.emitEvent(1, sessionStarted));
    act(() => made.emitEvent(2, delta("hello from the host")));
    const chat = useAgentStore.getState().chats[RID]!;
    expect(chat.remoteInfo).toMatchObject({ ownerDeviceId: OWNER, state: "remote-online" });
    expect(chat.remoteFollowing).toBe(true);
    expect(chat.ownershipRefused).toBe(true);
    expect(chat.saveError ?? null).toBeNull();
    expect(JSON.stringify(chat.turns)).toContain("hello from the host");
    expect(useAgentStore.getState().notes[RID]).toBeUndefined();
    // this server does not say what it takes: it is older than a message from here
    expect(placeholder(chat, false)).toBe("Update the server to reply from here.");
    expect(placeholder({ ...chat, remoteFollowing: false }, false)).toBe(
      "Follow only — Take over to reply",
    );
    expect(placeholder({ ...chat, remoteTakes: {} }, false)).toBe(
      "Message this chat, @ to add context",
    );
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
    const made = makeTarget({ read: vi.fn(async () => ({ markdown: note, summary: {} })) });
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
    await settle();
    const after = useAgentStore.getState().chats[RID]!;
    expect(after.turns.length).toBe(1);
    expect(after.turns.map((t) => t.id)).toEqual(turnIds);
    expect(after.turns.flatMap((t) => t.blocks.map((b) => b.id))).toEqual(blockIds);
    const texts = after.turns.flatMap((t) => t.blocks.filter((b) => b.kind === "text"));
    expect(texts).toHaveLength(1);
    if (texts[0]?.kind === "text") expect(texts[0].text).toBe("The final answer.");
  });

  it("a gap asks the host for what was missed, and reads the note only when it cannot replay", async () => {
    const made = makeTarget();
    register({ remoteChat: () => made.target });
    seedChat();
    await attachRemoteChat(RID, OWNER);
    act(() => made.emitSnapshot({ afterSeq: 1 }));
    await settle();
    expect(made.target.read).toHaveBeenCalledTimes(1);
    act(() => made.emitEvent(2, delta("one ")));
    // seq 4 skips 3: the follow starts again after the last event seen
    act(() => made.emitEvent(4, delta("three")));
    expect(made.target.follow).toHaveBeenLastCalledWith(
      { chatId: RID, afterSeq: 2, stream: "run-1" },
      expect.anything(),
    );
    act(() =>
      made.emitSnapshot({
        afterSeq: 4,
        events: [
          { chatId: RID, seq: 3, event: delta("two ") },
          { chatId: RID, seq: 4, event: delta("three") },
        ],
      }),
    );
    await settle();
    expect(shown()).toContain("one two three");
    expect(made.target.read).toHaveBeenCalledTimes(1);
    // the host cannot replay: its note is shown
    act(() => made.emitEvent(9, delta("far")));
    act(() => made.emitSnapshot({ resync: true, afterSeq: 9 }));
    await settle();
    expect(made.target.read).toHaveBeenCalledTimes(2);
    expect(shown()).not.toContain("one two three");
  });

  it("a failed note read of a follow that was stopped shows no error", async () => {
    let fail: (e: unknown) => void = () => {};
    const read = vi.fn(() => new Promise<never>((_, reject) => (fail = reject)));
    const made = makeTarget({ read });
    register({ remoteChat: () => made.target });
    seedChat();
    await attachRemoteChat(RID, OWNER);
    act(() => made.emitSnapshot({ resync: true, afterSeq: 5 }));
    expect(read).toHaveBeenCalledTimes(1);
    stopFollow(RID);
    await act(async () => {
      fail(new Error("the server went away"));
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(useAgentStore.getState().chats[RID]!.remoteError ?? null).toBeNull();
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

  it("a subscription the host dropped starts again from its note", async () => {
    const made = makeTarget();
    register({ remoteChat: () => made.target });
    seedChat();
    await attachRemoteChat(RID, OWNER);
    act(() => made.emitSnapshot({ afterSeq: 1 }));
    await settle();
    // the notice of a refused resubscribe carries no useful sequence
    act(() => made.emitResync({ resync: true, afterSeq: 0 }));
    expect(made.stops[0]).toHaveBeenCalled();
    expect(made.target.follow).toHaveBeenCalledTimes(2);
    expect(made.target.follow).toHaveBeenLastCalledWith({ chatId: RID }, expect.anything());
    act(() => made.emitSnapshot({ afterSeq: 7 }));
    await settle();
    expect(made.target.read).toHaveBeenCalledTimes(2);
    act(() => made.emitEvent(8, delta("after the notice")));
    expect(shown()).toContain("after the notice");
  });

  it("opening a host-owned chat shows the host's note", async () => {
    const newer = NOTE.replace("hello there", "newer turn from the host");
    const made = makeTarget({ read: vi.fn(async () => ({ markdown: newer, summary: {} })) });
    register({ remoteChat: () => made.target });
    seedChat();
    await attachRemoteChat(RID, OWNER);
    act(() => made.emitSnapshot({ afterSeq: 9 }));
    await settle();
    expect(shown()).toContain("newer turn from the host");
  });

  it("opening mid-turn keeps what the turn already did", async () => {
    let finished = false;
    const made = makeTarget({
      read: vi.fn(async () => ({
        markdown: finished ? answered("Step one is done.\n\nStep two.") : NOTE,
        summary: {},
      })),
    });
    register({ remoteChat: () => made.target });
    seedChat();
    await attachRemoteChat(RID, OWNER);
    act(() =>
      made.emitSnapshot({
        afterSeq: 1,
        events: [{ chatId: RID, seq: 1, event: delta("Step one is done.") }],
      }),
    );
    await settle();
    // the message being answered is shown as answered now, and the reply lands under it
    expect(current().turns).toHaveLength(1);
    expect(current().turns[0]!.status).toBe("running");
    act(() => made.emitEvent(2, delta("Step two.")));
    expect(current().turns).toHaveLength(1);
    expect(shown()).toContain("Step two.");
    finished = true;
    act(() => made.emitEvent(3, finishedEvent));
    await settle();
    expect(shown()).toContain("Step two.");
    expect(shown()).toContain("Step one is done.");
    expect(made.target.read).toHaveBeenCalledTimes(2);
  });

  it("events that come before the host's answer to the subscription are not lost", async () => {
    const made = makeTarget();
    register({ remoteChat: () => made.target });
    seedChat();
    await attachRemoteChat(RID, OWNER);
    act(() => made.emitEvent(5, delta("early")));
    act(() => made.emitSnapshot({ afterSeq: 4 }));
    await settle();
    expect(shown()).toContain("early");
  });

  it("a turn that finished while the note was read shows once", async () => {
    let release: (markdown: string) => void = () => {};
    const full = answered("The answer.");
    const read = vi
      .fn<() => Promise<{ markdown: string; summary: Record<string, never> }>>()
      .mockImplementationOnce(
        () =>
          new Promise((r) => {
            release = (markdown) => r({ markdown, summary: {} });
          }),
      )
      .mockResolvedValue({ markdown: full, summary: {} });
    const made = makeTarget({ read });
    register({ remoteChat: () => made.target });
    seedChat();
    await attachRemoteChat(RID, OWNER);
    act(() => made.emitSnapshot({ afterSeq: 1 }));
    act(() => made.emitEvent(2, delta("The answer.")));
    act(() => made.emitEvent(3, finishedEvent));
    // the note that was read already holds the turn those events tell
    await act(async () => release(full));
    await settle();
    expect(shown().split("The answer.")).toHaveLength(2);
    expect(current().turns).toHaveLength(1);
  });

  it("the message the user sent on the host is visible to the follower", async () => {
    let sent = false;
    const second = answered("First reply.").concat(
      `\n## user · 2026-11-17 09:20\n<!-- writer:msg {"id":"u2","at":3000} -->\n\nfrom the phone\n`,
    );
    const made = makeTarget({
      read: vi.fn(async () => ({
        markdown: sent ? second : answered("First reply."),
        summary: {},
      })),
    });
    register({ remoteChat: () => made.target });
    seedChat();
    await attachRemoteChat(RID, OWNER);
    act(() => made.emitSnapshot({ afterSeq: 0, state: "idle" }));
    await settle();
    sent = true;
    act(() => made.emitEvent(1, delta("Second ")));
    act(() => made.emitEvent(2, delta("reply")));
    await settle();
    act(() => made.emitEvent(3, finishedEvent));
    await settle();
    const { turns } = current();
    expect(turns.map((t) => t.user?.text)).toEqual(["hello there", "from the phone"]);
    expect(JSON.stringify(turns[1])).toContain("Second reply");
    expect(turns[1]!.status).toBe("completed");
  });

  it("a message the agent took mid-turn is read from the note", async () => {
    const made = makeTarget();
    register({ remoteChat: () => made.target });
    seedChat();
    await attachRemoteChat(RID, OWNER);
    act(() => made.emitSnapshot({ afterSeq: 0 }));
    await settle();
    act(() =>
      made.emitEvent(1, {
        type: "message-received",
        messageId: "u2",
      } as unknown as AgentEvent),
    );
    act(() => made.emitEvent(2, delta("Reply to the new question")));
    act(() => made.emitEvent(3, finishedEvent));
    await settle();
    expect(current().turns).toHaveLength(1);
    expect(current().turns[0]!.user).toBeTruthy();
  });

  it("one read at a time, however many events come", async () => {
    const made = makeTarget({ read: vi.fn(() => new Promise<never>(() => {})) });
    register({ remoteChat: () => made.target });
    seedChat();
    await attachRemoteChat(RID, OWNER);
    act(() => made.emitSnapshot({ afterSeq: 3 }));
    for (const seq of [4, 5, 6]) act(() => made.emitEvent(seq, delta("x")));
    await settle();
    expect(made.target.read).toHaveBeenCalledTimes(1);
  });

  it("a repeated event is ignored", async () => {
    const made = makeTarget();
    register({ remoteChat: () => made.target });
    seedChat();
    await attachRemoteChat(RID, OWNER);
    act(() => made.emitSnapshot({ afterSeq: 3 }));
    await settle();
    const before = shown();
    act(() => made.emitEvent(3, delta("x")));
    await settle();
    expect(made.target.read).toHaveBeenCalledTimes(1);
    expect(made.target.follow).toHaveBeenCalledTimes(1);
    expect(shown()).toBe(before);
  });

  it("a superseded read that fails sets no error", async () => {
    let reject: (e: Error) => void = () => {};
    const made = makeTarget({
      read: vi.fn(
        () =>
          new Promise<never>((_r, j) => {
            reject = j;
          }),
      ),
    });
    register({ remoteChat: () => made.target });
    seedChat();
    await attachRemoteChat(RID, OWNER);
    act(() => made.emitSnapshot({ afterSeq: 3 }));
    act(() => startFollow(RID, made.target, { afterSeq: 5 }));
    await act(async () => reject(new Error("old read failed")));
    await settle();
    expect(current().remoteError ?? null).toBeNull();
  });

  it("a failed note read stops the live dot, and the next finished turn tries again", async () => {
    const read = vi
      .fn<() => Promise<{ markdown: string; summary: Record<string, never> }>>()
      .mockRejectedValueOnce(new Error("gone"))
      .mockResolvedValue({ markdown: answered("Back again."), summary: {} });
    const made = makeTarget({ read });
    register({ remoteChat: () => made.target });
    seedChat();
    await attachRemoteChat(RID, OWNER);
    act(() => made.emitSnapshot({ afterSeq: 1 }));
    await settle();
    expect(current().remoteFollowing).toBe(false);
    expect(current().remoteError).toBe("gone");
    act(() => made.emitEvent(2, finishedEvent));
    await settle();
    expect(current().remoteFollowing).toBe(true);
    expect(current().remoteError ?? null).toBeNull();
    expect(shown()).toContain("Back again.");
  });

  it("a lost connection shows the chat offline and keeps its follow; a new one restores it", async () => {
    const made = makeTarget();
    register({ remoteChat: () => made.target });
    seedChat();
    await attachRemoteChat(RID, OWNER);
    act(() => made.emitSnapshot({ afterSeq: 1 }));
    await settle();
    const bar = () => act(() => root.render(<RemoteChatBar chat={current()} />));
    act(() => notifyRemoteHostDisconnected("another-device"));
    expect(current().remoteFollowing).toBe(true);
    act(() => notifyRemoteHostDisconnected(OWNER));
    expect(current().remoteInfo?.state).toBe("remote-offline");
    bar();
    expect(container.querySelector("[data-agent-live-dot]")).toBeNull();
    expect(container.querySelector("[data-test=ownership-take-over]")).toBeNull();
    expect(made.stops[0]).not.toHaveBeenCalled();
    // still away: nothing changes
    made.target.state = "remote-offline";
    act(() => notifyRemoteHostsChanged());
    await settle();
    expect(current().remoteInfo?.state).toBe("remote-offline");
    made.target.state = "remote-online";
    act(() => notifyRemoteHostsChanged());
    await settle();
    bar();
    expect(container.querySelector("[data-agent-live-dot]")).not.toBeNull();
    expect(made.target.follow).toHaveBeenCalledTimes(1);
    act(() =>
      made.emitResync({ afterSeq: 2, events: [{ chatId: RID, seq: 2, event: delta("back") }] }),
    );
    expect(shown()).toContain("back");
  });

  it("a server that was forgotten is not live any more, and is followed again when it is back", async () => {
    const made = makeTarget();
    let known = true;
    register({ remoteChat: () => (known ? made.target : null) });
    seedChat();
    await attachRemoteChat(RID, OWNER);
    act(() => made.emitSnapshot({ afterSeq: 1 }));
    await settle();
    // another change of the list leaves a live follow alone
    act(() => notifyRemoteHostsChanged());
    await settle();
    expect(current().remoteFollowing).toBe(true);
    expect(made.target.follow).toHaveBeenCalledTimes(1);
    known = false;
    act(() => notifyRemoteHostsChanged());
    await settle();
    act(() => root.render(<RemoteChatBar chat={current()} />));
    expect(container.querySelector("[data-agent-live-dot]")).toBeNull();
    expect(container.querySelector("[data-test=ownership-take-over]")).toBeNull();
    expect(container.textContent).toContain("Owned by Studio Linux");
    expect(made.stops[0]).toHaveBeenCalledTimes(1);
    known = true;
    act(() => notifyRemoteHostsChanged());
    await settle();
    expect(made.target.follow).toHaveBeenCalledTimes(2);
  });

  it("a live follow ends when the Server feature goes off, and a new one starts when it is back", async () => {
    const made = makeTarget();
    register({ remoteChat: () => made.target });
    seedChat();
    await attachRemoteChat(RID, OWNER);
    act(() => made.emitSnapshot({ afterSeq: 1 }));
    await settle();
    expect(current().remoteFollowing).toBe(true);
    await act(() => host.unregister("fixture-remote"));
    await settle();
    expect(current()).toMatchObject({
      remoteInfo: { state: "remote-offline" },
      remoteFollowing: false,
    });
    act(() => root.render(<RemoteChatBar chat={current()} />));
    expect(container.querySelector("[data-agent-live-dot]")).toBeNull();
    expect(made.stops[0]).toHaveBeenCalledTimes(1);
    act(() => register({ remoteChat: () => made.target }));
    await settle();
    expect(made.target.follow).toHaveBeenCalledTimes(2);
    // live only once the host has answered the new subscription
    expect(current().remoteFollowing).toBe(false);
    act(() => made.emitSnapshot({ afterSeq: 4 }));
    await settle();
    expect(current().remoteFollowing).toBe(true);
    act(() => made.emitEvent(5, delta("after the switch")));
    expect(shown()).toContain("after the switch");
  });

  it("a follow whose client was replaced is live again only once the host answers the new one", async () => {
    const made = makeTarget();
    register({ remoteChat: () => made.target });
    seedChat();
    await attachRemoteChat(RID, OWNER);
    act(() => made.emitSnapshot({ afterSeq: 4 }));
    await settle();
    // the server was paired again, or its address changed: the client ended with its follows
    act(() => made.emitResync({ resync: true, afterSeq: 4 }));
    expect(made.target.follow).toHaveBeenCalledTimes(2);
    act(() => notifyRemoteHostDisconnected(OWNER));
    act(() => notifyRemoteHostsChanged());
    await settle();
    expect(current().remoteInfo?.state).toBe("remote-online");
    expect(current().remoteFollowing).toBe(false);
    act(() => made.emitSnapshot({ afterSeq: 4 }));
    await settle();
    expect(current().remoteFollowing).toBe(true);
    act(() => made.emitEvent(5, delta("on the new client")));
    expect(shown()).toContain("on the new client");
  });

  it("a forgotten server leaves no error of the follow that ended with it", async () => {
    const made = makeTarget();
    let known = true;
    register({ remoteChat: () => (known ? made.target : null) });
    seedChat();
    await attachRemoteChat(RID, OWNER);
    act(() => made.emitSnapshot({ afterSeq: 1 }));
    await settle();
    known = false;
    vi.mocked(made.target.follow).mockRejectedValueOnce(new Error("not found"));
    act(() => made.emitResync({ resync: true }));
    await settle();
    expect(current().remoteError).toBe("not found");
    act(() => notifyRemoteHostsChanged());
    await settle();
    expect(current()).toMatchObject({
      remoteInfo: { state: "remote-offline" },
      remoteFollowing: false,
      remoteError: null,
    });
  });

  it("the open chats of one server ask for it once when the servers change", async () => {
    const made = makeTarget({ state: "remote-offline" });
    const remoteChat = vi.fn(() => made.target);
    register({ remoteChat });
    const chat = seedChat();
    useAgentStore.setState({ chats: { [RID]: chat, other: { ...chat, chatId: "other" } } });
    await attachRemoteChat(RID, OWNER);
    await attachRemoteChat("other", OWNER);
    remoteChat.mockClear();
    act(() => notifyRemoteHostsChanged());
    await settle();
    expect(remoteChat).toHaveBeenCalledTimes(1);
  });

  describe("a slow answer about the host", () => {
    const online = makeTarget().target;
    const offline = makeTarget({ state: "remote-offline" }).target;
    type Target = typeof online | null;

    /** Every question about the host waits for its own answer. */
    const holdAnswers = () => {
      const answers: ((target: Target) => void)[] = [];
      register({ remoteChat: () => new Promise((r) => answers.push(r as never)) });
      return async (n: number, target: Target) => {
        await vi.waitFor(() => expect(answers.length).toBeGreaterThan(n));
        answers[n]!(target);
        await settle();
      };
    };

    it("does not win over a newer one", async () => {
      const made = makeTarget();
      const answer = holdAnswers();
      seedChat({ remoteInfo: { ownerDeviceId: OWNER, state: "remote-offline" } });
      const attached = attachRemoteChat(RID, OWNER);
      await answer(0, offline);
      await attached;
      act(() => notifyRemoteHostsChanged());
      act(() => notifyRemoteHostsChanged());
      await answer(2, made.target);
      act(() => made.emitSnapshot({ afterSeq: 1 }));
      await answer(1, offline);
      expect(current()).toMatchObject({
        remoteInfo: { state: "remote-online" },
        remoteFollowing: true,
      });
      expect(made.target.follow).toHaveBeenCalledTimes(1);
      // the same for a chat that is live: forgotten, then added again
      act(() => notifyRemoteHostsChanged());
      act(() => notifyRemoteHostsChanged());
      await answer(4, made.target);
      await answer(3, null);
      expect(current()).toMatchObject({
        remoteInfo: { state: "remote-online" },
        remoteFollowing: true,
      });
    });

    it("to the first question does not hide that the host came up meanwhile", async () => {
      const made = makeTarget();
      const answer = holdAnswers();
      seedChat();
      const attached = attachRemoteChat(RID, OWNER);
      act(() => notifyRemoteHostsChanged());
      await answer(0, offline);
      await attached;
      await answer(1, made.target);
      expect(current().remoteInfo?.state).toBe("remote-online");
      expect(made.target.follow).toHaveBeenCalledTimes(1);
    });
  });

  it("a chat whose note could not be read shows offline once its server is forgotten", async () => {
    const made = makeTarget({ read: vi.fn(async () => Promise.reject(new Error("gone"))) });
    let known = true;
    register({ remoteChat: () => (known ? made.target : null) });
    seedChat();
    await attachRemoteChat(RID, OWNER);
    act(() => made.emitSnapshot({ afterSeq: 1 }));
    await settle();
    known = false;
    act(() => notifyRemoteHostsChanged());
    await settle();
    expect(current().remoteInfo?.state).toBe("remote-offline");
    act(() => root.render(<RemoteChatBar chat={current()} />));
    expect(container.querySelector("[data-test=ownership-take-over]")).toBeNull();
    expect(made.stops[0]).toHaveBeenCalledTimes(1);
  });

  it("closing the tab during the host check starts no follow", async () => {
    let release: () => void = () => {};
    const made = makeTarget();
    register({
      remoteChat: () =>
        new Promise((r) => {
          release = () => r(made.target as never);
        }),
    });
    seedChat();
    const pending = attachRemoteChat(RID, OWNER);
    useAgentStore.setState({ chats: {}, order: [], activeChatId: null });
    release();
    await pending;
    await settle();
    expect(made.target.follow).not.toHaveBeenCalled();
  });

  it("closing the tab while the follow connects ends the late subscription", async () => {
    let release: () => void = () => {};
    const stop = vi.fn();
    const made = makeTarget({
      follow: vi.fn(
        () =>
          new Promise<() => void>((r) => {
            release = () => r(stop);
          }),
      ),
    });
    register({ remoteChat: () => made.target });
    seedChat();
    await attachRemoteChat(RID, OWNER);
    useAgentStore.setState({ chats: {}, order: [], activeChatId: null });
    release();
    await settle();
    expect(stop).toHaveBeenCalledTimes(1);
  });

  it("an owner that cannot be looked up now changes nothing and is not acted on here", async () => {
    const made = makeTarget();
    let unreadable = false;
    register({
      remoteChat: () =>
        unreadable ? { unavailable: "The servers could not be read." } : made.target,
    });
    seedChat();
    await act(async () => void (await attachRemoteChat(RID, OWNER)));
    act(() => made.emitSnapshot());
    await settle();
    expect(current().remoteFollowing).toBe(true);
    unreadable = true;
    const before = current();
    const failures = () => useFeatureHealth.getState().failures["fixture-remote"]?.count;
    const failed = failures();
    notifyRemoteHostsChanged();
    await settle();
    expect(current()).toBe(before);
    expect(made.stops[0]).not.toHaveBeenCalled();
    // not this device's chat, so the caller must not go on as for a local one
    expect(await routeRemoteChatAction({ chatId: RID, owner: OWNER }, "delete")).toEqual({
      handled: true,
      reason: "The servers could not be read.",
    });
    expect(failures()).toBe(failed);
  });

  it("a chat whose owner could not be looked up when it opened is followed once it can", async () => {
    const made = makeTarget();
    let unreadable = true;
    register({
      remoteChat: () =>
        unreadable ? { unavailable: "The servers could not be read." } : made.target,
    });
    seedChat();
    const note = newNoteState(RID, null, 0);
    useAgentStore.setState({
      notes: { [RID]: { ...note, meta: { ...note.meta, owner: OWNER, ownerEpoch: 1 } } },
    });
    await attachRemoteChat(RID, OWNER);
    expect(current().remoteInfo).toBeUndefined();
    unreadable = false;
    act(() => notifyRemoteHostsChanged());
    await settle();
    expect(current().remoteInfo?.state).toBe("remote-online");
    expect(made.target.follow).toHaveBeenCalledTimes(1);
  });

  it("a failing contributor is recorded and the next one is asked", async () => {
    const made = makeTarget();
    register({
      remoteChat: () => {
        throw new Error("boom");
      },
    });
    host.register(
      defineFeature({
        id: "fixture-works",
        contributes: {
          agentRemoteChats: [
            { id: "fixture-works.remote", remoteChat: () => made.target as never },
          ],
        },
      }),
    );
    seedChat();
    const before = JSON.stringify(useFeatureHealth.getState());
    expect(await resolveRemoteTarget(RID, OWNER)).toMatchObject({ ownerDeviceId: OWNER });
    expect(JSON.stringify(useFeatureHealth.getState())).not.toBe(before);
  });

  it("a moved pane attaches to the device its note names, and saves again when it is taken back", async () => {
    const DESKTOP = "desktop-device-id";
    const mine = NOTE.replace(`writer-chat-owner: ${OWNER}`, `writer-chat-owner: ${DESKTOP}`);
    const made = makeTarget({ takeOver: vi.fn(async () => ({ markdown: mine, epoch: 3 })) });
    register({ remoteChat: ({ ownerDeviceId }) => (ownerDeviceId === OWNER ? made.target : null) });
    seedChat({ ownershipRefused: false, state: "idle" });
    const save = vi.fn(async () => ({ chatId: RID, path: "chats/remote.md" }));
    configureChatPersistenceForTests({
      history: {
        save,
        peek: vi.fn(async () => ({ summary: {}, markdown: NOTE, readOnly: true })),
      } as unknown as ChatHistoryClient,
      delayMs: 1,
      reload: async () => false,
    });
    useAgentStore.setState({ notes: { [RID]: noteStateFromDoc(parseChatNote(mine)) } });
    act(() => notifyChatMovedToServer(RID));
    expect(current().saveError ?? null).toBeNull();
    await vi.waitFor(() => expect(made.target.follow).toHaveBeenCalledTimes(1));
    act(() => root.render(<RemoteChatBar chat={current()} />));
    expect(container.querySelector("[data-test=ownership-take-over]")).not.toBeNull();
    expect(current().localNotice).toBe("Moved to server.");
    expect(useAgentStore.getState().notes[RID]!.meta.owner).toBe(OWNER);
    await act(async () => void (await takeOverRemoteChat(RID)));
    expect(current().ownershipRefused).toBe(false);
    await act(async () => {
      await useAgentStore.getState().setChatModel(null, null);
      await flushAgentChats();
    });
    expect(save).toHaveBeenCalled();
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
    await settle();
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
    expect(chat.saveError ?? null).toBeNull();
    expect(chat.remoteInfo).toMatchObject({ ownerDeviceId: OWNER, state: "remote-online" });
    expect(made.target.follow).toHaveBeenCalled();
    expect(made.target.read).not.toHaveBeenCalled();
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

  it("a chat moved to a server that went away shows it offline, and is followed when it is back", async () => {
    const made = makeTarget({ state: "remote-offline" });
    register({ remoteChat: () => made.target, moveTarget: () => made.target });
    seedChat({ ownershipRefused: false, state: "idle" });
    await act(async () => void (await moveRemoteChatToServer(RID)));
    expect(made.target.follow).not.toHaveBeenCalled();
    act(() => root.render(<RemoteChatBar chat={current()} />));
    expect(current().remoteInfo?.state).toBe("remote-offline");
    expect(container.querySelector("[data-agent-live-dot]")).toBeNull();
    expect(container.querySelector("[data-test=ownership-take-over]")).toBeNull();
    made.target.state = "remote-online";
    act(() => notifyRemoteHostsChanged());
    await settle();
    expect(made.target.follow).toHaveBeenCalledTimes(1);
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
    expect(useAgentStore.getState().movingToServer).toEqual({ [RID]: true });
    await act(async () => {
      await Promise.resolve();
    });
    expect(moveToServer).toHaveBeenCalledWith(RID);
    await act(async () => {
      resolveMove({ markdown: NOTE, epoch: 1 });
      await pending;
    });
    expect(useAgentStore.getState().movingToServer).toEqual({});
    expect(made.target.follow).not.toHaveBeenCalled();
    // a failed move surfaces its error per chat
    moveToServer.mockRejectedValueOnce(new Error("host refused"));
    const failed = await moveRemoteChatToServer(RID);
    expect(failed).toEqual({ ok: false, error: "host refused" });
    expect(useAgentStore.getState().movingToServer).toEqual({});
  });

  it("a declined move says why once in the pane, whichever of its two answers lands first", async () => {
    const note = NOTE.replace(OWNER, "this-device").replace("owner-epoch: 2", "owner-epoch: 3");
    const load = vi.fn(async () => ({ markdown: note, summary: {}, readOnly: false }));
    configureChatPersistenceForTests({ history: { load } as unknown as ChatHistoryClient });
    const why = "The server did not take the chat. It stays on this computer.";
    let eventFirst = true;
    const moveToServer = vi.fn(async () => {
      if (eventFirst) notifyChatReturned(RID, why);
      throw new Error(why);
    });
    const made = makeTarget({ moveToServer });
    register({ remoteChat: () => made.target, moveTarget: () => made.target });
    for (eventFirst of [true, false]) {
      seedChat({ ownershipRefused: false, state: "idle" });
      expect(await moveRemoteChatToServer(RID)).toEqual({ ok: false, error: why });
      if (!eventFirst) notifyChatReturned(RID, why);
      await vi.waitFor(() => expect(current().localNotice).toBe(why));
      act(() => root.render(<RemoteChatBar chat={current()} />));
      expect(container.textContent).toBe("");
    }
    configureChatPersistenceForTests({});
  });

  it("a move that cannot run says why", async () => {
    seedChat({ ownershipRefused: false, state: "idle" });
    const none = { ok: false, error: "No server is configured." };
    expect(await moveRemoteChatToServer(RID)).toEqual(none);
    register({ remoteChat: () => null, hasHost: () => true, moveTarget: () => null });
    expect(await moveRemoteChatToServer(RID)).toEqual({
      ok: false,
      error: "The server cannot take chats right now.",
    });
    await host.unregister("fixture-remote");
    register({
      remoteChat: () => null,
      hasHost: () => true,
      moveTarget: () => ({ unavailable: "Studio is offline." }),
    });
    expect(await moveRemoteChatToServer(RID)).toEqual({ ok: false, error: "Studio is offline." });
  });

  it("while a move runs the composer is disabled and the bar says so", async () => {
    const made = makeTarget({ moveToServer: vi.fn(() => new Promise<never>(() => {})) });
    register({ remoteChat: () => made.target, moveTarget: () => made.target });
    seedChat({ ownershipRefused: false, state: "idle" });
    void moveRemoteChatToServer(RID);
    await settle();
    expect(placeholder(current(), false)).toBe("Moving to server…");
    expect(isComposerDisabled(current())).toBe(true);
    act(() => root.render(<RemoteChatBar chat={current()} />));
    expect(container.textContent).toBe("Moving to server…");
  });

  it("a cancelled take over never touches the next one", async () => {
    type Taken = { markdown: string; epoch: number };
    const takes: { resolve: (v: Taken) => void; reject: (e: Error) => void }[] = [];
    const made = makeTarget({
      takeOver: vi.fn(
        () => new Promise<Taken>((resolve, reject) => takes.push({ resolve, reject })),
      ),
    });
    register({ remoteChat: () => made.target });
    seedChat();
    await attachRemoteChat(RID, OWNER);
    void takeOverRemoteChat(RID);
    await settle();
    await act(async () => void (await cancelPendingRemote(RID)));
    void takeOverRemoteChat(RID);
    await settle();
    await act(async () => takes[0]!.reject(new Error("the take over was cancelled")));
    await settle();
    expect(current().remotePending).toBe("taking-over");
    expect(current().remoteError ?? null).toBeNull();
    const mine = NOTE.replace(`writer-chat-owner: ${OWNER}`, "writer-chat-owner: desktop");
    await act(async () => takes[1]!.resolve({ markdown: mine, epoch: 3 }));
    await settle();
    expect(current().ownershipRefused).toBe(false);
    expect(current().remotePending).toBeUndefined();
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

  it("an action the owner refuses says why, and one that fails is a failure", async () => {
    const summary = { chatId: RID, owner: OWNER };
    const made = makeTarget({
      action: vi
        .fn()
        .mockRejectedValueOnce(new Error(CHAT_OWNERSHIP_REFUSED))
        .mockRejectedValueOnce(new Error("disk full")),
    });
    register({ remoteChat: () => made.target });
    expect(await routeRemoteChatAction(summary, "delete")).toEqual({
      handled: true,
      reason: CHAT_OWNERSHIP_REFUSED,
    });
    await expect(routeRemoteChatAction(summary, "delete")).rejects.toThrow("disk full");
  });

  it("stop follow calls the target disposer", async () => {
    const made = makeTarget();
    register({ remoteChat: () => made.target });
    seedChat();
    await attachRemoteChat(RID, OWNER);
    // re-attaching stops the previous subscription
    startFollow(RID, made.target, { afterSeq: 3 });
    await act(async () => {
      await Promise.resolve();
    });
    expect(made.stops[0]).toHaveBeenCalled();
  });
});
