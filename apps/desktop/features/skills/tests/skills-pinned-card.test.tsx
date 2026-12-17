// A skill review that waits for the user is pinned at the bottom of the chat, once: the row under
// the call shows only a line, never a second card. After Approve or Deny the card is under its row
// in its answered form and follows the group's collapse; a group with no card collapses as before.
// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), convertFileSrc: (p: string) => p }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
vi.mock("@/lib/link-activation", () => ({ openPath: vi.fn() }));
const ipc = vi.hoisted(() => ({
  skillsReviewGet: vi.fn(),
  skillsReviewAnswer: vi.fn(),
  skillsSecretNames: vi.fn(),
  skillsOpenSecretEntry: vi.fn(),
  skillsSetEnabled: vi.fn(),
  skillsDelete: vi.fn(),
}));
vi.mock("../web/ipc", () => ipc);

import { createFeatureHost } from "@/lib/features/registry";
import { TimelineGroup } from "@features/agent/web/components/timeline-group";
import { PinnedStack } from "@features/agent/web/components/pinned-stack";
import { ChatIdContext } from "@features/agent/web/lib/chat-id-context";
import { useCardAnswers } from "@features/agent/web/stores/card-answers-store";
import type { Chat, ToolBlock } from "@features/agent/web/lib/transcript";
import {
  appendUserTurn,
  createChat,
  reduceEvents,
  withCardWaits,
} from "@features/agent/web/lib/reduce";
import type { AgentEvent } from "@features/agent/web/lib/events";
import skills from "../web/index";
import { allowColdImports } from "@tests/helpers/cold-import";

// The feature loads its card with `import()`; on a cold transform cache (every CI run) that first
// load outlasts `mount`'s short settle, so load it once before any test mounts.
allowColdImports();
beforeAll(async () => {
  await import("../web/components/skill-cards");
});

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const host = createFeatureHost({ onError: () => {} });
let container: HTMLElement;
let root: Root | null;

const marker = (o: object) => `waiting for review\nwriter-skill ${JSON.stringify(o)}`;
const noId = () =>
  marker({ status: "review", tool: "skill_run", name: "aws", place: "vault", kind: "run" });
const review = (id: string) =>
  marker({
    status: "review",
    tool: "skill_run",
    name: "aws",
    place: "vault",
    reviewId: id,
    kind: "run",
  });

const block = (id: string, output: string | null): ToolBlock => ({
  kind: "tool",
  id,
  messageId: "m1",
  tool: "Bash",
  parentToolCallId: null,
  inputText: "",
  input: { command: "echo hi" },
  hasInput: true,
  status: "ok",
  output,
  truncated: false,
  permission: null,
});

beforeEach(() => {
  host.register(skills);
  ipc.skillsReviewGet.mockImplementation(async (id: string) => ({
    id,
    kind: "run",
    name: `skill-${id}`,
    place: "vault",
    files: [],
    hints: [],
    secrets: [],
    folders: [],
    info: [],
    args: [],
    reads: [],
    online: false,
    userWritten: false,
  }));
  ipc.skillsSecretNames.mockResolvedValue([]);
  ipc.skillsReviewAnswer.mockResolvedValue({ recorded: true, told: false });
  useCardAnswers.setState({ answers: {} });
  container = document.createElement("div");
  document.body.appendChild(container);
  root = null;
});
afterEach(async () => {
  act(() => root?.unmount());
  container.remove();
  for (const id of host.list()) await host.unregister(id);
  vi.clearAllMocks();
});

async function mount(blocks: ToolBlock[], pendingPermissions: unknown[] = []) {
  const chat = {
    chatId: "chat-1",
    backendId: "claude",
    pendingPermissions,
    turns: [{ id: "u1", blocks }],
  } as unknown as Chat;
  root = createRoot(container);
  await act(async () => {
    root!.render(
      <ChatIdContext.Provider value="chat-1">
        <TimelineGroup blocks={blocks} running={false} />
        <PinnedStack chat={chat} queued={undefined} />
      </ChatIdContext.Provider>,
    );
  });
  await act(async () => {
    await new Promise((r) => setTimeout(r, 50));
  });
}

const header = () => container.querySelector<HTMLButtonElement>("[data-agent-group] > button")!;
const pinnedCards = () => container.querySelectorAll("[data-agent-pinned] [data-skill-card]");
const allCards = () => container.querySelectorAll("[data-skill-card]");
const click = (el: Element) => act(async () => (el as HTMLElement).click());
const button = (re: RegExp) =>
  [...container.querySelectorAll("button")].find((b) => re.test(b.textContent ?? ""))!;

