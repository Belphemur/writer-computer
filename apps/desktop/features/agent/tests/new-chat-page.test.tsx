// @vitest-environment jsdom
// The new chat page (spec "New chat page", ADR 2026-12-01 "start a chat from a project welcome
// page"): heading and project chip, the composer centred then docked, the project's last 14 days
// of chats, and the project-scoped chat search over the one content search.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

const h = vi.hoisted(() => ({
  indexSearch: vi.fn(),
  openChatNote: vi.fn(async () => {}),
}));
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => undefined) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: vi.fn() }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ ask: vi.fn(async () => true), open: vi.fn() }));
vi.mock("@tauri-apps/plugin-clipboard-manager", () => ({ writeText: vi.fn() }));
vi.mock("@tauri-apps/plugin-store", () => ({
  load: vi.fn(async () => ({ get: async () => undefined, set: async () => {} })),
}));
vi.mock("@/lib/tauri", () => ({
  fuzzySearch: vi.fn(async () => []),
  resolveWikiLinkTarget: vi.fn(),
  recentLogErrors: vi.fn(async () => []),
  openLogFolder: vi.fn(),
}));
vi.mock("@/lib/content-search", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/content-search")>()),
  indexSearch: h.indexSearch,
}));
vi.mock("@features/agent/web/service", () => ({
  agentChatsService: { openChatNote: h.openChatNote, openChat: vi.fn() },
  agentContextService: {},
}));

import { AgentPane } from "@features/agent/web/components/agent-pane";
import { EmptyState } from "@features/agent/web/components/empty-state";
import { NewChatRecent } from "@features/agent/web/components/new-chat-recent";
import { FIXTURE_ID, registerFixtureBackend } from "@features/agent/tests/helpers/fixture-backend";
import {
  typeInComposer,
  composerView,
  pressKey,
} from "@features/agent/tests/helpers/agent-composer";
import { goldens } from "@features/agent/tests/helpers/agent-goldens";
import chatsFolders from "@shared/chats-folders.json";
import { chatsFolderOf, RECENT_CHAT_DAYS } from "@features/agent/web/lib/chat-history";
import type { ChatSummary } from "@features/agent/web/lib/events";
import { createMockAgentClient, type Goldens } from "@features/agent/web/lib/mock-client";
import type { ProjectDetail } from "@features/agent/web/lib/project-client";
import {
  configureAgentRuntimeForTests,
  useAgentStore,
} from "@features/agent/web/stores/agent-store";
import { useChatFamilyStore } from "@features/agent/web/stores/chat-family-store";
import { AGENT_PANE_DEFAULT_WIDTH, usePaneStore } from "@features/agent/web/stores/pane-store";
import { useProjectsStore } from "@features/agent/web/stores/projects-store";
import { useWorkspaceStore } from "@/stores/workspace-store";
import { dispatchMouse } from "@tests/helpers/events";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
void FIXTURE_ID;
void registerFixtureBackend;

const DAY = 24 * 60 * 60 * 1000;
const NOW = Date.UTC(2026, 11, 1, 12);
const ACME = "Projects/Acme";
const OTHER = "Projects/Other";
const mk = (id: string, over: Partial<ChatSummary> = {}): ChatSummary => ({
  chatId: id,
  path: `${ACME}/.chats/${id}.md`,
  title: id,
  projectPath: ACME,
  sessionId: id,
  createdAt: NOW - 30 * DAY,
  updatedAt: NOW - DAY,
  turnCount: 1,
  archived: false,
  pinned: false,
  titleSource: "none",
  ...over,
});
const project = (path: string, name: string) => ({ path, name }) as unknown as ProjectDetail;

let container: HTMLElement;
let root: Root;
const $ = (sel: string) => container.querySelector<HTMLElement>(sel);
const $$ = (sel: string) => [...container.querySelectorAll<HTMLElement>(sel)];
const flush = () => act(async () => {});
const rowIds = () => $$("[data-agent-recent-row]").map((r) => r.dataset.agentRecentRow);

function setChats(list: ChatSummary[]) {
  useChatFamilyStore.setState({ byId: Object.fromEntries(list.map((c) => [c.chatId, c])) });
}

