// @vitest-environment jsdom
// Chat branching (ADR 2026-12-01): the family derivations, the store flow (a summary from the
// chat's own agent, or the replay that says so), the child's header and the parent's markers as
// links, the summary chip and its editor, History nesting.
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

import { ContextChips } from "@features/agent/web/components/context-chips";
import { HistoryList } from "@features/agent/web/components/history-list";
import { Transcript } from "@features/agent/web/components/transcript";
import { UserTurnCard } from "@features/agent/web/components/user-turn-card";
import {
  childrenOf,
  markerSlots,
  nestChats,
  branchPoint,
} from "@features/agent/web/lib/chat-family";
import type { ChatHistoryClient } from "@features/agent/web/lib/chat-history-client";
import { serializeChatNote, type ChatNoteDoc } from "@features/agent/web/lib/chat-note";
import { buildPrompt, branchSummaryLabel } from "@features/agent/web/lib/context-text";
import type { BranchSummary, ChatSummary, ContextRef } from "@features/agent/web/lib/events";
import { createMockAgentClient, type Goldens } from "@features/agent/web/lib/mock-client";
import {
  configureAgentRuntimeForTests,
  configureChatPersistenceForTests,
  useAgentStore,
} from "@features/agent/web/stores/agent-store";
import { useBranchLoadStore } from "@features/agent/web/stores/branch-load-store";
import { useChatFamilyStore } from "@features/agent/web/stores/chat-family-store";
import { AGENT_PANE_DEFAULT_WIDTH, usePaneStore } from "@features/agent/web/stores/pane-store";
import { goldens } from "@features/agent/tests/helpers/agent-goldens";
import { useSettingsStore } from "@/stores/settings-store";
import { useWorkspaceStore } from "@/stores/workspace-store";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const get = () => useAgentStore.getState();

const mk = (id: string, over: Partial<ChatSummary> = {}): ChatSummary => ({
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
  ...over,
});

const doc = (id: string, over: Partial<ChatNoteDoc["meta"]> = {}): ChatNoteDoc => ({
  meta: {
    chatId: id,
    title: `Title of ${id}`,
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
    turns: 2,
    pinned: false,
    archivedAt: null,
    usage: null,
    preview: null,
    ...over,
  } as ChatNoteDoc["meta"],
  messages: [
    { role: "user", id: "u1", at: 1_000, text: "first question" },
    { role: "assistant", id: "u1-a", at: 1_500, reason: "completed", text: "the answer" },
    { role: "user", id: "u2", at: 2_000, text: "second question" },
    { role: "assistant", id: "u2-a", at: 2_500, reason: "completed", text: "the second answer" },
  ],
  trimmed: 0,
  extraFrontmatter: "",
});

