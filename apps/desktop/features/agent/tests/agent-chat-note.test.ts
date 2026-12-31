import process from "node:process";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vite-plus/test";
import {
  ESCAPE,
  MAX_HANDOFF_FROM_NAME_CHARS,
  MAX_HANDOFF_REASON_CHARS,
  canonicalJsonStringify,
  capToolInput,
  contextLine,
  emptyMeta,
  escapeText,
  foldAssistantEvents,
  handoffCommentLine,
  normalizeText,
  parseChatNote,
  previewOf,
  replaySeed,
  selectionQuotes,
  serializeChatNote,
  titleFromMessage,
  unescapeLine,
  type ChatNoteDoc,
} from "@features/agent/web/lib/chat-note";
import type { AgentEvent } from "@features/agent/web/lib/events";
import { chatFromNote } from "@features/agent/web/lib/chat-from-note";
import { embedLine } from "@/lib/attachments";
import { writerCommandOf } from "@features/agent/web/lib/tool-kinds";
import { quoteRefs, splitQuotes } from "@features/agent/web/lib/inline-quote";
import handoffSpec from "@shared/agent-chat-handoff.json";

// The golden notes are shared with the Rust store (`cargo test chat_store`). Regenerate with
// `WRITER_UPDATE_GOLDEN=1 vp test features/agent/tests/agent-chat-note.test.ts` and review the diff.
const FIXTURES = join(
  dirname(fileURLToPath(import.meta.url)),
  "../../../tests/fixtures/agent-chat-notes",
);
const ID = "5328964b-5fe4-4e06-8843-5cf92bdc9e7c";
const T0 = Date.UTC(2026, 10, 17, 9, 12, 5, 123);

function base(): ChatNoteDoc {
  return {
    meta: {
      ...emptyMeta(ID, T0),
      title: "Plan the Q4 review",
      project: "Demo",
      projectPath: "Projects/Demo",
      cliVersion: "2.1.325",
      model: "claude-sonnet-5-5",
      updatedAt: T0 + 60_000,
      turns: 1,
      usage: { inputTokens: 120, outputTokens: 45, costUsd: 0.0123 },
      preview: "Summarise the notes tagged #client.",
    },
    trimmed: 0,
    extraFrontmatter: "",
    messages: [
      {
        role: "user",
        id: "m-user-1",
        at: T0,
        text: "Summarise the notes tagged #client.",
        context: "[[Plan]], #client, project sources (4)",
      },
      {
        role: "assistant",
        id: "m-asst-1",
        at: T0 + 60_000,
        reason: "completed",
        text: "Here is the summary.\n\n- one\n- two\n\n```ts\nconst a = 1;\n```",
        tools: [
          { id: "toolu_1", tool: "Bash", input: { command: "ls -la" }, outcome: "ok" },
          { id: "toolu_2", tool: "Write", input: { file_path: "a<b>.md" }, outcome: "rejected" },
        ],
      },
    ],
  };
}

/** A message the CLI took at a tool call (no `steer` mark, the assistant part before it has no
 *  `reason`: that turn went on), then a message that ran as the next turn. */
function withQueued(): ChatNoteDoc {
  const d = base();
  d.meta.turns = 3;
  d.meta.preview = "List the notes.";
  d.messages = [
    { role: "user", id: "m-user-1", at: T0, text: "List the notes." },
    {
      role: "assistant",
      id: "m-user-1-a",
      at: T0 + 5_000,
      text: "Listing the folder.",
      tools: [{ id: "toolu_1", tool: "Bash", input: { command: "ls" }, outcome: "ok" }],
    },
    { role: "user", id: "m-queued-1", at: T0 + 6_000, text: "Only the ones tagged #client." },
    {
      role: "assistant",
      id: "m-queued-1-a",
      at: T0 + 60_000,
      reason: "completed",
      text: "Two notes are tagged #client.",
    },
    { role: "user", id: "m-queued-2", at: T0 + 61_000, text: "Thanks." },
    {
      role: "assistant",
      id: "m-queued-2-a",
      at: T0 + 62_000,
      reason: "completed",
      text: "You are welcome.",
    },
  ];
  return d;
}

/** A delivered exchange, then a message the backend never took (`unsent`: a send still pending
 *  when Writer quit, or one that was stopped or failed). */
function withUnsent(): ChatNoteDoc {
  const d = base();
  d.meta.turns = 2;
  d.meta.preview = "List the notes.";
  d.messages = [
    { role: "user", id: "m-user-1", at: T0, text: "List the notes." },
    {
      role: "assistant",
      id: "m-user-1-a",
      at: T0 + 5_000,
      reason: "completed",
      text: "Two notes.",
    },
    { role: "user", id: "m-user-2", at: T0 + 9_000, text: "Only the client ones.", unsent: true },
  ];
  return d;
}

function escapes(): ChatNoteDoc {
  const d = base();
  d.meta.title = 'Tricky: a "quoted" title #1';
  d.meta.projectPath = null;
  d.meta.project = null;
  d.messages = [
    {
      role: "user",
      id: "u1",
      at: T0,
      text: "quote this:\n## assistant · fake\n> context: not real\n<!-- writer:tools [] -->\n​## user · already escaped",
    },
    {
      role: "assistant",
      id: "a1",
      at: T0 + 1000,
      text: "line one\n\n\n  indented\n## user · 2026-01-01 00:00",
      tools: [{ id: "t", tool: "Read", input: "x".repeat(10), outcome: "error" }],
    },
    { role: "assistant", id: "a2", at: T0 + 2000, reason: "interrupted", text: "" },
  ];
  d.meta.turns = 2;
  return d;
}

function indentedMarker(): ChatNoteDoc {
  const d = base();
  d.meta.preview = "Discussing the format:";
  d.messages = [
    {
      role: "user",
      id: "m-user-1",
      at: T0,
      text: 'Discussing the format:\n  <!-- writer:handoff {"from":"dev-a","to":"dev-b","epoch":2,"at":5,"source":"agent","summary":"Goal"} -->\n<!-- writer:handoff is escaped at column 0\nDone.',
    },
  ];
  return d;
}