beforeEach(() => {
  h.indexSearch.mockReset();
  useWorkspaceStore.setState({ isIndexing: false, indexFailed: false });
  h.openChatNote.mockClear();
  useWorkspaceStore.setState({ root: "/v/Vault" });
  useProjectsStore.setState({
    projects: [project(ACME, "Acme roadmap"), project(OTHER, "Other")],
    loadedRoot: "/v/Vault",
  });
  setChats([]);
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.useRealTimers();
});

describe("new chat page: heading and chip", () => {
  beforeEach(() => {
    configureAgentRuntimeForTests(
      createMockAgentClient({ goldens: goldens as unknown as Goldens, delayMs: 0 }),
    );
    useAgentStore.setState({ chats: {}, order: [], activeChatId: null, drafts: {}, view: "chat" });
  });

  it("names the vault without a project, and the project with one", async () => {
    const id = useAgentStore.getState().newChat(null);
    await act(async () => root.render(<EmptyState chatId={id} />));
    expect($("h2")!.textContent).toBe("Welcome");
    expect($("[data-agent-empty]")!.textContent).toContain("You're starting a chat in");
    expect($("[data-agent-project-slot] button")!.textContent).toBe("Vault");
    act(() => {
      void useAgentStore.getState().newChat(ACME);
    });
    await flush();
    expect($("[data-agent-project-slot] button")!.textContent).toBe("Acme roadmap");
  });

  it("the chip switches this chat's project and the recent list follows", async () => {
    setChats([mk("a1"), mk("o1", { projectPath: OTHER, path: `${OTHER}/.chats/o1.md` })]);
    useAgentStore.getState().newChat(ACME);
    function Page() {
      const chat = useAgentStore((s) => s.chats[s.activeChatId!]!);
      return (
        <>
          <EmptyState chatId={chat.chatId} />
          <NewChatRecent projectPath={chat.projectPath} now={() => NOW} />
        </>
      );
    }
    await act(async () => root.render(<Page />));
    expect(rowIds()).toEqual(["a1"]);
    const draftId = useAgentStore.getState().activeChatId!;
    act(() => useAgentStore.getState().setDraft(draftId, { text: "my draft" }));
    const chip = $("[data-agent-project-slot] button")!;
    act(() => chip.click());
    // the popover is portalled out of the page's scroller (design.md section 4)
    expect(container.querySelector("[role=listbox]")).toBeNull();
    expect(
      document.body.querySelector("[role=dialog][aria-label=Projects] [role=listbox]"),
    ).not.toBeNull();
    const option = [...document.body.querySelectorAll<HTMLElement>("[role=option]")].find((o) =>
      o.textContent!.includes("Other"),
    )!;
    act(() => {
      dispatchMouse(option, "mousedown");
    });
    await flush();
    const chats = useAgentStore.getState().chats;
    expect(Object.keys(chats)).toHaveLength(1); // the empty chat was re-targeted, not piled up
    expect(Object.values(chats)[0]!.projectPath).toBe(OTHER);
    expect(useAgentStore.getState().drafts[draftId]?.text).toBe("my draft"); // typed text survives
    expect($("[data-agent-project-slot] button")!.textContent).toBe("Other");
    expect(rowIds()).toEqual(["o1"]);
  });
});