const SUMMARY_OF = (over: Partial<BranchSummary> = {}): BranchSummary => ({
  text: "## Goal\nship the review",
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

function fakeHistory(
  notes: Record<string, ChatNoteDoc>,
  summaries: ChatSummary[],
  over: Partial<ChatHistoryClient> = {},
) {
  return {
    list: vi.fn(async () => summaries),
    load: vi.fn(async (id: string) => ({
      summary: summaries.find((s) => s.chatId === id) ?? mk(id),
      markdown: serializeChatNote(notes[id] ?? doc(id)),
    })),
    save: vi.fn(async (a: { chatId: string }) => ({ ...mk(a.chatId) })),
    branchSummary: vi.fn(async () => SUMMARY_OF()),
    ...over,
  } as unknown as ChatHistoryClient & {
    branchSummary: ReturnType<typeof vi.fn>;
    load: ReturnType<typeof vi.fn>;
  };
}

function resetStore() {
  usePaneStore.setState({ open: false, width: AGENT_PANE_DEFAULT_WIDTH });
  useAgentStore.setState(useAgentStore.getInitialState(), true);
  useChatFamilyStore.setState({ byId: {} });
  useBranchLoadStore.setState({ loads: {} });
  useSettingsStore.setState({ settings: {} });
  useWorkspaceStore.setState({ root: "/ws" });
}

const msg = (role: "user" | "assistant", id: string, steer = false) => ({ role, id, steer });
const MESSAGES = [
  msg("user", "u1"),
  msg("assistant", "u1-a"),
  msg("user", "u2"),
  msg("assistant", "u2-a"),
];

describe("chat family (derived from the chats' own links)", () => {
  it("children are the chats naming the parent, in the order they were branched", () => {
    const all = [
      mk("late", { parentId: "p", branchedAt: 300 }),
      mk("other", { parentId: "q", branchedAt: 100 }),
      mk("early", { parentId: "p", branchedAt: 200 }),
      mk("p"),
    ];
    expect(childrenOf(all, "p").map((c) => c.chatId)).toEqual(["early", "late"]);
  });

  it("a branch at message N sits where N is: under a user message, after an assistant turn, else at the end", () => {
    const kids = [
      mk("a", { parentId: "p", branchMessage: "u1" }),
      mk("b", { parentId: "p", branchMessage: "u1-a" }),
      mk("c", { parentId: "p", branchMessage: "u2-a" }),
      mk("whole", { parentId: "p" }),
      mk("gone", { parentId: "p", branchMessage: "trimmed-away" }),
    ];
    const slots = markerSlots(kids, MESSAGES);
    expect(slots.afterUser.get("u1")?.map((c) => c.chatId)).toEqual(["a"]);
    // an assistant message belongs to the turn its user message opened
    expect(slots.afterTurn.get("u1")?.map((c) => c.chatId)).toEqual(["b"]);
    expect(slots.afterTurn.get("u2")?.map((c) => c.chatId)).toEqual(["c"]);
    expect(slots.end.map((c) => c.chatId)).toEqual(["whole", "gone"]);
  });

  it("'Branch from here' on a user message ends with it; on the answer it runs to the end of that message", () => {
    expect(branchPoint(MESSAGES, "u1", "user")).toBe("u1");
    expect(branchPoint(MESSAGES, "u2", "user")).toBe("u2");
    expect(branchPoint(MESSAGES, "u1", "answer")).toBe("u1-a");
    expect(branchPoint(MESSAGES, "u2", "answer")).toBe("u2-a");
    // no answer yet: nothing to end at
    expect(branchPoint(MESSAGES.slice(0, 3), "u2", "answer")).toBeNull();
    expect(branchPoint(MESSAGES, "nope", "user")).toBeNull();
    expect(branchPoint(MESSAGES, "nope", "answer")).toBeNull();
  });

  it("nests a branch under its parent (deeper for a branch of a branch), keeps the rest, never loops", () => {
    const list = [
      mk("x"),
      mk("grand", { parentId: "child", branchedAt: 3 }),
      mk("p"),
      mk("child", { parentId: "p", branchedAt: 2 }),
      mk("orphan", { parentId: "elsewhere" }),
      mk("loop-a", { parentId: "loop-b" }),
      mk("loop-b", { parentId: "loop-a" }),
    ];
    const out = nestChats(list).map((n) => `${n.depth}:${n.chat.chatId}`);
    expect(out.slice(0, 5)).toEqual(["0:x", "0:p", "1:child", "2:grand", "0:orphan"]);
    expect(out).toHaveLength(list.length);
  });
});

describe("branching from the store", () => {
  beforeEach(() => {
    configureAgentRuntimeForTests(
      createMockAgentClient({ goldens: goldens as unknown as Goldens }),
    );
    resetStore();
    get().openPane();
  });

  async function openParent(history: ChatHistoryClient) {
    configureChatPersistenceForTests({ history, delayMs: 1000, reload: async () => false });
    await get().openSavedChat("parent");
  }

  it("Branch summarizes the whole chat and opens a new chat with the summary in its draft, linked in its note", async () => {
    const history = fakeHistory({ parent: doc("parent") }, [mk("parent")]);
    await openParent(history);
    const child = await get().branchChat("parent");
    expect(history.branchSummary).toHaveBeenCalledWith("parent", null, null);
    expect(child).toBe(get().activeChatId);
    expect(child).not.toBe("parent");
    const draft = get().drafts[child!]!;
    expect(draft.mentions).toEqual([
      expect.objectContaining({ kind: "branch-summary", chatId: "parent", replay: false }),
    ]);
    const note = get().notes[child!]!;
    expect(note.meta.parentId).toBe("parent");
    // a whole-chat branch records the last message: a parent that goes on does not drag it
    expect(note.meta.branchMessage).toBe("u2-a");
    expect(note.meta.branchedAt).toBeGreaterThan(0);
    // the link property is Rust's alone (set at the first save from the parent id): not built here
    expect(note.extraFrontmatter).toBe("");
    // the parent's tab is untouched
    expect(get().order).toContain("parent");
    expect(get().branching).toBeNull();
  });

  it("Branch from here asks for the summary up to that message", async () => {
    const history = fakeHistory({ parent: doc("parent") }, [mk("parent")], {
      branchSummary: vi.fn(async () => SUMMARY_OF({ lastMessage: "u1-a", messages: 2 })),
    });
    await openParent(history);
    const child = await get().branchChat("parent", { upTo: "u1-a" });
    expect(history.branchSummary).toHaveBeenCalledWith("parent", "u1-a", null);
    expect(get().notes[child!]!.meta.branchMessage).toBe("u1-a");
  });

  it("another agent on a locked chip branches onto it", async () => {
    const history = fakeHistory({ parent: doc("parent") }, [mk("parent")]);
    await openParent(history);
    const child = await get().branchChat("parent", { backendId: "claude" });
    expect(get().chats[child!]!.backendId).toBe("claude");
    expect(get().notes[child!]!.meta.backend).toBe("claude");
  });

  it("when the agent could not write it, the chip says it is the replay", async () => {
    const history = fakeHistory({ parent: doc("parent") }, [mk("parent")], {
      branchSummary: vi.fn(async () =>
        SUMMARY_OF({ source: "replay", reason: "failed", text: "[Branched from] replay text" }),
      ),
    });
    await openParent(history);
    const child = await get().branchChat("parent");
    const ref = get().drafts[child!]!.mentions[0] as Extract<
      ContextRef,
      { kind: "branch-summary" }
    >;
    expect(ref.replay).toBe(true);
    expect(branchSummaryLabel(ref)).toBe("Replay of Title of parent (no summary)");
  });

  it("a summary that cannot be made leaves the new chat with a failed card, not an error banner", async () => {
    const history = fakeHistory({ parent: doc("parent") }, [mk("parent")], {
      branchSummary: vi.fn(async () => {
        throw new Error("nothing to summarize");
      }),
    });
    await openParent(history);
    const child = await get().branchChat("parent");
    expect(child).toBe(get().activeChatId);
    const load = useBranchLoadStore.getState().loads[child!]!;
    expect(load.status).toBe("failed");
    expect(load.error).toMatch(/nothing to summarize/);
    expect(get().drafts[child!]?.mentions ?? []).toEqual([]);
    expect(get().branching).toBeNull();
  });

  it("the summary reaches the new agent in the prompt footer, labelled as the earlier chat", () => {
    const prompt = buildPrompt({
      text: "carry on",
      refs: [
        {
          kind: "branch-summary",
          chatId: "parent",
          title: 'Plan "q4"',
          text: "## Goal\nship",
          replay: false,
        },
      ],
      cwd: null,
    });
    expect(prompt).toContain(
      "- summary of the earlier chat \"Plan 'q4'\" (this chat branched from it):",
    );
    expect(prompt).toContain("  ## Goal\n  ship");
  });
});

describe("the family on screen", () => {
  let container: HTMLElement;
  let root: Root;
  const q = (sel: string) => container.querySelector<HTMLElement>(sel);
  const qa = (sel: string) => [...container.querySelectorAll<HTMLElement>(sel)];

  beforeEach(() => {
    configureAgentRuntimeForTests(
      createMockAgentClient({ goldens: goldens as unknown as Goldens }),
    );
    resetStore();
    get().openPane();
    (globalThis as { ResizeObserver?: unknown }).ResizeObserver = class {
      observe() {}
      unobserve() {}
      disconnect() {}
    };
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });
  afterEach(() => {
    act(() => root.unmount());
    container.remove();
  });

  it("the parent shows 'Branched → child' at the branch point, the child's title being a link", async () => {
    const kids = [
      mk("kid-a", { parentId: "parent", branchMessage: "u1", branchedAt: 10 }),
      mk("kid-b", { parentId: "parent", branchMessage: "u1-a", branchedAt: 20 }),
      mk("kid-end", { parentId: "parent", branchedAt: 30 }),
    ];
    const history = fakeHistory({ parent: doc("parent") }, [mk("parent"), ...kids]);
    configureChatPersistenceForTests({ history, delayMs: 1000, reload: async () => false });
    await get().openSavedChat("parent");
    await act(async () => {});
    expect(Object.keys(useChatFamilyStore.getState().byId)).toContain("kid-a");
    await act(async () => root.render(<Transcript chat={get().chats.parent!} />));
    const turns = qa("[data-agent-turn]");
    const markersOf = (el: HTMLElement) =>
      [...el.querySelectorAll("[data-agent-branch-marker]")].map((m) => m.textContent);
    expect(markersOf(turns[0]!)).toEqual([
      expect.stringContaining("Branched → Title of kid-a"),
      expect.stringContaining("Branched → Title of kid-b"),
    ]);
    // kid-a is right under the user message, kid-b after the turn's answer
    const turn0 = turns[0]!;
    const order = [...turn0.children].map((c) =>
      c.matches("[data-agent-user-turn]")
        ? "user"
        : c.matches("[data-agent-branch-marker]")
          ? `marker:${c.textContent?.includes("kid-a") ? "a" : "b"}`
          : "other",
    );
    expect(order.indexOf("user")).toBe(0);
    expect(order[1]).toBe("marker:a");
    expect(order.at(-1)).toBe("marker:b");
    expect(markersOf(turns[1]!)).toEqual([]);
    // the chat's own end holds the branch of the whole chat
    const all = qa("[data-agent-branch-marker]").map((m) => m.textContent ?? "");
    expect(all.at(-1)).toContain("Title of kid-end");
  });

  it("the child shows 'Branched from <parent> · date' and its link opens the parent (a middle click, behind)", async () => {
    // the parent id is a real uuid (the note parser validates `writer-chat-parent`)
    const parent = "aaaaaaaa-0000-4000-8000-000000000001";
    const child = doc("child", {
      parentId: parent,
      branchMessage: "u1-a",
      branchedAt: Date.UTC(2026, 11, 1, 12),
    } as never);
    const history = fakeHistory({ [parent]: doc(parent, { title: "Title of parent" }), child }, [
      mk(parent, { title: "Title of parent" }),
      mk("child", {
        parentId: parent,
        branchMessage: "u1-a",
        branchedAt: Date.UTC(2026, 11, 1, 12),
      }),
    ]);
    configureChatPersistenceForTests({ history, delayMs: 1000, reload: async () => false });
    await get().openSavedChat("child");
    await act(async () => {});
    await act(async () => root.render(<Transcript chat={get().chats.child!} />));
    const header = q("[data-agent-branched-from]")!;
    expect(header.textContent).toContain("Branched from Title of parent");
    const link = header.querySelector<HTMLElement>("[data-agent-branch-link]")!;
    // a middle click opens the parent and shows it, like a plain click
    await act(async () => {
      link.dispatchEvent(
        new MouseEvent("auxclick", { button: 1, bubbles: true, cancelable: true }),
      );
    });
    await vi.waitFor(() => expect(get().branching).toBeNull());
    await vi.waitFor(() => expect(get().activeChatId).toBe(parent));
    expect(get().order).toEqual(["child", parent]);
    // back on the child, a plain click shows the parent again
    act(() => get().selectChat("child"));
    await act(async () => link.click());
    expect(get().activeChatId).toBe(parent);
  });

  it("the summary is no chip: the composer's chips leave it to the card", async () => {
    const id = get().newChat();
    const ref: Extract<ContextRef, { kind: "branch-summary" }> = {
      kind: "branch-summary",
      chatId: "parent",
      title: "Title of parent",
      text: "old text",
      replay: false,
    };
    get().setDraft(id, { mentions: [ref] });
    await act(async () => root.render(<ContextChips chatId={id} draft={get().drafts[id]!} />));
    expect(q("[data-agent-chip]")).toBeNull();
    expect(container.textContent).not.toContain("Summary of");
  });

  it("the sent summary is quoted on the user's card under its label, once", async () => {
    const ref: ContextRef = {
      kind: "branch-summary",
      chatId: "parent",
      title: "Title of parent",
      text: "## Goal\nship",
      replay: false,
    };
    await act(async () =>
      root.render(
        <UserTurnCard
          chatId="child"
          message={{ messageId: "m1", text: "carry on", context: [ref], ts: 1_000 }}
        />,
      ),
    );
    const quote = q("[data-agent-branch-summary]")!;
    expect(quote.dataset.agentBranchState).toBe("sent");
    expect(quote.textContent).toContain("Summary of Title of parent");
    expect(quote.querySelector("h2")!.textContent).toBe("Goal");
    expect(quote.textContent).toContain("ship");
    // the sent block has no draft controls
    expect(quote.querySelector("[data-agent-branch-edit], [data-agent-branch-drop]")).toBeNull();
    expect(quote.textContent).not.toContain("Not sent");
    expect(container.textContent?.match(/Summary of Title of parent/g)).toHaveLength(1);
    expect(q("[data-agent-message-menu]")).not.toBeNull();
  });

  it("'Branch from here' is on every message: a user message summarizes through it, an answer through its end", async () => {
    const history = fakeHistory({ parent: doc("parent") }, [mk("parent")]);
    configureChatPersistenceForTests({ history, delayMs: 1000, reload: async () => false });
    await get().openSavedChat("parent");
    await act(async () => {});
    await act(async () => root.render(<Transcript chat={get().chats.parent!} />));
    // two turns: the user message and the answer of each have a menu, closed until opened
    const menus = qa("[data-agent-message-menu]");
    expect(menus).toHaveLength(4);
    expect(container.textContent).not.toContain("Branch from here");
    const item = () =>
      [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find(
        (b) => b.textContent === "Branch from here",
      )!;
    // the first user message: through it, its answer left out
    await act(async () => menus[0]!.click());
    expect(item().disabled).toBe(false);
    await act(async () => item().click());
    await vi.waitFor(() =>
      expect(history.branchSummary).toHaveBeenCalledWith("parent", "u1", null),
    );
    await vi.waitFor(() => expect(get().branching).toBeNull());
    history.branchSummary.mockClear();
    // the first answer: through its end
    await act(async () => qa("[data-agent-message-menu]")[1]!.click());
    await act(async () => item().click());
    await vi.waitFor(() =>
      expect(history.branchSummary).toHaveBeenCalledWith("parent", "u1-a", null),
    );
  });

  it("'Branch from here' waits while the turn runs", async () => {
    const history = fakeHistory({ parent: doc("parent") }, [mk("parent")]);
    configureChatPersistenceForTests({ history, delayMs: 1000, reload: async () => false });
    await get().openSavedChat("parent");
    await act(async () => {});
    await act(async () =>
      root.render(
        <UserTurnCard
          chatId="parent"
          running
          message={{ messageId: "u1", text: "q", context: [], ts: 1_000 }}
        />,
      ),
    );
    await act(async () => q("[data-agent-message-menu]")!.click());
    const item = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find(
      (b) => b.textContent === "Branch from here",
    )!;
    expect(item.disabled).toBe(true);
  });

  it("'Branch from here' is disabled when the message has no branch point, read as the menu opens", async () => {
    const history = fakeHistory({ parent: doc("parent") }, [mk("parent")]);
    configureChatPersistenceForTests({ history, delayMs: 1000, reload: async () => false });
    await get().openSavedChat("parent");
    await act(async () => {});
    const item = () =>
      [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find(
        (b) => b.textContent === "Branch from here",
      )!;
    // a message the note does not hold yet (not saved): nothing to branch from
    await act(async () =>
      root.render(
        <UserTurnCard
          chatId="parent"
          message={{ messageId: "not-in-the-note", text: "q", context: [], ts: 1_000 }}
        />,
      ),
    );
    await act(async () => q("[data-agent-message-menu]")!.click());
    expect(item().disabled).toBe(true);
    // one the note holds: enabled, and it branches through it
    await act(async () => q("[data-agent-message-menu]")!.click()); // closes
    await act(async () =>
      root.render(
        <UserTurnCard
          chatId="parent"
          message={{ messageId: "u1", text: "q", context: [], ts: 1_000 }}
        />,
      ),
    );
    await act(async () => q("[data-agent-message-menu]")!.click());
    expect(item().disabled).toBe(false);
  });

  it("History nests a branch under its parent and offers Branch on a row", async () => {
    const summaries = [
      mk("solo"),
      mk("child", { parentId: "parent", branchedAt: 5 }),
      mk("parent"),
    ];
    const history = fakeHistory({ parent: doc("parent") }, summaries);
    configureChatPersistenceForTests({ history, delayMs: 1000, reload: async () => false });
    await act(async () => {
      root.render(<HistoryList onOpen={vi.fn()} client={history} now={() => 10_000} />);
    });
    await act(async () => {});
    const rows = qa("[data-agent-history-row]");
    const ids = rows.map((r) => r.dataset.agentHistoryRow);
    expect(ids.indexOf("child")).toBe(ids.indexOf("parent") + 1);
    expect(rows[ids.indexOf("child")]!.dataset.agentBranchDepth).toBe("1");
    expect(rows[ids.indexOf("parent")]!.dataset.agentBranchDepth).toBeUndefined();
    // the row's menu branches that chat (its own agent summarizes it)
    await act(async () =>
      rows[ids.indexOf("parent")]!.querySelector<HTMLButtonElement>(
        'button[aria-label="More actions"]',
      )!.click(),
    );
    const entry = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find(
      (b) => b.textContent === "Branch",
    )!;
    await act(async () => entry.click());
    await vi.waitFor(() =>
      expect(history.branchSummary).toHaveBeenCalledWith("parent", null, null),
    );
  });
});
