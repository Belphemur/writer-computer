// A skill review raised from OpenCode's Code Mode (a `writer_skill_create` inner call of an
// `execute` script): the marker of the outcome is in the script's aggregate output, on the
// `execute` row, because OpenCode puts no output on the inner row. The card must still be found,
// during the wait (the app's `card-waiting`) and after it (the result's marker), or the user is
// never asked and the review is lost. @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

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
import { useCardAnswers, waitingCards } from "@features/agent/web/stores/card-answers-store";
import type { AgentEvent } from "@features/agent/web/lib/events";
import { createChat, reduceEvents } from "@features/agent/web/lib/reduce";
import opencodeTools from "../../opencode/tools.json";
import skills from "../web/index";
import { registerFixtureBackend } from "@features/agent/tests/helpers/fixture-backend";

const REVIEW = "review-1-de7262a2";
const marker = (o: object) => `Logs:\nstill waiting\nwriter-skill ${JSON.stringify(o)}`;

const review = (id: string) =>
  marker({
    status: "review",
    tool: "skill_create",
    name: "tower-docker-compose",
    place: "Projects:Personal",
    folder: "Projects/Personal/.agents/skills/tower-docker-compose",
    files: ["SKILL.md"],
    hints: [],
    reviewId: id,
  });

const events: AgentEvent[] = [
  {
    type: "tool-call-started",
    toolCallId: "exec",
    messageId: "m1",
    tool: "execute",
    parentToolCallId: null,
  },
  {
    type: "tool-call-input",
    toolCallId: "exec",
    input: { code: "await tools.writer_skill_create({})" },
  },
  {
    type: "tool-call-started",
    toolCallId: "exec:0",
    messageId: "m1",
    tool: "writer_skill_create",
    parentToolCallId: "exec",
  },
  { type: "tool-call-input", toolCallId: "exec:0", input: { name: "tower-docker-compose" } },
  {
    type: "card-waiting",
    cardId: REVIEW,
    waiting: true,
    command: "skill_create",
    toolCallId: "exec:0",
  },
] as unknown as AgentEvent[];

const finished: AgentEvent[] = [
  {
    type: "tool-call-finished",
    toolCallId: "exec",
    output: review(REVIEW),
    isError: false,
    outcome: "ok",
    truncated: false,
  },
  { type: "card-waiting", cardId: REVIEW, waiting: false },
] as unknown as AgentEvent[];

let host: ReturnType<typeof createFeatureHost>;
let removeBackend: (() => void) | undefined;

beforeEach(() => {
  host = createFeatureHost({ onError: () => {} });
  host.register(skills);
  // the OpenCode table, as its feature registers it
  removeBackend = registerFixtureBackend({ toolTable: opencodeTools });
  useCardAnswers.setState({ answers: {} });
});
afterEach(async () => {
  removeBackend?.();
  for (const id of host.list()) await host.unregister(id);
});

const chatNow = () => {
  const chat = reduceEvents(createChat("chat-1", { backendId: "opencode" }), events, 1);
  return chat;
};

