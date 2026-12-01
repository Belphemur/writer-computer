// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

const open = vi.hoisted(() => vi.fn());
vi.mock("@/hooks/workspace-api", async (orig) => ({
  ...(await orig<object>()),
  getWorkspaceRoot: () => "/v",
}));
vi.mock("@/hooks/editor-api", async (orig) => ({
  ...(await orig<object>()),
  navigateToFile: (p: string) => open(p.replace("/v/", "")),
  openFileFromLink: (p: string, o?: { activate?: boolean }) =>
    open(p.replace("/v/", ""), o?.activate === false ? "bg" : "tab"),
}));

import { renderUserMessage } from "@features/agent/web/components/message-text";
import { UserTurnCard } from "@features/agent/web/components/user-turn-card";
import type { ContextRef } from "@features/agent/web/lib/events";
import type { ChatNoteDoc } from "@features/agent/web/lib/chat-note";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

describe("user message tokens", () => {
  let container: HTMLElement;
  let root: Root;
  beforeEach(() => {
    open.mockClear();
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });
  afterEach(() => {
    act(() => root.unmount());
    container.remove();
  });
  const render = (text: string, context: ContextRef[]) =>
    act(() =>
      root.render(<UserTurnCard message={{ messageId: "m", text, context, ts: 0 } as never} />),
    );
  const tokens = () => [...container.querySelectorAll<HTMLElement>("[data-agent-token]")];

  it("styles @refs and /skills inline, keeps the typed text, opens notes on click", () => {
    render(
      'compare @Projects/Plan.md with @activenote and @Docs and @"My Plan.md" then /summarize',
      [
        { kind: "active-note", path: "Notes/Today.md", inline: false },
        { kind: "note", path: "Projects/Plan.md" },
        { kind: "folder", path: "Docs" },
        { kind: "note", path: "My Plan.md" },
      ],
    );
    // pills show the readable label; the typed token text is the composer document's, not the DOM's
    expect(tokens().map((t) => [t.dataset.agentToken, t.dataset.pillKind, t.textContent])).toEqual([
      ["mention", "note", "Plan"],
      ["mention", "active-note", "Today"],
      ["mention", "folder", "Docs"],
      ["mention", "note", "My Plan"],
      ["skill", "skill", "/summarize"],
    ]);
    act(() => tokens()[0]!.click());
    expect(open).toHaveBeenLastCalledWith("Projects/Plan.md");
    act(() => tokens()[1]!.click());
    expect(open).toHaveBeenLastCalledWith("Notes/Today.md");
    act(() => tokens()[3]!.click());
    expect(open).toHaveBeenLastCalledWith("My Plan.md");
    expect(tokens()[2]!.tagName).toBe("SPAN"); // a folder is not a button
    expect(tokens()[4]!.tagName).toBe("SPAN");
  });

  it("shows the readable name with the full path as tooltip and opens that path", () => {
    const path = "Management/2026-11-16 - Daniel Plan.md";
    render('prep @"Daniel Plan"', [{ kind: "note", path, label: "Daniel Plan" }]);
    const t = tokens()[0]!;
    expect(t.textContent).toBe("Daniel Plan");
    expect(t.title).toBe(path);
    act(() => t.click());
    expect(open).toHaveBeenLastCalledWith(path);
  });

  it("leaves @activenote inert when the note it meant is unknown (a reopened chat)", () => {
    render("see @activenote and @Nothing", []);
    expect(tokens()[0]!.tagName).toBe("SPAN");
    expect(tokens().map((t) => t.dataset.resolved)).toEqual(["false", "false"]); // muted
  });

  it("renders Markdown in the editor's typography and keeps pills inside it", () => {
    render(
      [
        "# Plan",
        "",
        "Compare **@Projects/Plan.md** with `code` and ~~old~~",
        "second line",
        "",
        "- [ ] task one",
        "- see @Docs",
        "",
        "> quoted /summarize",
        "",
        "```ts",
        "let a = 1;",
        "```",
        "",
        "[site](https://example.com) and [[Wiki Note]]",
      ].join("\n"),
      [
        { kind: "note", path: "Projects/Plan.md" },
        { kind: "folder", path: "Docs" },
      ],
    );
    const md = container.querySelector(".agent-markdown")!;
    expect(md.querySelector("h1")!.textContent).toBe("Plan");
    expect(md.querySelector("strong [data-agent-token]")!.textContent).toBe("Plan");
    expect(md.querySelector("code")!.textContent).toBe("code");
    expect(md.querySelector("del")!.textContent).toBe("old");
    expect(md.querySelectorAll("p br").length).toBeGreaterThan(0); // one newline stays a line break
    expect(md.querySelectorAll("ul li")).toHaveLength(2);
    expect(md.querySelector("li [data-pill-kind='folder']")).not.toBeNull();
    expect(md.querySelector("blockquote [data-pill-kind='skill']")!.textContent).toBe("/summarize");
    expect(md.querySelector("pre code")!.textContent).toContain("let a = 1;");
    expect(md.querySelector("a[href='https://example.com']")!.textContent).toBe("site");
    expect(md.querySelector("a[href='#wikilink:Wiki%20Note']")).not.toBeNull();
    expect(tokens().map((t) => t.dataset.agentToken)).toEqual(["mention", "mention", "skill"]);
    act(() => tokens()[0]!.click());
    expect(open).toHaveBeenLastCalledWith("Projects/Plan.md");
  });

  it("plain text stays plain: same words, pills in place, no stray markup", () => {
    render("just a plain line with @Docs", [{ kind: "folder", path: "Docs" }]);
    expect(container.querySelector(".agent-markdown")!.innerHTML).toMatch(
      /^<p data-md="[^"]*">just a plain line with <span data-pill-slot="0"[^>]*>.*<\/span><\/p>\n?$/s,
    );
  });
});