describe("a card that waits for the user", () => {
  it("is pinned once while waiting, whatever the group does", async () => {
    await mount([block("t1", review("r1"))]);
    expect(header().getAttribute("aria-expanded")).toBe("false");
    expect(pinnedCards().length).toBe(1);
    await click(header());
    // open: the row has a line, not a second interactive card
    expect(container.querySelector("[data-agent-card-waiting]")).not.toBeNull();
    expect(allCards().length).toBe(1);
  });

  it("moves under its row in its answered form after Approve", async () => {
    await mount([block("t1", review("r1"))]);
    await click(button(/^Approve/));
    expect(pinnedCards().length).toBe(0);
    expect(container.querySelector("[data-agent-pinned]")).toBeNull();
    await click(header());
    expect(container.querySelector("[data-skill-review-done]")?.textContent).toMatch(/Approved/);
    expect(container.querySelector("[data-agent-card-waiting]")).toBeNull();
    // answered cards follow the group's collapse
    await click(header());
    expect(container.querySelector("[data-skill-review-done]")).toBeNull();
  });

  it("says so under its row after Deny", async () => {
    await mount([block("t1", review("r1"))]);
    await click(button(/^Deny/));
    await click(header());
    expect(container.querySelector("[data-skill-review-done]")?.textContent).toMatch(
      /Not approved/,
    );
    expect(ipc.skillsReviewAnswer).toHaveBeenCalledWith(
      expect.objectContaining({ id: "r1", allow: false }),
    );
  });

  it("stacks several in order and answers each alone", async () => {
    await mount([block("t1", review("r1")), block("t2", review("r2"))]);
    const names = () => [...pinnedCards()].map((c) => c.querySelector("strong")?.textContent);
    expect(names()).toEqual(["Run skill script skill-r1", "Run skill script skill-r2"]);
    await click(button(/^Approve/));
    expect(names()).toEqual(["Run skill script skill-r2"]);
  });

  it("settles a review that is gone, under its row", async () => {
    ipc.skillsReviewGet.mockRejectedValue("Not found: skill-review-gone");
    await mount([block("t1", review("r1"))]);
    expect(pinnedCards().length).toBe(0);
    await click(header());
    expect(container.textContent).toContain("This review is gone");
  });

  it("does not pin again after a remount once answered", async () => {
    await mount([block("t1", review("r1"))]);
    await click(button(/^Approve/));
    act(() => root!.unmount());
    container.replaceChildren();
    await mount([block("t1", review("r1"))]);
    expect(pinnedCards().length).toBe(0);
  });

  it("is one wait per review: two rows of one id pin one card, and both rows show the answer", async () => {
    await mount([block("t1", review("r1")), block("t2", review("r1"))]);
    expect(pinnedCards().length).toBe(1);
    await click(header());
    expect(container.querySelectorAll("[data-agent-card-waiting]").length).toBe(2);
    await click(button(/^Approve/));
    expect(pinnedCards().length).toBe(0);
    expect(container.querySelectorAll("[data-skill-review-done]").length).toBe(2);
    expect(container.querySelectorAll("[data-agent-card-waiting]").length).toBe(0);
  });

  it("a review marker without an id waits for nothing", async () => {
    await mount([block("t1", noId())]);
    expect(container.querySelector("[data-agent-pinned]")).toBeNull();
    expect(ipc.skillsReviewGet).not.toHaveBeenCalled();
  });

  it("settles and unpins when the answer says the review is gone", async () => {
    ipc.skillsReviewAnswer.mockRejectedValue("Not found: skill-review-gone");
    await mount([block("t1", review("r1"))]);
    await click(button(/^Approve/));
    expect(pinnedCards().length).toBe(0);
    await click(header());
    expect(container.textContent).toContain("This review is gone");
  });

  it("keeps a card pinned on any other failure to load it, with a Retry that loads again", async () => {
    ipc.skillsReviewGet.mockRejectedValueOnce("the app did not answer");
    await mount([block("t1", review("r1"))]);
    expect(container.querySelector("[data-agent-pinned] [role=alert]")?.textContent).toContain(
      "did not answer",
    );
    await click(button(/^Retry/));
    await act(async () => {
      await new Promise((r) => setTimeout(r, 20));
    });
    expect(pinnedCards().length).toBe(1);
    expect(ipc.skillsReviewGet).toHaveBeenCalledTimes(2);
  });

  it("keeps a card pinned on any other failure of the answer", async () => {
    ipc.skillsReviewAnswer.mockRejectedValue("the keychain is locked");
    await mount([block("t1", review("r1"))]);
    await click(button(/^Approve/));
    expect(pinnedCards().length).toBe(1);
    expect(container.querySelector("[role=alert]")?.textContent).toContain("keychain");
  });

  it("sits above the permission card, which stays nearest the composer", async () => {
    await mount(
      [block("t1", review("r1"))],
      [
        {
          requestId: "p1",
          toolCallId: "x",
          tool: "Write",
          displayName: null,
          input: {},
          description: null,
          decisionReason: null,
          suggestions: [],
        },
      ],
    );
    const stack = container.querySelector("[data-agent-pinned]")!;
    const order = [...stack.children].map((c) =>
      c.hasAttribute("data-agent-pinned-cards") ? "cards" : "other",
    );
    expect(order[0]).toBe("cards");
    expect(order.length).toBeGreaterThan(1);
  });

  it("drops a closed chat's answers", async () => {
    await mount([block("t1", review("r1"))]);
    await click(button(/^Approve/));
    expect(Object.keys(useCardAnswers.getState().answers).length).toBe(1);
    useCardAnswers.getState().forgetChat("chat-1");
    expect(useCardAnswers.getState().answers).toEqual({});
  });

  it("a group with no card collapses as before", async () => {
    await mount([block("t1", "plain output")]);
    expect(header().getAttribute("aria-expanded")).toBe("false");
    expect(container.querySelector("[data-agent-pinned]")).toBeNull();
  });
});