describe("new chat page: recent chats", () => {
  const render = (projectPath: string | null = ACME) =>
    act(async () => root.render(<NewChatRecent projectPath={projectPath} now={() => NOW} />));

  it("lists the project's chats of the last 14 days, newest first, nested, with the running dot", async () => {
    expect(RECENT_CHAT_DAYS).toBe(14);
    setChats([
      mk("old", { updatedAt: NOW - 15 * DAY }),
      mk("edge", { updatedAt: NOW - 13 * DAY }),
      mk("newest", { updatedAt: NOW - 1000, pinned: false }),
      mk("child", { parentId: "newest", updatedAt: NOW - 2000 }),
      mk("mid", { updatedAt: NOW - 3 * DAY }),
      mk("archived", { archived: true }),
      mk("elsewhere", { projectPath: OTHER }),
      mk("vault", { projectPath: null }),
    ]);
    useAgentStore.setState({
      chats: { newest: { chatId: "newest", state: "running" } as never },
    });
    await render();
    expect(rowIds()).toEqual(["newest", "child", "mid", "edge"]);
    const depth = (id: string) => $(`[data-agent-recent-row=${id}]`)!.dataset.agentBranchDepth;
    expect(depth("newest")).toBeUndefined();
    expect(depth("child")).toBe("1");
    expect($("[data-agent-recent-row=newest] [data-agent-running]")).not.toBeNull();
    expect($("[data-agent-recent-row=mid] [data-agent-running]")).toBeNull();
    expect($("[data-agent-recent-row=mid]")!.textContent).toContain("3 days ago");
    expect($("[data-agent-recent-empty]")).toBeNull();
    expect(container.textContent).not.toMatch(/Show all/);
    useAgentStore.setState({ chats: {} });
  });

  it("shows the vault's own chats without a project", async () => {
    setChats([mk("v1", { projectPath: null }), mk("a1")]);
    await render(null);
    expect(rowIds()).toEqual(["v1"]);
  });

  it("says so when nothing was active in 14 days", async () => {
    setChats([mk("old", { updatedAt: NOW - 20 * DAY })]);
    await render();
    expect(rowIds()).toEqual([]);
    expect($("[data-agent-recent-empty]")!.textContent).toBe(
      "No chats in the last 14 days. Search to find older ones.",
    );
  });

  it("a row is a link: click opens in the pane, middle click a background tab", async () => {
    setChats([mk("a1")]);
    const open = vi.fn(async () => {});
    useAgentStore.setState({ openSavedChat: open });
    await render();
    const row = $("[data-agent-recent-row=a1] button")!;
    act(() => {
      dispatchMouse(row, "click", { button: 0 });
    });
    expect(open).toHaveBeenLastCalledWith("a1", { background: false });
    expect(dispatchMouse(row, "mousedown", { button: 1 }).defaultPrevented).toBe(true);
    act(() => {
      dispatchMouse(row, "auxclick", { button: 1 });
    });
    expect(open).toHaveBeenLastCalledWith("a1", { background: true });
  });
});

