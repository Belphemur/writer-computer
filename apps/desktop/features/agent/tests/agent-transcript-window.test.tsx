// @vitest-environment jsdom
// Spec 3.5: the transcript mounts the last page of turns, older pages on demand; rendered Markdown
// is kept across remounts; a streaming message keeps its finished blocks; a chat tab has its own
// transcript state.
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

const hoisted = vi.hoisted(() => ({ blocks: vi.fn(), segment: vi.fn(), now: { value: 0 } }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => undefined) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: vi.fn() }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ ask: vi.fn(async () => true), open: vi.fn() }));
vi.mock("@tauri-apps/plugin-clipboard-manager", () => ({ writeText: vi.fn() }));
vi.mock("@tauri-apps/plugin-store", () => ({
  load: vi.fn(async () => ({ get: async () => undefined, set: async () => {} })),
}));
vi.mock("@features/agent/web/lib/markdown", async (orig) => {
  const real = await orig<typeof import("@features/agent/web/lib/markdown")>();
  return {
    ...real,
    renderAgentMarkdownBlocks: (...a: Parameters<typeof real.renderAgentMarkdownBlocks>) => {
      hoisted.blocks();
      return real.renderAgentMarkdownBlocks(...a);
    },
  };
});
vi.mock("@features/agent/web/lib/timeline", async (orig) => {
  const real = await orig<typeof import("@features/agent/web/lib/timeline")>();
  return {
    ...real,
    segmentTurn: (...a: Parameters<typeof real.segmentTurn>) => {
      hoisted.segment();
      return real.segmentTurn(...a);
    },
  };
});

import { AssistantText, resetLiveBlocks } from "@features/agent/web/components/assistant-text";
import { AgentPane } from "@features/agent/web/components/agent-pane";
import {
  renderUserMessageCached,
  resetUserMessageCache,
} from "@features/agent/web/components/message-text";
import { revealSubagentCard } from "@features/agent/web/components/subagent-card";
import { Transcript } from "@features/agent/web/components/transcript";
import { chatFromNote } from "@features/agent/web/lib/chat-from-note";
import {
  markdownBlockCache,
  renderAgentMarkdown,
  renderAgentMarkdownBlocks,
} from "@features/agent/web/lib/markdown";
import { createMockAgentClient, type Goldens } from "@features/agent/web/lib/mock-client";
import type { Chat, TextBlock } from "@features/agent/web/lib/transcript";
import {
  LIVE_TURNS,
  PAGE_TURNS,
  TEXT_BUDGET,
  initialStart,
  pageStart,
} from "@features/agent/web/lib/transcript-window";
import {
  configureAgentRuntimeForTests,
  useAgentStore,
} from "@features/agent/web/stores/agent-store";
import { useChatFamilyStore } from "@features/agent/web/stores/chat-family-store";
import { usePaneStore } from "@features/agent/web/stores/pane-store";
import { useWorkspaceStore } from "@/stores/workspace-store";
import { goldens } from "@features/agent/tests/helpers/agent-goldens";
import { H1_SHAPE, bigChatDoc, type BigChatShape } from "./support/big-chat-fixture";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const SMALL: BigChatShape = {
  ...H1_SHAPE,
  pasteTurn: -1,
  pasteCols: 0,
  answerParagraphs: 1,
  answerTables: 0,
  toolsPerTurn: 0,
};
const chatOf = (turns: number, id = "c1", shape: Partial<BigChatShape> = {}): Chat =>
  chatFromNote(bigChatDoc({ ...SMALL, ...shape, turns }, id), { projectPath: null });

let container: HTMLElement;
let root: Root;
const q = (sel: string) => container.querySelector<HTMLElement>(sel);
const qa = (sel: string) => [...container.querySelectorAll<HTMLElement>(sel)];
const turns = () => qa("[data-agent-turn]");

beforeEach(() => {
  markdownBlockCache.reset();
  resetLiveBlocks();
  resetUserMessageCache();
  hoisted.blocks.mockClear();
  hoisted.segment.mockClear();
  (globalThis as { ResizeObserver?: unknown }).ResizeObserver = class {
    observe() {}
    unobserve() {}
    disconnect() {}
  };
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.restoreAllMocks();
});