// D8: a call that opens a review blocks until the user answers, so while it waits it has no result.
// The pinned card then comes from the app's pending card (`card-waiting`), by the same id the
// result's marker would name; one source, one key, never a second card.
const mcp = (command: string, id: string, over: Partial<ToolBlock> = {}): ToolBlock => ({
  ...block(id, null),
  tool: `mcp__writer__${command}`,
  status: "running",
  ...over,
});
const written = (tool: string) =>
  marker({ status: "written", tool, name: "aws", place: "vault", folder: "skills/aws" });
const reviewFor = (tool: string, id: string) =>
  marker({ status: "review", tool, name: "aws", place: "vault", reviewId: id, kind: "write" });
const waiting = (command: string, id: string, over: Partial<ToolBlock> = {}) =>
  mcp(command, "t1", { waitingCard: { key: id, command }, ...over });

describe("a call that waits on its review (D8)", () => {
  for (const command of ["skill_create", "skill_update", "skill_run"]) {
    it(`pins ${command}'s card while the call is still running`, async () => {
      await mount([waiting(command, "r1")]);
      expect(pinnedCards().length).toBe(1);
      expect(ipc.skillsReviewGet).toHaveBeenCalledWith("r1", "chat-1");
    });

    it(`pins ${command}'s card from its review marker too (the wait ran out)`, async () => {
      await mount([mcp(command, "t1", { status: "ok", output: reviewFor(command, "r1") })]);
      expect(pinnedCards().length).toBe(1);
    });
  }

  it("shows that the agent is waiting on the pinned card when the app said so", async () => {
    const chat = {
      chatId: "chat-1",
      backendId: "claude",
      pendingPermissions: [],
      turns: [],
      cardWaits: { r1: { command: "skill_update", toolCallId: null } },
    };
    const blocks = [waiting("skill_update", "r1")];
    chat.turns = [{ id: "u1", blocks }] as never;
    root = createRoot(container);
    await act(async () => {
      root!.render(
        <ChatIdContext.Provider value="chat-1">
          <PinnedStack chat={chat as unknown as Chat} queued={undefined} />
        </ChatIdContext.Provider>,
      );
    });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 50));
    });
    expect(container.querySelector("[data-agent-pinned] [data-agent-waiting]")?.textContent).toBe(
      "The agent is waiting for your answer.",
    );
  });

  it("after Approve the call returns and no second card appears", async () => {
    const running = waiting("skill_update", "r1");
    await mount([running]);
    await click(button(/^Approve/));
    expect(pinnedCards().length).toBe(0);
    // the call returns its written outcome in the same call: the row is the result's card, once
    act(() => root!.unmount());
    container.replaceChildren();
    await mount([{ ...running, status: "ok", output: written("skill_update") }]);
    expect(container.querySelector("[data-agent-pinned]")).toBeNull();
    await click(header());
    expect(container.querySelector("[data-agent-card-waiting]")).toBeNull();
    expect(allCards().length).toBe(0);
  });

  it("is the same wait as the later marker: one card for the call's two moments", async () => {
    await mount([
      waiting("skill_create", "r1"),
      mcp("skill_create", "t2", { status: "ok", output: reviewFor("skill_create", "r1") }),
    ]);
    expect(pinnedCards().length).toBe(1);
  });

  it("a finished call that waits on nothing is not pinned by an old wait", async () => {
    await mount([waiting("skill_update", "r1", { status: "ok", output: written("skill_update") })]);
    expect(container.querySelector("[data-agent-pinned]")).toBeNull();
  });
});

