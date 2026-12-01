// @vitest-environment jsdom
// The branched chat's first message (ADR 2026-12-01 addendum): the tab opens at once, the summary is
// a draft card under "Branched from" (no composer chip), loading with a bar and the seconds, Cancel
// (the replay stands in), Retry, Send waits for the summary, the x drops it, Edit changes it, and
// the send carries the same message as before.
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
vi.mock("@/lib/preferences", () => ({
  getPreference: vi.fn(async (_k: string, fallback: unknown) => fallback),
  setPreference: vi.fn(async () => {}),
}));

import { AgentPane } from "@features/agent/web/components/agent-pane";
import type { ChatHistoryClient } from "@features/agent/web/lib/chat-history-client";
import { serializeChatNote, type ChatNoteDoc } from "@features/agent/web/lib/chat-note";
import type { BranchSummary, ChatSummary } from "@features/agent/web/lib/events";
import { createMockAgentClient, type Goldens } from "@features/agent/web/lib/mock-client";
import {
  configureAgentRuntimeForTests,
  configureChatPersistenceForTests,
  useAgentStore,
} from "@features/agent/web/stores/agent-store";
import { useBranchLoadStore } from "@features/agent/web/stores/branch-load-store";
import { useChatFamilyStore } from "@features/agent/web/stores/chat-family-store";
import { AGENT_PANE_DEFAULT_WIDTH, usePaneStore } from "@features/agent/web/stores/pane-store";
import {
  composerText,
  composerView,
  pressKey,
  typeInComposer,
} from "@features/agent/tests/helpers/agent-composer";
import { goldens } from "@features/agent/tests/helpers/agent-goldens";
import { useSettingsStore } from "@/stores/settings-store";
import { useWorkspaceStore } from "@/stores/workspace-store";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const get = () => useAgentStore.getState();

const summaryOf = (over: Partial<BranchSummary> = {}): BranchSummary => ({
  text: "## Goal\nship the review\n\n## Notes\n\n**Changed**\n- [[Plan]]",
  source: "agent",
  chatId: "parent",
  title: "Title of parent",
  parentPath: "P/.chats/2026-12-01-0912-parent-parentxx.md",
  projectPath: null,
  backend: "claude",
  messages: 4,
  lastMessage: "u2-a",
  estimatedTokens: 9,
  ...over,
});

const mk = (id: string): ChatSummary => ({
  chatId: id,
  path: `P/.chats/2026-12-01-0912-${id}-${id.padEnd(8, "x").slice(0, 8)}.md`,
  title: `Title of ${id}`,
  projectPath: null,
  sessionId: null,
  createdAt: 1_000,
  updatedAt: 2_000,
  turnCount: 2,
  archived: false,
  pinned: false,
  titleSource: "none",
});

const parentDoc = (): ChatNoteDoc =>
  ({
    meta: {
      chatId: "parent",
      title: "Title of parent",
      titleRenamed: false,
      titleAuto: false,
      backend: "claude",
      sessionId: null,
      project: null,
      projectPath: null,
      cliVersion: null,
      model: null,
      createdAt: 1_000,
      updatedAt: 2_000,
      turns: 1,
      pinned: false,
      archivedAt: null,
      usage: null,
      preview: null,
    },
    messages: [
      { role: "user", id: "u1", at: 1_000, text: "first question" },
      { role: "assistant", id: "u1-a", at: 1_500, reason: "completed", text: "the answer" },
    ],
    trimmed: 0,
    extraFrontmatter: "",
  }) as ChatNoteDoc;

/** A summary call the test settles by hand: each call is one entry. */
function controlledHistory() {
  const calls: {
    args: unknown[];
    resolve: (s: BranchSummary) => void;
    reject: (e: Error) => void;
  }[] = [];
  const history = {
    list: vi.fn(async () => [mk("parent")]),
    load: vi.fn(async (id: string) => ({
      summary: mk(id),
      markdown: serializeChatNote(parentDoc()),
    })),
    save: vi.fn(async (a: { chatId: string }) => mk(a.chatId)),
    branchSummary: vi.fn(
      (...args: unknown[]) =>
        new Promise<BranchSummary>((resolve, reject) => calls.push({ args, resolve, reject })),
    ),
  } as unknown as ChatHistoryClient & { branchSummary: ReturnType<typeof vi.fn> };
  return { history, calls };
}