// ---------------------------------------------------------------------------------------------
describe("the window of turns", () => {
  const fake = (n: number, size = 10) =>
    Array.from({ length: n }, () => ({ user: { text: "x".repeat(size) }, blocks: [] })) as never;

  it("is the last page of turns, and pages walk back from a given end", () => {
    expect(initialStart(fake(5))).toBe(0);
    expect(initialStart(fake(50))).toBe(50 - PAGE_TURNS);
    expect(pageStart(fake(50), 30)).toBe(30 - PAGE_TURNS);
    expect(pageStart(fake(50), 10)).toBe(0);
    expect(initialStart(fake(0))).toBe(0);
  });

  it("stops at the text budget, taking at least one whole turn", () => {
    const heavy = fake(10, TEXT_BUDGET / 3);
    expect(10 - initialStart(heavy)).toBe(3);
    expect(10 - initialStart(fake(10, TEXT_BUDGET * 2))).toBe(1);
  });
});

// ---------------------------------------------------------------------------------------------
describe("the transcript mounts a page", () => {
  it("a 300-turn chat mounts one page; every finished turn but the last few is deferred", () => {
    act(() => root.render(<Transcript chat={chatOf(300)} />));
    expect(turns()).toHaveLength(PAGE_TURNS);
    expect(q("[data-agent-earlier]")!.textContent).toBe(`${300 - PAGE_TURNS} earlier turns`);
    const deferred = turns().filter((t) => t.style.contentVisibility === "auto");
    // the last turns are live, the two under the "earlier" line are drawn in full
    expect(deferred).toHaveLength(PAGE_TURNS - LIVE_TURNS - 2);
    expect(turns().at(-1)!.style.contentVisibility).toBe("");
    expect(turns()[0]!.style.contentVisibility).toBe("");
    expect(turns()[1]!.style.contentVisibility).toBe("");
    expect(turns()[2]!.style.contentVisibility).toBe("auto");
  });

  it("a short chat has no line above it", () => {
    act(() => root.render(<Transcript chat={chatOf(8)} />));
    expect(turns()).toHaveLength(8);
    expect(q("[data-agent-earlier]")).toBeNull();
  });

  it("a page above is mounted on demand and nothing mounted is rebuilt", () => {
    act(() => root.render(<Transcript chat={chatOf(60)} />));
    const lastBefore = turns().at(-1)!;
    act(() => q("[data-agent-earlier]")!.click());
    expect(turns()).toHaveLength(2 * PAGE_TURNS);
    expect(turns().at(-1)).toBe(lastBefore);
    act(() => q("[data-agent-earlier]")!.click());
    expect(turns()).toHaveLength(60);
    expect(q("[data-agent-earlier]")).toBeNull();
  });

  it("the line above the first turn asks for the next page when it nears the top", () => {
    const watching: { cb: (e: { isIntersecting: boolean }[]) => void; el: Element }[] = [];
    (globalThis as { IntersectionObserver?: unknown }).IntersectionObserver = class {
      cb: (e: { isIntersecting: boolean }[]) => void;
      constructor(cb: (e: { isIntersecting: boolean }[]) => void) {
        this.cb = cb;
      }
      observe(el: Element) {
        watching.push({ cb: this.cb, el });
      }
      unobserve() {}
      disconnect() {}
    };
    try {
      act(() => root.render(<Transcript chat={chatOf(70)} />));
      const line = watching.find((w) => w.el === q("[data-agent-earlier]"))!;
      act(() => line.cb([{ isIntersecting: false }]));
      expect(turns()).toHaveLength(PAGE_TURNS);
      act(() => line.cb([{ isIntersecting: true }]));
      expect(turns()).toHaveLength(2 * PAGE_TURNS);
    } finally {
      delete (globalThis as { IntersectionObserver?: unknown }).IntersectionObserver;
    }
  });

  it("keeps the first visible turn where it was and does not pin to the bottom", () => {
    act(() => root.render(<Transcript chat={chatOf(60)} />));
    const scroller = q("[data-agent-transcript]")!;
    let top = 5;
    Object.defineProperty(scroller, "scrollHeight", { configurable: true, get: () => 100_000 });
    Object.defineProperty(scroller, "clientHeight", { configurable: true, get: () => 500 });
    Object.defineProperty(scroller, "scrollTop", {
      configurable: true,
      get: () => top,
      set: (v: number) => {
        top = v;
      },
    });
    // layout of a document: every turn is 100px tall, the first one starts at the content's top
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (
      this: HTMLElement,
    ) {
      const i = turns().indexOf(this);
      const y = (i < 0 ? 0 : i * 100) - top;
      return { top: y, bottom: y + 100, left: 0, right: 0, width: 0, height: 100 } as DOMRect;
    });
    // the user scrolled up a little: not at the bottom, so not stuck
    act(() => {
      scroller.dispatchEvent(new WheelEvent("wheel", { deltaY: -50 }));
    });
    act(() => q("[data-agent-earlier]")!.click());
    // the turn that was first (now index 20) is back at the same offset: scrollTop moved by 20 turns
    expect(top).toBe(5 + PAGE_TURNS * 100);
    expect(top).not.toBe(100_000);
  });

  it("the card of a sub-agent run in an older page: its page is mounted, then the card is scrolled to", async () => {
    const chat = chatOf(60, "c-reveal");
    chat.turns[3] = { ...chat.turns[3]!, subagents: { call1: {} as never } };
    useAgentStore.setState({ chats: { [chat.chatId]: chat } });
    act(() => root.render(<Transcript chat={chat} />));
    expect(turns()).toHaveLength(PAGE_TURNS);
    // the card of a run is part of its turn: it appears when that turn is mounted
    const card = document.createElement("div");
    card.setAttribute("data-agent-subagent", "call1");
    const head = document.createElement("button");
    head.setAttribute("data-agent-subagent-head", "");
    card.append(head);
    const observer = new MutationObserver(() => {
      if (turns().length >= 60 - 3 && !card.isConnected) turns()[0]!.append(card);
    });
    observer.observe(container, { childList: true, subtree: true });
    const scroll = vi.fn();
    Element.prototype.scrollIntoView = scroll;
    let done!: Promise<void>;
    // act flushes React when its callback returns: the reveal waits for that commit, so it is
    // started inside and awaited after
    await act(async () => {
      done = revealSubagentCard(chat.chatId, "call1");
    });
    await act(async () => done);
    observer.disconnect();
    expect(turns().length).toBeGreaterThanOrEqual(60 - 3);
    expect(card.isConnected).toBe(true);
    expect(document.activeElement).toBe(head);
    delete (Element.prototype as { scrollIntoView?: unknown }).scrollIntoView;
    expect(scroll).not.toHaveBeenCalled(); // the transcript's own scroller moves, never the DOM scrollIntoView
  });
});

