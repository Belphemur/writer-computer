// @vitest-environment jsdom
import type { PermissionSuggestion } from "@features/agent/web/lib/events";
import { describe, expect, it, vi } from "vite-plus/test";
import writerCommands from "@shared/agent-tools/writer-commands.json";
import permissionVectors from "@shared/permission-choices.json";
import { contextRefLabel, estimateTokens } from "@features/agent/web/lib/context-text";
import { createEventPump } from "@features/agent/web/lib/client";
import type { AgentEvent, AgentEventEnvelope } from "@features/agent/web/lib/events";
import { renderAgentMarkdown, wikilinkTarget } from "@features/agent/web/lib/markdown";
import { candidatesFromResults, searchMentions } from "@features/agent/web/lib/mentions";
import {
  createMockAgentClient,
  pickScenario,
  splitTurns,
  type Goldens,
} from "@features/agent/web/lib/mock-client";
import {
  KIND_LABEL,
  overChars,
  permissionChoices,
  alwaysChoice,
  alwaysTooLong,
  permissionKind,
  permissionSummary,
  primaryArg,
  toolKind,
  toolLabel,
  truncate,
  writerCommandSpec,
  type ToolKind,
} from "@features/agent/web/lib/tool-kinds";
import { capWriterArgs } from "@features/agent/web/lib/chat-note";
import { keptReport, MAX_SUBAGENT_SUMMARY_CHARS } from "@features/agent/web/lib/subagents";
import { agentSettingsFrom } from "@features/agent/web/lib/agent-settings";
import { goldens } from "@features/agent/tests/helpers/agent-goldens";