describe("the branched chat's first message", () => {
  let container: HTMLElement;
  let root: Root;
  let mock: ReturnType<typeof createMockAgentClient>;
  const q = (sel: string) => container.querySelector<HTMLElement>(sel);
  const qa = (sel: string) => [...container.querySelectorAll<HTMLElement>(sel)];
  const click = (el: Element | null | undefined) => act(async () => (el as HTMLElement).click());
  const sendButton = () => q('button[aria-label="Send"]') as HTMLButtonElement;
  const card = () => q("[data-agent-branch-summary]");

  async function startBranch() {
    const { history, calls } = controlledHistory();
    configureChatPersistenceForTests({ history, delayMs: 1000, reload: async () => false });
    await get().openSavedChat("parent");
    await act(async () => root.render(<AgentPane />));
    let done!: Promise<string | null>;
    await act(async () => {
      done = get().branchChat("parent");
    });
    await vi.waitFor(() => expect(calls).toHaveLength(1));
    return { history, calls, done, child: get().activeChatId! };
  }

  beforeEach(() => {
    mock = createMockAgentClient({ goldens: goldens as unknown as Goldens, delayMs: 0 });
    configureAgentRuntimeForTests(mock);
    usePaneStore.setState({ open: false, width: AGENT_PANE_DEFAULT_WIDTH });
    useAgentStore.setState(useAgentStore.getInitialState(), true);
    useAgentStore.setState({
      binaries: {
        claude: {
          found: true,
          path: "/x",
          version: "1",
          source: "path",
          searched: [],
          authenticated: true,
          account: null,
        },
      },
    });
    useChatFamilyStore.setState({ byId: {} });
    useBranchLoadStore.setState({ loads: {} });
    useSettingsStore.setState({ settings: {} });
    useWorkspaceStore.setState({ root: "/ws" });
    (globalThis as { ResizeObserver?: unknown }).ResizeObserver = class {
      observe() {}
      unobserve() {}
      disconnect() {}
    };
    get().openPane();
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });
  afterEach(() => {
    vi.useRealTimers();
    act(() => root.unmount());
    container.remove();
  });

  it("Branch opens the tab at once: the card writes the summary, the composer asks for a message, nothing is sent", async () => {
    const { calls, child } = await startBranch();
    expect(child).not.toBe("parent");
    expect(get().order).toContain(child);
    const c = card()!;
    expect(c.dataset.agentBranchState).toBe("loading");
    expect(c.getAttribute("aria-busy")).toBe("true");
    // the indeterminate bar sits on the card's top edge
    expect(c.querySelector('[role="progressbar"].agent-progress')).not.toBeNull();
    expect(q("[data-agent-branch-writing]")!.textContent).toMatch(/^Writing summary with .+ · 0s$/);
    expect(q("[data-agent-branched-from]")!.textContent).toContain("Branched from");
    // the header comes first, the card is the first item of the transcript
    const start = q("[data-agent-branch-start]")!;
    expect(start.firstElementChild).toBe(q("[data-agent-branched-from]"));
    expect(start.children[1]).toBe(c);
    expect(q(".cm-placeholder")!.textContent).toBe("Write a message to start the chat");
    expect(q("[data-agent-empty]")).toBeNull();
    // the new tab shows the spinner of a running turn; the parent's menu item waits
    expect(q('[role="tab"][aria-selected="true"] .animate-spin')).not.toBeNull();
    expect(get().branching).toEqual({ chatId: "parent" });
    // the one call asked for the whole chat
    expect(calls[0]!.args).toEqual(["parent", null, null]);
    // no chip, and the draft holds no summary yet
    expect(q("[data-agent-chip]")).toBeNull();
    expect(get().drafts[child]?.mentions ?? []).toEqual([]);
  });

  it("counts the seconds while it waits", async () => {
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval", "Date"] });
    await startBranch();
    await act(async () => void vi.advanceTimersByTime(3_000));
    expect(q("[data-agent-branch-writing]")!.textContent).toMatch(/· 3s$/);
  });

  it("the user can type while it loads, Send waits (disabled, with its reason), Enter does nothing", async () => {
    const { child } = await startBranch();
    typeInComposer(composerView(container), "carry on with the plan");
    expect(composerText(composerView(container))).toBe("carry on with the plan");
    expect(sendButton().disabled).toBe(true);
    expect(sendButton().title).toBe("Waiting for the summary");
    pressKey(composerView(container), "Enter");
    await act(async () => {});
    expect(get().chats[child]!.turns).toHaveLength(0);
    expect(composerText(composerView(container))).toBe("carry on with the plan");
  });

  it("the summary lands as the draft card: Not sent, rendered Markdown, Edit and x, Send enabled, typed text kept", async () => {
    const { calls, done, child } = await startBranch();
    typeInComposer(composerView(container), "carry on");
    await act(async () => calls[0]!.resolve(summaryOf()));
    await act(async () => void (await done));
    const c = card()!;
    expect(c.dataset.agentBranchState).toBe("draft");
    expect(c.getAttribute("aria-busy")).toBeNull();
    expect(c.querySelector('[role="progressbar"]')).toBeNull();
    expect(c.querySelector("[data-agent-branch-unsent]")!.textContent).toBe("Not sent");
    expect(c.querySelector("h2")!.textContent).toBe("Goal");
    expect(c.querySelector("[data-agent-branch-edit]")).not.toBeNull();
    expect(c.querySelector('[aria-label="Drop the summary"]')).not.toBeNull();
    // no chip anywhere: the summary is never shown twice
    expect(q("[data-agent-chip]")).toBeNull();
    expect(qa("[data-agent-branch-summary]")).toHaveLength(1);
    // the spinner and the parent's wait are over
    expect(q('[role="tab"][aria-selected="true"] .animate-spin')).toBeNull();
    expect(get().branching).toBeNull();
    expect(composerText(composerView(container))).toBe("carry on");
    expect(sendButton().disabled).toBe(false);
    expect(get().notes[child]!.meta.branchMessage).toBe("u2-a");
    expect(useBranchLoadStore.getState().loads[child]).toBeUndefined();
  });

  it("a replay says it is one in the amber line", async () => {
    const { calls } = await startBranch();
    await act(async () =>
      calls[0]!.resolve(summaryOf({ source: "replay", reason: "failed", text: "replay text" })),
    );
    const label = q("[data-agent-branch-replay]")!;
    expect(label.textContent).toBe("Replay of Title of parent (no summary)");
    expect(card()!.dataset.agentBranchState).toBe("draft");
  });

  it("Edit opens the editor in the card and Save changes the text that will be sent", async () => {
    const { calls, child } = await startBranch();
    await act(async () => calls[0]!.resolve(summaryOf({ text: "old text" })));
    await click(q("[data-agent-branch-edit]"));
    const area = q("[data-agent-branch-editor] textarea") as HTMLTextAreaElement;
    expect(area.value).toBe("old text");
    await act(async () => {
      const set = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!;
      set.call(area, "edited text");
      area.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await click(qa("button").find((b) => b.textContent === "Save"));
    expect(get().drafts[child]!.mentions[0]).toMatchObject({
      kind: "branch-summary",
      text: "edited text",
    });
    expect(q("[data-agent-branch-editor]")).toBeNull();
    expect(card()!.textContent).toContain("edited text");
  });

  it("the x drops the summary: the chat stays branched, the card goes, sending carries no summary", async () => {
    const { calls, child } = await startBranch();
    await act(async () => calls[0]!.resolve(summaryOf()));
    await click(q('[aria-label="Drop the summary"]'));
    expect(card()).toBeNull();
    expect(get().drafts[child]!.mentions).toEqual([]);
    expect(get().notes[child]!.meta.parentId).toBe("parent");
    expect(q("[data-agent-branched-from]")).not.toBeNull();
    typeInComposer(composerView(container), "just a question");
    await act(async () => await get().sendMessage("just a question"));
    expect(get().chats[child]!.turns[0]!.user!.context).toEqual(
      expect.not.arrayContaining([expect.objectContaining({ kind: "branch-summary" })]),
    );
  });

  it("sending carries the same message as before: the summary rides in the first message's context", async () => {
    const { calls, child } = await startBranch();
    const summary = summaryOf();
    await act(async () => calls[0]!.resolve(summary));
    typeInComposer(composerView(container), "carry on");
    await act(async () => await get().sendMessage("carry on"));
    const first = get().chats[child]!.turns[0]!.user!;
    expect(first.text).toBe("carry on");
    expect(first.context).toEqual([
      {
        kind: "branch-summary",
        chatId: "parent",
        title: "Title of parent",
        text: summary.text,
        replay: false,
      },
    ]);
    // the draft card is spent; the transcript shows the sent block, once
    await act(async () => {});
    expect(qa("[data-agent-branch-summary]")).toHaveLength(1);
    expect(card()!.dataset.agentBranchState).toBe("sent");
    expect(get().drafts[child]?.mentions ?? []).toEqual([]);
  });

  describe("Cancel", () => {
    it("drops the call's result when it lands and shows the replay card", async () => {
      const { history, calls, child } = await startBranch();
      await click(q("[data-agent-branch-cancel]"));
      // the parent is free at once; the replay is asked for without the agent
      expect(get().branching).toBeNull();
      await vi.waitFor(() => expect(calls).toHaveLength(2));
      expect(calls[1]!.args).toEqual(["parent", null, null, true]);
      await act(async () =>
        calls[1]!.resolve(
          summaryOf({ source: "replay", reason: "cancelled", text: "the replay text" }),
        ),
      );
      expect(card()!.dataset.agentBranchState).toBe("draft");
      expect(q("[data-agent-branch-replay]")).not.toBeNull();
      expect(card()!.textContent).toContain("the replay text");
      // the agent's call finally answers: its result is discarded
      await act(async () => calls[0]!.resolve(summaryOf({ text: "late agent text" })));
      expect(card()!.textContent).not.toContain("late agent text");
      expect(get().drafts[child]!.mentions).toHaveLength(1);
      expect(history.branchSummary).toHaveBeenCalledTimes(2);
    });

    it("a cancelled call that fails late does not turn the replay into an error", async () => {
      const { calls } = await startBranch();
      await click(q("[data-agent-branch-cancel]"));
      await vi.waitFor(() => expect(calls).toHaveLength(2));
      await act(async () => calls[1]!.resolve(summaryOf({ source: "replay", text: "replay" })));
      await act(async () => calls[0]!.reject(new Error("the agent timed out")));
      expect(card()!.dataset.agentBranchState).toBe("draft");
      expect(q("[data-agent-branch-error]")).toBeNull();
    });
  });

  describe("failure", () => {
    it("shows the error and Retry; Retry asks again and the card lands", async () => {
      const { calls, child } = await startBranch();
      await act(async () => calls[0]!.reject(new Error("the chat note could not be read")));
      const c = card()!;
      expect(c.dataset.agentBranchState).toBe("failed");
      expect(q("[data-agent-branch-error]")!.textContent).toMatch(/could not be read/);
      await click(q("[data-agent-branch-retry]"));
      await vi.waitFor(() => expect(calls).toHaveLength(2));
      expect(calls[1]!.args).toEqual(["parent", null, null]);
      expect(card()!.dataset.agentBranchState).toBe("loading");
      await act(async () => calls[1]!.resolve(summaryOf()));
      expect(card()!.dataset.agentBranchState).toBe("draft");
      expect(get().drafts[child]!.mentions).toHaveLength(1);
    });
  });

  describe("a failed card is not a dead end", () => {
    it("the x clears it: the chat stays branched, Send works and the message has no summary", async () => {
      const { calls, child } = await startBranch();
      await act(async () => calls[0]!.reject(new Error("the chat note could not be read")));
      typeInComposer(composerView(container), "start anyway");
      // a failed wait does not gate Send
      expect(sendButton().disabled).toBe(false);
      await click(q('[aria-label="Drop the summary"]'));
      expect(card()).toBeNull();
      expect(useBranchLoadStore.getState().loads[child]).toBeUndefined();
      expect(get().notes[child]!.meta.parentId).toBe("parent");
      await act(async () => await get().sendMessage("start anyway"));
      const first = get().chats[child]!.turns[0]!.user!;
      expect(first.text).toBe("start anyway");
      expect(first.context.some((r) => r.kind === "branch-summary")).toBe(false);
    });

    it("Retry waits (disabled, with its reason) while another branch is being summarized", async () => {
      const { calls, child } = await startBranch();
      await act(async () => calls[0]!.reject(new Error("failed")));
      await act(async () => void get().branchChat("parent"));
      await vi.waitFor(() => expect(calls).toHaveLength(2));
      await act(async () => get().selectChat(child));
      const retry = q("[data-agent-branch-retry]") as HTMLButtonElement;
      expect(retry.disabled).toBe(true);
      expect(retry.title).toBe("Another summary is being written");
    });
  });

  describe("releasing a wait", () => {
    it("closing a tab that is still loading frees the parent and drops the wait", async () => {
      const { child } = await startBranch();
      expect(get().branching).toEqual({ chatId: "parent" });
      await act(async () => get().closeChat(child));
      expect(get().branching).toBeNull();
      expect(useBranchLoadStore.getState().loads[child]).toBeUndefined();
      // Branch works again on the parent
      let again: Promise<string | null> | undefined;
      await act(async () => {
        again = get().branchChat("parent");
      });
      expect(again).toBeDefined();
      expect(get().branching).toEqual({ chatId: "parent" });
    });

    it("closing a tab whose wait failed leaves nothing behind", async () => {
      const { calls, child } = await startBranch();
      await act(async () => calls[0]!.reject(new Error("failed")));
      await act(async () => get().closeChat(child));
      expect(useBranchLoadStore.getState().loads).toEqual({});
    });

    it("Cancel shows 'Getting the replay…', and never clears another branch's state", async () => {
      const { calls, child: a } = await startBranch();
      await click(q("[data-agent-branch-cancel]"));
      await vi.waitFor(() => expect(calls).toHaveLength(2));
      expect(q("[data-agent-branch-writing]")!.textContent).toBe("Getting the replay…");
      // A's replay is still on its way; another branch starts and is being summarized
      await act(async () => void get().branchChat("parent"));
      await vi.waitFor(() => expect(calls).toHaveLength(3));
      const b = get().activeChatId!;
      expect(b).not.toBe(a);
      expect(get().branching).toEqual({ chatId: "parent" });
      // cancelling A again must leave B's wait alone
      await act(async () => get().selectChat(a));
      await click(q("[data-agent-branch-cancel]"));
      expect(get().branching).toEqual({ chatId: "parent" });
      expect(useBranchLoadStore.getState().loads[b]?.status).toBe("loading");
    });
  });

  it("the draft lives in pane state only: closing the unsent tab writes nothing", async () => {
    const { history, calls, child } = await startBranch();
    await act(async () => calls[0]!.resolve(summaryOf()));
    (history.save as ReturnType<typeof vi.fn>).mockClear();
    await act(async () => get().closeChat(child));
    await act(async () => {});
    expect(history.save).not.toHaveBeenCalled();
    expect(get().chats[child]).toBeUndefined();
  });
});