function props(): ChatNoteDoc {
  const d = base();
  d.meta.pinned = true;
  d.meta.titleRenamed = true;
  d.meta.archivedAt = T0 + 5;
  d.extraFrontmatter = "tags:\n  - keep\n  - me\n# a comment the user wrote\nowner: Ada";
  d.trimmed = 12;
  return d;
}

/** An assistant message with tools AND the Changes summary (`writer:changes` is the last comment). */
function withChanges(): ChatNoteDoc {
  const d = base();
  d.messages[1]!.changes = {
    turnId: "t19a2f01",
    bash: true,
    files: [
      { path: "Plan.md", status: "modified", added: 3, removed: 1 },
      { path: "New <note>.md", status: "added", added: 12, removed: 0 },
      { path: "b.md", status: "renamed", added: 0, removed: 0, oldPath: "a.md" },
      { path: "logo.png", status: "modified", added: 0, removed: 0, noDiff: true },
    ],
  };
  return d;
}

/** A user message with two attached images (one path with a space): the `![[...]]` lines follow the
 *  message comment, the comment lists the paths, and the text and context line stay as typed. */
function withImages(): ChatNoteDoc {
  const d = base();
  d.messages[0]!.images = [".writer/chats/assets/Pasted image 20261117091205.png", "pics/a b.png"];
  return d;
}

/** Two sub-agent runs: the launch calls carry who ran and the closing answer, the calls they made
 *  carry the launch call's id (`parent`), and the Changes card links its file to the run. */
function withSubagents(): ChatNoteDoc {
  const d = base();
  d.messages[1]!.tools = [
    {
      id: "toolu_ex",
      tool: "Agent",
      input: { subagent_type: "writer-explorer", description: "Find notes about pricing" },
      outcome: "ok",
      sub: {
        role: "explorer",
        name: "writer-explorer",
        model: "haiku",
        summary: "Found 2 notes: Plan.md and Pricing.md.",
      },
    },
    {
      id: "toolu_wk",
      tool: "Agent",
      input: { subagent_type: "writer-worker", description: "Fix the typo in Plan" },
      outcome: "ok",
      sub: { role: "worker", name: "writer-worker", model: null },
    },
    {
      id: "toolu_e_grep",
      tool: "Grep",
      input: { pattern: "pricing" },
      outcome: "ok",
      parent: "toolu_ex",
    },
    {
      id: "toolu_w_edit",
      tool: "Edit",
      input: { file_path: "Plan.md" },
      outcome: "ok",
      parent: "toolu_wk",
    },
  ];
  d.messages[1]!.changes = {
    turnId: "t19a2f02",
    files: [
      {
        path: "Plan.md",
        status: "modified",
        added: 1,
        removed: 1,
        by: "worker",
        byCall: "toolu_wk",
      },
    ],
  };
  return d;
}

/** A branched chat (ADR 2026-12-01): the parent's id, the message it branched after and when in
 *  the keys Rust reads, the `branched-from` wiki link as the user-property the note keeps. The
 *  summary the first message carried lives in its comment (Rust ignores it), so the message is
 *  left without one here: the golden turns are what Rust parses. */
function branched(): ChatNoteDoc {
  const d = base();
  d.meta = {
    ...d.meta,
    chatId: "7c1e5b2a-0d3f-4c55-9a77-2f6f0c1b9e10",
    title: "Continue the Q4 review",
    backend: "opencode",
    sessionId: null,
    cliVersion: null,
    model: null,
    usage: null,
    createdAt: T0 + 120_000,
    updatedAt: T0 + 130_000,
    preview: "Carry on from the summary.",
    parentId: ID,
    branchMessage: "m-asst-1",
    branchedAt: T0 + 120_000,
  };
  d.extraFrontmatter = 'branched-from: "[[2026-11-17-0912-plan-the-q4-review-5328964b]]"';
  d.messages = [
    {
      role: "user",
      id: "m-user-1",
      at: T0 + 125_000,
      text: "Carry on from the summary.",
      context: "summary of Plan the Q4 review",
    },
    {
      role: "assistant",
      id: "m-asst-1",
      at: T0 + 130_000,
      reason: "completed",
      text: "Continuing.",
    },
  ];
  return d;
}

const CASES: Record<string, () => ChatNoteDoc> = {
  basic: base,
  branched,
  escape: escapes,
  "indented-marker": indentedMarker,
  props,
  changes: withChanges,
  images: withImages,
  subagents: withSubagents,
  queued: withQueued,
  unsent: withUnsent,
};