describe("tool kinds", () => {
  it("maps tools to kinds", () => {
    expect(
      ["Bash", "Edit", "Write", "Read", "WebFetch", "Task", "mcp__x__y"].map(toolKind),
    ).toEqual(["execute", "edit", "edit", "read", "fetch", "agent", "other"]);
  });
  it("renders Writer's own MCP tools by what they do", () => {
    expect(toolKind("mcp__writer__search")).toBe("search");
    expect(toolKind("mcp__writer__graph_backlinks")).toBe("search");
    expect(toolKind("mcp__writer__read")).toBe("read");
    // a write is an edit by the registry's kind (ADR 2026-12-16), another server's tool the generic row
    expect(toolKind("mcp__writer__create")).toBe("edit");
    expect(toolKind("mcp__other__create")).toBe("other");
    expect(toolLabel("mcp__writer__search", { query: "pricing" }, false)).toBe("Searched pricing");
    expect(toolLabel("mcp__writer__read", { file: "a/note.md" }, true)).toBe("Reading note.md");
    // rows of old chats keep their rendering
    expect(toolKind("Grep")).toBe("search");
    expect(toolKind("Glob")).toBe("search");
  });
  it("labels rows with the verb and the primary argument", () => {
    expect(toolLabel("Bash", { command: "ls -la\nmore" }, false)).toBe("Ran ls -la");
    expect(toolLabel("Read", { file_path: "/v/a/note.md" }, true)).toBe("Reading note.md");
    expect(primaryArg("Grep", { pattern: "todo" })).toBe("todo");
    expect(toolLabel("Weird", {}, false)).toBe("Used Weird");
  });
  it("derives always-allow choices only from the suggestions the CLI sent", () => {
    const rules = permissionChoices([
      {
        type: "addRules",
        behavior: "allow",
        destination: "localSettings",
        rules: [{ toolName: "Bash", ruleContent: "python3 -c 'print(1)'" }],
      },
    ]);
    expect(rules.map((c) => c.persist)).toEqual(["project", "session"]);
    expect(rules[0]!.rule).toBe("Bash(python3 -c 'print(1)')");
    expect(
      permissionChoices([{ type: "setMode", mode: "acceptEdits", destination: "session" }]).map(
        (c) => c.persist,
      ),
    ).toEqual(["accept-edits"]);
    // the host offers the same for a chat it runs (`permission_update.rs`)
    for (const { name, suggestions, offered } of permissionVectors) {
      const choices = permissionChoices(suggestions as never);
      for (const [place, persist] of [
        ["chat", "session"],
        ["project", "project"],
      ] as const) {
        const choice = choices.find((c) => c.persist === persist);
        const expected = offered[place];
        expect(choice?.rule ?? null, `${name}: ${place}`).toEqual(
          expected ? expected.shown.join(", ") || null : null,
        );
        expect(choice !== undefined, `${name}: ${place}`).toBe(expected !== null);
        // the rules to save: the ticked patterns, or what is shown, and never "all of them"
        if (choice) expect([expected?.rules, expected?.shown]).toContainEqual(choice.rules);
        if (expected?.rules.length === 0) expect(choice?.rules).toEqual(expected.shown);
      }
    }
    expect(permissionChoices([])).toEqual([]);
    expect(permissionChoices([{ type: "addRules", behavior: "deny", rules: [] }])).toEqual([]);
  });
  // a rule over `shared/shell-rule-limits.json` cannot be kept for good: no project choice, so the
  // press cannot fail on the store's limit (the chat's choice stays, it stores nothing)
  it("offers no project choice for a rule over the limit, and says so", () => {
    const rule = (n: number) => `${"x".repeat(n - 2)}:*`;
    const addRule = (n: number): PermissionSuggestion[] => [
      {
        type: "addRules",
        behavior: "allow",
        destination: "localSettings",
        rules: [{ toolName: "Bash", ruleContent: rule(n) }],
      },
    ];
    expect(permissionChoices(addRule(1024)).map((c) => c.persist)).toEqual(["project", "session"]);
    expect(alwaysTooLong(addRule(1024))).toBe(false);
    expect(permissionChoices(addRule(1025)).map((c) => c.persist)).toEqual(["session"]);
    expect(alwaysTooLong(addRule(1025))).toBe(true);
    expect(alwaysChoice(addRule(1025))).toBeUndefined();
    // the exact-command proposal of a long command: nothing to offer, and the card says why
    const exact: PermissionSuggestion[] = [
      {
        type: "addRules",
        behavior: "allow",
        destination: "localSettings",
        proposal: "exact",
        rules: [{ toolName: "Bash", ruleContent: "x".repeat(1500) }],
      },
    ];
    expect(permissionChoices(exact)).toEqual([]);
    expect(alwaysTooLong(exact)).toBe(true);
    // only the shell tool's rules are limited (Writer keeps no other tool's): the table's role says
    const readRule: PermissionSuggestion[] = [
      {
        type: "addRules",
        behavior: "allow",
        destination: "localSettings",
        rules: [{ toolName: "Read", ruleContent: "x".repeat(1500) }],
      },
    ];
    expect(permissionChoices(readRule).map((c) => c.persist)).toEqual(["project", "session"]);
    expect(alwaysTooLong(readRule)).toBe(false);
    // characters, not UTF-16 units: 1024 emoji fit
    expect(
      alwaysTooLong(
        addRule(1024).map((s) => ({
          ...s,
          rules: [{ toolName: "Bash", ruleContent: "😀".repeat(1024) }],
        })),
      ),
    ).toBe(false);
    // a request with no rule to offer is not "too long"
    expect(alwaysTooLong([{ type: "setMode", mode: "acceptEdits", destination: "session" }])).toBe(
      false,
    );
  });
  it("words the card body per tool kind", () => {
    const base = {
      requestId: "r",
      toolCallId: null,
      displayName: null,
      description: null,
      decisionReason: null,
      suggestions: [],
    };
    expect(permissionSummary({ ...base, tool: "Bash", input: { command: "rm x" } })).toBe(
      "The agent wants to run Bash: rm x",
    );
    expect(permissionSummary({ ...base, tool: "Write", input: { file_path: "a.md" } })).toBe(
      "The agent wants to write a.md",
    );
    expect(permissionSummary({ ...base, tool: "Edit", input: { file_path: "a.md" } })).toBe(
      "The agent wants to edit a.md",
    );
    expect(permissionSummary({ ...base, tool: "WebFetch", input: { url: "https://x.test" } })).toBe(
      "The agent wants to use WebFetch: https://x.test",
    );
    // a Writer write has the registry's kind `edit`, but the card still says the use of its tool
    // (ADR 2026-12-16: approval cards unchanged), never "edit" for a delete
    expect(
      permissionSummary({ ...base, tool: "mcp__writer__delete", input: { path: "Plan.md" } }),
    ).toBe("The agent wants to use mcp__writer__delete: Plan.md");
    // a shell request stays a command run, a bare `writer` line too
    const shell = { ...base, tool: "Bash", input: { command: "writer search query=x" } };
    expect(permissionKind(shell).kind).toBe("execute");
    expect(permissionSummary(shell)).toBe("The agent wants to run Bash: writer search query=x");
  });

  // ADR 2026-12-16: the permission card reads exactly as before the registry described Writer's
  // calls. The old hand-written classes (`writer-mcp.json`, deleted) and the old card's reading of
  // them are frozen here as the reference: for every Writer tool and every input of one key (so a
  // key the card used to pick is never hidden by another), the summary and the "Type:" line match.
  it("words a Writer tool's permission and its type as before the registry described it", () => {
    const FALLBACK = ["description", "query", "path", "file_path", "command", "url"];
    const OLD_CLASSES: [RegExp, ToolKind, string[]][] = [
      [
        /^(search|search_context|files|folders|tags?|tasks|graph_.+|bases?(_.+)?|dql|properties|property_read)$/,
        "search",
        ["query", "file", "path", "name", "tag", "format"],
      ],
      [/^(read|file|folder|outline|wordcount|active|status|vaults?)$/, "read", ["file", "path"]],
      [/^run_python$/, "execute", ["files", "dependencies"]],
    ];
    const old = (tool: string, input: Record<string, string>) => {
      const [, kind, keys] = OLD_CLASSES.find(([re]) => re.test(tool)) ?? [
        null,
        "other" as ToolKind,
        FALLBACK,
      ];
      const arg = keys.map((k) => input[k]).find(Boolean);
      const name = `mcp__writer__${tool}`;
      const verb = kind === "execute" ? "run" : "use";
      return { summary: `The agent wants to ${verb} ${name}${arg ? `: ${arg}` : ""}`, kind };
    };
    const base = {
      requestId: "r",
      toolCallId: null,
      displayName: null,
      description: null,
      decisionReason: null,
      suggestions: [],
    };
    // The `temp_*` tools (ADR 2026-12-18) and `functions` (ADR 2026-12-21) came after the old
    // classes: they have no "as before".
    const tools = Object.values(writerCommands.commands).flatMap((c) =>
      "tool" in c && c.tool && !c.tool.startsWith("temp_") && c.tool !== "functions"
        ? [c.tool]
        : [],
    );
    expect(tools.length).toBeGreaterThan(50);
    const keys = new Set([...FALLBACK, ...OLD_CLASSES.flatMap(([, , k]) => k), "content", "x"]);
    const inputs = [{}, ...[...keys].map((k) => ({ [k]: `v-${k}` }))];
    let checked = 0;
    for (const tool of tools) {
      for (const input of inputs) {
        const req = { ...base, tool: `mcp__writer__${tool}`, input };
        const want = old(tool, input);
        expect(permissionSummary(req), `${tool} ${JSON.stringify(input)}`).toBe(want.summary);
        expect(KIND_LABEL[permissionKind(req).kind], tool).toBe(KIND_LABEL[want.kind]);
        checked++;
      }
    }
    expect(checked).toBeGreaterThan(500);
  });
});