describe("new chat page: search", () => {
  const page = (hits: unknown[], total = hits.length) => ({ hits, total, truncated: false });
  const hit = (id: string, over: Record<string, unknown> = {}) => ({
    path: `${ACME}/.chats/${id}.md`,
    title: id,
    folder: `${ACME}/.chats`,
    kind: "chat",
    score: 1,
    snippets: [],
    stale: false,
    ...over,
  });
  async function mount() {
    vi.useFakeTimers();
    await act(async () => root.render(<NewChatRecent projectPath={ACME} now={() => NOW} />));
  }
  const input = () => $("input[type=search]") as HTMLInputElement;
  async function type(value: string) {
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(
        input(),
        value,
      );
      input().dispatchEvent(new Event("input", { bubbles: true }));
    });
  }
  const advance = (ms: number) => act(async () => void (await vi.advanceTimersByTimeAsync(ms)));
  const key = (k: string, init: KeyboardEventInit = {}) =>
    act(
      () =>
        void input().dispatchEvent(
          new KeyboardEvent("keydown", { key: k, bubbles: true, cancelable: true, ...init }),
        ),
    );
  const hitIds = () => $$("[data-agent-hit]").map((e) => e.dataset.agentHit!.split("/").pop());

  it("asks the one content search for chats under the project's chats folder, debounced", async () => {
    h.indexSearch.mockResolvedValue(page([]));
    await mount();
    await type("zeb");
    await type("zebra");
    await advance(100);
    expect(h.indexSearch).not.toHaveBeenCalled();
    await advance(100);
    expect(h.indexSearch).toHaveBeenCalledTimes(1);
    expect(h.indexSearch).toHaveBeenCalledWith(
      expect.objectContaining({ query: "zebra", folder: `${ACME}/.chats`, kinds: ["chat"] }),
    );
  });

  it("builds the scope from the shared vectors (Rust pins the same file)", () => {
    for (const v of chatsFolders.vectors) expect(chatsFolderOf(v.project)).toBe(v.folder);
  });

  it("finds a chat older than 14 days by its title, and the vault's search is scoped to .writer/chats", async () => {
    setChats([mk("ancient", { title: "Release checklist", updatedAt: NOW - 90 * DAY })]);
    h.indexSearch.mockResolvedValue(page([hit("ancient")]));
    await mount();
    expect(rowIds()).toEqual([]); // not in the 14 days
    await type("checklist");
    await advance(250);
    expect($$("[data-agent-hit]")[0]!.textContent).toContain("Release checklist");
    expect($$("[data-agent-hit]")[0]!.textContent).toContain("13 weeks ago");
    expect($("[data-agent-recent]")!.textContent).not.toContain("No chats in the last");
    await act(async () => root.render(<NewChatRecent projectPath={null} now={() => NOW} />));
    await advance(250);
    expect(h.indexSearch).toHaveBeenLastCalledWith(
      expect.objectContaining({ folder: ".writer/chats", kinds: ["chat"] }),
    );
  });

  it("drops a stale answer: the older query resolving last never shows", async () => {
    let resolveFirst!: (p: unknown) => void;
    h.indexSearch
      .mockImplementationOnce(() => new Promise((r) => (resolveFirst = r)))
      .mockResolvedValueOnce(page([hit("second")]));
    await mount();
    await type("one");
    await advance(250);
    await type("two");
    await advance(250);
    expect(hitIds()).toEqual(["second.md"]);
    await act(async () => resolveFirst(page([hit("first")])));
    expect(hitIds()).toEqual(["second.md"]);
  });

  it("highlights the matched words of a one-line snippet, and shows the count footer", async () => {
    h.indexSearch.mockResolvedValue(
      page([
        hit("a", {
          snippets: [{ line: 3, inFile: true, text: "the zebra crossing", ranges: [[4, 9]] }],
        }),
        hit("b"),
      ]),
    );
    await mount();
    await type("zebra");
    await advance(250);
    const marks = $$("[data-agent-hit-snippet] mark");
    expect(marks.map((m) => m.textContent)).toEqual(["zebra"]);
    expect($$("[data-agent-hit]")[1]!.querySelector("[data-agent-hit-snippet]")).toBeNull();
    expect($("[data-agent-search-footer]")!.textContent).toBe("2 chats · ↑↓ to move · ↵ open");
  });

  it("moves with the arrows, opens with Enter, clears with Escape", async () => {
    h.indexSearch.mockResolvedValue(page([hit("a"), hit("b")]));
    await mount();
    await type("xy");
    await advance(250);
    const selected = () =>
      $$("[role=option]").findIndex((o) => o.getAttribute("aria-selected") === "true");
    expect(selected()).toBe(0);
    await key("ArrowDown");
    expect(selected()).toBe(1);
    await key("ArrowDown");
    expect(selected()).toBe(0); // wraps
    await key("ArrowUp");
    expect(selected()).toBe(1);
    await key("Enter");
    expect(h.openChatNote).toHaveBeenLastCalledWith(`${ACME}/.chats/b.md`, { background: false });
    await key("Escape");
    expect(input().value).toBe("");
    expect($$("[data-agent-hit]")).toHaveLength(0);
  });

  it("a hit is a link: middle click opens a background tab", async () => {
    h.indexSearch.mockResolvedValue(page([hit("a")]));
    await mount();
    await type("ab");
    await advance(250);
    const el = $("[data-agent-hit]")!;
    act(() => {
      dispatchMouse(el, "click", { button: 0 });
    });
    expect(h.openChatNote).toHaveBeenLastCalledWith(`${ACME}/.chats/a.md`, { background: false });
    act(() => {
      dispatchMouse(el, "auxclick", { button: 1 });
    });
    expect(h.openChatNote).toHaveBeenLastCalledWith(`${ACME}/.chats/a.md`, { background: true });
  });

  it("says 'No chats match' for an empty answer", async () => {
    h.indexSearch.mockResolvedValue(page([]));
    await mount();
    await type("nothing");
    await advance(250);
    expect($("[data-agent-search-empty]")!.textContent).toBe("No chats match");
    expect($("[data-agent-search-footer]")).toBeNull();
  });
});