// ---------------------------------------------------------------------------------------------
describe("rendered Markdown is kept", () => {
  const block = (text: string, id = "text:m:0", final = true): TextBlock => ({
    kind: "text",
    id,
    messageId: "m",
    blockIndex: 0,
    text,
    final,
  });

  it("a finished block renders no Markdown again after a remount", () => {
    const b = block("# Title\n\n| a | b |\n| - | - |\n| 1 | 2 |\n");
    act(() => root.render(<AssistantText block={b} />));
    const html = container.innerHTML;
    expect(hoisted.blocks).toHaveBeenCalledTimes(1);
    act(() => root.render(<div />));
    act(() => root.render(<AssistantText block={b} />));
    expect(hoisted.blocks).toHaveBeenCalledTimes(1);
    expect(container.innerHTML).toBe(html);
  });

  it("a user message is rendered once per (text, refs)", () => {
    const first = renderUserMessageCached("hello **there**", []);
    expect(renderUserMessageCached("hello **there**", [])).toBe(first);
    expect(renderUserMessageCached("hello **there**", [{ kind: "note", path: "A.md" }])).not.toBe(
      first,
    );
  });

  it("a table is drawn in a scrolling box and blocks come one by one", () => {
    const parts = renderAgentMarkdownBlocks("para\n\n| a |\n| - |\n| 1 |\n\nend");
    expect(parts).toHaveLength(3);
    expect(parts[1]).toMatch(/^<div class="agent-md-table" data-md="#\d+-\d+"><table>/);
    expect(renderAgentMarkdown("para\n\n| a |\n| - |\n| 1 |\n\nend")).toBe(parts.join(""));
  });

  it("a growing last block is not cached; the finished block above it keeps hitting", () => {
    const fixed = "A paragraph that does not change while the fence below grows.";
    for (let i = 0; i < 700; i++) {
      renderAgentMarkdownBlocks(`${fixed}\n\n\`\`\`\n${"line of code\n".repeat(i + 1)}`);
    }
    const { entries, chars } = markdownBlockCache.stats();
    expect(entries).toBeLessThanOrEqual(2);
    expect(chars).toBeLessThan(1000);
    // the paragraph was rendered once: the same pass again finds it
    markdownBlockCache.reset();
    renderAgentMarkdownBlocks(`${fixed}\n\n\`\`\`\nx`);
    expect(markdownBlockCache.stats().entries).toBe(1);
  });

  it("least recently used blocks are dropped by characters, a hit refreshes", () => {
    const big = (n: number) => `${"w".repeat(900_000)} ${n}\n\nend`;
    renderAgentMarkdownBlocks(`keep me\n\nend`);
    for (let i = 0; i < 8; i++) {
      renderAgentMarkdownBlocks(`keep me\n\nend`); // a hit keeps it fresh
      renderAgentMarkdownBlocks(big(i));
    }
    const { chars } = markdownBlockCache.stats();
    expect(chars).toBeLessThanOrEqual(4_000_000 + 1_000_000);
    const hits = markdownBlockCache.stats().hits;
    renderAgentMarkdownBlocks(`keep me\n\nend`);
    expect(markdownBlockCache.stats().hits).toBe(hits + 1); // still there after the big ones passed
  });

  it("a streaming message keeps the nodes of its finished blocks (200 deltas)", () => {
    const base = "| a | b |\n| - | - |\n| 1 | 2 |\n\nThe tail";
    // each pass is past the 120 ms throttle
    vi.spyOn(Date, "now").mockImplementation(() => (hoisted.now.value += 130));
    act(() => root.render(<AssistantText block={block(base, "text:s:0", false)} />));
    const table = q("table")!;
    for (let i = 0; i < 200; i++) {
      act(() =>
        root.render(
          <AssistantText block={block(`${base} ${"word ".repeat(i)}`, "text:s:0", false)} />,
        ),
      );
    }
    expect(q("table")).toBe(table);
    expect(q("[data-agent-text]")!.textContent).toContain("word word word");
    // the final pass replaces the tail only
    act(() => root.render(<AssistantText block={block(`${base} done`, "text:s:0", true)} />));
    expect(q("table")).toBe(table);
    expect(q("[data-agent-text]")!.textContent).toContain("The tail done");
  });
});

