// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => undefined) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: vi.fn() }));
vi.mock("@tauri-apps/plugin-store", () => ({
  load: vi.fn(async () => ({ get: async () => undefined, set: async () => {} })),
}));

import { Transcript } from "@features/agent/web/components/transcript";
import { SubagentTray } from "@features/agent/web/components/subagent-tray";
import { renderFinishedParts } from "@features/agent/web/components/assistant-text";
import { revealSubagentCard } from "@features/agent/web/components/subagent-card";
import { chatFromNote } from "@features/agent/web/lib/chat-from-note";
import {
  emptyMeta,
  foldAssistantEvents,
  parseChatNote,
  serializeChatNote,
  type ChatNoteDoc,
} from "@features/agent/web/lib/chat-note";
import type { AgentEvent, ToolOutcome } from "@features/agent/web/lib/events";
import { appendUserTurn, createChat, reduceEvents } from "@features/agent/web/lib/reduce";
import { selectionMarkdown } from "@features/agent/web/lib/selection-markdown";
import {
  MAX_SUBAGENT_SUMMARY_CHARS,
  listedParts,
  listedRows,
  splitRuns,
  subagentCounts,
  subagentSummary,
} from "@features/agent/web/lib/subagents";
import { toolNameOf } from "@features/agent/web/lib/tool-kinds";
import { groupHeader } from "@features/agent/web/lib/timeline";
import type { Chat } from "@features/agent/web/lib/transcript";
import { useSettingsStore } from "@/stores/settings-store";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

// the tools by their role in the table, never by name
const LAUNCH = toolNameOf("launch")!;
const READ = toolNameOf("read")!;
const HANDBACK = toolNameOf("handback")!;

const started = (id: string, tool: string, parent: string | null): AgentEvent => ({
  type: "tool-call-started",
  toolCallId: id,
  messageId: `m-${id}`,
  tool,
  parentToolCallId: parent,
});
const finished = (id: string, outcome: ToolOutcome = "ok"): AgentEvent => ({
  type: "tool-call-finished",
  toolCallId: id,
  output: "",
  isError: outcome === "error",
  outcome,
  truncated: false,
});
const status = (
  s: "running" | "completed",
  report: string | null = null,
  id = "a1",
): AgentEvent => ({ type: "subagent-status", toolCallId: id, status: s, report });

/** A run that read one note and handed its report back (`handback`: the hand-back's outcome;
 *  `report`: what Rust's `subagent-status` carried). */
function runEvents(opts: { report?: string | null; handback?: ToolOutcome } = {}): AgentEvent[] {
  const { report = "## Found\n\n- one\n- [Plan](https://example.com/plan)", handback = "ok" } =
    opts;
  return [
    started("a1", LAUNCH, null),
    { type: "tool-call-input", toolCallId: "a1", input: { description: "Jira actuals" } },
    { type: "subagent-started", toolCallId: "a1", role: null, name: "general", model: null },
    status("running"),
    started("r1", READ, "a1"),
    { type: "tool-call-input", toolCallId: "r1", input: { file_path: "/vault/a.md" } },
    finished("r1"),
    started("h1", HANDBACK, "a1"),
    finished("h1", handback),
    status("completed", report),
  ];
}

/** A text block `text` the sub-agent of `a1` wrote (its message linked to the run). */
const subText = (id: string, text: string): AgentEvent[] => [
  { type: "subagent-message", messageId: id, parentToolCallId: "a1" },
  { type: "text", messageId: id, blockIndex: 0, text },
];

const chatOf = (events: readonly AgentEvent[]): Chat =>
  reduceEvents(
    appendUserTurn(createChat("c"), { messageId: "u", text: "go", context: [] }, 0, true),
    events,
    1000,
  );