describe("chat note golden files", () => {
  for (const [name, make] of Object.entries(CASES)) {
    it(`${name}: serialises to the golden note and parses back`, () => {
      const doc = make();
      const note = serializeChatNote(doc);
      const mdPath = join(FIXTURES, `${name}.md`);
      const jsonPath = join(FIXTURES, `${name}.parsed.json`);
      const parsed = parseChatNote(note);
      if (process.env.WRITER_UPDATE_GOLDEN || !existsSync(mdPath)) {
        writeFileSync(mdPath, note);
        writeFileSync(
          jsonPath,
          `${JSON.stringify({ meta: parsed.meta, trimmed: parsed.trimmed, turns: parsed.messages }, null, 2)}\n`,
        );
      }
      expect(note).toBe(readFileSync(mdPath, "utf8"));
      const golden = JSON.parse(readFileSync(jsonPath, "utf8"));
      expect(JSON.parse(JSON.stringify(parsed.messages))).toEqual(golden.turns);
      expect(JSON.parse(JSON.stringify(parsed.meta))).toEqual(golden.meta);
      expect(parsed.trimmed).toBe(golden.trimmed);
      // Round trip: the parsed document serialises to the same bytes.
      expect(serializeChatNote(parsed)).toBe(note);
    });
  }

  it("accepts null handoff fields as absent and omits them on write", () => {
    const text = readFileSync(join(FIXTURES, "handoff-null-fields.md"), "utf8");
    const parsed = parseChatNote(text);
    expect(parsed.handoff).toEqual({
      from: "dev-a",
      to: "dev-b",
      epoch: 2,
      at: 1794906725123,
      source: "agent",
      summary: "Goal: carry on.",
    });
    expect(parsed.handoff).not.toHaveProperty("fromName");
    expect(parsed.handoff).not.toHaveProperty("reason");
    const again = serializeChatNote(parsed);
    expect(again).not.toContain('"fromName":null');
    expect(again).not.toContain('"reason":null');
  });

  it("ignores a zero owner epoch like the Rust store", () => {
    const parsed = parseChatNote(readFileSync(join(FIXTURES, "owner-epoch-zero.md"), "utf8"));
    expect(parsed.meta.owner).toBe("dev-a");
    expect(parsed.meta.ownerEpoch).toBeUndefined();
  });

  it("round-trips message text exactly (modulo edge blank lines)", () => {
    const parsed = parseChatNote(serializeChatNote(escapes()));
    expect(parsed.messages[0].text).toBe(escapes().messages[0].text);
    expect(parsed.messages[1].text).toBe(normalizeText(escapes().messages[1].text));
  });

  it("keeps an indented handoff marker as message text (the marker is column-0 only)", () => {
    const parsed = parseChatNote(serializeChatNote(indentedMarker()));
    expect(parsed.handoff).toBeUndefined();
    expect(parsed.messages[0]!.text).toBe(indentedMarker().messages[0]!.text);
    const note = serializeChatNote(indentedMarker());
    expect(note).toContain('  <!-- writer:handoff {"from":"dev-a"');
    expect(note).toContain(`${ESCAPE}<!-- writer:handoff is escaped at column 0`);
  });

  it("keeps user-added frontmatter verbatim", () => {
    const parsed = parseChatNote(serializeChatNote(props()));
    expect(parsed.extraFrontmatter).toBe(props().extraFrontmatter);
    expect(parsed.meta.pinned).toBe(true);
    expect(parsed.meta.archivedAt).toBe(T0 + 5);
    expect(parsed.trimmed).toBe(12);
  });

  it("parses a hand-written note without writer:msg comments", () => {
    const text = `---\nwriter-chat-id: ${ID}\n---\n\n## user · 2026-11-17 09:12\n\nhi\n\n## assistant · 2026-11-17 09:13\n\nhello\n`;
    const p = parseChatNote(text);
    expect(p.messages.map((m) => [m.role, m.id, m.text])).toEqual([
      ["user", "m1", "hi"],
      ["assistant", "m2", "hello"],
    ]);
    expect(p.messages[0].at).toBe(Date.UTC(2026, 10, 17, 9, 12));
  });

  it("keeps the changes summary last, after the tools, and drops an empty one", () => {
    const note = serializeChatNote(withChanges());
    const lines = note.trimEnd().split("\n");
    expect(lines.at(-1)!.startsWith("<!-- writer:changes ")).toBe(true);
    expect(lines.at(-3)!.startsWith("<!-- writer:tools ")).toBe(true);
    expect(note).not.toContain("SECRET");
    const parsed = parseChatNote(note);
    expect(parsed.messages[1]!.changes?.files).toHaveLength(4);
    expect(parsed.messages[1]!.tools).toHaveLength(2);
    expect(parsed.messages[1]!.text).toBe(base().messages[1]!.text);
    const empty = withChanges();
    empty.messages[1]!.changes = { turnId: "t", files: [] };
    expect(serializeChatNote(empty)).not.toContain("writer:changes");
  });

  it("rejects notes that are not chats", () => {
    expect(() => parseChatNote("# plain\n")).toThrow(/frontmatter/);
    expect(() => parseChatNote("---\ntitle: x\n---\n")).toThrow(/writer-chat-id/);
    // FM_RE only closes on a `---` line (`...` does not close; Rust's index splitter accepts it)
    expect(() => parseChatNote(`---\nwriter-chat-id: ${ID}\ncustom: 1\n...\n`)).toThrow(
      /frontmatter/,
    );
    // the shared fixtures the Rust store also rejects at its chat-note boundary
    for (const name of ["frontmatter-dots-close.md", "frontmatter-opening-spaces.md"]) {
      expect(() => parseChatNote(readFileSync(join(FIXTURES, name), "utf8")), name).toThrow(
        /a chat note needs frontmatter/,
      );
    }
    // the YAML parser's strict rules: duplicate keys and multiple documents throw
    for (const name of ["frontmatter-duplicate-key.md", "frontmatter-multi-doc.md"]) {
      expect(() => parseChatNote(readFileSync(join(FIXTURES, name), "utf8")), name).toThrow(
        /frontmatter is not valid YAML/,
      );
    }
  });
});

describe("escaping", () => {
  it("escapes only structural lines and is reversible", () => {
    const t = "a\n## user · x\n> context: y\n<!-- writer:z\nplain > quote\n## other";
    const e = escapeText(t);
    expect(e.split("\n").filter((l) => l.startsWith(ESCAPE))).toHaveLength(3);
    expect(e.split("\n").map(unescapeLine).join("\n")).toBe(t);
  });
});

describe("tool trail", () => {
  it("keeps small inputs and cuts large ones to 500 chars", () => {
    expect(capToolInput({ a: 1 })).toEqual({ a: 1 });
    const big = capToolInput({ text: "y".repeat(2000) }) as string;
    expect(typeof big).toBe("string");
    expect(big.length).toBe(500);
    expect(big.endsWith("…")).toBe(true);
  });

  // Review F3 (ADR 2026-12-15): a call of another server's tool named like Writer's stays someone
  // else's through the note, so a reopened chat never shows it as Writer's command.
  it("keeps a foreign call foreign through the note", () => {
    const started = (id: string, foreign?: boolean): AgentEvent =>
      ({
        type: "tool-call-started",
        toolCallId: id,
        messageId: "m",
        tool: "mcp__writer__search",
        parentToolCallId: null,
        ...(foreign ? { foreign } : {}),
      }) as AgentEvent;
    const fold = foldAssistantEvents([started("t1", true), started("t2")]);
    expect(fold.tools.map((t) => t.foreign)).toEqual([true, undefined]);
    const doc = base();
    doc.messages = [
      { id: "u", role: "user", at: T0, text: "go" },
      { id: "a", role: "assistant", at: T0 + 1, text: "", tools: fold.tools, reason: "completed" },
    ];
    const back = chatFromNote(parseChatNote(serializeChatNote(doc)), { projectPath: null });
    const blocks = back.turns.flatMap((t) => t.blocks).filter((b) => b.kind === "tool");
    expect(blocks.map((b) => writerCommandOf(b))).toEqual([undefined, "search"]);
  });
});