// ---------------------------------------------------------------------------------------------
describe("a delta renders one turn", () => {
  it("only the running turn is rendered again for a 50-turn chat", () => {
    const chat = chatOf(50);
    act(() => root.render(<Transcript chat={chat} />));
    hoisted.segment.mockClear();
    const turnsNext = chat.turns.slice();
    const lastTurn = turnsNext[49]!;
    turnsNext[49] = { ...lastTurn, blocks: [...lastTurn.blocks] };
    act(() => root.render(<Transcript chat={{ ...chat, turns: turnsNext }} />));
    expect(hoisted.segment).toHaveBeenCalledTimes(1);
  });
});

// ---------------------------------------------------------------------------------------------
describe("each chat tab has its own transcript", () => {
  it("a card expanded in one chat is not expanded in the next", () => {
    const withChanges = (id: string) => {
      const chat = chatOf(1, id);
      chat.turns[0] = {
        ...chat.turns[0]!,
        changes: {
          turnId: "t1",
          files: Array.from({ length: 6 }, (_, i) => ({
            path: `N/${i}.md`,
            status: "modified" as const,
            added: 1,
            removed: 0,
          })),
        },
      };
      return chat;
    };
    configureAgentRuntimeForTests(
      createMockAgentClient({ goldens: goldens as unknown as Goldens, delayMs: 0 }),
    );
    const a = withChanges("chat-a");
    const b = withChanges("chat-b");
    useAgentStore.setState(useAgentStore.getInitialState(), true);
    useChatFamilyStore.setState({ byId: {} });
    useWorkspaceStore.setState({ root: "/ws" });
    usePaneStore.getState().setOpen(true);
    useAgentStore.setState({
      chats: { [a.chatId]: a, [b.chatId]: b },
      order: [a.chatId, b.chatId],
      activeChatId: a.chatId,
      view: "chat",
    });
    act(() => root.render(<AgentPane />));
    const header = () => q("[data-agent-changes] button[aria-expanded]")!;
    expect(header().getAttribute("aria-expanded")).toBe("false");
    act(() => header().click());
    expect(header().getAttribute("aria-expanded")).toBe("true");
    act(() => useAgentStore.getState().selectChat(b.chatId));
    expect(header().getAttribute("aria-expanded")).toBe("false");
  });
});