describe("card-waiting in the reducer", () => {
  const ev = (e: object) => ({ chatId: "chat-1", ...e }) as unknown as AgentEvent;
  const started = (id: string, tool: string): AgentEvent[] => [
    ev({
      type: "tool-call-started",
      toolCallId: id,
      messageId: "m1",
      tool,
      parentToolCallId: null,
    }),
  ];
  const withTurn = () =>
    appendUserTurn(createChat("chat-1"), { messageId: "u1", text: "hi", context: [] }, 1, true);
  const tools = (chat: Chat) => chat.turns[chat.turns.length - 1]!.blocks as ToolBlock[];

  it("marks the call the route named, and says the card waits until the app says it does not", () => {
    let chat = reduceEvents(withTurn(), [
      ...started("t1", "mcp__writer__skill_update"),
      ...started("t2", "mcp__writer__skill_update"),
      ev({
        type: "card-waiting",
        cardId: "r1",
        waiting: true,
        command: "skill_update",
        toolCallId: "t1",
      }),
    ]);
    expect(tools(chat)[0]!.waitingCard).toEqual({ key: "r1", command: "skill_update" });
    expect(tools(chat)[1]!.waitingCard).toBeUndefined();
    expect(chat.cardWaits).toEqual({ r1: { command: "skill_update", toolCallId: "t1" } });
    chat = reduceEvents(chat, [ev({ type: "card-waiting", cardId: "r1", waiting: false })]);
    expect(chat.cardWaits).toEqual({});
    // the card stays known: the call is still unanswered for the pane until its result
    expect(tools(chat)[0]!.waitingCard).toBeDefined();
  });

  it("without a call id, takes the newest working call of that command, else the newest shell call", () => {
    let chat = reduceEvents(withTurn(), [
      ...started("t1", "mcp__writer__skill_update"),
      ...started("t2", "mcp__writer__skill_create"),
      ev({ type: "card-waiting", cardId: "r1", waiting: true, command: "skill_update" }),
    ]);
    expect(tools(chat)[0]!.waitingCard?.key).toBe("r1");
    expect(tools(chat)[1]!.waitingCard).toBeUndefined();
    chat = reduceEvents(withTurn(), [
      ...started("t1", "Bash"),
      ev({ type: "card-waiting", cardId: "r2", waiting: true, command: "skill_create" }),
    ]);
    expect(tools(chat)[0]!.waitingCard).toEqual({ key: "r2", command: "skill_create" });
  });

  it("a wait without a call id that found no row is never put on a row that starts later", () => {
    const chat = reduceEvents(withTurn(), [
      ev({ type: "card-waiting", cardId: "r1", waiting: true, command: "skill_update" }),
      ...started("t1", "Bash"),
      ...started("t2", "mcp__writer__skill_update"),
    ]);
    expect(tools(chat).map((b) => b.waitingCard)).toEqual([undefined, undefined]);
    expect(chat.cardWaits).toEqual({ r1: { command: "skill_update", toolCallId: null } });
  });

  it("a card that is not a feature's (no command) only records the wait", () => {
    const chat = reduceEvents(withTurn(), [
      ...started("t1", "mcp__writer__run_python"),
      ev({ type: "card-waiting", cardId: "s1", waiting: true }),
    ]);
    expect(chat.cardWaits).toEqual({ s1: { command: null, toolCallId: null } });
    expect(tools(chat)[0]!.waitingCard).toBeUndefined();
  });

  it("a resync replaces the waits the events said with the ones the app reports, marking the row", () => {
    let chat = reduceEvents(withTurn(), [
      ...started("t1", "mcp__writer__skill_update"),
      ev({ type: "card-waiting", cardId: "old", waiting: true }),
    ]);
    expect(chat.cardWaits).toEqual({ old: { command: null, toolCallId: null } });
    chat = withCardWaits(chat, [{ cardId: "r1", command: "skill_update", toolCallId: "t1" }]);
    expect(chat.cardWaits).toEqual({ r1: { command: "skill_update", toolCallId: "t1" } });
    expect(tools(chat)[0]!.waitingCard).toEqual({ key: "r1", command: "skill_update" });
    expect(withCardWaits(chat, []).cardWaits).toEqual({});
  });

  it("a closed request clears its wait, whichever event said so first", () => {
    let chat = reduceEvents(withTurn(), [
      ev({ type: "secret-request", requestId: "q1", secrets: [] }),
      ev({ type: "card-waiting", cardId: "q1", waiting: true }),
    ]);
    expect(chat.cardWaits).toEqual({ q1: { command: null, toolCallId: null } });
    chat = reduceEvents(chat, [
      ev({ type: "secret-resolved", requestId: "q1", outcome: "declined" }),
    ]);
    expect(chat.cardWaits).toEqual({});
    expect(chat.secretRequest ?? null).toBeNull();
  });
});