describe("the one cut", () => {
  it("cuts by code point, never inside an emoji, a label, a note's Writer argument and a report alike", () => {
    const text = "ab😀😀😀";
    expect(truncate(text, 10)).toBe(text);
    // 5 code points (7 UTF-16 units) over a cap of 4: 3 kept and the mark
    expect(truncate(text, 4)).toBe("ab😀…");
    expect(truncate("😀".repeat(30), 20)).toBe(`${"😀".repeat(19)}…`);
    expect(Array.from(truncate("😀".repeat(30), 20)).length).toBe(20);
    expect(overChars("😀😀", 2)).toBeNull();
    const note = capWriterArgs({ code: "😀".repeat(5000) }, writerCommandSpec("run_python")) as {
      code: string;
    };
    expect(note.code.endsWith("😀…")).toBe(true);
    expect(keptReport("😀".repeat(MAX_SUBAGENT_SUMMARY_CHARS + 1))).toBe(
      `${"😀".repeat(MAX_SUBAGENT_SUMMARY_CHARS)}…`,
    );
  });
});

describe("a Writer call's arguments in the note", () => {
  const read = writerCommandSpec("read");
  it("keeps arguments that fit whole, a long path included", () => {
    const input = { path: `${"d/".repeat(100)}a.md` };
    expect(capWriterArgs(input, read)).toEqual(input);
  });
  it("never cuts a value the row links: the others are cut, else no fields at all", () => {
    const path = `${"d/".repeat(100)}a.md`;
    const capped = capWriterArgs({ path, x: "y".repeat(400) }, read) as Record<string, string>;
    expect(capped.path).toBe(path);
    expect(capped.x!.endsWith("…")).toBe(true);
    // a path that alone is over the budget: the input as capped text, no field to link
    expect(typeof capWriterArgs({ path: "d/".repeat(400) }, read)).toBe("string");
  });
});

