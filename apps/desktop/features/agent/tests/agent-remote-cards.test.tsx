// @vitest-environment jsdom
// The cards of a chat a server runs, in the pane that follows it (ADR 2026-12-31 "show a server
// chat's cards in its Matrix room and on the desktop that follows it"): they open and close with the
// host's events and lists, are drawn from what the host says, and an answer shows as given only
// when the host said so.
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
  RemoteAnswer,
  RemoteCardReply,
  RemoteCardView,
  RemoteFollowHandlers,
  RemoteFollowSnapshot,
} from "@/lib/features/remote-chats";
import { canStop, createChat } from "@features/agent/web/lib/reduce";
import type { AgentEvent } from "@features/agent/web/lib/events";
import type { Chat } from "@features/agent/web/lib/transcript";
import { useAgentStore } from "@features/agent/web/stores/agent-store";
import {
  resetRemoteChatsForTests,
  startFollow,
  stopFollow,
} from "@features/agent/web/stores/remote-chat";
import { selectRemoteWaits, useRemoteCards } from "@features/agent/web/stores/remote-cards";
import { PinnedStack } from "@features/agent/web/components/pinned-stack";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const RID = "5328964b-5fe4-4e06-8843-5cf92bdc9e7c";
const NOTE = `---
writer-chat-id: ${RID}
writer-chat-title: Remote chat
writer-chat-backend: claude
writer-chat-created: 1000
writer-chat-updated: 1000
---

## user · 2026-11-17 09:12
<!-- writer:msg {"id":"m1","at":1000} -->

hello there
`;

type Of<T extends AgentEvent["type"]> = Extract<AgentEvent, { type: T }>;
const ev = (event: unknown) => event as AgentEvent;
const question = (multiSelect: boolean) => ({
  question: "Which?",
  header: "Color",
  multiSelect,
  options: [
    { label: "Red", description: "" },
    { label: "Blue", description: "" },
  ],
});

/** One card of each kind the host has: the event that opens it and the one that closes it. */
const KINDS: { kind: string; open: AgentEvent; close: AgentEvent | null }[] = [
  {
    kind: "permission",
    open: ev({
      type: "permission-request",
      requestId: "k",
      tool: "Edit",
      input: {},
      suggestions: [],
    }),
    close: ev({ type: "permission-resolved", requestId: "k", resolution: "allowed" }),
  },
  {
    kind: "question",
    open: ev({ type: "question-request", requestId: "k", questions: [question(false)] }),
    close: ev({ type: "question-resolved", requestId: "k", resolution: "answered" }),
  },
  {
    kind: "run",
    open: ev({
      type: "secret-run-request",
      requestId: "k",
      secrets: ["KEY"],
      folders: [],
      online: true,
      input: {},
      viaShell: false,
    }),
    close: ev({ type: "secret-resolved", requestId: "k", outcome: "approved" }),
  },
  {
    kind: "secret",
    open: ev({ type: "secret-request", requestId: "k", secrets: [] }),
    close: ev({ type: "secret-resolved", requestId: "k", outcome: "saved" }),
  },
  {
    // closes with no event of its own
    kind: "review",
    open: ev({ type: "card-waiting", cardId: "k", waiting: true, command: "skill_create" }),
    close: null,
  },
];

const VIEW: RemoteCardView = {
  title: "Permission: Edit",
  blocks: [
    { type: "agent-says", text: "Trust me" },
    { type: "text", text: "Without asking again: docs/**" },
    { type: "code", lang: "", text: "the whole call" },
  ],
  offers: [
    { choice: "yes", label: "allow once" },
    { choice: "always", label: "always allow in this project" },
    { choice: "no", label: "deny" },
  ],
  wants: [],
};

const answeredIn = (place: Of<"card-answered">["place"]) =>
  ev({ type: "card-answered", cardId: "k", end: { type: "allowed" }, place });
const ROOM = { type: "room" } as const;
const HERE = { type: "device", name: "Desk" } as const;
const TURN_ENDED = ev({ type: "turn-finished", reason: "completed", errors: [] });

const settle = () => act(async () => void (await new Promise((r) => setTimeout(r, 5))));
const cards = () => useRemoteCards.getState().cards[RID] ?? [];