describe("helpers", () => {
  it("builds the context line without contents", () => {
    expect(
      contextLine([
        { kind: "active-note", path: "Plan.md", inline: false },
        { kind: "tag", tag: "client" },
        { kind: "folder", path: "Clients" },
        { kind: "selection", path: "A.md", text: "SECRET", fromLine: 3, toLine: 9 },
        { kind: "project-instructions", path: "P/AGENTS.md" },
        { kind: "project-source", source: { kind: "tag", tag: "x", raw: "#x" } },
      ]),
    ).toBe("[[Plan]], #client, Clients/, selection of [[A]] (lines 3-9), project sources (1)");
  });

  it("spells raw JSON numbers and keys like the Rust canonical writer", () => {
    for (const x of [
      1.0, 1e20, 1e-7, -0, 0.5, 100000, 1e21, 1e-6, 1.5e-7, -161647069304469.125,
      161647069304469.125,
    ]) {
      expect(canonicalJsonStringify(x), String(x)).toBe(String(x));
    }
    expect(canonicalJsonStringify({ n: 1.0, b: 2, z: [1e-7, 1e20, 0.5] })).toBe(
      '{"b":2,"n":1,"z":[1e-7,100000000000000000000,0.5]}',
    );
    expect(canonicalJsonStringify({ "\u{1F600}": 1, "\uFFFF": 2, a: 3 })).toBe(
      '{"a":3,"\uFFFF":2,"\u{1F600}":1}',
    );
  });

  it("derives titles from the first message", () => {
    expect(titleFromMessage("  hello\n world ")).toBe("hello world");
    expect(titleFromMessage("x".repeat(100)).length).toBe(60);
    expect(titleFromMessage("   ")).toBe("New chat");
  });

  it("builds a capped replay seed, newest messages first kept", () => {
    const doc = base();
    doc.messages = Array.from({ length: 40 }, (_, i) => ({
      role: i % 2 === 0 ? ("user" as const) : ("assistant" as const),
      id: `m${i}`,
      at: i,
      text: `message ${i} ${"w".repeat(400)}`,
    }));
    const seed = replaySeed(doc, 1000);
    expect(seed.turnsIncluded).toBeLessThan(40);
    expect(seed.turnsIncluded).toBeGreaterThan(0);
    expect(seed.text).toContain("message 39");
    expect(seed.text).not.toContain("message 0 ");
    expect(seed.text).toContain("[Resumed from notes]");
    expect(Math.ceil(Array.from(seed.text).length / 4)).toBeLessThanOrEqual(1100);
  });

  for (const name of ["unsent", "branched", "attached", "attached-in-project"]) {
    it(`replays ${name}.md exactly like the Rust fold (shared golden text)`, () => {
      const dir = join(FIXTURES, "replay-seed");
      const md = readFileSync(join(dir, `${name}.md`), "utf8");
      const seed = replaySeed(parseChatNote(md), 1000);
      const txtPath = join(dir, `${name}.txt`);
      if (process.env.WRITER_UPDATE_GOLDEN || !existsSync(txtPath)) {
        mkdirSync(dir, { recursive: true });
        writeFileSync(txtPath, seed.text);
      }
      expect(seed.text).toBe(readFileSync(txtPath, "utf8"));
      if (name === "branched") {
        expect(seed.text).toContain(
          "[This chat branched from \"Plan the 'review'\"; its summary follows.]",
        );
        expect(seed.turnsIncluded).toBeLessThan(seed.turnsTotal);
      }
      if (name === "attached") {
        expect(seed.text).toContain("User: (attached: .writer/chats/assets/photo 1.jpg)");
        expect(seed.turnsIncluded).toBe(seed.turnsTotal);
      }
      if (name === "unsent") {
        expect(seed.text).not.toContain("Only the client ones.");
        expect(seed.turnsTotal).toBe(2);
      }
    });
  }
});

describe("image embed lines", () => {
  it("matches the fold rule for plain paths and wikilink breakers", () => {
    expect(embedLine("assets/plain.png", "")).toBe("![[assets/plain.png]]");
    expect(embedLine("assets/a [1].png", "")).toBe("![](assets/a%20%5B1%5D.png)");
    expect(embedLine("notes/a|b.png", "")).toBe("![](notes/a%7Cb.png)");
    expect(embedLine("assets/with space.png", "")).toBe("![[assets/with space.png]]");
    const doc = base();
    doc.messages = [
      {
        role: "user",
        id: "m-u1",
        at: T0,
        text: "See these images.",
        images: ["assets/plain.png", "assets/a [1].png", "notes/a|b.png"],
      },
    ];
    expect(serializeChatNote(doc)).toContain(
      "![[assets/plain.png]]\n![](assets/a%20%5B1%5D.png)\n![](notes/a%7Cb.png)",
    );
  });
});

describe("selection quotes in the note", () => {
  const withSelections = (): ChatNoteDoc => {
    const d = base();
    d.messages[0]!.context = "selection of [[Notes/A]] (lines 2-3)";
    d.messages[0]!.selections = [{ path: "Notes/A.md", from: 2, to: 3, text: "quoted\nlines" }];
    return d;
  };

  it("stores the quoted text in the message comment and parses it back", () => {
    const note = serializeChatNote(withSelections());
    // the quoted text rides in the `writer:msg` comment; the context line never holds contents
    const line = note.split("\n").find((l) => l.startsWith("<!-- writer:msg"))!;
    expect(line).toContain('"selections"');
    expect(note).toContain("selection of [[Notes/A]] (lines 2-3)");
    expect(note).not.toContain("quoted\nlines");
    const parsed = parseChatNote(note);
    expect(parsed.messages[0]!.selections).toEqual([
      { path: "Notes/A.md", from: 2, to: 3, text: "quoted\nlines" },
    ]);
    expect(serializeChatNote(parsed)).toBe(note);
  });

  it("a message without selections parses unchanged", () => {
    const parsed = parseChatNote(serializeChatNote(base()));
    expect(parsed.messages[0]!.selections).toBeUndefined();
  });

  it("reads back only entries of the shape written", () => {
    const doc = withSelections();
    doc.messages[0]!.selections = [
      { path: "A.md", from: 1, to: 2, text: "ok" },
      { path: "" } as never,
      { path: "B.md", from: Number.NaN, to: 2, text: "x" } as never,
    ];
    const parsed = parseChatNote(serializeChatNote(doc));
    expect(parsed.messages[0]!.selections).toEqual([{ path: "A.md", from: 1, to: 2, text: "ok" }]);
  });
});