describe("context text", () => {
  it("labels refs and estimates tokens (the prompt itself: agent-prompt.test.ts)", () => {
    expect(
      contextRefLabel({ kind: "selection", path: "a.md", text: "", fromLine: 1, toLine: 2 }),
    ).toBe("a.md:1-2");
    expect(estimateTokens(9)).toBe(3);
  });
});

describe("markdown", () => {
  it("renders prose and strips anything active", () => {
    const html = renderAgentMarkdown(
      "**bold** <script>alert(1)</script> [x](javascript:alert(1)) ![i](http://a/b.png)",
    );
    expect(html).toContain("<strong>bold</strong>");
    expect(html).not.toContain("<script");
    expect(html).not.toContain("javascript:");
    expect(html).not.toContain("<img");
  });
  it("opens http links safely and turns wikilinks into resolvable anchors", () => {
    const html = renderAgentMarkdown("[a](https://example.com) and [[My Note|alias]]");
    expect(html).toContain('rel="noopener noreferrer nofollow"');
    const href = /href="(#wikilink:[^"]+)"/.exec(html)![1]!;
    expect(wikilinkTarget(href)).toBe("My Note");
    expect(html).toContain(">alias</a>");
  });
});

describe("mentions", () => {
  it("offers matching folders first, then notes", () => {
    const out = candidatesFromResults("proj", [
      { relative_path: "Projects/Alpha/plan.md" },
      { relative_path: "Other/project-x.md" },
    ]);
    expect(out[0]).toMatchObject({ kind: "folder", path: "Projects" });
    expect(out.some((c) => c.kind === "note" && c.path === "Other/project-x.md")).toBe(true);
  });

  it("offers only what the vault search returns: an archived file the search left out is never suggested, nor its folders", async () => {
    // `fuzzy_search` leaves the archive folder out in Rust (SPECs/search-spec.md "Archive"); the
    // menu keeps no list of its own and derives its folders from the hits alone
    const search = vi.fn(async () => [{ relative_path: "Notes/plan.md" }]);
    const out = await searchMentions("plan", search);
    expect(search).toHaveBeenCalledWith("plan", expect.any(Number));
    expect(out.map((c) => c.path)).toEqual(["Notes/plan.md"]);
    expect(out.some((c) => c.path.startsWith("Archive"))).toBe(false);
  });

  it("shows a title override first with the file path behind it, else the file name", () => {
    const out = candidatesFromResults("quarterly", [
      { relative_path: "Notes/Spec.md", title: "Quarterly Plan" },
      { relative_path: "Notes/Plain.md", title: null },
    ]);
    expect(out).toContainEqual({
      kind: "note",
      path: "Notes/Spec.md",
      label: "Quarterly Plan",
      detail: "Notes/Spec.md",
    });
    expect(out).toContainEqual({
      kind: "note",
      path: "Notes/Plain.md",
      label: "Plain",
      detail: "Notes",
    });
  });
});