describe("selection blockquotes", () => {
  let container: HTMLElement;
  let root: Root;
  beforeEach(() => {
    open.mockClear();
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });
  afterEach(() => {
    act(() => root.unmount());
    container.remove();
  });
  const render = (text: string, context: ContextRef[]) =>
    act(() =>
      root.render(<UserTurnCard message={{ messageId: "m", text, context, ts: 0 } as never} />),
    );

  it("renders each selection ref as a labeled quote above the typed text", () => {
    render("rewrite these", [
      { kind: "active-note", path: "Notes/A.md", inline: false },
      { kind: "selection", path: "Notes/A.md", text: "first part", fromLine: 2, toLine: 2 },
      { kind: "selection", path: "Other/B.md", text: "second\npart", fromLine: 10, toLine: 11 },
    ]);
    const quotes = [...container.querySelectorAll<HTMLElement>("[data-agent-selection]")];
    expect(quotes).toHaveLength(2);
    expect(quotes[0]!.querySelector("button")!.textContent).toBe("A L2-2");
    expect(quotes[0]!.textContent).toContain("first part");
    expect(quotes[1]!.textContent).toContain("B L10-11");
    expect(quotes[1]!.textContent).toContain("second\npart");
    // the typed message sits under them
    expect([...container.children].at(-1)!.textContent).toContain("rewrite these");
    // selections are not repeated as label pills
    expect(container.textContent).not.toContain("Notes/A.md:2-2");
  });

  it("a message without selections renders as before", () => {
    render("no selection", [{ kind: "note", path: "A.md" }]);
    expect(container.querySelectorAll("[data-agent-selection]")).toHaveLength(0);
    expect(container.querySelector("[data-agent-selections]")).toBeNull();
  });

  it("the quote's label opens the note", () => {
    render("rewrite", [
      { kind: "selection", path: "Notes/A.md", text: "part", fromLine: 1, toLine: 2 },
    ]);
    act(() => container.querySelector<HTMLElement>("[data-agent-selection] button")!.click());
    expect(open).toHaveBeenLastCalledWith("Notes/A.md");
  });

  it("a reopened chat renders the same quotes from the stored block, a pre-change chat unchanged", async () => {
    const { parseChatNote, serializeChatNote, emptyMeta } =
      await import("@features/agent/web/lib/chat-note");
    const { chatFromNote } = await import("@features/agent/web/lib/chat-from-note");
    const doc: ChatNoteDoc = {
      meta: emptyMeta("chat", 0),
      trimmed: 0,
      extraFrontmatter: "",
      messages: [
        {
          role: "user",
          id: "u1",
          at: 0,
          text: "rewrite these",
          context: "selection of [[Notes/A]] (lines 2-3)",
          selections: [{ path: "Notes/A.md", from: 2, to: 3, text: "first part" }],
        },
      ],
    };
    const chat = chatFromNote(parseChatNote(serializeChatNote(doc)), { projectPath: null });
    render(chat.turns[0]!.user!.text, chat.turns[0]!.user!.context);
    const quote = container.querySelector("[data-agent-selection]")!;
    expect(quote.textContent).toContain("A L2-3");
    expect(quote.textContent).toContain("first part");

    // a chat saved before the change has no entries: it renders as today, without the quote
    const old = { ...doc, messages: [{ ...doc.messages[0]!, selections: undefined }] };
    const before = chatFromNote(parseChatNote(serializeChatNote(old)), { projectPath: null });
    render(before.turns[0]!.user!.text, before.turns[0]!.user!.context);
    expect(container.querySelector("[data-agent-selection]")).toBeNull();
  });
});

