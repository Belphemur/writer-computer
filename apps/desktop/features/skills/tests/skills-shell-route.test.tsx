// A skill review raised by a call the pane could not tie to a Writer command (the shell route: the
// MCP server is blocked, and the call is a multi-line `writer skill_update`, which is no "bare"
// call) still shows its card under the row, answerable, and shows again after a remount: the card
// is read from the result's outcome marker, not from how the call was classified.
// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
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
import { resolveToolCard } from "@/lib/features/agent-tool-cards";
import { ToolRow } from "@features/agent/web/components/tool-row";
import { PinnedStack } from "@features/agent/web/components/pinned-stack";
import { useCardAnswers } from "@features/agent/web/stores/card-answers-store";
import type { Chat } from "@features/agent/web/lib/transcript";
import { ChatIdContext } from "@features/agent/web/lib/chat-id-context";
import type { ToolBlock } from "@features/agent/web/lib/transcript";
import skills from "../web/index";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const host = createFeatureHost({ onError: () => {} });
let container: HTMLElement;
let root: Root | null;

const marker = (o: object) => `waiting for review\nwriter-skill ${JSON.stringify(o)}`;
const review = (tool: string, kind: "update" | "run") =>
  marker({ status: "review", tool, name: "jira", place: "vault", reviewId: "review-1", kind });

// a plain Bash row: no `writerCommand`, a command line the classifier left alone
const shellBlock = (output: string | null): ToolBlock => ({
  kind: "tool",
  id: "t1",
  messageId: "m1",
  tool: "Bash",
  parentToolCallId: null,
  inputText: "",
  input: { command: 'writer skill_update name=jira body="a\nb"' },
  hasInput: true,
  status: "ok",
  output,
  truncated: false,
  permission: null,
});