describe("settings", () => {
  it("falls back to the spec defaults", () => {
    expect(agentSettingsFrom({})).toEqual({
      binaryPath: null,
      model: null,
      effort: null,
      permissionMode: "manual",
      allowedTools: expect.arrayContaining(["Bash(writer search *)"]),
      disallowedTools: [],
      orchestrate: true,
      showThinking: true,
      autoReload: true,
      memory: "vault",
      tierModels: { cheap: "haiku", standard: "sonnet", strong: "default" },
    });
    expect(
      agentSettingsFrom({
        "agent.permission-mode": "plan",
        "agent.allowed-tools": ["Bash(ls)", "  ", "Read"],
      }),
    ).toMatchObject({ permissionMode: "plan", allowedTools: ["Bash(ls)", "Read"] });
    expect(agentSettingsFrom({ "agent.permission-mode": "bypassPermissions" }).permissionMode).toBe(
      "manual",
    );
  });
});

const env = (chatId: string, seq: number, text = String(seq)): AgentEventEnvelope => ({
  chatId,
  seq,
  event: { type: "text-delta", messageId: "m", blockIndex: 0, text },
});
const texts = (batches: AgentEvent[][]) => batches.flat().map((e) => (e as { text: string }).text);

describe("event pump", () => {
  function pump(snapshot = vi.fn()) {
    const batches: AgentEvent[][] = [];
    const queue: (() => void)[] = [];
    const p = createEventPump({
      snapshot,
      onBatch: (_id, events) => batches.push(events),
      schedule: (f) => queue.push(f),
    });
    return { p, batches, queue, snapshot, frame: () => queue.splice(0).forEach((f) => f()) };
  }

  it("batches one frame of events into one delivery, in order", () => {
    const { p, batches, frame } = pump();
    [1, 2, 3].forEach((n) => p.push(env("c", n)));
    expect(batches).toEqual([]);
    frame();
    expect(batches).toHaveLength(1);
    expect(texts(batches)).toEqual(["1", "2", "3"]);
  });

  it("drops duplicates and stale replays", () => {
    const { p, batches, frame } = pump();
    [1, 2, 2, 1, 3].forEach((n) => p.push(env("c", n)));
    frame();
    expect(texts(batches)).toEqual(["1", "2", "3"]);
  });

  it("a gap resynchronises through agent_snapshot, then continues without loss or repeats", async () => {
    const snapshot = vi.fn(async ({ afterSeq }: { afterSeq: number }) => ({
      state: "running" as const,
      events: [env("c", 2), env("c", 3)].filter((e) => e.seq > afterSeq),
      allowances: [],
    }));
    const { p, batches, frame } = pump(snapshot);
    p.push(env("c", 1));
    p.push(env("c", 4)); // 2 and 3 missed
    p.push(env("c", 5)); // buffered while resyncing
    await vi.waitFor(() => expect(snapshot).toHaveBeenCalledTimes(1));
    await Promise.resolve();
    await Promise.resolve();
    frame();
    expect(snapshot).toHaveBeenCalledWith({ chatId: "c", afterSeq: 1 });
    expect(texts(batches)).toEqual(["1", "2", "3", "4", "5"]);
  });

  it("a resync hands the chat's allowances to the store, not only the events", async () => {
    const allowances = [{ id: "a1", secrets: ["JIRA_TOKEN"], folders: [] }];
    const cardWaits = [{ cardId: "r1", command: "skill_update", toolCallId: null }];
    const snapshot = vi.fn(async () => ({
      state: "idle" as const,
      events: [],
      allowances,
      cardWaits,
      runsInFlight: 2,
    }));
    const onResync = vi.fn();
    const p = createEventPump({
      snapshot,
      onBatch: () => {},
      onResync,
      schedule: (f) => f(),
    });
    p.push(env("c", 1));
    p.push(env("c", 4)); // a gap: the ring may have dropped the event that announced the allowance
    await vi.waitFor(() =>
      expect(onResync).toHaveBeenCalledWith("c", "idle", allowances, cardWaits, 2),
    );
  });

  it("a failed snapshot does not stall the stream", async () => {
    const onResyncError = vi.fn();
    const batches: AgentEvent[][] = [];
    const queue: (() => void)[] = [];
    const p = createEventPump({
      snapshot: async () => {
        throw new Error("gone");
      },
      onBatch: (_i, e) => batches.push(e),
      onResyncError,
      schedule: (f) => queue.push(f),
    });
    p.push(env("c", 1));
    p.push(env("c", 9));
    await vi.waitFor(() => expect(onResyncError).toHaveBeenCalled());
    await new Promise((r) => setTimeout(r, 0));
    queue.splice(0).forEach((f) => f());
    expect(texts(batches)).toEqual(["1", "9"]);
  });

  it("a stream starting above seq 1 is a gap; setLastSeq declares what is already applied", async () => {
    const a = pump(vi.fn(async () => ({ state: "idle" as const, events: [], allowances: [] })));
    a.p.push(env("c", 3));
    await vi.waitFor(() => expect(a.snapshot).toHaveBeenCalled());
    const b = pump();
    b.p.setLastSeq("c", 10);
    b.p.push(env("c", 11));
    b.frame();
    expect(b.snapshot).not.toHaveBeenCalled();
    expect(texts(b.batches)).toEqual(["11"]);
  });
});