describe("inline quotes in the note", () => {
  const typed =
    '> [from @Notes/A.md, lines 2-3]\n> quoted\n>\n> lines\ntighten this\n\n> [from @"My Notes/B.md", lines 1-1]\n> more\nand this';

  it("the text is stored as typed, so a reopened chat renders the same quotes", () => {
    const d = base();
    d.messages[0]!.text = typed;
    const note = serializeChatNote(d);
    const parsed = parseChatNote(note);
    expect(parsed.messages[0]!.text).toBe(typed);
    expect(splitQuotes(parsed.messages[0]!.text).map((p) => p.kind)).toEqual([
      "quote",
      "text",
      "quote",
      "text",
    ]);
    expect(serializeChatNote(parsed)).toBe(note);
  });

  it("a footer ref without text stores no selection copy (the text is in the message)", () => {
    expect(selectionQuotes(quoteRefs(typed), typed)).toEqual([]);
    expect(
      selectionQuotes(
        [{ kind: "selection", path: "A.md", text: "t", fromLine: 1, toLine: 1 }],
        typed,
      ),
    ).toHaveLength(1);
  });

  it("the preview and the default title skip the quotes", () => {
    expect(previewOf(typed)).toBe("tighten this and this");
    expect(titleFromMessage(typed)).toBe("tighten this and this");
    expect(titleFromMessage("> [from @A.md, lines 1-1]\n> only a quote")).toBe("New chat");
    // a quote the user typed themselves (no header) is theirs and stays
    expect(previewOf("> my own quote\nreply")).toBe("> my own quote reply");
  });
});

describe("folding events", () => {
  const golden = import.meta.glob("@shared/agent-golden/*.events.json", {
    eager: true,
    import: "default",
  }) as Record<string, AgentEvent[]>;
  const get = (n: string) => Object.entries(golden).find(([k]) => k.includes(n))![1];

  it("plain turn: final text, no tools, completed", () => {
    const f = foldAssistantEvents(get("ok-turn"));
    expect(f.text).toBe("ok");
    expect(f.tools).toEqual([]);
    expect(f.reason).toBe("completed");
  });

  it("denied tool: the trail records the rejected call with its input", () => {
    const f = foldAssistantEvents(get("permission-deny"));
    expect(f.tools).toHaveLength(1);
    expect(f.tools[0].tool).toBe("Bash");
    expect(f.tools[0].outcome).not.toBe("ok");
    expect(JSON.stringify(f.tools[0].input)).toContain("print(2)");
    expect(f.text).toContain("Denied");
  });

  it("interrupted turn: reason is interrupted and the open tool is not ok", () => {
    const f = foldAssistantEvents(get("interrupt"));
    expect(f.reason).toBe("interrupted");
    expect(f.tools.every((t) => t.outcome !== "ok")).toBe(true);
  });

  it("every golden stream folds into a note that parses back", () => {
    for (const [file, events] of Object.entries(golden)) {
      const f = foldAssistantEvents(events);
      const d = base();
      d.messages = [
        { role: "assistant", id: "a", at: T0, text: f.text, reason: f.reason, tools: f.tools },
      ];
      const back = parseChatNote(serializeChatNote(d));
      expect(back.messages[0].text, file).toBe(normalizeText(f.text));
      expect(back.messages[0].tools ?? [], file).toEqual(JSON.parse(JSON.stringify(f.tools)));
    }
  });
});