describe("new chat page: search availability", () => {
  const render = () =>
    act(async () => root.render(<NewChatRecent projectPath={ACME} now={() => NOW} />));
  const input = () => $("input[type=search]") as HTMLInputElement;

  it("disables the box while the vault indexes, keeps the list, and re-enables on index-ready", async () => {
    setChats([mk("a1")]);
    useWorkspaceStore.setState({ isIndexing: true });
    await render();
    expect(input().disabled).toBe(true);
    expect(input().placeholder).toBe("Search is ready once the vault is indexed");
    expect(rowIds()).toEqual(["a1"]);
    expect($("[data-agent-search-settings]")).not.toBeNull();
    expect(h.indexSearch).not.toHaveBeenCalled();
    // the `index:complete` handler flips the workspace store: no polling
    await act(async () => useWorkspaceStore.setState({ isIndexing: false }));
    expect(input().disabled).toBe(false);
    expect(input().placeholder).toBe("Search chats");
    expect($("[data-agent-search-settings]")).toBeNull();
    expect(rowIds()).toEqual(["a1"]);
  });

  it("disables the box when the index failed (it wins over indexing), with the status and a Settings link, list still shown", async () => {
    setChats([mk("a1")]);
    // a build still marked running when it failed: the failure wins
    useWorkspaceStore.setState({ isIndexing: true, indexFailed: true });
    await render();
    expect(input().disabled).toBe(true);
    expect(input().placeholder).toBe("Search is unavailable: the index failed");
    expect($("[data-agent-search-settings]")!.textContent).toBe("Search settings");
    expect(rowIds()).toEqual(["a1"]);
    expect(h.indexSearch).not.toHaveBeenCalled();
  });
});

describe("new chat page: layout in the pane", () => {
  let mock: ReturnType<typeof createMockAgentClient>;
  beforeEach(() => {
    mock = createMockAgentClient({ goldens: goldens as unknown as Goldens, delayMs: 0 });
    configureAgentRuntimeForTests(mock);
    usePaneStore.setState({ open: true, width: AGENT_PANE_DEFAULT_WIDTH });
    useAgentStore.setState({
      chats: {},
      order: [],
      activeChatId: null,
      drafts: {},
      queued: {},
      view: "chat",
      backend: "tauri",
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
    useWorkspaceStore.setState({ root: null });
  });

  it("centres the heading, composer and recent list in one scroller, then docks the composer", async () => {
    act(() => useAgentStore.getState().openPane());
    await act(async () => root.render(<AgentPane />));
    const body = $("[data-agent-chat-body]")!;
    expect(body.dataset.centered).toBe("true");
    expect(body.className).toContain("overflow-y-auto");
    // heading, composer, recent list: in this order, inside the one scroller
    const order = [...body.children].map((c) =>
      c.hasAttribute("data-agent-empty")
        ? "heading"
        : c.querySelector("[data-agent-composer]")
          ? "composer"
          : c.hasAttribute("data-agent-recent")
            ? "recent"
            : "other",
    );
    expect(order.filter((o) => o !== "other")).toEqual(["heading", "composer", "recent"]);
    // nothing else on the page scrolls
    const scrollers = $$("[data-agent-pane] *").filter(
      (e) => /\boverflow-y-auto\b/.test(e.className?.toString?.() ?? "") && e !== body,
    );
    expect(
      scrollers.filter((e) => body.contains(e) && !e.closest("[data-agent-composer-box]")),
    ).toEqual([]);
    expect(container.textContent).not.toMatch(
      /Summarize the note|Find notes related|Draft an outline/,
    );
    const composerBefore = $("[data-agent-composer-box]")!;

    typeInComposer(composerView(container), "hello");
    pressKey(composerView(container), "Enter");
    await act(async () => void (await new Promise((r) => setTimeout(r, 10))));
    const docked = $("[data-agent-chat-body]")!;
    expect(docked.dataset.centered).toBeUndefined();
    expect(docked.className).not.toContain("overflow-y-auto");
    expect($("[data-agent-recent]")).toBeNull();
    expect($("[data-agent-empty]")).toBeNull();
    // the composer stayed mounted: the same element, now the last block of the body
    expect($("[data-agent-composer-box]")).toBe(composerBefore);
  });

  it("keeps the binary card and the demo note, and drops the suggestions", async () => {
    useAgentStore.setState({
      backend: "mock",
      binaries: {
        claude: {
          found: false,
          path: null,
          version: null,
          source: null,
          searched: [],
          authenticated: false,
          account: null,
        } as never,
      },
    });
    act(() => useAgentStore.getState().openPane());
    await act(async () => root.render(<AgentPane />));
    expect($("[data-agent-binary-missing]")).not.toBeNull();
    expect($("[data-agent-demo]")).not.toBeNull();
    expect($("ul[aria-label=Suggestions]")).toBeNull();
  });
});