describe("several ranges of one note", () => {
  let container: HTMLElement;
  let root: Root;
  beforeEach(() => {
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });
  afterEach(() => {
    act(() => root.unmount());
    container.remove();
  });

  it("a reopened chat redraws one blockquote per stored range, in order", async () => {
    const { parseChatNote, serializeChatNote, emptyMeta } =
      await import("@features/agent/web/lib/chat-note");
    const { chatFromNote } = await import("@features/agent/web/lib/chat-from-note");
    const doc: ChatNoteDoc = {
      meta: emptyMeta("chat", 0),
      trimmed: 0,
      extraFrontmatter: "",
      messages: [
        {
          role: "user",
          id: "u1",
          at: 0,
          text: "compare these",
          context: "selection of [[Notes/A]] (lines 2-2), selection of [[Notes/A]] (lines 9-10)",
          selections: [
            { path: "Notes/A.md", from: 2, to: 2, text: "first range" },
            { path: "Notes/A.md", from: 9, to: 10, text: "second\nrange" },
          ],
        },
      ],
    };
    const chat = chatFromNote(parseChatNote(serializeChatNote(doc)), { projectPath: null });
    const user = chat.turns[0]!.user!;
    act(() => root.render(<UserTurnCard message={{ messageId: "m", ...user, ts: 0 } as never} />));
    const quotes = [...container.querySelectorAll<HTMLElement>("[data-agent-selection]")];
    expect(quotes.map((q) => q.querySelector("button")!.textContent)).toEqual([
      "A L2-2",
      "A L9-10",
    ]);
    expect(quotes[1]!.textContent).toContain("second\nrange");
  });
});

describe("renderUserMessage", () => {
  it("keeps tokens out of Markdown (underscores, asterisks) and out of attributes", () => {
    const r = renderUserMessage('see @"my_file_name_*x*.md" and [t](@Docs)', [
      { kind: "note", path: "my_file_name_*x*.md" },
    ]);
    expect(r.pills).toHaveLength(2);
    expect(r.html).toMatch(/<span data-pill-slot="0" data-md-raw="[^"]*"><\/span>/);
    expect(r.html).not.toContain("<em>");
    expect(r.html).not.toMatch(/[\uE000\uE001]/);
  });

  it("escapes HTML and never lets raw tags through", () => {
    const r = renderUserMessage("<img src=x onerror=alert(1)> <b>x</b>", []);
    expect(r.html).not.toContain("<img");
    expect(r.html).not.toContain("<b>");
  });
});