describe("a skill review of an OpenCode Code Mode call", () => {
  it("is pinned while the app's card waits", () => {
    const chat = chatNow();
    expect(waitingCards(chat, {})).toHaveLength(1);
  });

  it("stays pinned after the wait, from the script's aggregate result", () => {
    const chat = reduceEvents(chatNow(), finished, 2);
    const waits = waitingCards(chat, {});
    expect(waits.map((w) => w.waitKey)).toEqual([REVIEW]);
  });

  it("keeps the card when the aggregate result has no standalone marker to parse", () => {
    const chat = reduceEvents(
      chatNow(),
      [
        {
          type: "tool-call-finished",
          toolCallId: "exec",
          output: JSON.stringify({ content: review(REVIEW) }),
          isError: false,
          outcome: "ok",
          truncated: false,
        },
        { type: "card-waiting", cardId: REVIEW, waiting: false },
      ] as unknown as AgentEvent[],
      2,
    );
    // the inner row has no output of its own: its own wait key keeps the review pinned even when
    // the script's aggregate text cannot be parsed (the app still accepts the late approval)
    expect(waitingCards(chat, {}).map((w) => w.waitKey)).toEqual([REVIEW]);
  });

  it("never pins an unrelated working row for a named call that has no row of the command", () => {
    const chat = reduceEvents(
      createChat("chat-1", { backendId: "opencode" }),
      [
        {
          type: "tool-call-started",
          toolCallId: "exec",
          messageId: "m1",
          tool: "execute",
          parentToolCallId: null,
        },
        {
          type: "tool-call-started",
          toolCallId: "shell",
          messageId: "m1",
          tool: "Bash",
          parentToolCallId: null,
        },
        {
          type: "card-waiting",
          cardId: REVIEW,
          waiting: true,
          command: "skill_create",
          toolCallId: "part_x",
        },
      ] as unknown as AgentEvent[],
      1,
    );
    const rows = chat.turns[chat.turns.length - 1]!.blocks;
    expect(rows.map((b) => (b.kind === "tool" ? b.waitingCard : undefined))).toEqual([
      undefined,
      undefined,
    ]);
    expect(chat.cardWaits).toEqual({ [REVIEW]: { command: "skill_create", toolCallId: "part_x" } });
    // the call is blocked on the card all the same: it is pinned from the wait, with no row
    expect(waitingCards(chat, {}).map((w) => [w.waitKey, w.block, w.card.command])).toEqual([
      [REVIEW, null, "skill_create"],
    ]);
    // answered, or the wait over: nothing left to pin
    expect(waitingCards(chat, { [`chat-1\u0000${REVIEW}`]: "approved" })).toEqual([]);
    const over = reduceEvents(
      chat,
      [{ type: "card-waiting", cardId: REVIEW, waiting: false }] as unknown as AgentEvent[],
      2,
    );
    expect(waitingCards(over, {})).toEqual([]);
  });

  it("keeps one card per review when a script waits on two skill writes", () => {
    const two = [
      ...events.slice(0, 4),
      {
        type: "tool-call-started",
        toolCallId: "exec:1",
        messageId: "m1",
        tool: "writer_skill_create",
        parentToolCallId: "exec",
      },
      { type: "tool-call-input", toolCallId: "exec:1", input: { name: "second" } },
      {
        type: "card-waiting",
        cardId: "review-a",
        waiting: true,
        command: "skill_create",
        toolCallId: "exec:0",
      },
      {
        type: "card-waiting",
        cardId: "review-b",
        waiting: true,
        command: "skill_create",
        toolCallId: "exec:1",
      },
    ] as unknown as AgentEvent[];
    let chat = reduceEvents(createChat("chat-1", { backendId: "opencode" }), two, 1);
    const rows = chat.turns[chat.turns.length - 1]!.blocks;
    expect(rows.map((b) => (b.kind === "tool" ? b.waitingCard?.key : undefined))).toEqual([
      undefined,
      "review-a",
      "review-b",
    ]);
    chat = reduceEvents(
      chat,
      [
        {
          type: "tool-call-finished",
          toolCallId: "exec",
          output: [review("review-a"), review("review-b")].join("\n"),
          isError: false,
          outcome: "ok",
          truncated: false,
        },
        { type: "card-waiting", cardId: "review-a", waiting: false },
        { type: "card-waiting", cardId: "review-b", waiting: false },
      ] as unknown as AgentEvent[],
      2,
    );
    expect(
      waitingCards(chat, {})
        .map((w) => w.waitKey)
        .sort(),
    ).toEqual(["review-a", "review-b"]);
  });

  it("pins the first review when its card-waiting beats its inner row", () => {
    // parallel inner calls race the stream that shows their rows: the first call's review can be
    // announced before any inner row exists (seen live 2026-12-14: four parallel skill_runs, only
    // the first -- never shown -- cards in the log, the other three pinned and approved). The wait
    // is kept whole, so the row takes it when it arrives.
    const raced = [
      {
        type: "tool-call-started",
        toolCallId: "exec",
        messageId: "m1",
        tool: "execute",
        parentToolCallId: null,
      },
      { type: "tool-call-input", toolCallId: "exec", input: { code: "run()" } },
      {
        type: "card-waiting",
        cardId: REVIEW,
        waiting: true,
        command: "skill_run",
        toolCallId: "exec:0",
      },
      {
        type: "tool-call-started",
        toolCallId: "exec:0",
        messageId: "m1",
        tool: "writer_skill_run",
        parentToolCallId: "exec",
      },
      { type: "tool-call-input", toolCallId: "exec:0", input: { skill: "authentik-users" } },
    ] as unknown as AgentEvent[];
    const chat = reduceEvents(createChat("chat-1", { backendId: "opencode" }), raced, 1);
    expect(waitingCards(chat, {}).map((w) => w.waitKey)).toEqual([REVIEW]);
    const rows = chat.turns[chat.turns.length - 1]!.blocks;
    expect(rows.map((b) => (b.kind === "tool" ? b.waitingCard?.key : undefined))).toEqual([
      undefined,
      REVIEW,
    ]);
  });

  it("pins every review of four parallel inner calls whose waits all beat their rows", () => {
    const ids = [0, 1, 2, 3].map((n) => `review-${n}`);
    const raced = [
      {
        type: "tool-call-started",
        toolCallId: "exec",
        messageId: "m1",
        tool: "execute",
        parentToolCallId: null,
      },
      ...ids.flatMap((id, n) => [
        {
          type: "card-waiting",
          cardId: id,
          waiting: true,
          command: "skill_run",
          toolCallId: `exec:${n}`,
        },
      ]),
      ...ids.flatMap((_, n) => [
        {
          type: "tool-call-started",
          toolCallId: `exec:${n}`,
          messageId: "m1",
          tool: "writer_skill_run",
          parentToolCallId: "exec",
        },
        {
          type: "tool-call-input",
          toolCallId: `exec:${n}`,
          input: { skill: "authentik-users", args: `["--username","u${n}"]` },
        },
      ]),
    ] as unknown as AgentEvent[];
    const chat = reduceEvents(createChat("chat-1", { backendId: "opencode" }), raced, 1);
    expect(
      waitingCards(chat, {})
        .map((w) => w.waitKey)
        .sort(),
    ).toEqual([...ids].sort());
  });
});