let container: HTMLDivElement;
let root: Root;
let handlers: RemoteFollowHandlers<AgentEvent>;
let seq = 0;
let view: RemoteCardView | null;
let target: AgentRemoteChat<AgentEvent>;
let answer: (a: RemoteAnswer | Error) => Promise<void>;

function Pane() {
  const chat = useAgentStore((s) => s.chats[RID]);
  return chat ? <PinnedStack chat={chat} queued={undefined} /> : null;
}

const snapshot = (over: Partial<RemoteFollowSnapshot<AgentEvent>> = {}) => ({
  chatId: RID,
  ownerDeviceId: "host",
  ownerEpoch: 1,
  state: "running",
  afterSeq: seq,
  stream: "run-1",
  events: [],
  resync: false,
  ...over,
});
const says = async (...events: AgentEvent[]) => {
  act(() => {
    for (const event of events) handlers.onEvent({ chatId: RID, seq: ++seq, event });
  });
  await settle();
};
const text = () => container.textContent ?? "";
const button = (label: string) =>
  [...container.querySelectorAll("button")].find((b) => b.textContent === label);
const press = async (label: string) => {
  const found = button(label);
  if (!found) throw new Error(`no button ${label} in: ${text()}`);
  act(() => found.click());
  await settle();
};

beforeEach(async () => {
  seq = 0;
  view = VIEW;
  target = {
    ownerDeviceId: "host",
    hostName: "Studio",
    state: "remote-online",
    follow: vi.fn(async (_opts, h) => {
      handlers = h;
      return () => {};
    }),
    viewCard: vi.fn(async () => view),
    answerCard: vi.fn(
      () =>
        new Promise<RemoteAnswer>((resolve, reject) => {
          answer = async (a) => {
            act(() => (a instanceof Error ? reject(a) : resolve(a)));
            await settle();
          };
        }),
    ),
    enterSecret: vi.fn(async () => {}),
    send: vi.fn(async () => ({ state: "taken" as const })),
    cancelSend: vi.fn(async () => true),
    fileStamps: vi.fn(async () => []),
    picture: vi.fn(async () => "data:image/png;base64,AA=="),
    read: vi.fn(async () => ({ markdown: NOTE, summary: {} })),
    action: vi.fn(async () => ({})),
    takeOver: vi.fn(async () => ({ markdown: NOTE, epoch: 3 })),
    cancelTakeOver: vi.fn(async () => true),
    moveToServer: vi.fn(async () => ({ markdown: NOTE, epoch: 1 })),
  };
  const chat: Chat = {
    ...createChat(RID, { projectPath: null }),
    ownershipRefused: true,
    state: "ended",
  };
  useAgentStore.setState({ chats: { [RID]: chat }, order: [RID], activeChatId: RID, notes: {} });
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  act(() => root.render(<Pane />));
  startFollow(RID, target);
  await settle();
  act(() => handlers.onSnapshot(snapshot({ openCards: [] })));
  await settle();
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
  resetRemoteChatsForTests();
  useAgentStore.setState({ chats: {}, order: [], activeChatId: null });
});