describe("handoff comment parse", () => {
  it("recognises a handoff comment anywhere in the body and never as message text", () => {
    const line = `<!-- writer:handoff {"from":"dev-a","to":"dev-b","epoch":2,"at":5,"source":"agent","summary":"Goal"} -->`;
    const note = `---\nwriter-chat-id: ${ID}\n---\n\n## user · 2026-11-17 09:12\n<!-- writer:msg {"id":"m1","at":1} -->\n\n${line}\n\nAfter the comment.\n`;
    const parsed = parseChatNote(note);
    expect(parsed.handoff?.summary).toBe("Goal");
    expect(parsed.messages[0]!.text).toBe("After the comment.");
    expect(parsed.messages.every((m) => !m.text.includes("writer:handoff"))).toBe(true);
  });

  it("drops handoff shapes Rust rejects (epoch out of u32, non-integer at)", () => {
    const bad = [
      { epoch: -1 },
      { epoch: 1.5 },
      { epoch: 4294967296 },
      { at: 1.5 },
      { at: Number.NaN },
    ];
    for (const over of bad) {
      const comment = {
        from: "dev-a",
        to: "dev-b",
        epoch: 2,
        at: 5,
        source: "agent",
        summary: "Goal",
        ...over,
      };
      const note = `---\nwriter-chat-id: ${ID}\n---\n\n## user · 2026-11-17 09:12\n<!-- writer:msg {"id":"m1","at":1} -->\n\nAfter.\n\n<!-- writer:handoff ${JSON.stringify(comment)} -->\n`;
      const parsed = parseChatNote(note);
      expect(parsed.handoff, JSON.stringify(over)).toBeUndefined();
      expect(serializeChatNote(parsed)).not.toContain("writer:handoff");
    }
    // a valid comment still parses and round-trips
    const good = `---\nwriter-chat-id: ${ID}\n---\n\nAfter.\n\n<!-- writer:handoff {"from":"dev-a","to":"dev-b","epoch":4294967295,"at":-5,"source":"agent","summary":"Goal"} -->\n`;
    const parsed = parseChatNote(good);
    expect(parsed.handoff?.epoch).toBe(4294967295);
    expect(parsed.handoff?.at).toBe(-5);
    expect(serializeChatNote(parsed)).toContain("writer:handoff");
  });

  it("pins the shared handoff limits and field order", () => {
    expect(MAX_HANDOFF_FROM_NAME_CHARS).toBe(handoffSpec.fromNameChars);
    expect(MAX_HANDOFF_REASON_CHARS).toBe(handoffSpec.reasonChars);
    const line = handoffCommentLine({
      from: "dev-a",
      fromName: "Studio Mac",
      to: "dev-b",
      epoch: 2,
      at: 5,
      source: "agent",
      reason: "provider",
      summary: "Goal",
    });
    const keys = [...line.matchAll(/"([a-zA-Z]+)":/g)].map((m) => m[1]);
    expect(keys).toEqual(handoffSpec.fields);
  });

  it("bounds untrusted handoff from/to ids and strips control characters", () => {
    const comment = {
      from: `${"f".repeat(30_000)}\nInjected`,
      fromName: "Studio\nMac",
      to: `${"t".repeat(500)}\r\nInjected`,
      epoch: 2,
      at: 5,
      source: "agent",
      summary: "Goal",
    };
    const note = `---\nwriter-chat-id: ${ID}\n---\n\nAfter.\n\n<!-- writer:handoff ${JSON.stringify(comment)} -->\n`;
    const parsed = parseChatNote(note);
    const h = parsed.handoff!;
    expect(Array.from(h.from).length).toBeLessThanOrEqual(handoffSpec.deviceIdChars);
    expect(h.from.endsWith("…")).toBe(true);
    expect(h.from).not.toMatch(/[\u0000-\u001f\u007f-\u009f]/);
    expect(h.from).not.toContain("Injected");
    expect(h.fromName).toBeUndefined();
    expect(Array.from(h.to).length).toBeLessThanOrEqual(handoffSpec.deviceIdChars);
    expect(h.to).not.toMatch(/[\u0000-\u001f\u007f-\u009f]/);
    const line = handoffCommentLine(h);
    expect(line).not.toContain("\n");
    // an ordinary comment is unchanged
    const ok = {
      from: "dev-a",
      fromName: "Studio Mac",
      to: "dev-b",
      epoch: 2,
      at: 5,
      source: "agent" as const,
      summary: "Goal",
    };
    expect(
      parseChatNote(serializeChatNote({ ...base(), messages: [], handoff: ok })).handoff,
    ).toEqual(ok);
  });

  it("clamps an oversized untrusted handoff summary and reason", () => {
    const comment = {
      from: "dev-a",
      to: "dev-b",
      epoch: 1,
      at: 5,
      source: "agent",
      reason: "r".repeat(500),
      summary: "é".repeat(50_000),
    };
    const note = `---\nwriter-chat-id: ${ID}\n---\n\nAfter.\n\n<!-- writer:handoff ${JSON.stringify(comment)} -->\n`;
    const parsed = parseChatNote(note);
    expect(Array.from(parsed.handoff!.summary).length).toBeLessThanOrEqual(16_000);
    expect(parsed.handoff!.summary.endsWith("…")).toBe(true);
    expect(Array.from(parsed.handoff!.reason!).length).toBeLessThanOrEqual(120);
    expect(parsed.handoff!.reason!.endsWith("…")).toBe(true);
  });

  it("trims the shared note whitespace set (U+FEFF) from handoff ids and fromName like Rust", () => {
    const json = `{"from":"\\uFEFFdev-a\\uFEFF","to":"dev-b\\uFEFF","epoch":2,"at":5,"source":"agent","fromName":"\\uFEFF","summary":"Goal"}`;
    const note = `---\nwriter-chat-id: ${ID}\n---\n\nAfter.\n\n<!-- writer:handoff ${json} -->\n`;
    const h = parseChatNote(note).handoff!;
    expect(h.from).toBe("dev-a");
    expect(h.to).toBe("dev-b");
    expect(h.fromName).toBeUndefined();
    // U+0085 is a control character on both sides and is stripped before trimming
    const nel = `---\nwriter-chat-id: ${ID}\n---\n\nAfter.\n\n<!-- writer:handoff ${JSON.stringify({ from: "dev\u0085a", to: "dev\u0085b", epoch: 2, at: 5, source: "agent", summary: "Goal" })} -->\n`;
    const hn = parseChatNote(nel).handoff!;
    expect(hn.from).toBe("deva");
    expect(hn.to).toBe("devb");
  });
});

