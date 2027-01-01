// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => []) }));
vi.mock("@/lib/preferences", () => ({
  getPreference: vi.fn(async (_k: string, fallback: unknown) => fallback),
  setPreference: vi.fn(async () => {}),
}));

const editor = vi.hoisted(() => ({ renamed: [] as [string, string][] }));
vi.mock("@/hooks/editor-api", async (importOriginal) => {
  const real = await importOriginal<typeof import("@/hooks/editor-api")>();
  return {
    ...real,
    followFileMove: (from: string, to: string) => editor.renamed.push([from, to]),
  };
});

const refusal = vi.hoisted(() => ({ calls: [] as string[] }));
vi.mock("@features/agent/web/stores/agent-store", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@features/agent/web/stores/agent-store")>();
  return {
    ...actual,
    applyOwnershipRefusal: (chatId: string) => {
      refusal.calls.push(chatId);
      actual.applyOwnershipRefusal(chatId);
    },
  };
});

import { useWorkspaceStore } from "@/stores/workspace-store";
import { pickDropdownValue } from "@tests/helpers/dropdown";
import { CHAT_OWNERSHIP_REFUSED } from "@features/agent/web/stores/agent-store";
import { useChatFamilyStore } from "@features/agent/web/stores/chat-family-store";
import { HistoryList } from "@features/agent/web/components/history-list";
import type { ChatHistoryClient } from "@features/agent/web/lib/chat-history-client";
import { serializeChatNote, emptyMeta } from "@features/agent/web/lib/chat-note";
import type { RegenerateOutcome } from "@features/agent/web/lib/auto-title";
import type { ChatSummary } from "@features/agent/web/lib/events";
import {
  agentRemoteChatContributions,
  notifyRemoteHostsChanged,
  notifyChatReturned,
} from "@/lib/features/remote-chats";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const DAY = 24 * 60 * 60 * 1000;
const NOW = Date.UTC(2026, 10, 17);
const mk = (id: string, over: Partial<ChatSummary> = {}): ChatSummary => ({
  chatId: id,
  path: `P/.chats/${id}.md`,
  title: id,
  projectPath: null,
  sessionId: id,
  createdAt: NOW - 3 * DAY,
  updatedAt: NOW - DAY,
  turnCount: 1,
  archived: false,
  pinned: false,
  titleSource: "none",
  ...over,
});

let container: HTMLElement;
let root: Root;
let chats: ChatSummary[];
let calls: string[];
let client: ChatHistoryClient;

const flush = () => act(async () => {});
const rows = () => [...container.querySelectorAll<HTMLElement>("[data-agent-history-row]")];
const ids = () => rows().map((r) => r.dataset.agentHistoryRow);
const button = (row: HTMLElement | Document, text: string) =>
  [...(row as HTMLElement).querySelectorAll("button")].find((b) => b.textContent?.trim() === text)!;

/** Runs a row action the only way the row offers it: its "..." menu. */
async function pick(row: HTMLElement, label: string) {
  await act(async () =>
    row.querySelector<HTMLButtonElement>('button[aria-label="More actions"]')!.click(),
  );
  const entry = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find(
    (b) => b.textContent === label,
  )!;
  await act(async () => entry.click());
}

async function mount(props: Partial<Parameters<typeof HistoryList>[0]> = {}) {
  const onOpen = vi.fn();
  await act(async () => {
    root.render(<HistoryList onOpen={onOpen} client={client} now={() => NOW} {...props} />);
  });
  await flush();
  return onOpen;
}