describe("the cards of a followed chat", () => {
  it.each(KINDS)("a $kind card is shown, answered, and closes as the host says", async (k) => {
    await says(k.open);
    expect(cards().map((c) => c.id)).toEqual(["k"]);
    let reply: RemoteCardReply = { chose: "yes" };
    if (k.kind === "question") {
      act(() => container.querySelectorAll("input")[1]!.click());
      await press("Submit");
      reply = { picked: [[1]] };
    } else {
      expect(text()).toContain("Agent's words: Trust me");
      expect(text()).toContain("the whole call");
      await press("Allow once");
    }
    expect(target.answerCard).toHaveBeenCalledWith(RID, "k", reply);
    // pending until the host's event, also once the answer was taken
    expect(text()).toContain("Waiting for the server…");
    expect([...container.querySelectorAll("button")].every((b) => b.disabled)).toBe(true);
    await answer({ state: "taken" });
    expect(text()).toContain("Waiting for the server…");
    await says(answeredIn(HERE), ...(k.close ? [k.close] : []));
    expect(cards()).toEqual([]);
    expect(text()).toBe("");
  });

  it.each(KINDS)("a $kind card answered in the room says so until the turn ends", async (k) => {
    await says(k.open);
    await says(answeredIn(ROOM), ...(k.close ? [k.close] : []));
    expect(text()).toContain("Answered in the room");
    expect(container.querySelector("button")).toBeNull();
    await says(TURN_ENDED);
    expect(text()).toBe("");
  });

  it.each(KINDS)("a $kind card that is over with no answer is gone", async (k) => {
    await says(k.open);
    view = null;
    await says(k.close ?? ev({ type: "card-waiting", cardId: "k", waiting: false }));
    expect(text()).toBe("");
  });

  it("the room answers while an answer from here is on its way", async () => {
    await says(KINDS[0]!.open);
    await press("Allow once");
    await says(answeredIn(ROOM), KINDS[0]!.close!);
    await answer({ state: "refused", message: "Already answered" });
    expect(text()).toBe("Permission: Edit · Answered in the room");
  });

  it("another desktop answers while an answer from here is on its way", async () => {
    await says(KINDS[0]!.open);
    await press("Allow once");
    await says(answeredIn({ type: "device", name: "Studio" }), KINDS[0]!.close!);
    expect(text()).toContain("Waiting for the server…");
    view = null;
    await answer({ state: "refused", message: "Already answered" });
    expect(text()).toBe("Permission: Edit · Answered on Studio");
    await says(TURN_ENDED);
    expect(text()).toBe("");
  });

  it("the host's event comes before its answer: the card just closes", async () => {
    await says(KINDS[0]!.open);
    await press("Allow once");
    await says(answeredIn(HERE), KINDS[0]!.close!);
    await answer({ state: "taken" });
    expect(cards()).toEqual([]);
  });

  it("a second press sends nothing", async () => {
    await says(KINDS[0]!.open);
    const allow = button("Allow once")!;
    act(() => {
      allow.click();
      allow.click();
      button("Deny")!.click();
    });
    expect(target.answerCard).toHaveBeenCalledTimes(1);
  });

  it("a no in the app's own dialog leaves the card as it was", async () => {
    await says(KINDS[0]!.open);
    await press("Always allow in this project");
    expect(target.answerCard).toHaveBeenCalledWith(RID, "k", { chose: "always" });
    await answer({ state: "cancelled" });
    expect(button("Always allow in this project")!.disabled).toBe(false);
    expect(container.querySelector("[data-agent-remote-card-status]")).toBeNull();
  });

  it("an answer the host did not take says why, and the card is asked for again", async () => {
    await says(KINDS[0]!.open);
    await press("Allow once");
    await answer({ state: "refused", message: "That could not be done. Try again." });
    expect(text()).toContain("That could not be done. Try again.");
    expect(button("Allow once")!.disabled).toBe(false);
    // the card is over by now: it goes
    await press("Allow once");
    view = null;
    await answer({ state: "refused", message: "Already answered" });
    expect(text()).toBe("");
  });

  it("an answer that got lost stays pending until the next connection's list", async () => {
    await says(KINDS[0]!.open);
    vi.mocked(target.viewCard).mockRejectedValue(new Error("offline"));
    await press("Allow once");
    await answer({ state: "unknown", message: "the control connection is closed" });
    expect(text()).toContain("Waiting for the server…");
    vi.mocked(target.viewCard).mockImplementation(async () => view);
    // still open there: it was not taken
    act(() => handlers.onResync(snapshot({ openCards: [KINDS[0]!.open] })));
    await settle();
    expect(button("Allow once")!.disabled).toBe(false);
    // not in the list: it was
    act(() => handlers.onResync(snapshot({ openCards: [] })));
    await settle();
    expect(text()).toBe("");
  });

  it("a host that lists no cards keeps those its events told of", async () => {
    await says(KINDS[0]!.open);
    act(() => handlers.onResync(snapshot({ openCards: null })));
    await settle();
    expect(cards()).toHaveLength(1);
  });

  it("a pane that opens late shows the card that waits", async () => {
    act(() => handlers.onSnapshot(snapshot({ openCards: [KINDS[0]!.open] })));
    await settle();
    expect(button("Allow once")).toBeDefined();
  });

  it("a host too old to be answered from here says so, and Retry asks again", async () => {
    vi.mocked(target.viewCard).mockRejectedValueOnce("Update the server to answer here.");
    await says(KINDS[0]!.open);
    expect(text()).toContain("Update the server to answer here.");
    expect(button("Allow once")).toBeUndefined();
    await press("Retry");
    expect(button("Allow once")).toBeDefined();
  });

  it("a secret is typed in its own window, never in the card", async () => {
    view = { ...VIEW, wants: ["GARDEN_KEY"], offers: [{ choice: "no", label: "not now" }] };
    await says(KINDS[3]!.open);
    expect(container.querySelector("input")).toBeNull();
    await press("Enter GARDEN_KEY…");
    expect(target.enterSecret).toHaveBeenCalledWith("GARDEN_KEY");
    // the value is there: the card offers what is left
    view = VIEW;
    await says(ev({ type: "secret-row-stored", requestId: "k", name: "GARDEN_KEY" }));
    expect(button("Allow once")).toBeDefined();
  });

  it("several options of a question are picked, and none can be typed", async () => {
    await says(ev({ type: "question-request", requestId: "k", questions: [question(true)] }));
    expect(container.querySelector("input[type=text]")).toBeNull();
    act(() => container.querySelectorAll("input")[1]!.click());
    act(() => container.querySelectorAll("input")[0]!.click());
    await press("Submit");
    expect(target.answerCard).toHaveBeenCalledWith(RID, "k", { picked: [[0, 1]] });
  });

  it("nothing can be pressed while the server is away", async () => {
    await says(KINDS[0]!.open);
    act(() =>
      useAgentStore.setState((s) => ({
        chats: {
          [RID]: {
            ...s.chats[RID]!,
            remoteInfo: { ownerDeviceId: "host", state: "remote-offline" },
          },
        },
      })),
    );
    expect(text()).toContain("The server is offline.");
    expect(button("Allow once")!.disabled).toBe(true);
  });

  it("the end of the session and of the follow take the cards away", async () => {
    await says(KINDS[0]!.open);
    await says(ev({ type: "session-ended", reason: "exit" }));
    expect(cards()).toEqual([]);
    act(() => stopFollow(RID));
    expect(useRemoteCards.getState().cards).toEqual({});
  });

  it("a card that outlives its turn can still be stopped", async () => {
    await says(KINDS[0]!.open, TURN_ENDED);
    const chat = useAgentStore.getState().chats[RID]!;
    expect(canStop(chat)).toBe(false);
    expect(selectRemoteWaits(RID)(useRemoteCards.getState())).toBe(true);
    await act(async () => void (await useAgentStore.getState().stop()));
    expect(target.action).toHaveBeenCalledWith(RID, "stop");
    await says(KINDS[0]!.close!);
    expect(selectRemoteWaits(RID)(useRemoteCards.getState())).toBe(false);
    await act(async () => void (await useAgentStore.getState().stop()));
    expect(target.action).toHaveBeenCalledTimes(1);
  });

  it("Stop is the host's, and never waits for an event", async () => {
    await says(ev({ type: "text-delta", messageId: "m", blockIndex: 0, text: "x" }));
    const chat = () => useAgentStore.getState().chats[RID]!;
    expect(canStop(chat())).toBe(true);
    let done = () => {};
    vi.mocked(target.action).mockImplementationOnce(
      () => new Promise((resolve) => (done = () => resolve({}))),
    );
    let stopping: Promise<void> | undefined;
    await act(async () => void (stopping = useAgentStore.getState().stop()));
    await settle();
    expect(chat().state).toBe("cancelling");
    await act(async () => void (await useAgentStore.getState().stop()));
    expect(target.action).toHaveBeenCalledTimes(1);
    expect(target.action).toHaveBeenCalledWith(RID, "stop");
    done();
    await act(async () => void (await stopping));
    expect(chat().state).not.toBe("cancelling");
    vi.mocked(target.action).mockRejectedValueOnce(new Error("The turn could not be stopped."));
    await act(async () => void (await useAgentStore.getState().stop()));
    expect(chat().remoteError).toBe("The turn could not be stopped.");
    await says(TURN_ENDED);
    expect(canStop(chat())).toBe(false);
  });
});