let container: HTMLElement;
let root: Root;
beforeEach(() => {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  useSettingsStore.setState({ settings: {} });
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

const $ = (sel: string, from: ParentNode = container) => from.querySelector<HTMLElement>(sel);
const $$ = (sel: string, from: ParentNode = container) => [
  ...from.querySelectorAll<HTMLElement>(sel),
];
const mount = async (chat: Chat) => act(async () => root.render(<Transcript chat={chat} />));
const card = () => $("[data-agent-subagent]")!;
const header = () => $("button[aria-expanded]", card())!;
const openAll = () => {
  act(() => header().click());
  for (const g of $$("[data-agent-group] > button", card())) act(() => g.click());
};

describe("the report card of a sub-agent run", () => {
  it("is the first thing under the header, there while the block is closed and when it is open", async () => {
    await mount(chatOf(runEvents()));
    expect(header().getAttribute("aria-expanded")).toBe("false");
    const kids = () => [...card().children];
    expect(kids()[0]).toBe(header());
    expect(kids()[1]!.hasAttribute("data-agent-subagent-report")).toBe(true);
    act(() => header().click());
    expect(kids()[1]!.hasAttribute("data-agent-subagent-report")).toBe(true);
    // the rows come after it
    expect(kids()[2]!.querySelector("[data-agent-group]")).not.toBeNull();
  });

  it("renders the report's Markdown with the transcript's renderer, and a selection copies the source", async () => {
    const md = "## Found\n\n- one\n- [Plan](https://example.com/plan)";
    await mount(chatOf(runEvents({ report: md })));
    const body = $("[data-agent-subagent-summary]", card())!;
    expect(body.querySelector("h2")!.textContent).toBe("Found");
    expect($$("li", body).map((li) => li.textContent)).toEqual(["one", "Plan"]);
    expect(body.querySelector("a")!.getAttribute("href")).toBe("https://example.com/plan");
    expect(body.classList.contains("agent-markdown")).toBe(true);
    const range = document.createRange();
    range.selectNodeContents(body);
    const sel = window.getSelection()!;
    sel.removeAllRanges();
    sel.addRange(range);
    expect(selectionMarkdown(container, sel)).toBe(md);
  });

  it("shows no card for a run without a report", async () => {
    await mount(chatOf(runEvents({ report: null })));
    expect(card()).not.toBeNull();
    expect($("[data-agent-subagent-report]", card())).toBeNull();
  });

  describe("clamped to about 12 lines", () => {
    // jsdom lays nothing out: the report's own height and the clamp box's are given here
    let restore: () => void;
    const stub = (contentHeight: number) => {
      const offset = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "offsetHeight")!;
      const client = Object.getOwnPropertyDescriptor(Element.prototype, "clientHeight")!;
      Object.defineProperty(HTMLElement.prototype, "offsetHeight", {
        configurable: true,
        get(this: HTMLElement) {
          return this.matches("[data-agent-subagent-summary], [data-agent-tray-report]")
            ? contentHeight
            : 0;
        },
      });
      Object.defineProperty(Element.prototype, "clientHeight", {
        configurable: true,
        get(this: Element) {
          return this.hasAttribute("data-agent-report-clip") ? 250 : 0;
        },
      });
      restore = () => {
        Object.defineProperty(HTMLElement.prototype, "offsetHeight", offset);
        Object.defineProperty(Element.prototype, "clientHeight", client);
      };
    };
    afterEach(() => restore());

    it("a long report is cut with a fade and Show all / Show less toggle it, without opening the block", async () => {
      stub(900);
      await mount(chatOf(runEvents({ report: "line\n\n".repeat(40) })));
      const clip = $("[data-agent-report-clip]", card())!;
      expect(clip.hasAttribute("data-clamped")).toBe(true);
      // a max height of about 12 lines, never a scroller of its own
      expect(clip.style.maxHeight).toBe("19.5em");
      expect(clip.className).toContain("overflow-clip");
      expect(clip.className).not.toMatch(/overflow-(auto|scroll|y-auto)/);
      const toggle = $("[data-agent-report-toggle]", card())!;
      expect(toggle.textContent).toBe("Show all");
      act(() => toggle.click());
      expect(clip.hasAttribute("data-clamped")).toBe(false);
      expect(clip.style.maxHeight).toBe("");
      expect(toggle.textContent).toBe("Show less");
      expect(header().getAttribute("aria-expanded")).toBe("false");
      act(() => toggle.click());
      expect(clip.hasAttribute("data-clamped")).toBe(true);
      expect(toggle.textContent).toBe("Show all");
    });

    it("is shorter in the tray, so its fade and toggle show inside the tray's capped box", async () => {
      stub(900);
      const chat = chatOf(runEvents({ report: "line\n\n".repeat(40) }));
      await mount(chat);
      const inCard = parseFloat($("[data-agent-report-clip]", card())!.style.maxHeight);
      act(() => root.render(<SubagentTray chat={chat} />));
      act(() => $("[data-agent-tray-run] > button")!.click());
      const body = $("[data-agent-tray-body]")!;
      const inTray = parseFloat($("[data-agent-report-clip]", body)!.style.maxHeight);
      expect(inTray).toBeLessThan(inCard);
      // under the tray's 12rem box (13px text): the clamp, its fade and the toggle fit
      expect(inTray * 13 + 24).toBeLessThan(12 * 16);
      expect($("[data-agent-report-clip]", body)!.hasAttribute("data-clamped")).toBe(true);
      expect($("[data-agent-report-toggle]", body)!.textContent).toBe("Show all");
    });

    it("a short report has no toggle and no fade", async () => {
      stub(100);
      await mount(chatOf(runEvents({ report: "Short." })));
      expect($("[data-agent-report-clip]", card())!.hasAttribute("data-clamped")).toBe(false);
      expect($("[data-agent-report-toggle]", card())).toBeNull();
    });
  });
});

describe("a run's hand-back call", () => {
  it("is not listed among the run's rows nor counted once it delivered", async () => {
    const chat = chatOf(runEvents());
    const run = splitRuns(chat.turns[0]!).runs.get("a1")!;
    expect(subagentCounts(listedRows(listedParts(run))).toolCalls).toBe(1);
    await mount(chat);
    expect($("[data-agent-subagent-counts]", card())!.textContent).toBe(
      "1 tool call · 1 file read · 0 edits",
    );
    openAll();
    const rows = $$("[data-agent-tool]", card()).map((r) => r.textContent ?? "");
    expect(rows).toHaveLength(1);
    expect(rows.join()).not.toContain(HANDBACK);
    // the rows' own header counts the same calls: it reads as the one read alone
    const read = run.children.find((b) => b.id === "r1")!;
    expect($("[data-agent-group] > button", card())!.textContent).toBe(groupHeader([read], false));
  });

  it("is listed and counted when it failed or was rejected: it delivered nothing", async () => {
    for (const outcome of ["error", "rejected"] as const) {
      const chat = chatOf(runEvents({ handback: outcome, report: null }));
      await mount(chat);
      expect($("[data-agent-subagent-counts]", card())!.textContent).toContain("2 tool calls");
      openAll();
      expect($$("[data-agent-tool]", card())).toHaveLength(2);
      act(() => root.render(<></>));
    }
  });

  it("is listed and counted when the run has no report to show in its place", async () => {
    await mount(chatOf(runEvents({ report: null })));
    expect($("[data-agent-subagent-counts]", card())!.textContent).toContain("2 tool calls");
    openAll();
    expect($$("[data-agent-tool]", card())).toHaveLength(2);
  });

  it("is hidden before a restart without moving the divider: rows are cut first, then listed", async () => {
    const chat = chatOf([
      ...runEvents({ report: "one" }),
      status("running"),
      started("r2", READ, "a1"),
      finished("r2"),
      started("h2", HANDBACK, "a1"),
      finished("h2"),
      status("completed", "two"),
    ]);
    await mount(chat);
    openAll();
    const order = $$("[data-agent-tool], [data-agent-subagent-resumed]", card()).map((el) =>
      el.hasAttribute("data-agent-subagent-resumed") ? "divider" : "row",
    );
    expect(order).toEqual(["row", "divider", "row"]);
  });

  it("a run that only handed back, once, has a header that is no toggle", async () => {
    await mount(
      chatOf([
        started("a1", LAUNCH, null),
        status("running"),
        started("h1", HANDBACK, "a1"),
        finished("h1"),
        status("completed", "done"),
      ]),
    );
    const head = $("[data-agent-subagent-head]", card())!;
    // no button that does nothing: not in the tab order, no hover, still focusable by script
    expect(head.tagName).toBe("DIV");
    expect(head.tabIndex).toBe(-1);
    expect(head.className).not.toContain("hover:");
    expect(head.hasAttribute("aria-expanded")).toBe(false);
    expect(head.hasAttribute("aria-controls")).toBe(false);
    act(() => head.click());
    expect([...card().children]).toHaveLength(2); // the header and the report
    // the Changes card's link still lands on it
    await act(async () => revealSubagentCard("c", "a1"));
    expect(document.activeElement).toBe(head);
  });

  it("a run that only handed back, twice, keeps its divider and earlier report and says no 'No activity'", async () => {
    const chat = chatOf([
      started("a1", LAUNCH, null),
      { type: "subagent-started", toolCallId: "a1", role: null, name: "general", model: null },
      status("running"),
      started("h1", HANDBACK, "a1"),
      finished("h1"),
      status("completed", "first"),
      status("running"),
      started("h2", HANDBACK, "a1"),
      finished("h2"),
      status("completed", "second"),
    ]);
    await mount(chat);
    act(() => header().click());
    expect(card().textContent).not.toContain("No activity");
    act(() => $("[data-agent-subagent-resumed] button", card())!.click());
    expect($("[data-agent-subagent-earlier-report]", card())!.textContent!.trim()).toBe("first");
  });

  it("is not listed in the tray's rows either", async () => {
    const chat = chatOf(runEvents());
    // the run ended after the user's last send: the tray lists it
    chat.turns[0]!.subagents!.a1!.endedAt = 1000;
    await act(async () => root.render(<SubagentTray chat={chat} />));
    act(() => $("[data-agent-tray-run] > button")!.click());
    act(() => $("[data-agent-tray-body] [data-agent-group] > button")!.click());
    expect($$("[data-agent-tray-body] [data-agent-tool]")).toHaveLength(1);
  });
});

describe("the closing text and the report", () => {
  it("a closing text over the cap that is the report is not listed beside the cut card", async () => {
    const long = "w".repeat(MAX_SUBAGENT_SUMMARY_CHARS + 200);
    await mount(
      chatOf([
        started("a1", LAUNCH, null),
        status("running"),
        started("r1", READ, "a1"),
        finished("r1"),
        ...subText("mx", long),
        status("completed", long),
      ]),
    );
    expect($("[data-agent-report-cut]", card())).not.toBeNull();
    act(() => header().click());
    expect($$("[data-agent-tool]", card())).toHaveLength(0); // the group is closed: one row hidden
    expect($("[data-agent-group]", card())).not.toBeNull();
    expect($$("[data-agent-text]", card())).toHaveLength(0);
  });

  it("an earlier run's closing text is never the latest run's report", async () => {
    const chat = chatOf([
      started("a1", LAUNCH, null),
      status("running"),
      started("r1", READ, "a1"),
      finished("r1"),
      ...subText("m1", "first"),
      status("completed"),
      status("running"),
      started("h2", HANDBACK, "a1"),
      finished("h2"),
      status("completed"),
    ]);
    await mount(chat);
    // no report to show in its place: the latest run's hand-back is listed and counted
    expect($("[data-agent-subagent-summary]", card())).toBeNull();
    expect($("[data-agent-subagent-counts]", card())!.textContent).toContain("2 tool calls");
    openAll();
    expect(
      $$("[data-agent-tool]", card())
        .map((r) => r.textContent)
        .join(),
    ).toContain(HANDBACK);
  });
});

describe("the tray and the card list and count a run's calls alike", () => {
  it("a run working again: the earlier run's delivered hand-back is in neither", async () => {
    const chat = chatOf([
      ...runEvents({ report: "first" }),
      status("running"),
      started("r2", READ, "a1"),
      { type: "tool-call-input", toolCallId: "r2", input: { file_path: "/vault/b.md" } },
    ]);
    await mount(chat);
    expect(card().getAttribute("data-state")).toBe("running");
    expect($("[data-agent-subagent-counts]", card())!.textContent).toContain("2 tool calls");
    act(() => root.render(<SubagentTray chat={chat} />));
    expect($("[data-agent-tray-tools]")!.textContent).toBe("2 tools");
    act(() => $("[data-agent-tray-run] > button")!.click());
    const body = $("[data-agent-tray-body]")!;
    for (const g of $$("[data-agent-group] > button", body))
      if (g.getAttribute("aria-expanded") === "false") act(() => g.click());
    const rows = $$("[data-agent-tool]", body).map((r) => r.textContent ?? "");
    expect(rows).toHaveLength(2);
    expect(rows.join()).not.toContain(HANDBACK);
    // the hidden hand-back's report is reachable where it is hidden: at the tray's divider
    act(() => $("[data-agent-subagent-resumed] button", body)!.click());
    expect($("[data-agent-subagent-earlier-report]", body)!.textContent!.trim()).toBe("first");
  });

  it("a report-less first run keeps its hand-back row though a later run has a report", async () => {
    const chat = chatOf([
      ...runEvents({ report: null }),
      status("running"),
      started("r2", READ, "a1"),
      finished("r2"),
      started("h2", HANDBACK, "a1"),
      finished("h2"),
      status("completed", "second"),
    ]);
    await mount(chat);
    // r1, h1 (run 1 has no report: its hand-back is its trace), r2; h2 is the report's
    expect($("[data-agent-subagent-counts]", card())!.textContent).toContain("3 tool calls");
    openAll();
    const rows = $$("[data-agent-tool]", card()).map((r) => r.textContent ?? "");
    expect(rows).toHaveLength(3);
    expect(rows.filter((r) => r.includes(HANDBACK))).toHaveLength(1);
  });
});

describe("the report card in the tray", () => {
  const openLine = async (chat: Chat) => {
    await act(async () => root.render(<SubagentTray chat={chat} />));
    act(() => $("[data-agent-tray-run] > button")!.click());
    return $("[data-agent-tray-body]")!;
  };

  it("is the first thing in an open tray line, above the rows, rendered", async () => {
    const body = await openLine(chatOf(runEvents()));
    const kids = [...body.children];
    expect(kids[0]!.hasAttribute("data-agent-subagent-report")).toBe(true);
    expect(kids[0]!.querySelector("h2")!.textContent).toBe("Found");
    expect(kids.findIndex((k) => k.hasAttribute("data-agent-group"))).toBeGreaterThan(0);
    // the same component as the transcript's card: its clamp box and toggle
    expect(kids[0]!.querySelector("[data-agent-report-clip]")).not.toBeNull();
  });

  it("an open line whose only call is the delivered hand-back shows the report, not 'No activity'", async () => {
    const body = await openLine(
      chatOf([
        started("a1", LAUNCH, null),
        status("running"),
        started("h1", HANDBACK, "a1"),
        finished("h1"),
        status("completed", "done"),
      ]),
    );
    expect($("[data-agent-subagent-report]", body)).not.toBeNull();
    expect(body.textContent).not.toContain("No activity");
  });

  it("a selection in the tray's report copies its Markdown source", async () => {
    const body = await openLine(chatOf(runEvents({ report: "## Found\n\n- one" })));
    const host = $("[data-agent-tray-report]", body)!;
    const range = document.createRange();
    range.selectNodeContents(host);
    const sel = window.getSelection()!;
    sel.removeAllRanges();
    sel.addRange(range);
    const setData = vi.fn();
    const ev = new Event("copy", { bubbles: true, cancelable: true });
    Object.defineProperty(ev, "clipboardData", { value: { setData } });
    act(() => {
      document.dispatchEvent(ev);
    });
    expect(setData).toHaveBeenCalledWith("text/plain", "## Found\n\n- one");
  });

  it("shows none for a run without a report", async () => {
    const body = await openLine(chatOf(runEvents({ report: null })));
    expect($("[data-agent-subagent-report]", body)).toBeNull();
    expect($("[data-agent-group]", body)).not.toBeNull();
  });
});

describe("an earlier run's report at its divider", () => {
  it("is the same report component as the card at the top", async () => {
    const chat = chatOf([
      ...runEvents({ report: "**first** report" }),
      status("running"),
      started("r2", READ, "a1"),
      finished("r2"),
      status("completed", "second report"),
    ]);
    await mount(chat);
    expect($("[data-agent-subagent-summary]", card())!.textContent!.trim()).toBe("second report");
    act(() => header().click());
    act(() => $("[data-agent-subagent-resumed] button", card())!.click());
    const earlier = $("[data-agent-subagent-earlier-report]", card())!;
    const top = $("[data-agent-subagent-summary]", card())!;
    // the same component: the same wrapper, clamp box and renderer around both
    const clipOf = (el: HTMLElement) => el.closest<HTMLElement>("[data-agent-report-clip]")!;
    expect(clipOf(earlier)).not.toBe(clipOf(top));
    expect(clipOf(earlier).className).toBe(clipOf(top).className);
    expect(clipOf(earlier).style.maxHeight).toBe(clipOf(top).style.maxHeight);
    expect(earlier.className).toBe(top.className);
    expect(earlier.closest("[data-agent-subagent-report]")).not.toBeNull();
    expect(earlier.querySelector("strong")!.textContent).toBe("first");
  });
});

describe("the render cache of a report", () => {
  it("renders again when the same owner holds a new text, never the stale one", async () => {
    const owner = {};
    expect(renderFinishedParts(owner, "**one**").join("")).toContain("<strong");
    const again = renderFinishedParts(owner, "*two*").join("");
    expect(again).toContain("two");
    expect(again).not.toContain("one");
    // and in the component: the same owner, a changed text
    const { SubagentReport } = await import("@features/agent/web/components/subagent-card");
    const el = (text: string) => (
      <SubagentReport text={text} owner={owner} cut={false} dataAttr="data-r" className="" />
    );
    act(() => root.render(el("first text")));
    act(() => root.render(el("second text")));
    expect($("[data-r]")!.textContent!.trim()).toBe("second text");
  });
});

describe("the chat note keeps a run's report", () => {
  const roundTrip = (report: string): Chat => {
    const fold = foldAssistantEvents(runEvents({ report }));
    const doc: ChatNoteDoc = {
      meta: { ...emptyMeta("c1", 0), title: "t" },
      trimmed: 0,
      extraFrontmatter: "",
      messages: [
        { role: "user", id: "u", at: 1, text: "go" },
        { role: "assistant", id: "a", at: 2, text: "", reason: "completed", tools: fold.tools },
      ],
    };
    return chatFromNote(parseChatNote(serializeChatNote(doc))!, { projectPath: null });
  };
  const runOf = (chat: Chat) => splitRuns(chat.turns[chat.turns.length - 1]!).runs.get("a1")!;

  it("whole, at 10 000 characters, with no cut mark", async () => {
    const report = `# Report\n\n${"word ".repeat(1998)}end.`;
    expect(report.length).toBeGreaterThanOrEqual(10_000);
    const chat = roundTrip(report);
    expect(subagentSummary(runOf(chat))).toBe(report);
    await mount(chat);
    expect($("[data-agent-report-cut]", card())).toBeNull();
  });

  it("cut at 16 KiB over the cap, and the card says so", async () => {
    expect(MAX_SUBAGENT_SUMMARY_CHARS).toBe(16_384);
    const report = "x".repeat(MAX_SUBAGENT_SUMMARY_CHARS + 500);
    const chat = roundTrip(report);
    expect(runOf(chat).meta!.summary).toBe(`${report.slice(0, MAX_SUBAGENT_SUMMARY_CHARS)}…`);
    await mount(chat);
    expect($("[data-agent-report-cut]", card())!.textContent).toBe("Report cut at 16 KiB");
  });

  it("cuts by characters, never through an emoji, and counts an emoji as one", async () => {
    const report = `${"x".repeat(MAX_SUBAGENT_SUMMARY_CHARS - 1)}😀y`;
    const kept = runOf(roundTrip(report)).meta!.summary!;
    expect(kept).toBe(`${"x".repeat(MAX_SUBAGENT_SUMMARY_CHARS - 1)}😀…`);
    expect(/[\uD800-\uDBFF](?![\uDC00-\uDFFF])/.test(kept)).toBe(false);
    // exactly the cap in characters (one more UTF-16 unit) is whole
    const whole = `${"x".repeat(MAX_SUBAGENT_SUMMARY_CHARS - 1)}😀`;
    expect(runOf(roundTrip(whole)).meta!.summary).toBe(whole);
    await mount(roundTrip(whole));
    expect($("[data-agent-report-cut]", card())).toBeNull();
  });

  it("whole and not marked cut at exactly the cap", async () => {
    const report = "z".repeat(MAX_SUBAGENT_SUMMARY_CHARS);
    const chat = roundTrip(report);
    expect(runOf(chat).meta!.summary).toBe(report);
    await mount(chat);
    expect($("[data-agent-report-cut]", card())).toBeNull();
  });

  it("the live card reads like the reopened one: the same cut and mark", async () => {
    const chat = chatOf(runEvents({ report: "y".repeat(MAX_SUBAGENT_SUMMARY_CHARS + 1) }));
    expect(runOf(chat).meta!.summary).toBe(
      roundTrip("y".repeat(MAX_SUBAGENT_SUMMARY_CHARS + 1)).turns.at(-1)!.subagents!.a1!.summary,
    );
    await mount(chat);
    expect($("[data-agent-report-cut]", card())!.textContent).toBe("Report cut at 16 KiB");
  });
});