async function type(el: HTMLInputElement, value: string) {
  await act(async () => {
    const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
    set.call(el, value);
    el.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

beforeEach(() => {
  chats = [
    mk("alpha", { title: "Quarterly review", projectPath: "Projects/Demo", preview: "plan q4" }),
    mk("beta", { title: "Groceries", preview: "buy oat milk", updatedAt: NOW - 2 * DAY }),
    mk("gamma", { title: "Archived one", archived: true }),
    mk("delta", { title: "Ancient", updatedAt: NOW - 120 * DAY, projectPath: "Projects/Demo" }),
  ];
  calls = [];
  client = {
    list: vi.fn(async () => chats),
    load: vi.fn(async (chatId: string) => ({
      summary: chats.find((c) => c.chatId === chatId)!,
      markdown: serializeChatNote({
        meta: emptyMeta("5328964b-5fe4-4e06-8843-5cf92bdc9e7c", NOW),
        trimmed: 0,
        extraFrontmatter: "",
        messages: [{ role: "user", id: "u", at: NOW, text: "hello there" }],
      }),
    })),
    save: vi.fn(),
    action: vi.fn(async (chatId, action, title) => {
      calls.push(`${action}:${chatId}${title ? `:${title}` : ""}`);
      if (action === "delete") chats = chats.filter((c) => c.chatId !== chatId);
      if (action === "rename")
        chats = chats.map((c) => (c.chatId === chatId ? { ...c, title: title! } : c));
      return null;
    }),
    regenerateTitle: vi.fn(),
    replay: vi.fn(),
    permissionRules: vi.fn(),
    removePermissionRule: vi.fn(),
  } as unknown as ChatHistoryClient;
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

describe("HistoryList", () => {
  it("lists chats grouped by project, hides archived ones, newest first", async () => {
    await mount();
    const groups = [...container.querySelectorAll<HTMLElement>("[data-agent-history-group]")];
    expect(groups.map((g) => g.dataset.agentHistoryGroup)).toEqual(["Projects/Demo", ""]);
    expect(ids()).toEqual(["alpha", "delta", "beta"]);
    expect(container.textContent).not.toContain("Archived one");
  });

  it("shows archived chats on request", async () => {
    await mount();
    const box = container.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
    await act(async () => box.click());
    expect(ids()).toContain("gamma");
  });

  it("searches titles and the first message", async () => {
    await mount();
    const search = container.querySelector<HTMLInputElement>('input[aria-label="Search chats"]')!;
    await type(search, "oat milk");
    expect(ids()).toEqual(["beta"]);
    await type(search, "zzz");
    expect(container.querySelector("[data-agent-history-empty]")?.textContent).toMatch(/match/);
  });

  it("filters to one project", async () => {
    await mount();
    pickDropdownValue("Project", "Projects/Demo");
    await act(async () => {});
    expect(ids()).toEqual(["alpha", "delta"]);
  });

  it("starts filtered when given an initial project", async () => {
    await mount({ initialProject: null });
    expect(ids()).toEqual(["beta"]);
  });

  it("resumes a chat on click", async () => {
    const onOpen = await mount();
    await act(async () => rows()[0].querySelector<HTMLButtonElement>("button")!.click());
    expect(onOpen).toHaveBeenCalledWith(expect.objectContaining({ chatId: "alpha" }));
  });

  it("renames inline and refreshes", async () => {
    await mount();
    await pick(rows()[0], "Rename");
    const input = container.querySelector<HTMLInputElement>('input[aria-label="Chat title"]')!;
    await type(input, "Renamed chat");
    await act(async () => {
      input.form!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });
    await flush();
    expect(calls).toEqual(["rename:alpha:Renamed chat"]);
    expect(container.textContent).toContain("Renamed chat");
  });

  it("a rename that moves the note's file moves its open editor tab to the new path", async () => {
    useWorkspaceStore.setState({ root: "/vault" });
    editor.renamed.length = 0;
    vi.mocked(client.action).mockImplementationOnce(async (chatId, _a, title) => {
      const moved = {
        ...chats.find((c) => c.chatId === chatId)!,
        title: title!,
        path: "P/.chats/renamed-chat-alpha.md",
      };
      chats = chats.map((c) => (c.chatId === chatId ? moved : c));
      return moved;
    });
    await mount();
    await pick(rows()[0], "Rename");
    const input = container.querySelector<HTMLInputElement>('input[aria-label="Chat title"]')!;
    await type(input, "Renamed chat");
    await act(async () => {
      input.form!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });
    await flush();
    expect(editor.renamed).toEqual([
      ["/vault/P/.chats/alpha.md", "/vault/P/.chats/renamed-chat-alpha.md"],
    ]);
    useWorkspaceStore.setState({ root: null });
  });

  it("an action on a row older than the note's last rename still moves the tab", async () => {
    useWorkspaceStore.setState({ root: "/vault" });
    await mount();
    // an automatic title renamed the file since the list was read: the tab is there now
    useChatFamilyStore.getState().adopt({ ...chats[0]!, path: "P/.chats/titled-alpha.md" });
    editor.renamed.length = 0;
    vi.mocked(client.action).mockImplementationOnce(async () => ({
      ...chats[0]!,
      pinned: true,
      path: "P/.chats/again-alpha.md",
    }));
    await pick(rows()[0], "Pin");
    await flush();
    expect(editor.renamed).toContainEqual([
      "/vault/P/.chats/titled-alpha.md",
      "/vault/P/.chats/again-alpha.md",
    ]);
    useChatFamilyStore.setState({ byId: {} });
    useWorkspaceStore.setState({ root: null });
  });

  it("pins, archives and asks before deleting", async () => {
    await mount();
    await pick(rows()[0], "Pin");
    await pick(rows()[0], "Archive");
    expect(calls).toEqual(["pin:alpha", "archive:alpha"]);
    await pick(rows()[0], "Delete");
    expect(calls).toHaveLength(2);
    expect(container.textContent).toContain("Move this chat note to the Trash?");
    await act(async () => button(rows()[0], "Cancel").click());
    expect(calls).toHaveLength(2);
    await pick(rows()[0], "Delete");
    await act(async () => button(rows()[0], "Move to Trash").click());
    await flush();
    expect(calls.at(-1)).toMatch(/^delete:/);
    expect(ids()).toHaveLength(2);
  });

  it("copies the transcript as markdown and reveals the note", async () => {
    const copyText = vi.fn(async () => {});
    const onReveal = vi.fn();
    await mount({ copyText, onReveal });
    await pick(rows()[0], "Copy as markdown");
    await flush();
    expect(copyText).toHaveBeenCalledWith("**user**\n\nhello there");
    await pick(rows()[0], "Reveal note");
    expect(onReveal).toHaveBeenCalledWith(expect.objectContaining({ chatId: "alpha" }));
  });

  it("offers clean-up of old chats only when keep-days is set, and trashes them", async () => {
    await mount();
    expect(container.querySelector("[data-agent-history-cleanup]")).toBeNull();
    await mount({ keepDays: 90 });
    const bar = container.querySelector<HTMLElement>("[data-agent-history-cleanup]")!;
    expect(bar.textContent).toContain("1 chat not touched for 90 days");
    await act(async () => button(bar, "Clean up").click());
    await act(async () => button(bar, "Move 1 to Trash").click());
    await flush();
    expect(calls).toEqual(["delete:delta"]);
    expect(container.textContent).toContain("Moved 1 old chat to the Trash.");
  });

  it("counts only the chats it moved when an ownership refusal skips one", async () => {
    refusal.calls.length = 0;
    chats = [
      mk("old1", { updatedAt: NOW - 120 * DAY }),
      mk("old2", { updatedAt: NOW - 120 * DAY, owner: "dev-b", ownerEpoch: 1 }),
    ];
    vi.mocked(client.action).mockImplementation(async (chatId, action) => {
      calls.push(`${action}:${chatId}`);
      if (chatId === "old2") throw new Error(CHAT_OWNERSHIP_REFUSED);
      chats = chats.filter((c) => c.chatId !== chatId);
      return null;
    });
    await mount({ keepDays: 90 });
    const bar = container.querySelector<HTMLElement>("[data-agent-history-cleanup]")!;
    await act(async () => button(bar, "Clean up").click());
    await act(async () => button(bar, "Move 2 to Trash").click());
    await flush();
    expect(refusal.calls).toEqual(["old2"]);
    expect(container.textContent).toContain(
      "Moved 1 old chat to the Trash; 1 kept (owned elsewhere).",
    );
  });

  it("clean up deletes a chat a reachable host owns through that host, and keeps an offline one", async () => {
    chats = [
      mk("old", { updatedAt: NOW - 120 * DAY, owner: "host-device", ownerEpoch: 1 }),
      mk("away", { updatedAt: NOW - 120 * DAY, owner: "away-device", ownerEpoch: 1 }),
    ];
    client.action = vi.fn(async () => {
      throw new Error(CHAT_OWNERSHIP_REFUSED);
    }) as never;
    const action = vi.fn(async () => ({ summary: undefined }));
    const off = agentRemoteChatContributions.add("probe.remote", {
      id: "probe.remote",
      owner: "builtin:probe",
      remoteChat: ({ ownerDeviceId }) =>
        ({
          ownerDeviceId,
          state: ownerDeviceId === "host-device" ? "remote-online" : "remote-offline",
          action,
        }) as never,
    });
    try {
      await mount({ keepDays: 30 });
      const bar = container.querySelector<HTMLElement>("[data-agent-history-cleanup]")!;
      await act(async () => button(bar, "Clean up").click());
      await act(async () => button(bar, "Move 2 to Trash").click());
      await flush();
      expect(action.mock.calls).toEqual([["old", "delete", undefined]]);
      expect(client.action).not.toHaveBeenCalled();
      expect(container.textContent).toContain("Moved 1 old chat to the Trash; 1 kept");
    } finally {
      off();
    }
  });

  describe("clean up of a server's chats", () => {
    /** Twenty old chats of one host, and the clean-up started on them. */
    async function cleanTwenty(state: string, action: () => Promise<unknown>) {
      chats = Array.from({ length: 20 }, (_, i) =>
        mk(`c${i}`, { updatedAt: NOW - 120 * DAY, owner: "host-device", ownerEpoch: 1 }),
      );
      const remoteChat = vi.fn(
        async ({ ownerDeviceId }: { ownerDeviceId: string | null }) =>
          ({ ownerDeviceId, state, action }) as never,
      );
      const off = agentRemoteChatContributions.add("probe.remote", {
        id: "probe.remote",
        owner: "builtin:probe",
        remoteChat,
      });
      try {
        await mount({ keepDays: 30 });
        const bar = container.querySelector<HTMLElement>("[data-agent-history-cleanup]")!;
        await act(async () => button(bar, "Clean up").click());
        const move = button(bar, "Move 20 to Trash");
        await act(async () => {
          move.click();
          move.click();
        });
        await act(async () => void (await new Promise((r) => setTimeout(r, 20))));
      } finally {
        off();
      }
      return remoteChat;
    }

    it("asks for an offline server once", async () => {
      const action = vi.fn(async () => ({}));
      expect(await cleanTwenty("remote-offline", action)).toHaveBeenCalledTimes(1);
      expect(action).not.toHaveBeenCalled();
      expect(container.textContent).toContain("Moved 0 old chats to the Trash; 20 kept");
    });

    it("stops at a failure of the server and says it, and a repeated click runs it once", async () => {
      const action = vi.fn(async () => Promise.reject(new Error("disk full")));
      await cleanTwenty("remote-online", action);
      expect(action).toHaveBeenCalledTimes(1);
      expect(container.querySelector('[role="alert"]')?.textContent).toBe("disk full");
      expect(container.textContent).not.toContain("kept");
    });
  });

  it("fifty chats ask for the host list once", async () => {
    chats = Array.from({ length: 50 }, (_, i) => mk(`c${i}`));
    const hasHost = vi.fn(async () => false);
    const canMoveChat = vi.fn(async () => true);
    const off = agentRemoteChatContributions.add("probe.remote", {
      id: "probe.remote",
      owner: "builtin:probe",
      remoteChat: () => null,
      moveTarget: () => null,
      hasHost,
      canMoveChat,
    });
    try {
      await mount();
      expect(hasHost).toHaveBeenCalledTimes(1);
      expect(canMoveChat).not.toHaveBeenCalled();
    } finally {
      off();
    }
  });

  it("resets the clean-up bar after a non-ownership failure", async () => {
    chats = [
      mk("old1", { updatedAt: NOW - 120 * DAY }),
      mk("old2", { updatedAt: NOW - 120 * DAY }),
    ];
    client = {
      ...client,
      action: vi.fn(async (chatId: string, action: string) => {
        calls.push(`${action}:${chatId}`);
        if (chatId === "old2") throw new Error("disk full");
        chats = chats.filter((c) => c.chatId !== chatId);
        return null;
      }),
    } as unknown as ChatHistoryClient;
    await mount({ keepDays: 90 });
    const bar = () => container.querySelector<HTMLElement>("[data-agent-history-cleanup]")!;
    await act(async () => button(bar(), "Clean up").click());
    await act(async () => button(bar(), "Move 2 to Trash").click());
    await flush();
    expect(container.textContent).toContain("disk full");
    expect(bar().textContent).toContain("Clean up");
    expect(bar().textContent).not.toContain("Move 2 to Trash");
    expect(container.textContent).not.toContain("Moved");
  });

  it("reports every moved chat when a multi-chat clean-up succeeds", async () => {
    chats = [
      mk("old1", { updatedAt: NOW - 120 * DAY }),
      mk("old2", { updatedAt: NOW - 120 * DAY }),
    ];
    await mount({ keepDays: 90 });
    const bar = container.querySelector<HTMLElement>("[data-agent-history-cleanup]")!;
    await act(async () => button(bar, "Clean up").click());
    await act(async () => button(bar, "Move 2 to Trash").click());
    await flush();
    expect(container.textContent).toContain("Moved 2 old chats to the Trash.");
  });

  it("surfaces a load error", async () => {
    client.list = vi.fn(async () => {
      throw new Error("boom");
    });
    await mount();
    expect(container.querySelector('[role="alert"]')?.textContent).toBe("boom");
  });

  describe("row menu and Regenerate title", () => {
    const menu = () => document.querySelector<HTMLElement>('[role="menu"]');
    const item = (label: string) =>
      [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find(
        (b) => b.textContent === label,
      )!;
    const more = (row: HTMLElement) =>
      row.querySelector<HTMLButtonElement>('button[aria-label="More actions"]')!;
    const openMenu = async (row = rows()[0]) => act(async () => more(row).click());
    const deferred = () => {
      let resolve!: (o: RegenerateOutcome) => void;
      const promise = new Promise<RegenerateOutcome>((r) => (resolve = r));
      return { promise, resolve };
    };
    const done = (id: string, title: string): RegenerateOutcome => ({
      status: "done",
      summary: mk(id, { title, titleSource: "auto" }),
    });
    const retitle = (id: string, title: string, titleSource: ChatSummary["titleSource"]) => {
      chats = chats.map((c) => (c.chatId === id ? { ...c, title, titleSource } : c));
    };

    it("opens from the ... button with every action, and closes on Esc, outside click and a pick", async () => {
      await mount();
      await openMenu();
      expect(menu()).not.toBeNull();
      expect(more(rows()[0]).getAttribute("aria-expanded")).toBe("true");
      expect([...document.querySelectorAll('[role="menuitem"]')].map((b) => b.textContent)).toEqual(
        [
          "Resume",
          "Rename",
          "Branch",
          "Pin",
          "Archive",
          "Regenerate title",
          "Copy as markdown",
          "Reveal note",
          "Delete",
        ],
      );
      await act(async () =>
        document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })),
      );
      expect(menu()).toBeNull();
      await openMenu();
      await act(async () =>
        document.body.dispatchEvent(new Event("pointerdown", { bubbles: true })),
      );
      expect(menu()).toBeNull();
      // the other actions stay reachable from the menu
      await openMenu();
      await act(async () => item("Pin").click());
      expect(menu()).toBeNull();
      expect(calls).toEqual(["pin:alpha"]);
    });

    it("opens on right click and moves with the arrow keys", async () => {
      await mount();
      await act(async () => {
        rows()[0].dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true }));
      });
      expect(menu()).not.toBeNull();
      expect(document.activeElement).toBe(item("Resume"));
      const key = (k: string) =>
        act(async () => {
          menu()!.dispatchEvent(new KeyboardEvent("keydown", { key: k, bubbles: true }));
        });
      await key("ArrowDown");
      expect(document.activeElement).toBe(item("Rename"));
      await key("ArrowUp");
      await key("ArrowUp");
      expect(document.activeElement).toBe(item("Delete"));
    });

    it("regenerates a closed chat: Generating... on its row, then the new title", async () => {
      const d = deferred();
      const regenerateTitle = vi.fn(() => d.promise);
      await mount({ regenerateTitle });
      await openMenu();
      await act(async () => item("Regenerate title").click());
      expect(regenerateTitle).toHaveBeenCalledWith("alpha");
      const status = rows()[0].querySelector('[role="status"]')!;
      expect(status.textContent).toContain("Generating");
      expect(container.textContent).toContain("Quarterly review");
      // the entry is disabled while the call runs
      await openMenu();
      expect(item("Regenerate title").disabled).toBe(true);
      await act(async () =>
        document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })),
      );
      retitle("alpha", "Q4 review plan", "auto");
      await act(async () => d.resolve(done("alpha", "Q4 review plan")));
      await flush();
      expect(rows()[0].querySelector('[role="status"]')).toBeNull();
      expect(container.textContent).toContain("Q4 review plan");
      expect(container.textContent).not.toContain("Quarterly review");
      expect(container.querySelector('[role="alert"]')).toBeNull();
    });

    it("shows a short inline error, keeps the old title, and allows a retry", async () => {
      const regenerateTitle = vi
        .fn<(id: string) => Promise<RegenerateOutcome>>()
        .mockResolvedValueOnce({ status: "refused", reason: "no-binary" })
        .mockRejectedValueOnce(new Error("disk full"));
      await mount({ regenerateTitle });
      await openMenu();
      await act(async () => item("Regenerate title").click());
      await flush();
      const alert = rows()[0].querySelector('[role="alert"]')!;
      expect(alert.textContent).toContain("Claude Code was not found");
      expect(container.textContent).toContain("Quarterly review");
      await openMenu();
      await act(async () => item("Regenerate title").click());
      await flush();
      expect(rows()[0].querySelector('[role="alert"]')!.textContent).toContain("disk full");
      await act(async () => button(rows()[0], "Dismiss").click());
      expect(rows()[0].querySelector('[role="alert"]')).toBeNull();
      expect(regenerateTitle).toHaveBeenCalledTimes(2);
    });

    it("asks before replacing a title the user chose, and Cancel does nothing", async () => {
      chats = chats.map((c) => (c.chatId === "alpha" ? { ...c, titleSource: "user" } : c));
      const regenerateTitle = vi.fn(async () => done("alpha", "Auto words"));
      await mount({ regenerateTitle });
      await openMenu();
      await act(async () => item("Regenerate title").click());
      expect(regenerateTitle).not.toHaveBeenCalled();
      expect(rows()[0].textContent).toContain("Replace your title?");
      await act(async () => button(rows()[0], "Cancel").click());
      expect(rows()[0].textContent).not.toContain("Replace your title?");
      await openMenu();
      await act(async () => item("Regenerate title").click());
      await act(async () => button(rows()[0], "Replace").click());
      await flush();
      expect(regenerateTitle).toHaveBeenCalledTimes(1);
    });

    it("does not ask for an automatic or placeholder title", async () => {
      const regenerateTitle = vi.fn(async () => done("beta", "Shopping list"));
      await mount({ regenerateTitle });
      const beta = rows().find((r) => r.dataset.agentHistoryRow === "beta")!;
      await openMenu(beta);
      await act(async () => item("Regenerate title").click());
      await flush();
      expect(regenerateTitle).toHaveBeenCalledWith("beta");
      expect(container.textContent).not.toContain("Replace your title?");
    });

    it("is disabled for a chat with nothing to title", async () => {
      chats = chats.map((c) => (c.chatId === "alpha" ? { ...c, turnCount: 0 } : c));
      const regenerateTitle = vi.fn(async () => done("alpha", "x"));
      await mount({ regenerateTitle });
      await openMenu();
      const entry = item("Regenerate title");
      expect(entry.disabled).toBe(true);
      expect(entry.title).toMatch(/no reply/);
      await act(async () => entry.click());
      expect(regenerateTitle).not.toHaveBeenCalled();
      // the keyboard skips it
      expect(document.activeElement).toBe(item("Resume"));
    });

    it("guards a double click: one call per chat", async () => {
      chats = chats.map((c) => (c.chatId === "alpha" ? { ...c, titleSource: "user" } : c));
      const d = deferred();
      const regenerateTitle = vi.fn(() => d.promise);
      await mount({ regenerateTitle });
      await openMenu();
      await act(async () => item("Regenerate title").click());
      const replace = button(rows()[0], "Replace");
      await act(async () => {
        replace.click();
        replace.click();
      });
      expect(regenerateTitle).toHaveBeenCalledTimes(1);
      await act(async () => d.resolve(done("alpha", "Once")));
      await flush();
    });
  });

  describe("Move to server", () => {
    const registerHost = (
      hasHost: () => boolean,
      moveToServer = vi.fn(async () => ({ markdown: "# moved", epoch: 1 })),
    ) => {
      const remove = agentRemoteChatContributions.add("test.remote-chats", {
        owner: "test",
        id: "test.remote-chats",
        remoteChat: () => null,
        hasHost,
        canMoveChat: ({ owner }: { chatId: string; owner: string | null }) =>
          owner !== "host-device",
        moveTarget: async () => ({
          ownerDeviceId: "host-device",
          state: "remote-online" as const,
          follow: vi.fn(async () => () => {}),
          viewCard: vi.fn(async () => null),
          answerCard: vi.fn(async () => ({ state: "taken" as const })),
          enterSecret: vi.fn(async () => {}),
          send: vi.fn(async () => ({ state: "taken" as const })),
          cancelSend: vi.fn(async () => true),
          fileStamps: vi.fn(async () => []),
          picture: vi.fn(async () => "data:image/png;base64,AA=="),
          read: vi.fn(async () => ({ markdown: "", summary: {} })),
          action: vi.fn(async () => ({})),
          takeOver: vi.fn(async () => ({ markdown: "", epoch: 1 })),
          cancelTakeOver: vi.fn(async () => true),
          moveToServer,
        }),
      });
      return { remove, moveToServer };
    };
    const menuLabels = () =>
      [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].map(
        (b) => b.textContent,
      );
    const openRowMenu = async () =>
      act(async () =>
        rows()[0].querySelector<HTMLButtonElement>('button[aria-label="More actions"]')!.click(),
      );

    it("re-evaluates Move to server when the host list changes", async () => {
      let hasHost = false;
      const { remove } = registerHost(() => hasHost);
      try {
        await mount();
        await openRowMenu();
        expect(menuLabels()).not.toContain("Move to server");
        await act(async () =>
          document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })),
        );
        hasHost = true;
        await act(async () => notifyRemoteHostsChanged());
        await flush();
        await openRowMenu();
        expect(menuLabels()).toContain("Move to server");
      } finally {
        remove();
      }
    });

    it("hides Move to server on a chat owned by another device or host", async () => {
      chats = [
        mk("hosted", { title: "Hosted", owner: "host-device", updatedAt: NOW }),
        mk("local", { title: "Local", updatedAt: NOW - 1 }),
      ];
      const { remove } = registerHost(() => true);
      try {
        await mount();
        await openRowMenu();
        expect(menuLabels()).not.toContain("Move to server");
        await act(async () =>
          document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })),
        );
        const local = rows().find((r) => r.dataset.agentHistoryRow === "local")!;
        await act(async () =>
          local.querySelector<HTMLButtonElement>('button[aria-label="More actions"]')!.click(),
        );
        expect(menuLabels()).toContain("Move to server");
      } finally {
        remove();
      }
    });

    it("each moving chat keeps its own busy state until its own move ends", async () => {
      chats = [mk("a", { updatedAt: NOW }), mk("b", { updatedAt: NOW - 1 })];
      const ends: Record<string, () => void> = {};
      const { remove } = registerHost(
        () => true,
        vi.fn(
          (chatId?: string) =>
            new Promise<{ markdown: string; epoch: number }>((r) => {
              ends[chatId!] = () => r({ markdown: "# moved", epoch: 1 });
            }),
        ) as never,
      );
      const moveItem = async (row: number) => {
        await act(async () =>
          document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })),
        );
        await act(async () =>
          rows()
            [row].querySelector<HTMLButtonElement>('button[aria-label="More actions"]')!
            .click(),
        );
        return [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find((b) =>
          b.textContent?.includes("Move to server"),
        )!;
      };
      try {
        await mount();
        await pick(rows()[0], "Move to server");
        await pick(rows()[1], "Move to server");
        await vi.waitFor(() => expect(Object.keys(ends)).toHaveLength(2));
        expect((await moveItem(0)).disabled).toBe(true);
        await act(async () => ends.a!());
        await vi.waitFor(async () => {
          await flush();
          expect((await moveItem(0)).disabled).toBe(false);
        });
        expect((await moveItem(1)).disabled).toBe(true);
        await act(async () => ends.b!());
        await flush();
      } finally {
        remove();
      }
    });

    it("a declined move says why once, in this list, whichever of its two answers lands first", async () => {
      const why = "The chat stays here.";
      for (const eventFirst of [true, false]) {
        const told: boolean[] = [];
        const tell = () => told.push(notifyChatReturned("alpha", why));
        const { remove } = registerHost(
          () => true,
          vi.fn(async () => {
            if (eventFirst) tell();
            throw new Error(why);
          }),
        );
        try {
          await mount();
          // not a move of this list: said elsewhere
          expect(notifyChatReturned("alpha", why)).toBe(false);
          expect(container.textContent).not.toContain(why);
          await pick(rows()[0], "Move to server");
          await flush();
          if (!eventFirst) await act(async () => void tell());
          expect(told).toEqual([true]);
          expect(container.textContent!.split(why)).toHaveLength(2);
        } finally {
          remove();
          await act(async () => root.render(<></>));
        }
        expect(notifyChatReturned("alpha", why)).toBe(false);
      }
    });

    it("reloads the list after a successful move", async () => {
      let listCalls = 0;
      vi.mocked(client.list).mockImplementation(async () => {
        listCalls++;
        return chats;
      });
      const { remove, moveToServer } = registerHost(() => true);
      try {
        await mount();
        expect(listCalls).toBe(1);
        await pick(rows()[0], "Move to server");
        for (let i = 0; i < 5 && listCalls < 2; i++) await flush();
        expect(moveToServer).toHaveBeenCalledWith("alpha");
        expect(listCalls).toBe(2);
        expect(container.textContent).toContain("Moved");
      } finally {
        remove();
      }
    });
  });
});
