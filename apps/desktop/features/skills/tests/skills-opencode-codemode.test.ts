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
import { registerFixtureBackend } from "../../agent/tests/helpers/fixture-backend";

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
    toolCallId: "part_x",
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
});