describe("malformed note fields follow the shared strict rules", () => {
  it("drops bad selections, summaries, reasons, tools; keeps indented/oversized quotes as text; matches the golden", () => {
    for (const name of [
      "malformed-fields",
      "malformed-meta",
      "malformed-headers",
      "malformed-trimmed-float",
      "malformed-numbers",
      "header-variants",
      "header-time-range",
      "bom-note",
      "tool-roundtrip",
      "reordered-changes",
      "whitespace-edges",
      "canonical-json",
      "frontmatter-crlf",
      "frontmatter-dots-then-fence",
      "frontmatter-scalar-coercion",
      "whitespace-shared-set",
    ]) {
      const text = readFileSync(join(FIXTURES, `${name}.md`), "utf8");
      const parsed = parseChatNote(text);
      const projection = {
        meta: parsed.meta,
        trimmed: parsed.trimmed,
        turns: parsed.messages,
        ...(parsed.sessionChanges ? { sessionChanges: parsed.sessionChanges } : {}),
        serialized: serializeChatNote(parsed),
      };
      const jsonPath = join(FIXTURES, `${name}.parsed.json`);
      if (process.env.WRITER_UPDATE_GOLDEN || !existsSync(jsonPath)) {
        writeFileSync(jsonPath, `${JSON.stringify(projection, null, 2)}\n`);
      }
      expect(JSON.parse(JSON.stringify(projection)), name).toEqual(
        JSON.parse(readFileSync(jsonPath, "utf8")),
      );
      // stable round trip
      const round = serializeChatNote(parseChatNote(serializeChatNote(parsed)));
      expect(round, name).toBe(serializeChatNote(parsed));
    }
    const parsed = parseChatNote(readFileSync(join(FIXTURES, "malformed-fields.md"), "utf8"));
    expect(parsed.meta.backend).toBeNull();
    expect(parsed.messages[0]!.selections).toEqual([
      { path: "A.md", from: 1, to: 2, text: "ok" },
      { path: "D.md", from: 0, to: 4294967295, text: "max" },
    ]);
    expect(parsed.messages[0]!.summaries).toEqual([
      { chatId: "p1", title: "Parent", text: "sum", replay: true },
      { chatId: "p4", title: "FalseReplay", text: "sum", replay: false },
    ]);
    expect(parsed.messages[0]!.reason).toBeUndefined();
    expect(parsed.messages[0]!.text).toContain("> [from @a.md, lines 4294967296-4294967297]");
    expect(parsed.messages[0]!.text).toContain('> [from @"a"x, lines 1-2]');
    expect(parsed.messages[1]!.reason).toBe("max-turns");
    // one malformed tool entry is skipped, the valid entries stay (including an empty sub summary)
    expect(parsed.messages[1]!.tools).toHaveLength(2);
    expect(parsed.messages[1]!.tools![1]!.sub?.summary).toBe("");
    expect(parsed.sessionChanges).toEqual([
      { path: "Second.md", status: "added", added: 2, removed: 0 },
    ]);
  });

  it("normalises reordered changes, selections and summaries with per-entry filtering", () => {
    const parsed = parseChatNote(readFileSync(join(FIXTURES, "reordered-changes.md"), "utf8"));
    expect(parsed.messages[0]!.selections).toEqual([{ path: "A.md", from: 1, to: 2, text: "ok" }]);
    expect(parsed.messages[0]!.summaries).toEqual([
      { chatId: "p1", title: "Parent", text: "sum", replay: true },
    ]);
    expect(parsed.messages[0]!.context).toBe("");
    expect(parsed.messages[1]!.changes).toEqual({
      turnId: "t-reordered",
      files: [
        { path: "Plan.md", status: "modified", added: 3, removed: 1 },
        { path: "New.md", status: "added", added: 12, removed: 0, noDiff: true },
      ],
    });
    const serialized = serializeChatNote(parsed);
    expect(serialized).not.toContain("> context:");
    expect(serialized).toContain(
      '{"turnId":"t-reordered","files":[{"path":"Plan.md","status":"modified","added":3,"removed":1},{"path":"New.md","status":"added","added":12,"removed":0,"noDiff":true}]}',
    );
  });

  it("normalises nested writerCommand and ask fields in tool entries", () => {
    const parsed = parseChatNote(readFileSync(join(FIXTURES, "tool-roundtrip.md"), "utf8"));
    const tools = parsed.messages[1]!.tools!;
    const t8 = tools.find((t) => t.id === "t8")!;
    expect(t8.writerCommand).toEqual({ command: "create", input: {}, streamed: [] });
    expect("vault" in t8.writerCommand!).toBe(false);
    const t9 = tools.find((t) => t.id === "t9")!;
    expect(t9.ask).toEqual({
      status: "answered",
      answers: [{ question: "Proceed?", answers: ["yes"] }],
    });
    const serialized = serializeChatNote(parsed);
    expect(serialized).toContain('"writerCommand":{"command":"create","input":{},"streamed":[]}');
    expect(serialized).toContain(
      '"ask":{"status":"answered","answers":[{"question":"Proceed?","answers":["yes"]}]}',
    );
  });

  it("parses malformed metadata and headers with the shared strict rules", () => {
    const meta = parseChatNote(readFileSync(join(FIXTURES, "malformed-meta.md"), "utf8")).meta;
    expect(meta.sessionId).toBe("12");
    expect(meta.createdAt).toBe(0);
    expect(meta.updatedAt).toBe(-5);
    expect(meta.turns).toBe(4294967295);
    expect(meta.archivedAt).toBeNull();
    expect(meta.branchMessage).toBe("7");
    expect(meta.owner).toBe("dev-a");
    expect(meta.ownerAt).toBe(2);
    expect(meta.parentId).toBeUndefined();
    expect(meta.branchedAt).toBeUndefined();
    expect(meta.ownerEpoch).toBeUndefined();
    // negative and fractional whole fields fall back identically on both twins
    const edge = parseChatNote(
      "---\nwriter-chat-id: x\nwriter-chat-turns: -3\nwriter-chat-created: 1.5\n---\n",
    );
    expect(edge.meta.turns).toBe(0);
    expect(edge.meta.createdAt).toBe(0);
    const headers = parseChatNote(readFileSync(join(FIXTURES, "malformed-headers.md"), "utf8"));
    expect(headers.messages.map((m) => m.at)).toEqual([
      0,
      Date.UTC(2027, 0, 1, 0, 0),
      0,
      Date.UTC(1905, 1, 3, 4, 5),
      Date.UTC(2026, 0, 99, 99, 99),
      Date.UTC(2026, 10, 17, 9, 12),
    ]);
  });

  it("drops an out-of-safe-range at on writer:msg and on the handoff comment", () => {
    const parsed = parseChatNote(readFileSync(join(FIXTURES, "malformed-numbers.md"), "utf8"));
    const last = parsed.messages[parsed.messages.length - 1]!;
    expect(last.id).toBe("m-huge-at");
    expect(last.at).toBe(1794906840000);
    expect(parsed.handoff?.summary).toBe("ok");
    expect(parsed.handoff?.at).toBe(5000);
  });

  it("reads header times after any gap character (none, tab, padded) like Rust", () => {
    const parsed = parseChatNote(readFileSync(join(FIXTURES, "header-variants.md"), "utf8"));
    expect(parsed.messages.map((m) => m.id)).toEqual(["m-nospace", "m-tab", "m-padded"]);
    const expected = Date.UTC(2026, 10, 17, 9, 12);
    expect(parsed.messages.map((m) => m.at)).toEqual([expected, expected, expected]);
  });

  it("accepts message at values only inside the JS Date range and pads years to four digits", () => {
    const parsed = parseChatNote(readFileSync(join(FIXTURES, "header-time-range.md"), "utf8"));
    expect(parsed.messages.map((m) => m.id)).toEqual([
      "m-year-one",
      "m-year-9999",
      "m-huge",
      "m-negative-huge",
    ]);
    expect(parsed.messages.map((m) => m.at)).toEqual([
      -62135596800000,
      253402300799999,
      Date.UTC(2026, 10, 17, 9, 12),
      0,
    ]);
    const serialized = serializeChatNote(parsed);
    expect(serialized).toContain("## user · 0001-01-01 00:00");
    expect(serialized).toContain("## assistant · 9999-12-31 23:59");
  });

  it("omits a whitespace-only message context on serialisation", () => {
    const doc = base();
    doc.messages[0]!.context = " ";
    const note = serializeChatNote(doc);
    expect(note).not.toContain("> context:");
  });

  it("strips a leading BOM and keeps user frontmatter like Rust", () => {
    const raw = readFileSync(join(FIXTURES, "bom-note.md"), "utf8");
    expect(raw.startsWith("\uFEFF")).toBe(true);
    const parsed = parseChatNote(raw);
    expect(parsed.extraFrontmatter).toBe("custom: 1");
    expect(serializeChatNote(parsed)).toContain("custom: 1");
  });

  it("normalises unicode whitespace and lone CR edge lines like Rust", () => {
    expect(normalizeText("\u00A0\nhello\n\u00A0")).toBe("hello");
    expect(normalizeText("hello\n\r")).toBe("hello");
    // Unicode White_Space plus U+FEFF (JS \s plus U+0085), twin of Rust `note_ws`
    expect(normalizeText("   ")).toBe("");
    expect(normalizeText("  \n  ")).toBe("");
    expect(normalizeText("\uFEFF\nhello")).toBe("hello");
    expect(normalizeText("\u0085\nhello")).toBe("hello");
    expect(normalizeText("hello\n\uFEFF")).toBe("hello");
    expect(previewOf("a\uFEFFb")).toBe("a b");
    expect(previewOf("a\u0085b")).toBe("a b");
    expect(titleFromMessage("a\uFEFFb")).toBe("a b");
    const header = parseChatNote(
      `---\nwriter-chat-id: ${ID}\n---\n\n## user · \uFEFF2026-11-17 09:12\n\nhi\n`,
    );
    expect(header.messages[0]!.at).toBe(Date.UTC(2026, 10, 17, 9, 12));
    const doc = base();
    doc.messages = [{ role: "user", id: "m1", at: T0, text: "\u00A0\nhello\n\u00A0" }];
    expect(serializeChatNote(doc)).toContain("\n\nhello");
    doc.messages[0]!.text = "hello\n\r";
    expect(serializeChatNote(doc)).toContain("\n\nhello");
    doc.messages[0]!.text = "   ";
    expect(serializeChatNote(doc)).not.toContain("\n\n   \n");
    doc.messages[0]!.text = "hi";
    doc.messages[0]!.context = "a\uFEFFb";
    expect(serializeChatNote(doc)).toContain("> context: a b");
  });

  it("uses the shared note whitespace set for blank metadata and trims note payloads", () => {
    const id = `---\nwriter-chat-id: ${ID}\n`;
    for (const title of ['"\uFEFF"', '"\u0085"']) {
      const parsed = parseChatNote(`${id}writer-chat-title: ${title}\n---\n`);
      expect(parsed.meta.title, title).toBe("New chat");
    }
    // content with a trailing NEL/FEFF stays content (only the blank check trims)
    const kept = parseChatNote(`${id}writer-chat-title: "Title\u0085"\n---\n`);
    expect(kept.meta.title).toBe("Title\u0085");
    const nel = parseChatNote(
      `${id}---\n\n## user · 2026-11-17 09:12\n<!-- writer:msg \u0085{"id":"m1","at":1} -->\n\nHi.\n`,
    );
    expect(nel.messages[0]!.id).toBe("m1");
    const feff = parseChatNote(
      `${id}---\n\n## user · 2026-11-17 09:12\n<!-- writer:msg \uFEFF{"id":"m2","at":1} -->\n\nHi.\n`,
    );
    expect(feff.messages[0]!.id).toBe("m2");
  });

  it("serialises a non-finite usage cost as null and parses costUsd: null as no usage", () => {
    const doc = base();
    doc.meta.usage = { inputTokens: 1, outputTokens: 2, costUsd: Number.POSITIVE_INFINITY };
    expect(serializeChatNote(doc)).toContain("  costUsd: null\n");
    const nullCost = parseChatNote(
      `---\nwriter-chat-id: ${ID}\nwriter-chat-usage:\n  inputTokens: 1\n  outputTokens: 2\n  costUsd: null\n---\n`,
    );
    expect(nullCost.meta.usage).toBeNull();
  });

  it("drops unknown handoff comment keys like the Rust struct", () => {
    const note = `---\nwriter-chat-id: ${ID}\n---\n\nAfter.\n\n<!-- writer:handoff {"from":"dev-a","to":"dev-b","epoch":2,"at":5,"source":"agent","summary":"Goal","extra":1,"replay":true} -->\n`;
    const parsed = parseChatNote(note);
    expect(Object.keys(parsed.handoff!)).toEqual([
      "from",
      "to",
      "epoch",
      "at",
      "source",
      "summary",
    ]);
    expect(parsed.handoff).toEqual({
      from: "dev-a",
      to: "dev-b",
      epoch: 2,
      at: 5,
      source: "agent",
      summary: "Goal",
    });
  });

  it("serializes numeric tool input keys in JavaScript object order (C10)", () => {
    const md = readFileSync(join(FIXTURES, "event-sequences/json-number-key-order.md"), "utf8");
    const parsed = parseChatNote(md);
    const again = serializeChatNote(parsed);
    expect(again).toContain(
      '"input":{"1":"one","2":"two","10":"ten","a":"ay","nested":{"1":0,"2":[1]}}',
    );
    expect(again).toBe(md);
  });
});
