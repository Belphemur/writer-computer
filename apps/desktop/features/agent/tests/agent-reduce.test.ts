import { describe, expect, it } from "vite-plus/test";
import {
  createChat,
  appendSteer,
  appendUserTurn,
  isComposerDisabled,
  markCancelling,
  reduceEvent,
  reduceEvents,
  titleFromText,
} from "@features/agent/web/lib/reduce";
import type { AgentEvent } from "@features/agent/web/lib/events";
import type { TextBlock, ThinkingBlock, ToolBlock } from "@features/agent/web/lib/transcript";
import { groupHeader, segmentTurn } from "@features/agent/web/lib/timeline";
import { contextTokensOf } from "@features/agent/web/lib/context-usage";
import { goldens } from "@features/agent/tests/helpers/agent-goldens";

const run = (name: string, now = 1000) => {
  let chat = createChat("c1");
  chat = appendUserTurn(chat, { messageId: "u1", text: "hi", context: [] }, 0, false);
  return reduceEvents(chat, goldens[name]!, now);
};
describe("reducer over the golden streams", () => {
  it("has the goldens of every capture, the two steer ones among them", () => {
    expect(Object.keys(goldens)).toEqual(
      expect.arrayContaining([
        "interrupt",
        "multi-turn-rule",
        "ok-turn",
        "permission-allow",
        "permission-deny",
        "steer-deferred",
        "steer-injected",
        "steer-now-permission",
        "steer-now-text",
        "thinking-redacted",
        "thinking-summary",
        "tool-auto-allowed",
      ]),
    );
  });

  it("ok-turn: the final text replaces the deltas and the turn completes with usage", () => {
    const chat = run("ok-turn");
    const turn = chat.turns[0]!;
    const text = turn.blocks.filter((b): b is TextBlock => b.kind === "text");
    expect(text).toHaveLength(1);
    expect(text[0]).toMatchObject({ text: "ok", final: true });
    expect(turn.status).toBe("completed");
    expect(turn.durationMs).toBe(1614);
    expect(turn.usage?.costUsd).toBeCloseTo(0.0255343);
    expect(chat.state).toBe("idle");
    expect(chat.contextWindow).toBe(1_000_000);
    expect(contextTokensOf(chat.contextUsage!)).toBe(2 + 11863 + 6076);
    expect(chat.totalCostUsd).toBeCloseTo(0.0255343);
    expect(chat.session?.model).toBe("claude-sonnet-5-5");
    expect(chat.rateLimit).toEqual({ status: "allowed", resetsAt: 1800000000 });
  });

  it("a delta stream accumulates and a later text event replaces it", () => {
    let chat = appendUserTurn(createChat("c"), { messageId: "u", text: "x", context: [] }, 0, true);
    const ev = (e: Partial<AgentEvent> & { type: string }) => e as AgentEvent;
    chat = reduceEvent(
      chat,
      ev({ type: "text-delta", messageId: "m", blockIndex: 0, text: "Hel" }),
    );
    chat = reduceEvent(chat, ev({ type: "text-delta", messageId: "m", blockIndex: 0, text: "lo" }));
    const live = chat.turns[0]!.blocks[0] as TextBlock;
    expect(live).toMatchObject({ text: "Hello", final: false });
    chat = reduceEvent(chat, ev({ type: "text", messageId: "m", blockIndex: 0, text: "Hello!" }));
    expect(chat.turns[0]!.blocks[0]).toMatchObject({ text: "Hello!", final: true });
    // a stray delta after the final text is ignored
    chat = reduceEvent(chat, ev({ type: "text-delta", messageId: "m", blockIndex: 0, text: "x" }));
    expect((chat.turns[0]!.blocks[0] as TextBlock).text).toBe("Hello!");
  });

  it("tool lifecycle: started, streamed input, parsed input, finished", () => {
    const chat = run("tool-auto-allowed");
    const tool = chat.turns[0]!.blocks.find((b): b is ToolBlock => b.kind === "tool")!;
    expect(tool.hasInput).toBe(true);
    expect(tool.inputText).toBe("");
    expect(tool.status).toBe("ok");
    expect(tool.output).not.toBeNull();
    expect(chat.pendingPermissions).toEqual([]);
  });

  it("input deltas show as partial text until the parsed input arrives", () => {
    const events = goldens["permission-allow"]!;
    const cut = events.findIndex((e) => e.type === "tool-call-input");
    let chat = appendUserTurn(createChat("c"), { messageId: "u", text: "x", context: [] }, 0, true);
    chat = reduceEvents(chat, events.slice(0, cut));
    const tool = chat.turns[0]!.blocks.find((b): b is ToolBlock => b.kind === "tool")!;
    expect(tool.hasInput).toBe(false);
    expect(tool.inputText).toMatch(/^\{"file_path"/);
  });

  it("permission request pauses the turn on the tool row, with the card pending", () => {
    const events = goldens["permission-allow"]!;
    const at = events.findIndex((e) => e.type === "permission-request");
    let chat = appendUserTurn(createChat("c"), { messageId: "u", text: "x", context: [] }, 0, true);
    chat = reduceEvents(chat, events.slice(0, at + 1));
    expect(chat.state).toBe("awaiting-permission");
    expect(chat.pendingPermissions).toHaveLength(1);
    expect(chat.pendingPermissions[0]!.tool).toBe("Write");
    const tool = chat.turns[0]!.blocks.find((b): b is ToolBlock => b.kind === "tool")!;
    expect(tool).toMatchObject({ status: "waiting", permission: "pending" });
  });

  it("an allowed request resumes running, a cancelled one marks the row interrupted", () => {
    const events = goldens["permission-allow"]!;
    const at = events.findIndex((e) => e.type === "permission-request");
    const req = events[at] as Extract<AgentEvent, { type: "permission-request" }>;
    let chat = appendUserTurn(createChat("c"), { messageId: "u", text: "x", context: [] }, 0, true);
    chat = reduceEvents(chat, events.slice(0, at + 1));
    const allowed = reduceEvent(chat, {
      type: "permission-resolved",
      requestId: req.requestId,
      resolution: "allowed",
    });
    expect(allowed.state).toBe("running");
    expect(allowed.pendingPermissions).toEqual([]);
    expect((allowed.turns[0]!.blocks.find((b) => b.kind === "tool") as ToolBlock).status).toBe(
      "running",
    );
    const cancelled = reduceEvent(chat, {
      type: "permission-resolved",
      requestId: req.requestId,
      resolution: "cancelled",
    });
    expect(cancelled.turns[0]!.blocks.find((b) => b.kind === "tool") as ToolBlock).toMatchObject({
      status: "interrupted",
      permission: "cancelled",
    });
  });

  it("permission-deny: the rejected tool result clears a card nobody resolved", () => {
    const chat = run("permission-deny");
    expect(chat.pendingPermissions).toEqual([]);
    const tool = chat.turns[0]!.blocks.find((b): b is ToolBlock => b.kind === "tool")!;
    expect(tool.status).toBe("rejected");
    expect(tool.permission).toBe("denied");
    expect(chat.turns[0]!.status).toBe("completed");
    expect(chat.state).toBe("idle");
  });

  it("interrupt: pending cards cancelled, row interrupted, turn stopped", () => {
    const chat = run("interrupt");
    const tool = chat.turns[0]!.blocks.find((b): b is ToolBlock => b.kind === "tool")!;
    expect(tool.status).toBe("interrupted");
    expect(tool.permission).toBe("cancelled");
    expect(chat.turns[0]!.status).toBe("interrupted");
    expect(chat.pendingPermissions).toEqual([]);
    expect(chat.state).toBe("idle");
  });

  it("multi-turn-rule: the repeated session-started is idempotent and the second turn is its own", () => {
    let chat = createChat("c");
    const events = goldens["multi-turn-rule"]!;
    const split = events.findIndex((e) => e.type === "turn-finished") + 1;
    chat = appendUserTurn(chat, { messageId: "u1", text: "one", context: [] }, 0, false);
    chat = reduceEvents(chat, events.slice(0, split));
    const afterFirst = chat.session;
    chat = appendUserTurn(chat, { messageId: "u2", text: "two", context: [] }, 5, true);
    chat = reduceEvents(chat, events.slice(split));
    expect(chat.turns).toHaveLength(2);
    expect(chat.turns.map((t) => t.status)).toEqual(["completed", "completed"]);
    expect(chat.turns[0]!.blocks.filter((b) => b.kind === "tool")).toHaveLength(1);
    expect(chat.turns[1]!.blocks.filter((b) => b.kind === "tool")).toHaveLength(1);
    expect(chat.session).toEqual(afterFirst);
    expect(chat.title).toBe("one");
    expect(chat.totalCostUsd).toBeCloseTo(0.0440622 + 0.1126204);
  });

  it("replaying a golden twice never duplicates blocks (idempotent session-started, tool started)", () => {
    const once = run("tool-auto-allowed");
    const twice = reduceEvents(
      once,
      goldens["tool-auto-allowed"]!.filter((e) => e.type === "tool-call-started"),
    );
    expect(twice.turns.flatMap((t) => t.blocks).filter((b) => b.kind === "tool")).toHaveLength(
      once.turns.flatMap((t) => t.blocks).filter((b) => b.kind === "tool").length,
    );
  });

  // ADR 2026-12-15: the app marks a call of a tool named like Writer's that Writer did not list
  it("keeps the mark of a call and a request of another server's tool, and nothing else", () => {
    let chat = appendUserTurn(createChat("c"), { messageId: "u", text: "x", context: [] }, 0, true);
    const started = (id: string, foreign?: boolean): AgentEvent =>
      ({
        type: "tool-call-started",
        toolCallId: id,
        messageId: "m",
        tool: "mcp__writer__weather",
        parentToolCallId: null,
        ...(foreign ? { foreign } : {}),
      }) as AgentEvent;
    chat = reduceEvents(chat, [started("t1", true), started("t2")]);
    const tools = chat.turns[0]!.blocks.filter((b): b is ToolBlock => b.kind === "tool");
    expect(tools.map((t) => t.foreign)).toEqual([true, undefined]);
    chat = reduceEvent(chat, {
      type: "permission-request",
      requestId: "r1",
      toolCallId: "t1",
      tool: "mcp__writer__weather",
      displayName: null,
      input: {},
      description: null,
      decisionReason: null,
      suggestions: [],
      foreign: true,
    } as AgentEvent);
    expect(chat.pendingPermissions[0]!.foreign).toBe(true);
  });

  it("ignores event types it does not know", () => {
    const chat = createChat("c");
    expect(reduceEvent(chat, { type: "from-the-future" } as unknown as AgentEvent)).toBe(chat);
  });
});

describe("thinking, errors and session end", () => {
  const base = () =>
    appendUserTurn(createChat("c"), { messageId: "u", text: "x", context: [] }, 0, true);
  it("times Thought for from start to end in UI time", () => {
    let chat = reduceEvent(
      base(),
      {
        type: "thinking",
        messageId: "m",
        blockIndex: 0,
        phase: "start",
        text: "",
        estimatedTokens: null,
      },
      1000,
    );
    expect((chat.turns[0]!.blocks[0] as ThinkingBlock).endedAt).toBeNull();
    chat = reduceEvent(
      chat,
      {
        type: "thinking",
        messageId: "m",
        blockIndex: 0,
        phase: "end",
        text: "",
        estimatedTokens: 42,
      },
      5200,
    );
    expect(chat.turns[0]!.blocks[0]).toMatchObject({
      startedAt: 1000,
      endedAt: 5200,
      estimatedTokens: 42,
    });
  });

  it("error kinds drive the state machine", () => {
    const err = (kind: never, retryable: boolean) =>
      reduceEvent(base(), { type: "error", kind, message: "m", retryable });
    expect(err("auth" as never, false).state).toBe("error");
    expect(err("process-exited" as never, true).state).toBe("reconnecting");
    expect(err("api" as never, true).state).toBe("running");
    expect(err("process-exited" as never, true).banner).toBe("Connection lost, resuming");
  });

  it("a retryable spawn-failed while starting fails the turn and leaves the composer on (issue #9)", () => {
    let chat = createChat("c1");
    chat = appendUserTurn(chat, { messageId: "u1", text: "hi", context: [] }, 0, false);
    expect(chat.state).toBe("starting");
    const failed = reduceEvent(chat, {
      type: "error",
      kind: "spawn-failed" as never,
      message: "OpenCode exited while starting (exit code 1). Last output: boom",
      retryable: true,
    });
    expect(failed.state).toBe("error");
    expect(failed.turns[failed.turns.length - 1]!.status).toBe("error");
    expect(failed.error).toMatchObject({
      retryable: true,
      message: expect.stringContaining("boom"),
    });
    expect(isComposerDisabled(failed)).toBe(false);
  });

  it("a reload refused for want of a place is a lasting notice, never an error with Retry", () => {
    let chat = createChat("c1");
    chat = appendUserTurn(chat, { messageId: "u1", text: "hi", context: [] }, 0, false);
    const text =
      "4 chats are in use in this window, the most at once. Stop one or wait for it to finish.";
    const refused = reduceEvent(chat, { type: "notice", text, lasting: true });
    expect(refused.localNotice).toBe(text);
    // no error: the error card (and its Retry, which sends the last message again) stays away
    expect(refused.error).toBeNull();
  });

  it("a start notice is a banner the session start clears; a lasting one is the chat's notice", () => {
    let chat = createChat("c1");
    chat = appendUserTurn(chat, { messageId: "u1", text: "hi", context: [] }, 0, false);
    const loading = reduceEvent(chat, {
      type: "notice",
      text: "Loading your OpenCode config…",
      lasting: false,
    });
    expect(loading.banner).toBe("Loading your OpenCode config…");
    expect(loading.state).toBe("starting");
    const lasting = reduceEvent(loading, {
      type: "notice",
      text: "Started without your OpenCode config (it took too long)",
      lasting: true,
    });
    expect(lasting.banner).toBeNull();
    expect(lasting.localNotice).toBe("Started without your OpenCode config (it took too long)");
    const started = reduceEvent(loading, {
      type: "session-started",
      sessionId: "s",
      model: null,
      cwd: "/v",
      permissionMode: null,
      tools: [],
      slashCommands: [],
      skills: [],
      mcpServers: [],
      cliVersion: null,
    } as never);
    expect(started.banner).toBeNull();
  });

  it("a retryable rate-limit while starting leaves the chat busy", () => {
    let chat = createChat("c1");
    chat = appendUserTurn(chat, { messageId: "u1", text: "hi", context: [] }, 0, false);
    const limited = reduceEvent(chat, {
      type: "error",
      kind: "rate-limit" as never,
      message: "slow down",
      retryable: true,
    });
    expect(limited.state).toBe("starting");
  });

  it("session-ended mid-turn after an exit reconnects; a closed session ends", () => {
    const exit = reduceEvent(base(), {
      type: "session-ended",
      reason: "exit",
      exitCode: 1,
      signal: null,
    });
    expect(exit.state).toBe("reconnecting");
    expect(exit.turns[0]!.status).toBe("error");
    const closed = reduceEvent(base(), {
      type: "session-ended",
      reason: "closed",
      exitCode: null,
      signal: null,
    });
    expect(closed.state).toBe("ended");
    // a killed process (a stop the CLI ignored) ends the turn, never the chat
    const killed = reduceEvent(base(), {
      type: "session-ended",
      reason: "killed",
      exitCode: null,
      signal: null,
    });
    expect(killed.state).toBe("idle");
    expect(killed.turns[0]!.status).toBe("interrupted");
    // every state a chat can be left in accepts the next message, an ended one included
    expect(isComposerDisabled(closed)).toBe(false);
    expect(isComposerDisabled(killed)).toBe(false);
    // a chat handed to another device is read-only: the composer is disabled
    expect(isComposerDisabled({ ...closed, ownershipRefused: true })).toBe(true);
  });

  it("stop moves a running chat to cancelling and turn-finished returns it to idle", () => {
    const cancelling = markCancelling(base());
    expect(cancelling.state).toBe("cancelling");
    const done = reduceEvent(cancelling, {
      type: "turn-finished",
      reason: "interrupted",
      durationMs: 1,
      apiDurationMs: null,
      numTurns: 1,
      isError: true,
      result: null,
      sessionId: null,
      errors: [],
    });
    expect(done.state).toBe("idle");
    expect(done.turns[0]!.status).toBe("interrupted");
  });

  it("titles come from the first line, truncated", () => {
    expect(titleFromText("  Hello   world\nsecond")).toBe("Hello world");
    expect(titleFromText("x".repeat(60))).toHaveLength(40);
  });
});

describe("timeline grouping", () => {
  it("groups consecutive tool rows and keeps text apart", () => {
    const chat = run("tool-auto-allowed");
    const segs = segmentTurn(chat.turns[0]!);
    expect(segs.map((s) => s.kind)).toEqual(["group", "text"]);
    const g = segs[0]!;
    if (g.kind !== "group") throw new Error();
    expect(groupHeader(g.blocks, false)).toMatch(/^(Read|Ran|Listed|Searched|Used)/);
  });

  it("headers: one kind is counted, mixed kinds say Used N tools", () => {
    const mk = (tool: string) => ({ kind: "tool", tool }) as ToolBlock;
    expect(groupHeader([mk("Bash"), mk("Bash"), mk("Bash")], false)).toBe("Ran 3 commands");
    expect(groupHeader([mk("Read"), mk("Read"), mk("Read")], false)).toBe("Read 3 notes");
    expect(groupHeader([mk("Edit"), mk("Write")], false)).toBe("Edited 2 notes");
    expect(groupHeader([mk("Bash"), mk("Read")], false)).toBe("Used 2 tools");
    expect(groupHeader([mk("Bash")], true)).toBe("Running 1 command");
  });
});

describe("a steer in the timeline (golden steer-injected and steer-deferred)", () => {
  const STEER = { messageId: "s1", text: "go left", context: [] };
  /** Reduces the events before `at`, sends the steer, then reduces the rest. */
  function steerAt(name: string, at: (e: AgentEvent) => boolean) {
    const events = goldens[name]!;
    const i = events.findIndex(at);
    expect(i).toBeGreaterThan(0);
    let chat = appendUserTurn(
      createChat("c1"),
      { messageId: "u1", text: "go", context: [] },
      0,
      false,
    );
    chat = reduceEvents(chat, events.slice(0, i), 1000);
    chat = appendSteer(chat, STEER, 1500);
    return reduceEvents(chat, events.slice(i), 2000);
  }

  it("lands where it was sent, between the tool calls before and after it", () => {
    const chat = steerAt("steer-injected", (e) => e.type === "tool-call-finished");
    expect(chat.turns).toHaveLength(1);
    const kinds = chat.turns[0]!.blocks.map((b) => b.kind);
    const at = kinds.indexOf("steer");
    expect(kinds.slice(0, at)).toEqual(["tool"]); // the Bash call of the first round
    expect(kinds.slice(at + 1)).toContain("tool"); // the model's later reads follow the card
    expect(chat.turns[0]!.blocks[at]).toMatchObject({
      id: "steer:s1",
      message: { text: "go left", ts: 1500 },
    });
    expect(chat.turns[0]!.status).toBe("completed");
    expect(chat.state).toBe("idle");
  });

  it("a steer sent while text streams stays after the streaming text; its final text lands in place", () => {
    const chat = steerAt("steer-deferred", (e) => e.type === "text");
    const blocks = chat.turns[0]!.blocks;
    expect(blocks.map((b) => b.kind)).toEqual(["text", "steer"]);
    expect(blocks[0]).toMatchObject({ kind: "text", final: true });
  });

  it("a steer sent before any text is a card first; the answer streams after it", () => {
    const chat = steerAt("steer-deferred", (e) => e.type === "text-delta");
    expect(chat.turns[0]!.blocks.map((b) => b.kind)).toEqual(["steer", "text"]);
  });

  it("the deferred steer's turn is a second, agent-started turn that follows the first", () => {
    const chat = steerAt("steer-deferred", (e) => e.type === "text");
    expect(chat.turns).toHaveLength(2);
    expect(chat.turns[0]!.blocks.at(-1)!.kind).toBe("steer");
    expect(chat.turns[1]!.user).toBeNull();
    expect(chat.turns[1]!.status).toBe("completed");
  });

  it("segments render the steer on its own, splitting the tool group around it", () => {
    const chat = steerAt("steer-injected", (e) => e.type === "tool-call-finished");
    expect(segmentTurn(chat.turns[0]!).map((s) => s.kind)).toEqual([
      "group",
      "steer",
      ...segmentTurn(chat.turns[0]!)
        .slice(2)
        .map((s) => s.kind),
    ]);
  });

  it("with no running turn it is a normal send", () => {
    const idle = reduceEvents(
      appendUserTurn(createChat("c1"), { messageId: "u1", text: "go", context: [] }, 0, false),
      goldens["ok-turn"]!,
      1000,
    );
    const chat = appendSteer(idle, STEER, 3000);
    expect(chat.turns).toHaveLength(2);
    expect(chat.turns[1]!.user?.text).toBe("go left");
    expect(chat.state).toBe("running");
  });
});

describe("a forced steer (priority now) cuts the running turn cleanly", () => {
  const STEER = { messageId: "s1", text: "go left", context: [] };
  function cutAt(name: string, at: (e: AgentEvent) => boolean) {
    const events = goldens[name]!;
    const i = events.findIndex(at);
    let chat = appendUserTurn(
      createChat("c1"),
      { messageId: "u1", text: "go", context: [] },
      0,
      false,
    );
    chat = reduceEvents(chat, events.slice(0, i), 1000);
    expect(i).toBeGreaterThan(0);
    return { chat: appendSteer(chat, STEER, 1500), rest: events.slice(i) };
  }

  it("a tool waiting for permission becomes interrupted, its card is cancelled at once and none is left", () => {
    const { chat: sent, rest } = cutAt(
      "steer-now-permission",
      (e) => e.type === "permission-resolved",
    );
    const tool = sent.turns[0]!.blocks.find((b): b is ToolBlock => b.kind === "tool")!;
    expect(tool).toMatchObject({ status: "interrupted", permission: "cancelled" });
    expect(sent.pendingPermissions).toEqual([]);
    const chat = reduceEvents(sent, rest, 2000);
    const after = chat.turns[0]!.blocks.find((b): b is ToolBlock => b.kind === "tool")!;
    expect(after.status).toBe("interrupted");
    expect(chat.turns[0]!.status).toBe("interrupted");
    // the steer's own turn follows, as the next turn, and asks again
    expect(chat.turns).toHaveLength(2);
    expect(chat.turns[1]!.user).toBeNull();
    expect(chat.pendingPermissions).toHaveLength(1);
  });

  it("text being written is closed where it stopped and the steer's answer is the next turn", () => {
    const { chat: sent, rest } = cutAt("steer-now-text", (e) => e.type === "text");
    const kinds = sent.turns[0]!.blocks.map((b) => b.kind);
    expect(kinds).toEqual(["text", "steer"]);
    const chat = reduceEvents(sent, rest, 2000);
    expect(chat.turns).toHaveLength(2);
    expect(chat.turns[0]!.status).toBe("interrupted");
    expect(chat.turns[1]!.status).toBe("completed");
    expect(chat.state).toBe("idle");
  });

  it("an unacknowledged steer is marked not delivered with a notice, and the rest is untouched", () => {
    const { chat: sent } = cutAt("steer-now-text", (e) => e.type === "text");
    const chat = reduceEvent(sent, { type: "steer-undelivered", messageId: "s1" }, 3000);
    expect(chat.turns[0]!.blocks.at(-1)).toMatchObject({ kind: "steer", undelivered: true });
    expect(chat.localNotice).toBe("The steer was not acknowledged");
    expect(reduceEvent(sent, { type: "steer-undelivered", messageId: "other" }, 3000)).toBe(sent);
  });
});

describe("a message the CLI took mid-turn (message-received)", () => {
  const LINE = { text: "go left", context: [] };
  const lines = (id: string) => (id === "q1" ? LINE : undefined);
  const start = () =>
    appendUserTurn(createChat("c1"), { messageId: "u1", text: "go", context: [] }, 0, false);
  const received: AgentEvent = { type: "message-received", messageId: "q1" };

  it("injected after a tool result: a card in the running turn at that point, nothing interrupted", () => {
    const events = goldens["steer-injected"]!;
    const i = events.findIndex((e) => e.type === "tool-call-finished") + 1;
    const before = reduceEvents(start(), events.slice(0, i), 1000);
    const chat = reduceEvent(before, received, 1500, lines);
    expect(chat.turns).toHaveLength(1);
    const blocks = chat.turns[0]!.blocks;
    expect(blocks.at(-1)).toMatchObject({
      kind: "steer",
      id: "steer:q1",
      injected: true,
      message: { messageId: "q1", text: "go left", ts: 1500 },
    });
    // the blocks before it are exactly what they were: unlike a steer, nothing is closed
    expect(blocks.slice(0, -1)).toEqual(before.turns[0]!.blocks);
    expect(chat.turns[0]!.status).toBe("running");
    const rest = reduceEvents(chat, events.slice(i), 2000);
    const kinds = rest.turns[0]!.blocks.map((b) => b.kind);
    expect(kinds[kinds.indexOf("steer") + 1]).toBeDefined();
    expect(rest.turns).toHaveLength(1);
    expect(rest.turns[0]!.status).toBe("completed");
  });

  it("after the turn ended: the next turn's user card, the chat running again", () => {
    const events = goldens["steer-deferred"]!;
    const end = events.findIndex((e) => e.type === "turn-finished") + 1;
    const second = events.slice(end);
    // the CLI's second init comes first, then the receipt
    expect(second[0]!.type).toBe("session-started");
    let chat = reduceEvents(start(), events.slice(0, end), 1000);
    expect(chat.state).toBe("idle");
    chat = reduceEvents(chat, [second[0]!, received], 2000, lines);
    expect(chat.turns).toHaveLength(2);
    expect(chat.turns[1]!.user).toMatchObject({ text: "go left", ts: 2000 });
    expect(chat.state).toBe("running");
    chat = reduceEvents(chat, second.slice(1), 3000);
    expect(chat.turns[1]!.status).toBe("completed");
    expect(chat.turns[0]!.blocks.some((b) => b.kind === "steer")).toBe(false);
  });

  it("a receipt for a message nobody wrote changes nothing", () => {
    const chat = reduceEvents(start(), goldens["steer-injected"]!.slice(0, 3), 1000);
    expect(reduceEvent(chat, received, 1500, lines)).not.toBe(chat);
    expect(reduceEvent(chat, { type: "message-received", messageId: "x" }, 1500, lines)).toBe(chat);
    expect(reduceEvent(chat, received, 1500)).toBe(chat);
  });

  it("the timeline shows it between the tool groups, as its own segment", () => {
    const events = goldens["steer-injected"]!;
    const i = events.findIndex((e) => e.type === "tool-call-finished") + 1;
    let chat = reduceEvents(start(), events.slice(0, i), 1000);
    chat = reduceEvent(chat, received, 1500, lines);
    chat = reduceEvents(chat, events.slice(i), 2000);
    const kinds = segmentTurn(chat.turns[0]!).map((seg) => seg.kind);
    expect(kinds).toContain("steer");
    expect(kinds.indexOf("steer")).toBeGreaterThan(0);
  });
});