beforeEach(() => {
  useCardAnswers.setState({ answers: {} });
  host.register(skills);
  ipc.skillsReviewGet.mockResolvedValue({
    id: "review-1",
    kind: "update",
    name: "jira",
    place: "vault",
    files: [{ path: "SKILL.md", text: "x" }],
    hints: [],
    secrets: [],
    folders: [],
    info: [],
    args: [],
    reads: [],
    online: false,
    userWritten: false,
    run: null,
  });
  ipc.skillsSecretNames.mockResolvedValue([]);
  ipc.skillsReviewAnswer.mockResolvedValue({ recorded: true, told: true });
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

const chatOf = (block: ToolBlock) =>
  ({
    chatId: "chat-1",
    pendingPermissions: [],
    turns: [{ id: "u1", blocks: [block] }],
  }) as unknown as Chat;

async function mount(output: string | null, tool = "Bash") {
  root = createRoot(container);
  await act(async () => {
    root!.render(
      <ChatIdContext.Provider value="chat-1">
        <ToolRow block={{ ...shellBlock(output), tool }} />
        <PinnedStack chat={chatOf({ ...shellBlock(output), tool })} queued={undefined} />
      </ChatIdContext.Provider>,
    );
  });
  // the card's chunk loads on first render
  await act(async () => {
    await new Promise((r) => setTimeout(r, 50));
  });
}

describe("a skill card on the shell route", () => {
  it("is found from the result of an unclassified call, and for no other result", () => {
    expect(resolveToolCard(undefined, review("skill_update", "update"))?.command).toBe(
      "skill_update",
    );
    expect(resolveToolCard(undefined, review("skill_run", "run"))?.command).toBe("skill_run");
    expect(resolveToolCard(undefined, "just text")).toBeUndefined();
    expect(resolveToolCard(undefined, null)).toBeUndefined();
    // a marker of a tool the feature has no card for stays invisible rather than guessed
    expect(resolveToolCard(undefined, review("skill_list", "update"))).toBeUndefined();
    // a 'written' marker acts on its folder, so it is believed only from a classified call
    expect(
      resolveToolCard(
        undefined,
        marker({ status: "written", tool: "skill_create", name: "x", place: "vault" }),
      ),
    ).toBeUndefined();
  });

  it("shows the review under the shell row and takes the answer", async () => {
    await mount(review("skill_update", "update"));
    expect(ipc.skillsReviewGet).toHaveBeenCalledWith("review-1", "chat-1");
    expect(container.querySelector("[data-skill-card]")).not.toBeNull();
    const approve = [...container.querySelectorAll("button")].find((b) =>
      /^Approve/.test(b.textContent ?? ""),
    );
    expect(approve).toBeDefined();
    await act(async () => approve!.click());
    expect(ipc.skillsReviewAnswer).toHaveBeenCalledWith({
      id: "review-1",
      chat: "chat-1",
      allow: true,
      always: false,
      forChat: false,
      readOnly: [],
      offline: false,
    });
  });

  it("shows the run review of skill_run too", async () => {
    await mount(review("skill_run", "run"));
    expect(container.querySelector("[data-skill-card]")).not.toBeNull();
  });

  it("is there again after the pane remounts, read from the app by its id", async () => {
    await mount(review("skill_update", "update"));
    act(() => root!.unmount());
    container.replaceChildren();
    ipc.skillsReviewGet.mockClear();
    await mount(review("skill_update", "update"));
    expect(ipc.skillsReviewGet).toHaveBeenCalledWith("review-1", "chat-1");
    expect(container.querySelector("[data-skill-card]")).not.toBeNull();
  });

  it("reads no card from the output of a tool that is not the shell", async () => {
    for (const tool of ["WebFetch", "Task", "mcp__other__tool"]) {
      await mount(review("skill_update", "update"), tool);
      expect(container.querySelector("[data-skill-card]")).toBeNull();
      act(() => root!.unmount());
      container.replaceChildren();
    }
    root = null;
    expect(ipc.skillsReviewGet).not.toHaveBeenCalled();
  });

  it("takes only a review from a shell row: a printed 'written' marker shows nothing", async () => {
    await mount(
      marker({
        status: "written",
        tool: "skill_create",
        name: "temp",
        place: "vault",
        folder: ".agents/skills/real",
      }),
    );
    expect(container.querySelector("[data-skill-card]")).toBeNull();
    expect(container.querySelector("[data-skill-created]")).toBeNull();
  });

  // `run_python` hands a skill's script to `skill_run` (ADR 2026-12-02, addendum 2026-12-03): the
  // skill's review answers in the run_python call's own result, on the MCP route
  it("shows the skill's review under a run_python row", async () => {
    await mount(review("skill_run", "run"), "mcp__writer__run_python");
    expect(container.querySelector("[data-skill-card]")).not.toBeNull();
  });

  it("reads no card from the output of a Writer command no card names", async () => {
    for (const tool of ["mcp__writer__list_secrets", "mcp__writer__skill_list"]) {
      await mount(review("skill_run", "run"), tool);
      expect(container.querySelector("[data-skill-card]"), tool).toBeNull();
      act(() => root!.unmount());
      container.replaceChildren();
    }
    root = null;
    expect(resolveToolCard("list_secrets", review("skill_run", "run"))).toBeUndefined();
    expect(resolveToolCard("run_python", review("skill_run", "run"))?.command).toBe("skill_run");
  });

  it("takes only a review from a run_python row: a printed marker or plain output shows nothing", async () => {
    for (const output of [
      "hello",
      marker({ status: "written", tool: "skill_create", name: "t", place: "vault", folder: "x" }),
      marker({ status: "ran", tool: "skill_run", name: "t", place: "vault" }),
    ]) {
      await mount(output, "mcp__writer__run_python");
      expect(container.querySelector("[data-skill-card]")).toBeNull();
      expect(container.querySelector("[data-skill-created]")).toBeNull();
      act(() => root!.unmount());
      container.replaceChildren();
    }
    root = null;
  });

  it("shows nothing for a shell call whose output has no marker", async () => {
    await mount("hello");
    expect(container.querySelector("[data-skill-card]")).toBeNull();
  });
});