// ---------------------------------------------------------------------------------------------
describe("a table at the end of a message keeps no bottom margin", () => {
  it("no rule that gives the table box a margin is stronger than the first/last-child reset", () => {
    const css = readFileSync(
      join(dirname(fileURLToPath(import.meta.url)), "../../../src/App.css"),
      "utf8",
    );
    const rules = [...css.matchAll(/([^{}]+)\{([^{}]*)\}/g)];
    // classes and pseudo-classes outside :where( ), the part of the specificity the box rules differ in
    const weight = (sel: string) =>
      (sel.replace(/:where\([^)]*\)/g, "").match(/\.[\w-]+|:(?!:)[\w-]+/g) ?? []).length;
    const reset = rules.find((r) => r[1]!.trim() === ".agent-markdown > :last-child")!;
    const resetWeight = weight(reset[1]!);
    const boxRules = rules.filter(
      (r) => r[1]!.includes("agent-md-table") && /(^|[;\s])margin(-bottom|-top)?:/.test(r[2]!),
    );
    expect(boxRules.length).toBeGreaterThan(0);
    for (const r of boxRules) {
      for (const sel of r[1]!.split(",")) {
        if (!sel.includes("agent-md-table") || sel.includes("> table")) continue;
        expect(weight(sel), sel).toBeLessThan(resetWeight);
      }
    }
  });
});

// ---------------------------------------------------------------------------------------------
describe("the open trace", () => {
  it("drops a stale trace and ignores another chat's marks", async () => {
    const lines: string[] = [];
    const { logger } = await import("@/lib/logger");
    vi.spyOn(logger, "log").mockImplementation((level, source, message) => {
      if (source === "agent-open") lines.push(`${level}:${message}`);
    });
    const trace = await import("@features/agent/web/lib/open-trace");
    const clock = vi.spyOn(performance, "now");
    clock.mockReturnValue(0);
    trace.beginOpenTrace("a", "switch");
    trace.markOpen("b", "commit"); // another chat: ignored
    trace.finishOpenTrace("b");
    expect(lines).toHaveLength(0);
    // an empty chat never draws a transcript: a mark minutes later finds the trace expired
    clock.mockReturnValue(5 * 60_000);
    trace.markOpen("a", "commit");
    trace.finishOpenTrace("a");
    expect(lines).toHaveLength(0);
    // a trace that paints is logged once, at info when slow
    clock.mockReturnValue(10);
    trace.beginOpenTrace("c", "open");
    trace.markOpen("c", "commit", 7);
    clock.mockReturnValue(1510);
    trace.finishOpenTrace("c");
    expect(lines).toEqual(["info:open: 1500ms to first paint (commit 0ms), 7 turns"]);
    trace.finishOpenTrace("c"); // once
    expect(lines).toHaveLength(1);
  });
});