describe("mock client", () => {
  const g = goldens as unknown as Goldens;
  it("routes message text to a scenario", () => {
    expect(pickScenario("please write a file")).toBe("permission-allow");
    expect(pickScenario("deny it")).toBe("permission-deny");
    expect(pickScenario("stop")).toBe("interrupt");
    expect(pickScenario("again")).toBe("multi-turn-rule");
    expect(pickScenario("read my notes")).toBe("tool-auto-allowed");
    expect(pickScenario("hello")).toBe("ok-turn");
    expect(splitTurns(g["multi-turn-rule"]!)).toHaveLength(2);
  });

  it("replays a turn with increasing seq and pauses on a permission until answered", async () => {
    const client = createMockAgentClient({ goldens: g });
    const got: AgentEventEnvelope[] = [];
    await client.subscribe((e) => got.push(e));
    await client.send({ chatId: "c", messageId: "m", text: "write", context: [] });
    await vi.waitFor(() =>
      expect(got.some((e) => e.event.type === "permission-request")).toBe(true),
    );
    const before = got.length;
    await new Promise((r) => setTimeout(r, 10));
    expect(got).toHaveLength(before); // paused
    const req = got.find((e) => e.event.type === "permission-request")!.event as Extract<
      AgentEvent,
      { type: "permission-request" }
    >;
    await client.permission({ chatId: "c", requestId: req.requestId, decision: "allow" });
    // the capture holds a second request (a Bash command): answer it too
    await vi.waitFor(() =>
      expect(got.filter((e) => e.event.type === "permission-request")).toHaveLength(2),
    );
    const second = got.filter((e) => e.event.type === "permission-request")[1]!.event as Extract<
      AgentEvent,
      { type: "permission-request" }
    >;
    await client.permission({ chatId: "c", requestId: second.requestId, decision: "deny" });
    await client.idle("c");
    expect(got.map((e) => e.seq)).toEqual(got.map((_, i) => i + 1));
    expect(
      got.some((e) => e.event.type === "permission-resolved" && e.event.resolution === "allowed"),
    ).toBe(true);
    expect(
      got.some((e) => e.event.type === "permission-resolved" && e.event.resolution === "denied"),
    ).toBe(true);
    expect(got[got.length - 1]!.event.type).toBe("turn-finished");
    await expect(
      client.permission({ chatId: "c", requestId: req.requestId, decision: "allow" }),
    ).rejects.toThrow();
  });

  it("cancel answers a pending card with cancelled and finishes interrupted", async () => {
    const client = createMockAgentClient({ goldens: g });
    const got: AgentEventEnvelope[] = [];
    await client.subscribe((e) => got.push(e));
    await client.send({ chatId: "c", messageId: "m", text: "stop", context: [] });
    await vi.waitFor(() =>
      expect(got.some((e) => e.event.type === "permission-request")).toBe(true),
    );
    await client.cancel({ chatId: "c" });
    await client.idle("c");
    expect(got.filter((e) => e.event.type === "permission-resolved")).toHaveLength(1);
    const last = got[got.length - 1]!.event;
    expect(last).toMatchObject({ type: "turn-finished", reason: "interrupted" });
  });

  it("serves snapshots after a seq", async () => {
    const client = createMockAgentClient({ goldens: g });
    await client.send({ chatId: "c", messageId: "m", text: "hi", context: [] });
    await client.idle("c");
    const snap = await client.snapshot({ chatId: "c", afterSeq: 3 });
    expect(snap.events[0]!.seq).toBe(4);
    expect(snap.state).toBe("idle");
  });
});
