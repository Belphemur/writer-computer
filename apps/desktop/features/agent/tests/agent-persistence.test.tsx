// @vitest-environment jsdom
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

const hoisted = vi.hoisted(() => ({
  invoke: vi.fn(async (_cmd: string, _args?: unknown): Promise<unknown> => undefined),
}));
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (cmd: string, args?: unknown) => hoisted.invoke(cmd, args),
}));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: vi.fn() }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ ask: vi.fn(async () => true), open: vi.fn() }));
vi.mock("@tauri-apps/plugin-clipboard-manager", () => ({ writeText: vi.fn() }));
vi.mock("@tauri-apps/plugin-store", () => ({
  load: vi.fn(async () => ({ get: async () => undefined, set: async () => {} })),
}));

import { AgentPane } from "@features/agent/web/components/agent-pane";
import { HistoryList } from "@features/agent/web/components/history-list";
import { ProjectRecentChats } from "@features/agent/web/components/project-recent-chats";
import { agentSettingDefault, agentSettingsFrom } from "@features/agent/web/lib/agent-settings";
import type { AgentClient } from "@features/agent/web/lib/client";
import { chatFromNote } from "@features/agent/web/lib/chat-from-note";
import type { ChatHistoryClient } from "@features/agent/web/lib/chat-history-client";
import {
  parseChatNote,
  serializeChatNote,
  type ChatNoteDoc,
} from "@features/agent/web/lib/chat-note";
import {
  buildNote,
  eventErrorTexts,
  isSessionMissing,
  newNoteState,
  noteStateFromDoc,
  recordEvents,
  markDelivered,
  markUndelivered,
  type NoteState,
  recordSend,
  recordSteer,
  unrecordSend,
  writtenIn,
} from "@features/agent/web/lib/chat-persist";
import { createChatSaver, type SaveRequest } from "@features/agent/web/lib/chat-saver";
import type { AgentEvent, ChatSummary, ContextRef, HandOff } from "@features/agent/web/lib/events";
import {
  canStop,
  createChat,
  isComposerDisabled,
  reduceEvent,
} from "@features/agent/web/lib/reduce";
import { createMockAgentClient, type Goldens } from "@features/agent/web/lib/mock-client";
import {
  CHAT_NOT_FOUND,
  CHAT_NOTE_MISSING_NOTICE,
  CHAT_OWNERSHIP_REFUSED,
  CHAT_OWNERSHIP_REFUSED_NOTICE,
  configureAgentRuntimeForTests,
  configureRefIoForTests,
  configureChatPersistenceForTests,
  flushAgentChats,
  notifyChatSaveErrorForTests,
  refreshOwnership,
  syncChatFromNote,
  regenerateChatTitle,
  resetAgentStoreForTests,
  useAgentStore,
} from "@features/agent/web/stores/agent-store";
import { AGENT_PANE_DEFAULT_WIDTH, usePaneStore } from "@features/agent/web/stores/pane-store";
import { useBranchLoadStore } from "@features/agent/web/stores/branch-load-store";
import { useChatFamilyStore } from "@features/agent/web/stores/chat-family-store";
import { agentChatsService } from "@features/agent/web/service";
import {
  closeAgentPane,
  openAgentHistory,
  startNewAgentChat,
} from "@features/agent/web/hooks/agent-api";
import { useSettingsStore } from "@/stores/settings-store";
import { useWorkspaceStore } from "@/stores/workspace-store";
import { goldens } from "@features/agent/tests/helpers/agent-goldens";
import type { RegenerateOutcome } from "@features/agent/web/lib/auto-title";
import { handOff } from "@features/agent/tests/helpers/hand-off";
import {
  agentRemoteChatContributions,
  notifyChatMovedToServer,
  notifyChatReturned,
} from "@/lib/features/remote-chats";
import { moveRemoteChatToServer } from "@features/agent/web/stores/remote-chat";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
const g = goldens as unknown as Goldens;
const get = () => useAgentStore.getState();
const chat = () => get().chats[get().activeChatId!]!;

// ---------------------------------------------------------------------------------------------
describe("chat-persist: what the note holds", () => {
  it("send and a finished turn become a user and an assistant message that round-trip", () => {
    let note = newNoteState("c1", "Projects/Demo", 0);
    note = recordSend(note, {
      messageId: "m1",
      text: "write a file",
      context: [{ kind: "note", path: "Plan.md" }],
      ts: 1_000,
    });
    note = markDelivered(note, "m1");
    const r = recordEvents(note, goldens["permission-allow"]!, 2_000);
    expect(r.finished).toBe(true);
    note = r.note;
    expect(note.pending).toEqual([]);
    expect(note.messages.map((m) => m.role)).toEqual(["user", "assistant"]);
    expect(note.messages[0]!.context).toBe("[[Plan]]");
    const a = note.messages[1]!;
    expect(a.id).toBe("m1-a");
    expect(a.reason).toBe("completed");
    expect(a.tools?.map((t) => t.tool)).toEqual(["Write", "Bash"]);
    expect(note.meta.usage?.costUsd).toBeGreaterThan(0);

    const chatLike = {
      chatId: "c1",
      title: "x",
      projectPath: "Projects/Demo",
      session: null,
      resumeSessionId: null,
    };
    const { markdown, titleHint } = buildNote(chatLike, note, 3_000);
    expect(titleHint).toBe("write a file");
    const doc = parseChatNote(markdown);
    expect(doc.meta).toMatchObject({
      chatId: "c1",
      title: "write a file",
      projectPath: "Projects/Demo",
      turns: 1,
      updatedAt: 3_000,
      preview: "write a file",
    });
    expect(doc.messages).toHaveLength(2);
  });

  it("streaming events alone write nothing: a partial turn stays pending", () => {
    const events = goldens["ok-turn"]!.filter(
      (e) => e.type === "text-delta" || e.type === "session-started",
    );
    const r = recordEvents(newNoteState("c", null, 0), events, 1);
    expect(r.finished).toBe(false);
    expect(r.note.messages).toEqual([]);
    expect(r.note.pending.length).toBe(events.length);
  });

  it("a steer is a marked user message placed after the assistant message of the turn it cut", () => {
    let note = newNoteState("c", null, 0);
    note = recordSend(note, { messageId: "m1", text: "go", context: [], ts: 1 });
    const events = goldens["steer-now-text"]!;
    const firstEnd = events.findIndex((e) => e.type === "turn-finished");
    note = recordEvents(note, events.slice(0, 2), 2).note;
    note = recordSteer(note, { messageId: "m2", text: "also this", context: [], ts: 3 });
    expect(note.pending).toHaveLength(2); // the events before the steer are not lost
    expect(note.messages).toHaveLength(1); // not yet: the cut turn's answer comes first
    note = recordEvents(note, events.slice(2), 4).note;
    expect(note.messages.map((m) => `${m.role}:${m.id}${m.steer ? ":steer" : ""}`)).toEqual([
      "user:m1",
      "assistant:m1-a",
      "user:m2:steer",
      "assistant:m2-a",
    ]);
    expect(note.messages[1]!.reason).toBe("interrupted");
    expect(firstEnd).toBeGreaterThan(1);
  });

  it("a message the CLI took mid-turn is an ordinary user message between the assistant's parts", () => {
    let note = newNoteState("c", null, 0);
    note = recordSend(note, { messageId: "m1", text: "go", context: [], ts: 1 });
    const events = goldens["steer-injected"]!;
    const at = events.findIndex((e) => e.type === "tool-call-finished") + 1;
    const line = (id: string) => (id === "m2" ? { text: "only #client", context: [] } : undefined);
    note = recordEvents(note, events.slice(0, at), 2).note;
    note = recordEvents(note, [{ type: "message-received", messageId: "m2" }], 3, line).note;
    expect(note.pending).toEqual([]); // the part before it is written
    note = recordEvents(note, events.slice(at), 4).note;
    expect(
      note.messages.map((m) => `${m.role}:${m.id}${m.steer ? ":steer" : ""}:${m.reason ?? ""}`),
    ).toEqual([
      "user:m1:",
      "assistant:m1-a:", // the turn went on: no reason
      "user:m2:",
      "assistant:m2-a:completed",
    ]);
    expect(note.messages[1]!.tools).toHaveLength(1);
    // the saved note reads back as one turn with the message at the point it landed
    const { markdown } = buildNote(
      { chatId: "c", title: "t", projectPath: null, session: null, resumeSessionId: null },
      note,
      5,
    );
    const chat = chatFromNote(parseChatNote(markdown), { projectPath: null });
    expect(chat.turns).toHaveLength(1);
    const kinds = chat.turns[0]!.blocks.map((b) => b.kind);
    expect(kinds.indexOf("steer")).toBeGreaterThan(0);
    expect(chat.turns[0]!.blocks[kinds.indexOf("steer")]).toMatchObject({
      injected: true,
      message: { text: "only #client" },
    });
    expect(kinds.slice(kinds.indexOf("steer") + 1)).toContain("text");
    expect(chat.turns[0]!.status).toBe("completed");
  });

  it("a message that ran after the turn is the next user message, a new turn when reopened", () => {
    let note = newNoteState("c", null, 0);
    note = recordSend(note, { messageId: "m1", text: "go", context: [], ts: 1 });
    const events = goldens["steer-deferred"]!;
    const end = events.findIndex((e) => e.type === "turn-finished") + 1;
    note = recordEvents(note, events.slice(0, end), 2).note;
    const line = () => ({ text: "also this", context: [] });
    note = recordEvents(note, [{ type: "message-received", messageId: "m2" }], 3, line).note;
    note = recordEvents(note, events.slice(end), 4).note;
    expect(note.messages.map((m) => `${m.role}:${m.id}`)).toEqual([
      "user:m1",
      "assistant:m1-a",
      "user:m2",
      "assistant:m2-a",
    ]);
    const { markdown } = buildNote(
      { chatId: "c", title: "t", projectPath: null, session: null, resumeSessionId: null },
      note,
      5,
    );
    const chat = chatFromNote(parseChatNote(markdown), { projectPath: null });
    expect(chat.turns.map((t) => t.user?.text)).toEqual(["go", "also this"]);
  });

  it("the golden note reopens with the message where it landed, then the next turn", () => {
    const text = readFileSync(
      join(
        dirname(fileURLToPath(import.meta.url)),
        "../../../tests/fixtures/agent-chat-notes/queued.md",
      ),
      "utf8",
    );
    const chat = chatFromNote(parseChatNote(text), { projectPath: null });
    expect(chat.turns).toHaveLength(2);
    expect(chat.turns[0]!.blocks.map((b) => b.kind)).toEqual(["tool", "text", "steer", "text"]);
    expect(chat.turns[0]!.blocks[2]).toMatchObject({
      injected: true,
      message: { text: "Only the ones tagged #client." },
    });
    expect(chat.turns[1]!.user?.text).toBe("Thanks.");
  });

  it("keeps a renamed title and the session id of a resumed chat", () => {
    let note = newNoteState("c", null, 0);
    note = { ...note, meta: { ...note.meta, title: "Mine", titleRenamed: true } };
    note = recordSend(note, { messageId: "m", text: "hello", context: [], ts: 1 });
    const { markdown } = buildNote(
      { chatId: "c", title: "t", projectPath: null, session: null, resumeSessionId: "sess-1" },
      note,
      2,
    );
    const doc = parseChatNote(markdown);
    expect(doc.meta.title).toBe("Mine");
    expect(doc.meta.sessionId).toBe("sess-1");
  });

  it("saves the chosen model, else the reported one, in writer-chat-model", () => {
    let note = newNoteState("c", null, 0);
    note = recordSend(note, { messageId: "m", text: "hello", context: [], ts: 1 });
    const chat = {
      chatId: "c",
      title: "t",
      projectPath: null,
      session: null,
      resumeSessionId: null,
    };
    const meta = (c: object, chosen?: string | null) =>
      parseChatNote(buildNote({ ...chat, ...c }, note, 2, chosen).markdown).meta.model;
    expect(meta({ reportedModel: "claude-haiku-5-5" })).toBe("claude-haiku-5-5");
    expect(meta({ reportedModel: "claude-haiku-5-5" }, "opus")).toBe("opus");
    expect(meta({})).toBeNull();
  });

  it("saves an explicit Agent default as no model, not the reported or session model", () => {
    let note = newNoteState("c", null, 0);
    note = recordSend(note, { messageId: "m", text: "hello", context: [], ts: 1 });
    const chat = {
      chatId: "c",
      title: "t",
      projectPath: null,
      session: null,
      resumeSessionId: null,
      reportedModel: "claude-haiku-5-5",
    };
    const markdown = buildNote(chat, note, 2, null).markdown;
    expect(markdown).toContain('writer-chat-model: ""');
    const doc = parseChatNote(markdown);
    expect(doc.meta.model).toBeNull();
    expect(doc.meta.modelDefault).toBe(true);
    // no chat choice at all still falls back to what the backend reported
    const fallback = parseChatNote(buildNote(chat, note, 2).markdown);
    expect(fallback.meta.model).toBe("claude-haiku-5-5");
    expect(fallback.meta.modelDefault).toBeUndefined();
  });

  it("detects a lost CLI session like the Rust matcher", () => {
    expect(isSessionMissing("No conversation found with session ID: x")).toBe(true);
    expect(isSessionMissing("Session abc not found")).toBe(true);
    expect(isSessionMissing("rate limited")).toBe(false);
    const ev = [
      { type: "error", kind: "api", message: "No conversation found", retryable: false },
      { type: "turn-finished", reason: "error", isError: true, errors: ["boom"], result: null },
    ] as unknown as AgentEvent[];
    expect(eventErrorTexts(ev)).toEqual(["No conversation found", "boom", ""]);
  });
});

// ---------------------------------------------------------------------------------------------
const NOTE_DOC = (over: Partial<ChatNoteDoc["meta"]> = {}): ChatNoteDoc => ({
  meta: {
    chatId: "saved-1",
    title: "Plan the review",
    titleRenamed: false,
    titleAuto: false,
    backend: "claude",
    sessionId: "sess-9",
    project: null,
    projectPath: "Projects/Demo",
    cliVersion: "2.1.325",
    model: "claude-sonnet-5-5",
    createdAt: 1_000,
    updatedAt: 2_000,
    turns: 2,
    pinned: false,
    archivedAt: null,
    usage: { inputTokens: 10, outputTokens: 5, costUsd: 0.5 },
    preview: "first",
    ...over,
  },
  messages: [
    { role: "user", id: "u1", at: 1_000, text: "first question", context: "[[Plan]], #client" },
    {
      role: "assistant",
      id: "u1-a",
      at: 1_500,
      reason: "completed",
      text: "the answer",
      tools: [
        { id: "t1", tool: "Read", input: { file_path: "Plan.md" }, outcome: "ok" },
        { id: "t2", tool: "Bash", input: { command: "ls" }, outcome: "rejected" },
      ],
    },
    { role: "user", id: "u2", at: 2_000, text: "second" },
  ],
  trimmed: 0,
  extraFrontmatter: "",
});
const SUMMARY: ChatSummary = {
  chatId: "saved-1",
  path: "Projects/Demo/.chats/2026-11-17-0912-plan-saved-1.md",
  title: "Plan the review",
  projectPath: "Projects/Demo",
  sessionId: "sess-9",
  createdAt: 1_000,
  updatedAt: 2_000,
  turnCount: 2,
  archived: false,
  pinned: false,
  titleSource: "none",
};

describe("chat-from-note", () => {
  it("rebuilds the transcript: user cards, collapsed tool rows, final text, how turns ended", () => {
    const c = chatFromNote(NOTE_DOC(), SUMMARY);
    expect(c.title).toBe("Plan the review");
    expect(c.projectPath).toBe("Projects/Demo");
    expect(c.resumeSessionId).toBe("sess-9");
    expect(c.session).toBeNull();
    expect(c.state).toBe("idle");
    expect(c.turns).toHaveLength(2);
    const t = c.turns[0]!;
    expect(t.user).toMatchObject({
      messageId: "u1",
      text: "first question",
      contextLabel: "[[Plan]], #client",
    });
    expect(t.blocks.map((b) => b.kind)).toEqual(["tool", "tool", "text"]);
    expect(
      t.blocks.filter((b) => b.kind === "tool").map((b) => (b as { status: string }).status),
    ).toEqual(["ok", "rejected"]);
    expect(t.status).toBe("completed");
    expect(c.turns[1]!.user?.text).toBe("second");
    expect(c.totalCostUsd).toBe(0.5);
  });

  it("an assistant message without a user before it gets its own turn", () => {
    const doc = NOTE_DOC();
    doc.messages = [doc.messages[1]!];
    expect(chatFromNote(doc, SUMMARY).turns[0]!.user).toBeNull();
  });
});

type NoteOwner = { owner: string | null; epoch: number | null };
const THIS_DEVICE = "this-device";
/** An id this device had before its host name changed. */
const REPLACED_DEVICE = "this-device-before";

/** The owner of each chat's note on disk, and a save that refuses and claims as Rust does
 *  (`save_chat_in`, `check_writer`): the owner the writer expects must be the one on disk, only a
 *  writer that expects none makes a new note, and a note without an owner, or of a replaced device
 *  id, is claimed for this device. */
function noteOwners() {
  const owners = new Map<string, NoteOwner>();
  const save = (a: { chatId: string; owner?: string | null; epoch?: number | null }) => {
    const [owner, epoch] = [a.owner ?? null, a.epoch ?? null];
    const disk = owners.get(a.chatId);
    if (!disk && (owner !== null || epoch !== null)) throw new Error(CHAT_NOT_FOUND);
    if (disk && (disk.owner !== owner || disk.epoch !== epoch))
      throw new Error(CHAT_OWNERSHIP_REFUSED);
    const now =
      owner === THIS_DEVICE ? { owner, epoch } : { owner: THIS_DEVICE, epoch: (epoch ?? 0) + 1 };
    owners.set(a.chatId, now);
    return { ...SUMMARY, chatId: a.chatId, owner: now.owner, ownerEpoch: now.epoch };
  };
  return { owners, save };
}

// ---------------------------------------------------------------------------------------------
describe("chat saver", () => {
  const summary = SUMMARY;
  beforeEach(() => void vi.useFakeTimers());
  afterEach(() => void vi.useRealTimers());

  it("coalesces a burst into one write after the debounce", async () => {
    const save = vi.fn(async () => summary);
    const saver = createChatSaver({ save, delayMs: 500 });
    let n = 0;
    for (let i = 0; i < 20; i++)
      saver.schedule("c", () => ({ markdown: `v${++n}`, titleHint: "t" }));
    await vi.advanceTimersByTimeAsync(499);
    expect(save).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(2);
    expect(save).toHaveBeenCalledTimes(1);
    expect(save).toHaveBeenCalledWith("c", { markdown: "v1", titleHint: "t" });
  });

  it("never overlaps writes and runs exactly one more for changes made meanwhile", async () => {
    let release!: () => void;
    const gate = new Promise<void>((r) => (release = r));
    const calls: string[] = [];
    const save = vi.fn(async (_id: string, req: { markdown: string }) => {
      calls.push(req.markdown);
      if (calls.length === 1) await gate;
      return summary;
    });
    const saver = createChatSaver({ save, delayMs: 10 });
    let v = 0;
    const build = () => ({ markdown: `v${++v}`, titleHint: "t" });
    saver.schedule("c", build);
    await vi.advanceTimersByTimeAsync(11);
    saver.schedule("c", build);
    await vi.advanceTimersByTimeAsync(11);
    saver.schedule("c", build);
    await vi.advanceTimersByTimeAsync(11);
    expect(calls).toEqual(["v1"]); // first still in flight
    release();
    await vi.advanceTimersByTimeAsync(0);
    await saver.flush("c");
    expect(calls).toEqual(["v1", "v2"]);
  });

  it("clears a pending debounce timer when a follow-up write starts (no duplicate save)", async () => {
    let release!: () => void;
    const gate = new Promise<void>((r) => (release = r));
    const saved: string[] = [];
    const save = vi.fn(async (_id: string, req: { markdown: string }) => {
      saved.push(req.markdown);
      if (saved.length === 1) await gate;
      return summary;
    });
    const saver = createChatSaver({ save, delayMs: 10 });
    let v = 0;
    const build = () => ({ markdown: `v${++v}`, titleHint: "t" });
    saver.schedule("c", build);
    await vi.advanceTimersByTimeAsync(11); // write A starts and stays in flight
    expect(saved).toEqual(["v1"]);
    // a change fires its timer mid-write (dirty), then another change schedules a new timer
    saver.schedule("c", build);
    await vi.advanceTimersByTimeAsync(11);
    saver.schedule("c", build);
    release();
    await vi.advanceTimersByTimeAsync(0);
    expect(saved).toEqual(["v1", "v2"]);
    // the superseded timer must not fire a third write later
    await vi.advanceTimersByTimeAsync(50);
    expect(save).toHaveBeenCalledTimes(2);
    expect(saved).toEqual(["v1", "v2"]);
  });

  it("reports failures and keeps going; null from build skips the write", async () => {
    const onError = vi.fn();
    const save = vi.fn().mockRejectedValueOnce(new Error("disk full")).mockResolvedValue(summary);
    const saver = createChatSaver({ save, onError, delayMs: 1 });
    saver.schedule("c", () => ({ markdown: "a", titleHint: "t" }));
    await vi.advanceTimersByTimeAsync(5);
    expect(onError).toHaveBeenCalledWith("c", expect.any(Error));
    saver.schedule("c", () => null);
    await vi.advanceTimersByTimeAsync(5);
    saver.schedule("c", () => ({ markdown: "b", titleHint: "t" }));
    await vi.advanceTimersByTimeAsync(5);
    expect(save).toHaveBeenCalledTimes(2);
  });

  it("flush writes at once", async () => {
    const save = vi.fn(async () => summary);
    const saver = createChatSaver({ save, delayMs: 10_000 });
    saver.schedule("c", () => ({ markdown: "x", titleHint: "t" }));
    await saver.flush("c");
    expect(save).toHaveBeenCalledTimes(1);
  });

  it("cancel during the failing write stops the queued follow-up", async () => {
    let rejectSave!: (e: Error) => void;
    const save = vi.fn(
      () =>
        new Promise<typeof summary>((_, reject) => {
          rejectSave = reject;
        }),
    );
    let saver!: ReturnType<typeof createChatSaver>;
    const onError = vi.fn((chatId: string) => saver.cancel(chatId));
    saver = createChatSaver({ save, onError, delayMs: 1 });
    saver.schedule("c", () => ({ markdown: "first", titleHint: "t" }));
    await vi.advanceTimersByTimeAsync(2);
    expect(save).toHaveBeenCalledTimes(1);
    // a change while the failing write is in flight marks the slot dirty
    saver.schedule("c", () => ({ markdown: "second", titleHint: "t" }));
    await vi.advanceTimersByTimeAsync(2);
    rejectSave(new Error(CHAT_OWNERSHIP_REFUSED));
    await vi.advanceTimersByTimeAsync(10);
    expect(onError).toHaveBeenCalledTimes(1);
    expect(save).toHaveBeenCalledTimes(1);
  });

  it("cancel is sticky until reopen", async () => {
    const save = vi.fn(async () => summary);
    const saver = createChatSaver({ save, delayMs: 10 });
    saver.schedule("c", () => ({ markdown: "a", titleHint: "t" }));
    saver.cancel("c");
    saver.schedule("c", () => ({ markdown: "b", titleHint: "t" }));
    await vi.advanceTimersByTimeAsync(20);
    await saver.flush("c");
    expect(save).not.toHaveBeenCalled();
    saver.reopen("c");
    saver.schedule("c", () => ({ markdown: "c", titleHint: "t" }));
    await vi.advanceTimersByTimeAsync(20);
    expect(save).toHaveBeenCalledTimes(1);
  });

  it("finish writes what waits as it is now, and clears sticky cancels", async () => {
    for (const debounced of [true, false]) {
      const written: string[] = [];
      let release!: () => void;
      const gate = new Promise<void>((r) => (release = r));
      const save = vi.fn(async (_id: string, req: { markdown: string }) => {
        written.push(req.markdown);
        if (req.markdown === "v1") await gate;
        return summary;
      });
      const saver = createChatSaver({ save, delayMs: 10 });
      let now: string | null = "v1";
      const build = () => (now === null ? null : { markdown: now, titleHint: "t" });
      saver.schedule("held", build);
      await vi.advanceTimersByTimeAsync(11);
      now = "v2";
      saver.schedule("held", build);
      saver.schedule("idle", build);
      saver.cancel("gone");
      // the newer change still waits for its timer, or its timer found the write running
      if (!debounced) await vi.advanceTimersByTimeAsync(11);
      const all = saver.finish(() => true);
      now = null;
      expect(written).toEqual(["v1", "v2"]);
      release();
      await all;
      expect(written).toEqual(["v1", "v2", "v2"]);
      saver.schedule("gone", () => ({ markdown: "after", titleHint: "t" }));
      await vi.advanceTimersByTimeAsync(20);
      expect(written.at(-1)).toBe("after");
    }
  });

  it("finish writes what waits under the owner the save before it answered with", async () => {
    const starts: Record<string, NoteOwner | undefined> = {
      "a new chat": undefined,
      "a note without an owner": { owner: null, epoch: null },
      "a note of a replaced device id": { owner: REPLACED_DEVICE, epoch: 4 },
      "handed to another device meanwhile": undefined,
    };
    for (const [name, start] of Object.entries(starts)) {
      const handedOff = name === "handed to another device meanwhile";
      const disk = noteOwners();
      if (start) disk.owners.set("c", start);
      const written: string[] = [];
      let release!: () => void;
      const gate = new Promise<void>((r) => (release = r));
      const save = vi.fn(async (chatId: string, req: SaveRequest) => {
        const answer = disk.save({ chatId, ...req });
        written.push(req.markdown);
        if (req.markdown === "first") await gate;
        if (handedOff) disk.owners.set("c", { owner: "host-1", epoch: 2 });
        return answer;
      });
      const onError = vi.fn();
      const saver = createChatSaver({ save, onError, delayMs: 10 });
      const change = (markdown: string) => () => ({
        markdown,
        titleHint: "t",
        ...(start ?? { owner: null, epoch: null }),
      });
      saver.schedule("c", change("first"));
      await vi.advanceTimersByTimeAsync(11);
      saver.schedule("c", change("waiting"));
      const all = saver.finish(() => true);
      release();
      await all;
      expect(save, name).toHaveBeenCalledTimes(2);
      expect(written, name).toEqual(handedOff ? ["first"] : ["first", "waiting"]);
      expect(onError.mock.calls, name).toEqual(
        handedOff ? [["c", new Error(CHAT_OWNERSHIP_REFUSED)]] : [],
      );
    }
  });

  it("finish does not go back to the owner of an older save", async () => {
    const save = vi.fn(async (_id: string, _req: SaveRequest) => ({
      ...SUMMARY,
      owner: THIS_DEVICE,
      ownerEpoch: 1,
    }));
    const saver = createChatSaver({ save, delayMs: 10 });
    saver.schedule("c", () => ({ markdown: "a", titleHint: "t", owner: null, epoch: null }));
    await vi.advanceTimersByTimeAsync(11);
    // the chat went to a server and came back since
    saver.schedule("c", () => ({ markdown: "b", titleHint: "t", owner: THIS_DEVICE, epoch: 3 }));
    await saver.finish(() => true);
    expect(save.mock.lastCall![1]).toMatchObject({ markdown: "b", owner: THIS_DEVICE, epoch: 3 });
  });
});

// ---------------------------------------------------------------------------------------------
const settle = (ms = 0) => new Promise((r) => setTimeout(r, ms));

/** A note read the test answers itself. */
function deferredLoad() {
  let resolve!: (v: Awaited<ReturnType<ChatHistoryClient["load"]>>) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<Awaited<ReturnType<ChatHistoryClient["load"]>>>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { load: vi.fn(() => promise), resolve, reject };
}

function fakeHistory(over: Partial<ChatHistoryClient> = {}) {
  const saves: {
    chatId: string;
    markdown: string;
    titleHint?: string;
    owner?: string | null;
    epoch?: number | null;
  }[] = [];
  const client: ChatHistoryClient = {
    list: vi.fn(async () => [SUMMARY]),
    load: vi.fn(async () => ({
      summary: SUMMARY,
      markdown: serializeChatNote(NOTE_DOC()),
      readOnly: false,
    })),
    peek: vi.fn(async () => ({
      summary: SUMMARY,
      markdown: serializeChatNote(NOTE_DOC()),
      readOnly: false,
    })),
    adopt: vi.fn(async () => {}),
    save: vi.fn(async (a) => {
      saves.push(a);
      return { ...SUMMARY, chatId: a.chatId };
    }),
    action: vi.fn(async () => null),
    autoTitle: vi.fn(async () => null),
    regenerateTitle: vi.fn(),
    replay: vi.fn(async () => ({
      text: "[Resumed from notes] earlier text",
      turnsIncluded: 2,
      turnsTotal: 2,
      estimatedTokens: 9,
    })),
    branchSummary: vi.fn(),
    byPath: vi.fn(),
    saveImage: vi.fn(),
    importFile: vi.fn(),
    permissionRules: vi.fn(async () => ({ allow: [], deny: [] })),
    removePermissionRule: vi.fn(async () => {}),
    ...over,
  };
  return { client, saves };
}

function resetStore() {
  usePaneStore.setState({ open: false, width: AGENT_PANE_DEFAULT_WIDTH });
  useAgentStore.setState({
    chats: {},
    order: [],
    activeChatId: null,
    drafts: {},
    queued: {},
    modes: {},
    chatModels: {},
    notes: {},
    resuming: {},
    historyError: null,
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
    currentProjectPath: null,
  });
}

describe("autosave from the store", () => {
  it("saves after a send and after turn-finished, never per streaming delta", async () => {
    const { client, saves } = fakeHistory();
    const reload = vi.fn(async () => true);
    configureChatPersistenceForTests({ history: client, delayMs: 8, reload });
    const mock = createMockAgentClient({ goldens: g, delayMs: 3 });
    configureAgentRuntimeForTests(mock);
    resetStore();
    get().openPane();
    const id = get().activeChatId!;
    await get().sendMessage("multi word question about notes");
    await vi.waitFor(() => expect(saves.length).toBeGreaterThanOrEqual(1));
    expect(saves[0]!.markdown).toContain("multi word question about notes");
    expect(saves[0]!.markdown).not.toContain("## assistant");
    expect(saves[0]!.chatId).toBe(id);
    expect(saves[0]!.titleHint).toBe("multi word question about notes");
    await mock.idle(id);
    await vi.waitFor(() => expect(saves[saves.length - 1]!.markdown).toContain("## assistant"));
    await settle(30);
    const last = parseChatNote(saves[saves.length - 1]!.markdown);
    expect(last.messages.map((m) => m.role)).toEqual(["user", "assistant"]);
    expect(last.messages[1]!.text.trim()).toBe("ok");
    // the ok-turn capture has ~1 delta and a dozen events: far fewer writes than events
    expect(saves.length).toBeLessThanOrEqual(3);
    // the note is reloaded in an editor tab when open
    expect(reload).toHaveBeenCalledWith(SUMMARY.path);
  });

  it("a live switch to Agent default is saved as the default, not the old session model", async () => {
    const { client, saves } = fakeHistory();
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    const mock = createMockAgentClient({ goldens: g });
    const setModel = vi.spyOn(mock, "setModel").mockResolvedValue(undefined);
    configureAgentRuntimeForTests(mock);
    resetStore();
    get().openPane();
    const id = get().activeChatId!;
    await get().sendMessage("hi");
    await mock.idle(id);
    expect(get().chats[id]!.session?.model).toBe("claude-sonnet-5-5");
    await get().setChatModel(null, "high");
    expect(setModel).toHaveBeenCalled();
    await flushAgentChats();
    const doc = parseChatNote(saves[saves.length - 1]!.markdown);
    expect(doc.meta.model).toBeNull();
    expect(doc.meta.modelDefault).toBe(true);
  });

  it("a failed save is shown on the chat, not swallowed", async () => {
    const { client } = fakeHistory({
      save: vi.fn(async () => {
        throw new Error("disk full");
      }),
    });
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    configureAgentRuntimeForTests(createMockAgentClient({ goldens: g }));
    resetStore();
    get().openPane();
    await get().sendMessage("hi");
    await vi.waitFor(() => expect(chat().saveError).toMatch(/disk full/));
  });

  it("adopts the claimed owner keys from a save summary into the note", async () => {
    const { client, saves } = fakeHistory();
    vi.mocked(client.save).mockImplementation(async (a) => {
      saves.push(a);
      return { ...SUMMARY, chatId: a.chatId, owner: "dev-a", ownerEpoch: 1 };
    });
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    const mock = createMockAgentClient({ goldens: g, delayMs: 3 });
    configureAgentRuntimeForTests(mock);
    resetStore();
    get().openPane();
    const id = get().activeChatId!;
    await get().sendMessage("first");
    await vi.waitFor(() => expect(saves.length).toBeGreaterThanOrEqual(1));
    await vi.waitFor(() => expect(get().notes[id]!.meta.owner).toBe("dev-a"));
    expect(get().notes[id]!.meta.ownerEpoch).toBe(1);
    // the next pane save sends the claimed expectation
    await mock.idle(id);
    await vi.waitFor(() => expect(saves.length).toBeGreaterThanOrEqual(2));
    expect(saves[saves.length - 1]!.owner).toBe("dev-a");
    expect(saves[saves.length - 1]!.epoch).toBe(1);
  });

  it("adopts the claimed owner keys into a tab closed during its first save (C6)", async () => {
    let release!: () => void;
    let calls = 0;
    const saves: { chatId: string; owner?: string | null; epoch?: number | null }[] = [];
    const save = vi.fn(
      async (a: { chatId: string; owner?: string | null; epoch?: number | null }) => {
        saves.push(a);
        calls += 1;
        if (calls === 1) {
          await new Promise<void>((r) => (release = r));
          return { ...SUMMARY, chatId: a.chatId, owner: "dev-a", ownerEpoch: 1 };
        }
        return {
          ...SUMMARY,
          chatId: a.chatId,
          owner: a.owner ?? null,
          ownerEpoch: a.epoch ?? null,
        };
      },
    );
    const { client } = fakeHistory({ save });
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    const mock = createMockAgentClient({ goldens: g, delayMs: 3 });
    configureAgentRuntimeForTests(mock);
    resetStore();
    get().openPane();
    const id = get().activeChatId!;
    await get().sendMessage("first");
    await vi.waitFor(() => expect(calls).toBe(1));
    // close the tab while its first save is still in flight
    get().closeChat(id);
    await settle(10);
    release();
    await settle(20);
    // the closed tab's note adopted the claimed owner keys, so its next save sends them
    await vi.waitFor(() => expect(saves.length).toBeGreaterThanOrEqual(2));
    expect(saves[saves.length - 1]!.owner).toBe("dev-a");
    expect(saves[saves.length - 1]!.epoch).toBe(1);
  });

  it("an ownership-changed save failure stops the chat session and shows the error", async () => {
    const { client } = fakeHistory({
      save: vi.fn(async () => {
        throw new Error(CHAT_OWNERSHIP_REFUSED);
      }),
    });
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    const mock = createMockAgentClient({ goldens: g });
    const close = vi.spyOn(mock, "close").mockResolvedValue(undefined);
    configureAgentRuntimeForTests(mock);
    resetStore();
    get().openPane();
    await get().sendMessage("hi");
    await vi.waitFor(() => expect(chat().saveError).toBe(CHAT_OWNERSHIP_REFUSED));
    expect(chat().state).toBe("ended");
    await vi.waitFor(() => expect(close).toHaveBeenCalledTimes(1));
  });

  it("ownership refusal refuses further sends, ignores later events and never saves again", async () => {
    const save = vi.fn(async () => {
      throw new Error(CHAT_OWNERSHIP_REFUSED);
    });
    const { client } = fakeHistory({ save });
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    const mock = createMockAgentClient({ goldens: g });
    const close = vi.spyOn(mock, "close").mockResolvedValue(undefined);
    const start = vi.spyOn(mock, "start");
    const send = vi.spyOn(mock, "send");
    const steer = vi.spyOn(mock, "steer");
    configureAgentRuntimeForTests(mock);
    resetStore();
    get().openPane();
    const id = get().activeChatId!;
    await get().sendMessage("hi");
    await vi.waitFor(() => expect(chat().saveError).toBe(CHAT_OWNERSHIP_REFUSED));
    await vi.waitFor(() => expect(close).toHaveBeenCalledTimes(1));
    expect(close).toHaveBeenCalledWith({ chatId: id });
    const savesAfterRefusal = save.mock.calls.length;
    const calls = {
      start: start.mock.calls.length,
      send: send.mock.calls.length,
      steer: steer.mock.calls.length,
    };
    const noteBefore = structuredClone(get().notes[id]!);
    const turnsBefore = structuredClone(chat().turns);
    // another send is refused with a notice: no session started or touched
    await get().sendMessage("again");
    expect(start).toHaveBeenCalledTimes(calls.start);
    expect(send).toHaveBeenCalledTimes(calls.send);
    expect(steer).toHaveBeenCalledTimes(calls.steer);
    expect(chat().localNotice).toContain("another device");
    expect(get().notes[id]!.messages).toEqual(noteBefore.messages);
    // late events from the draining process are not folded into the read-only pane
    act(() =>
      get().ingest(
        id,
        [
          { type: "text-delta", messageId: "m", blockIndex: 0, text: "late" },
          {
            type: "turn-finished",
            reason: "completed",
            durationMs: 1,
            isError: false,
            errors: [],
          },
        ] as unknown as AgentEvent[],
        99,
      ),
    );
    expect(chat().turns).toEqual(turnsBefore);
    expect(get().notes[id]!).toEqual(noteBefore);
    await settle(20);
    expect(save.mock.calls.length).toBe(savesAfterRefusal);
  });

  it("an ownership refusal from agent_start takes the read-only path at once and schedules no save", async () => {
    const save = vi.fn(async () => SUMMARY);
    const { client } = fakeHistory({ save });
    configureChatPersistenceForTests({ history: client, delayMs: 5, reload: async () => false });
    const mock = createMockAgentClient({ goldens: g });
    const close = vi.spyOn(mock, "close").mockResolvedValue(undefined);
    const start = vi.spyOn(mock, "start").mockRejectedValue(new Error(CHAT_OWNERSHIP_REFUSED));
    const send = vi.spyOn(mock, "send");
    configureAgentRuntimeForTests(mock);
    resetStore();
    get().openPane();
    const id = get().activeChatId!;
    await get().sendMessage("hi");
    await vi.waitFor(() => expect(close).toHaveBeenCalledTimes(1));
    expect(close).toHaveBeenCalledWith({ chatId: id });
    expect(get().chats[id]!.ownershipRefused).toBe(true);
    expect(get().chats[id]!.state).toBe("ended");
    expect(get().chats[id]!.localNotice).toContain("another device");
    expect(isComposerDisabled(get().chats[id]!)).toBe(true);
    // a refused first send puts the typed text back in the draft
    expect(get().drafts[id]?.text).toBe("hi");
    const plainEnded = reduceEvent(createChat("plain"), {
      type: "session-ended",
      reason: "closed",
      exitCode: null,
      signal: null,
    });
    expect(plainEnded.state).toBe("ended");
    expect(isComposerDisabled(plainEnded)).toBe(false);
    await flushAgentChats();
    await settle(20);
    expect(save).not.toHaveBeenCalled();
    // the next send is refused with the notice and reaches neither start nor send
    const starts = start.mock.calls.length;
    await get().sendMessage("again");
    expect(start).toHaveBeenCalledTimes(starts);
    expect(send).not.toHaveBeenCalled();
    expect(save).not.toHaveBeenCalled();
    // two refusals in a row close the session once
    notifyChatSaveErrorForTests(id, new Error(CHAT_OWNERSHIP_REFUSED));
    await settle(10);
    expect(close).toHaveBeenCalledTimes(1);
  });

  it("an ownership refusal from a history action applies the read-only transition to the open chat", async () => {
    const { client } = fakeHistory({
      action: vi.fn(async () => {
        throw new Error(CHAT_OWNERSHIP_REFUSED);
      }),
    });
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    const mock = createMockAgentClient({ goldens: g });
    const close = vi.spyOn(mock, "close").mockResolvedValue(undefined);
    configureAgentRuntimeForTests(mock);
    resetStore();
    const id = SUMMARY.chatId;
    useAgentStore.setState({
      chats: { [id]: createChat(id, { projectPath: "Projects/Demo" }) },
      order: [id],
      activeChatId: id,
    });
    const container = document.createElement("div");
    document.body.appendChild(container);
    const root = createRoot(container);
    try {
      await act(async () => {
        root.render(<HistoryList onOpen={() => {}} client={client} now={() => 2000} />);
      });
      await act(async () => {});
      const row = container.querySelector<HTMLElement>(`[data-agent-history-row="${id}"]`)!;
      expect(row).not.toBeNull();
      await act(async () => {
        row.querySelector<HTMLButtonElement>('button[aria-label="More actions"]')!.click();
      });
      const remove = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find(
        (b) => b.textContent === "Delete",
      )!;
      await act(async () => remove.click());
      const trash = [...row.querySelectorAll<HTMLButtonElement>("button")].find(
        (b) => b.textContent === "Move to Trash",
      )!;
      await act(async () => trash.click());
      await act(async () => {});
      expect(container.querySelector('[role="alert"]')?.textContent).toContain(
        CHAT_OWNERSHIP_REFUSED,
      );
      expect(get().chats[id]!.ownershipRefused).toBe(true);
      expect(get().chats[id]!.state).toBe("ended");
      expect(get().chats[id]!.localNotice).toContain("another device");
      await vi.waitFor(() => expect(close).toHaveBeenCalledWith({ chatId: id }));
      expect(close).toHaveBeenCalledTimes(1);
    } finally {
      act(() => root.unmount());
      container.remove();
    }
  });

  it("a chat an action reclaimed for this device is saved with the owner the action answered", async () => {
    const row = { ...SUMMARY, owner: "dev-old", ownerEpoch: 1 };
    const { client, saves } = fakeHistory({
      list: vi.fn(async () => [row]),
      load: vi.fn(async () => ({
        summary: row,
        markdown: serializeChatNote(NOTE_DOC({ owner: "dev-old", ownerEpoch: 1 })),
        readOnly: false,
      })),
      action: vi.fn(async () => ({ ...row, pinned: true, owner: "dev-new", ownerEpoch: 2 })),
      regenerateTitle: vi.fn(async () => ({
        status: "done" as const,
        summary: { ...row, title: "New title", owner: "dev-newer", ownerEpoch: 3 },
      })),
    });
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    configureAgentRuntimeForTests(createMockAgentClient({ goldens: g }));
    resetStore();
    act(() => get().openPane());
    await get().openSavedChat("saved-1");
    const container = document.createElement("div");
    document.body.appendChild(container);
    const root = createRoot(container);
    try {
      await act(async () => {
        root.render(<HistoryList onOpen={() => {}} client={client} now={() => 2000} />);
      });
      await act(async () => {});
      const line = container.querySelector<HTMLElement>('[data-agent-history-row="saved-1"]')!;
      await act(async () => {
        line.querySelector<HTMLButtonElement>('button[aria-label="More actions"]')!.click();
      });
      const pin = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find(
        (b) => b.textContent === "Pin",
      )!;
      await act(async () => pin.click());
      await act(async () => {});
      await act(async () => void (await get().sendMessage("next message")));
      await act(async () => void (await settle(40)));
      expect(saves[0]).toMatchObject({ owner: "dev-new", epoch: 2 });
      // a title is a write too
      await act(async () => void (await regenerateChatTitle("saved-1")));
      expect(get().notes["saved-1"]!.meta).toMatchObject({ owner: "dev-newer", ownerEpoch: 3 });
    } finally {
      act(() => root.unmount());
      container.remove();
    }
  });

  it("an ownership refusal from history Regenerate title takes the open chat read-only", async () => {
    const { client } = fakeHistory({
      regenerateTitle: vi.fn(async () => {
        throw new Error(CHAT_OWNERSHIP_REFUSED);
      }),
    });
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    const mock = createMockAgentClient({ goldens: g });
    const close = vi.spyOn(mock, "close").mockResolvedValue(undefined);
    configureAgentRuntimeForTests(mock);
    resetStore();
    const id = SUMMARY.chatId;
    useAgentStore.setState({
      chats: { [id]: createChat(id, { projectPath: "Projects/Demo" }) },
      order: [id],
      activeChatId: id,
    });
    const container = document.createElement("div");
    document.body.appendChild(container);
    const root = createRoot(container);
    try {
      await act(async () => {
        root.render(<HistoryList onOpen={() => {}} client={client} now={() => 2000} />);
      });
      await act(async () => {});
      const row = container.querySelector<HTMLElement>(`[data-agent-history-row="${id}"]`)!;
      expect(row).not.toBeNull();
      await act(async () => {
        row.querySelector<HTMLButtonElement>('button[aria-label="More actions"]')!.click();
      });
      const regen = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find(
        (b) => b.textContent === "Regenerate title",
      )!;
      await act(async () => regen.click());
      await act(async () => {});
      expect(container.querySelector('[role="alert"]')?.textContent).toContain(
        CHAT_OWNERSHIP_REFUSED,
      );
      expect(get().chats[id]!.ownershipRefused).toBe(true);
      expect(get().chats[id]!.state).toBe("ended");
      expect(get().chats[id]!.localNotice).toContain("another device");
      await vi.waitFor(() => expect(close).toHaveBeenCalledWith({ chatId: id }));
      expect(close).toHaveBeenCalledTimes(1);
    } finally {
      act(() => root.unmount());
      container.remove();
    }
  });

  it("an ownership refusal from the /regenerate-title slash command takes the open chat read-only", async () => {
    const { client } = fakeHistory({
      regenerateTitle: vi.fn(async () => {
        throw new Error(CHAT_OWNERSHIP_REFUSED);
      }),
    });
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    const mock = createMockAgentClient({ goldens: g });
    const close = vi.spyOn(mock, "close").mockResolvedValue(undefined);
    const start = vi.spyOn(mock, "start");
    configureAgentRuntimeForTests(mock);
    resetStore();
    const id = SUMMARY.chatId;
    const doc = NOTE_DOC();
    useAgentStore.setState({
      chats: { [id]: chatFromNote(doc, SUMMARY) },
      order: [id],
      activeChatId: id,
      notes: { [id]: noteStateFromDoc(doc) },
    });
    await get().sendMessage("/regenerate-title");
    await vi.waitFor(() => expect(close).toHaveBeenCalledTimes(1));
    expect(close).toHaveBeenCalledWith({ chatId: id });
    expect(get().chats[id]!.ownershipRefused).toBe(true);
    expect(get().chats[id]!.state).toBe("ended");
    expect(isComposerDisabled(get().chats[id]!)).toBe(true);
    expect(get().chats[id]!.localNotice).toBe(CHAT_OWNERSHIP_REFUSED_NOTICE);
    expect(get().chats[id]!.localNotice).not.toContain("Could not regenerate the title");
    expect(start).not.toHaveBeenCalled();
  });

  it("a normal /regenerate-title still shows its result notice", async () => {
    const { client } = fakeHistory({
      regenerateTitle: vi.fn(
        async () =>
          ({
            status: "done",
            summary: { ...SUMMARY, title: "New title", titleSource: "auto" },
          }) as unknown as RegenerateOutcome,
      ),
    });
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    configureAgentRuntimeForTests(createMockAgentClient({ goldens: g }));
    resetStore();
    const id = SUMMARY.chatId;
    const doc = NOTE_DOC();
    useAgentStore.setState({
      chats: { [id]: chatFromNote(doc, SUMMARY) },
      order: [id],
      activeChatId: id,
      notes: { [id]: noteStateFromDoc(doc) },
    });
    await get().sendMessage("/regenerate-title");
    expect(get().chats[id]!.ownershipRefused).toBeUndefined();
    expect(get().chats[id]!.localNotice).toBe("Title regenerated: New title");
    expect(get().chats[id]!.title).toBe("New title");
  });

  it("an ownership refusal returned as a /regenerate-title refusal outcome takes the open chat read-only", async () => {
    const { client } = fakeHistory({
      regenerateTitle: vi.fn(
        async () =>
          ({ status: "refused", reason: CHAT_OWNERSHIP_REFUSED }) as unknown as RegenerateOutcome,
      ),
    });
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    const mock = createMockAgentClient({ goldens: g });
    const close = vi.spyOn(mock, "close").mockResolvedValue(undefined);
    configureAgentRuntimeForTests(mock);
    resetStore();
    const id = SUMMARY.chatId;
    const doc = NOTE_DOC();
    useAgentStore.setState({
      chats: { [id]: chatFromNote(doc, SUMMARY) },
      order: [id],
      activeChatId: id,
      notes: { [id]: noteStateFromDoc(doc) },
    });
    await get().sendMessage("/regenerate-title");
    await vi.waitFor(() => expect(close).toHaveBeenCalledTimes(1));
    expect(close).toHaveBeenCalledWith({ chatId: id });
    expect(get().chats[id]!.ownershipRefused).toBe(true);
    expect(get().chats[id]!.state).toBe("ended");
    expect(isComposerDisabled(get().chats[id]!)).toBe(true);
    expect(get().chats[id]!.localNotice).toBe(CHAT_OWNERSHIP_REFUSED_NOTICE);
  });

  it("a non-ownership refusal from /regenerate-title only shows the notice", async () => {
    const { client } = fakeHistory({
      regenerateTitle: vi.fn(async () => ({ status: "refused", reason: "no-reply" }) as const),
    });
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    const mock = createMockAgentClient({ goldens: g });
    const close = vi.spyOn(mock, "close").mockResolvedValue(undefined);
    configureAgentRuntimeForTests(mock);
    resetStore();
    const id = SUMMARY.chatId;
    const doc = NOTE_DOC();
    useAgentStore.setState({
      chats: { [id]: chatFromNote(doc, SUMMARY) },
      order: [id],
      activeChatId: id,
      notes: { [id]: noteStateFromDoc(doc) },
    });
    await get().sendMessage("/regenerate-title");
    expect(get().chats[id]!.ownershipRefused).toBeUndefined();
    expect(get().chats[id]!.state).not.toBe("ended");
    expect(get().chats[id]!.localNotice).toBe("This chat has no reply to title yet.");
    expect(close).not.toHaveBeenCalled();
  });

  it("an ownership refusal from history clean-up takes the open chat read-only", async () => {
    const { client } = fakeHistory({
      list: vi.fn(async () => [SUMMARY]),
      action: vi.fn(async () => {
        throw new Error(CHAT_OWNERSHIP_REFUSED);
      }),
    });
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    const mock = createMockAgentClient({ goldens: g });
    const close = vi.spyOn(mock, "close").mockResolvedValue(undefined);
    configureAgentRuntimeForTests(mock);
    resetStore();
    const id = SUMMARY.chatId;
    useAgentStore.setState({
      chats: { [id]: createChat(id, { projectPath: "Projects/Demo" }) },
      order: [id],
      activeChatId: id,
    });
    const container = document.createElement("div");
    document.body.appendChild(container);
    const root = createRoot(container);
    const button = (scope: ParentNode, text: string) =>
      [...scope.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
        b.textContent?.includes(text),
      )!;
    try {
      await act(async () => {
        root.render(
          <HistoryList
            onOpen={() => {}}
            client={client}
            keepDays={30}
            now={() => Date.UTC(2026, 11, 17)}
          />,
        );
      });
      await act(async () => {});
      const bar = container.querySelector<HTMLElement>("[data-agent-history-cleanup]")!;
      expect(bar.textContent).toContain("1 chat not touched for 30 days");
      await act(async () => button(bar, "Clean up").click());
      await act(async () => button(bar, "Move 1 to Trash").click());
      await act(async () => {});
      expect(get().chats[id]!.ownershipRefused).toBe(true);
      expect(get().chats[id]!.state).toBe("ended");
      expect(get().chats[id]!.localNotice).toContain("another device");
      await vi.waitFor(() => expect(close).toHaveBeenCalledWith({ chatId: id }));
      expect(close).toHaveBeenCalledTimes(1);
    } finally {
      act(() => root.unmount());
      container.remove();
    }
  });

  it("a partial history clean-up reports the moved count and the kept ownership refusal", async () => {
    const staleA: ChatSummary = {
      ...SUMMARY,
      chatId: "stale-a",
      path: "Projects/Demo/.chats/stale-a.md",
      updatedAt: 1_000,
    };
    const staleB: ChatSummary = {
      ...SUMMARY,
      chatId: "stale-b",
      path: "Projects/Demo/.chats/stale-b.md",
      updatedAt: 2_000,
    };
    const action = vi.fn(async (chatId: string) => {
      if (chatId === staleB.chatId) throw new Error(CHAT_OWNERSHIP_REFUSED);
      return null;
    });
    const { client } = fakeHistory({
      list: vi.fn(async () => [staleA, staleB]),
      action,
    });
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    const mock = createMockAgentClient({ goldens: g });
    const close = vi.spyOn(mock, "close").mockResolvedValue(undefined);
    configureAgentRuntimeForTests(mock);
    resetStore();
    useAgentStore.setState({
      chats: {
        [staleA.chatId]: createChat(staleA.chatId, { projectPath: "Projects/Demo" }),
        [staleB.chatId]: createChat(staleB.chatId, { projectPath: "Projects/Demo" }),
      },
      order: [staleA.chatId, staleB.chatId],
      activeChatId: staleA.chatId,
    });
    const container = document.createElement("div");
    document.body.appendChild(container);
    const root = createRoot(container);
    const button = (scope: ParentNode, text: string) =>
      [...scope.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
        b.textContent?.includes(text),
      )!;
    try {
      await act(async () => {
        root.render(
          <HistoryList
            onOpen={() => {}}
            client={client}
            keepDays={30}
            now={() => Date.UTC(2026, 11, 17)}
          />,
        );
      });
      await act(async () => {});
      const bar = container.querySelector<HTMLElement>("[data-agent-history-cleanup]")!;
      expect(bar.textContent).toContain("2 chats not touched for 30 days");
      await act(async () => button(bar, "Clean up").click());
      await act(async () => button(bar, "Move 2 to Trash").click());
      await act(async () => {});
      expect(action).toHaveBeenCalledTimes(2);
      expect(container.textContent).toContain(
        "Moved 1 old chat to the Trash; 1 kept (owned elsewhere).",
      );
      expect(get().chats[staleB.chatId]!.ownershipRefused).toBe(true);
      expect(get().chats[staleB.chatId]!.state).toBe("ended");
      expect(get().chats[staleB.chatId]!.localNotice).toContain("another device");
      // the deliberately deleted chat's tab is closed (its note is gone; nothing saved back)
      expect(get().chats[staleA.chatId]).toBeUndefined();
      expect(get().order).not.toContain(staleA.chatId);
      expect(close).toHaveBeenCalledWith({ chatId: staleB.chatId });
    } finally {
      act(() => root.unmount());
      container.remove();
    }
  });

  it("a non-refusal history title error still only shows the row message", async () => {
    const { client } = fakeHistory({
      regenerateTitle: vi.fn(async () => {
        throw new Error("disk full");
      }),
    });
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    configureAgentRuntimeForTests(createMockAgentClient({ goldens: g }));
    resetStore();
    const id = SUMMARY.chatId;
    useAgentStore.setState({
      chats: { [id]: createChat(id, { projectPath: "Projects/Demo" }) },
      order: [id],
      activeChatId: id,
    });
    const container = document.createElement("div");
    document.body.appendChild(container);
    const root = createRoot(container);
    try {
      await act(async () => {
        root.render(<HistoryList onOpen={() => {}} client={client} now={() => 2000} />);
      });
      await act(async () => {});
      const row = container.querySelector<HTMLElement>(`[data-agent-history-row="${id}"]`)!;
      await act(async () => {
        row.querySelector<HTMLButtonElement>('button[aria-label="More actions"]')!.click();
      });
      const regen = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find(
        (b) => b.textContent === "Regenerate title",
      )!;
      await act(async () => regen.click());
      await act(async () => {});
      expect(container.querySelector('[role="alert"]')?.textContent).toContain("disk full");
      expect(get().chats[id]!.ownershipRefused).toBeUndefined();
    } finally {
      act(() => root.unmount());
      container.remove();
    }
  });

  it("a repeated refusal error keeps one close and schedules no save", async () => {
    const save = vi.fn(async () => {
      throw new Error(CHAT_OWNERSHIP_REFUSED);
    });
    const { client } = fakeHistory({ save });
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    const mock = createMockAgentClient({ goldens: g });
    const close = vi.spyOn(mock, "close").mockResolvedValue(undefined);
    configureAgentRuntimeForTests(mock);
    resetStore();
    get().openPane();
    const id = get().activeChatId!;
    await get().sendMessage("hi");
    await vi.waitFor(() => expect(chat().saveError).toBe(CHAT_OWNERSHIP_REFUSED));
    await vi.waitFor(() => expect(close).toHaveBeenCalledTimes(1));
    const savesAfterRefusal = save.mock.calls.length;
    // a repeated error callback closes nothing twice and schedules nothing
    notifyChatSaveErrorForTests(id, new Error(CHAT_OWNERSHIP_REFUSED));
    await settle(10);
    expect(close).toHaveBeenCalledTimes(1);
    expect(save.mock.calls.length).toBe(savesAfterRefusal);
    // a chat that was not refused keeps saving normally
    const other = get().newChat();
    expect(other).not.toBe(id);
    expect(get().chats[other]!.ownershipRefused).toBeUndefined();
  });

  it("a successful save clears the refusal marker and the error", async () => {
    const { client, saves } = fakeHistory();
    configureChatPersistenceForTests({
      history: client,
      delayMs: 60_000,
      reload: async () => false,
    });
    configureAgentRuntimeForTests(createMockAgentClient({ goldens: g }));
    resetStore();
    get().openPane();
    const id = get().activeChatId!;
    await get().sendMessage("hi");
    // the write is scheduled but not run yet: mark refused (as if the refusal came and went)
    useAgentStore.setState((s) => ({
      chats: {
        ...s.chats,
        [id]: {
          ...s.chats[id]!,
          ownershipRefused: true,
          state: "ended",
          saveError: CHAT_OWNERSHIP_REFUSED,
        },
      },
    }));
    await flushAgentChats();
    expect(saves.length).toBe(1);
    expect(get().chats[id]!.ownershipRefused).toBe(false);
    expect(get().chats[id]!.saveError).toBeNull();
  });

  it("a reset clears a chat's sticky cancel so the same chat saves again", async () => {
    const { client, saves } = fakeHistory();
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    configureAgentRuntimeForTests(createMockAgentClient({ goldens: g }));
    resetStore();
    get().openPane();
    const id = get().activeChatId!;
    await get().sendMessage("hi");
    await vi.waitFor(() => expect(saves.length).toBeGreaterThanOrEqual(1));
    // a refusal cancels the saver stickily for this chat
    notifyChatSaveErrorForTests(id, new Error(CHAT_OWNERSHIP_REFUSED));
    resetAgentStoreForTests();
    // the chat comes back in the same process with its id; the reset saver accepts it again
    useAgentStore.setState({
      chats: { [id]: createChat(id, { projectPath: null, backendId: "claude" }) },
      notes: { [id]: newNoteState(id, null, Date.now()) },
      order: [id],
      activeChatId: id,
    });
    configureAgentRuntimeForTests(createMockAgentClient({ goldens: g }));
    const before = saves.length;
    await get().sendMessage("after reset");
    await vi.waitFor(() => expect(saves.length).toBeGreaterThan(before));
  });

  it("restoreChats reopens a restored chat whose id was cancelled before", async () => {
    const previousRoot = useWorkspaceStore.getState().root;
    const { client, saves } = fakeHistory();
    const io = {
      load: vi.fn(async () => ({
        chats: [{ chatId: SUMMARY.chatId, sessionId: SUMMARY.sessionId }],
        activeChatId: SUMMARY.chatId,
      })),
      save: vi.fn(async () => {}),
    };
    configureChatPersistenceForTests({
      history: client,
      delayMs: 2,
      reload: async () => false,
      chatsIo: io,
    });
    configureAgentRuntimeForTests(createMockAgentClient({ goldens: g }));
    resetStore();
    useWorkspaceStore.setState({ root: "/vault-restore-1" } as never);
    await get().restoreChats("/vault-restore-1");
    expect(get().chats[SUMMARY.chatId]).toBeTruthy();
    // a refusal cancels the saver stickily for this restored chat
    notifyChatSaveErrorForTests(SUMMARY.chatId, new Error(CHAT_OWNERSHIP_REFUSED));
    // a vault restore in the same process installs the chat again without showOpeningChat
    resetStore();
    useWorkspaceStore.setState({ root: "/vault-restore-2" } as never);
    await get().restoreChats("/vault-restore-2");
    expect(get().chats[SUMMARY.chatId]?.ownershipRefused).toBeFalsy();
    const before = saves.length;
    await get().sendMessage("after restore");
    await vi.waitFor(() => expect(saves.length).toBeGreaterThan(before));
    useWorkspaceStore.setState({ root: previousRoot } as never);
  });
});

describe("handoff comment clearing on session-started", () => {
  it("drops the handoff comment and writes the started session id on the next pane save", async () => {
    const doc: ChatNoteDoc = {
      ...NOTE_DOC(),
      handoff: {
        from: "dev-a",
        fromName: "Studio Mac",
        to: "dev-b",
        epoch: 2,
        at: 2_000,
        source: "agent",
        summary: "Goal: carry on. --> <tag>",
      },
    };
    const loaded = serializeChatNote(doc);
    const { client, saves } = fakeHistory({
      load: vi.fn(async () => ({ summary: SUMMARY, markdown: loaded, readOnly: false })),
    });
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    configureAgentRuntimeForTests(createMockAgentClient({ goldens: g }));
    resetStore();
    const ID = "saved-1";
    useAgentStore.setState({
      chats: { [ID]: createChat(ID, { projectPath: "Projects/Demo" }) },
      order: [ID],
      activeChatId: ID,
      notes: { [ID]: noteStateFromDoc(parseChatNote(loaded)) },
    });
    expect(get().notes[ID]!.handoff).toBeDefined();
    const events = [
      {
        type: "session-started",
        sessionId: "ses-new",
        model: "claude-sonnet-5-5",
        cwd: "/v",
        permissionMode: null,
        tools: [],
        slashCommands: [],
        skills: [],
        mcpServers: [],
        cliVersion: "2.1.346",
      },
      {
        type: "turn-finished",
        reason: "completed",
        durationMs: 0,
        isError: false,
        errors: [],
      },
    ] as unknown as AgentEvent[];
    get().ingest(ID, events, 1);
    expect(get().notes[ID]!.handoff).toBeUndefined();
    expect(get().notes[ID]!.meta.sessionId).toBe("ses-new");
    await vi.waitFor(() => expect(saves.length).toBeGreaterThanOrEqual(1));
    await flushAgentChats();
    const saved = saves[saves.length - 1]!.markdown;
    expect(saved).not.toContain("writer:handoff");
    expect(saved).toContain("writer-chat-session-id: ses-new");
    const parsed = parseChatNote(saved);
    expect(parsed.handoff).toBeUndefined();
    expect(parsed.messages.every((m) => !m.text.includes("writer:handoff"))).toBe(true);
  });
});

describe("Stop that finds nothing to stop", () => {
  beforeEach(() => {
    resetStore();
  });

  /** A chat whose message the backend never took: the optimistic turn, no event ever arrives. */
  async function lostMessage(cancel: AgentClient["cancel"]) {
    const { client } = fakeHistory();
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    const mock = createMockAgentClient({ goldens: g });
    vi.spyOn(mock, "start").mockResolvedValue({ chatId: "x", sessionId: "s" });
    vi.spyOn(mock, "send").mockResolvedValue(handOff());
    vi.spyOn(mock, "cancel").mockImplementation(cancel);
    configureAgentRuntimeForTests(mock);
    get().openPane();
    await get().sendMessage("hi");
    expect(chat().turns[0]!.status).toBe("running");
  }

  it("leaves Stopping and shows the unsent message as not sent", async () => {
    // the send answered, the message still waited in Writer: the Stop names it
    await lostMessage(async () => handOff(false, [chat().turns[0]!.user!.messageId]));
    await get().stop();
    expect(chat().state).toBe("error");
    expect(chat().error?.message).toBe("Not sent");
    expect(chat().error?.retryable).toBe(true);
    expect(chat().turns[0]!.status).toBe("error");
  });

  it("a Stop during the start of a send means the message is never sent", async () => {
    const { client } = fakeHistory();
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    const mock = createMockAgentClient({ goldens: g });
    let release!: () => void;
    const held = new Promise<void>((r) => (release = r));
    vi.spyOn(mock, "start").mockImplementation(async () => {
      await held;
      return { chatId: "x", sessionId: "s" };
    });
    const send = vi.spyOn(mock, "send").mockResolvedValue(handOff());
    vi.spyOn(mock, "cancel").mockResolvedValue(handOff(false));
    configureAgentRuntimeForTests(mock);
    get().openPane();
    const sending = get().sendMessage("hi");
    await vi.waitFor(() => expect(chat().turns).toHaveLength(1));
    await get().stop();
    release();
    await sending;
    expect(send).not.toHaveBeenCalled();
    expect(chat().state).toBe("error");
    expect(chat().error?.message).toBe("Not sent");
    // nothing that arrives afterwards revives the turn
    const late = reduceEvent(chat(), {
      type: "text-delta",
      messageId: "m",
      blockIndex: 0,
      text: "late",
    } as never);
    expect(late.state).toBe("error");
  });

  it("a Stop before the backend has a session settles the turn whatever the backend answers", async () => {
    const { client } = fakeHistory();
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    const mock = createMockAgentClient({ goldens: g });
    let release!: () => void;
    const held = new Promise<void>((r) => (release = r));
    vi.spyOn(mock, "start").mockImplementation(async () => {
      await held;
      return { chatId: "x", sessionId: "s" };
    });
    const send = vi.spyOn(mock, "send").mockResolvedValue(handOff());
    vi.spyOn(mock, "cancel").mockRejectedValue(new Error("no such chat: start it first"));
    configureAgentRuntimeForTests(mock);
    get().openPane();
    const sending = get().sendMessage("hi");
    await vi.waitFor(() => expect(chat().turns).toHaveLength(1));
    await get().stop();
    release();
    await sending;
    expect(send).not.toHaveBeenCalled();
    expect(chat().turns.some((t) => t.status === "running")).toBe(false);
    expect(chat().error?.message).toBe("Not sent");
  });

  it("closing the chat while its start is held sends nothing and closes the session the start made", async () => {
    const { client } = fakeHistory();
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    const mock = createMockAgentClient({ goldens: g });
    let release!: () => void;
    const held = new Promise<void>((r) => (release = r));
    const order: string[] = [];
    vi.spyOn(mock, "start").mockImplementation(async () => {
      await held;
      order.push("start returned");
      return { chatId: "x", sessionId: "s" };
    });
    const send = vi.spyOn(mock, "send").mockResolvedValue(handOff());
    vi.spyOn(mock, "close").mockImplementation(async () => {
      order.push("close");
      return handOff();
    });
    configureAgentRuntimeForTests(mock);
    get().openPane();
    const sending = get().sendMessage("hi");
    await vi.waitFor(() => expect(chat().turns).toHaveLength(1));
    const id = get().activeChatId!;
    get().closeChat(id);
    release();
    await sending;
    await vi.waitFor(() => expect(order.at(-1)).toBe("close"));
    expect(send).not.toHaveBeenCalled();
    expect(order.indexOf("start returned")).toBeLessThan(order.lastIndexOf("close"));
  });

  it("a Stop during a queued send's awaits cancels it and the chip goes back to waiting", async () => {
    const { client } = fakeHistory();
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    const mock = createMockAgentClient({ goldens: g });
    vi.spyOn(mock, "start").mockResolvedValue({ chatId: "x", sessionId: "s" });
    const send = vi.spyOn(mock, "send").mockResolvedValue(handOff());
    const queue = vi.spyOn(mock, "queue").mockResolvedValue(handOff());
    vi.spyOn(mock, "cancel").mockResolvedValue(handOff(true));
    configureAgentRuntimeForTests(mock);
    get().openPane();
    await get().sendMessage("first");
    useAgentStore.setState((st) => {
      const c = st.chats[st.activeChatId!]!;
      return { chats: { ...st.chats, [c.chatId]: { ...c, state: "running" } } };
    });
    let release!: () => void;
    const held = new Promise<void>((r) => (release = r));
    configureRefIoForTests({
      exists: async () => {
        await held;
        return false;
      },
      findByName: async () => [],
    } as never);
    try {
      const queuing = get().sendMessage("then @docs/x.md");
      await vi.waitFor(() => expect(get().queued[get().activeChatId!]?.id).toBeTruthy());
      await get().stop();
      release();
      await queuing;
      expect(queue).not.toHaveBeenCalled();
      expect(send).toHaveBeenCalledTimes(1);
      expect(get().queued[get().activeChatId!]?.id).toBeNull();
    } finally {
      configureRefIoForTests(null);
    }
  });

  it("a Stop during a steer's awaits sends no steer and marks its card undelivered", async () => {
    const { client } = fakeHistory();
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    const mock = createMockAgentClient({ goldens: g });
    vi.spyOn(mock, "start").mockResolvedValue({ chatId: "x", sessionId: "s" });
    vi.spyOn(mock, "send").mockResolvedValue(handOff());
    const steer = vi.spyOn(mock, "steer").mockResolvedValue(handOff());
    vi.spyOn(mock, "cancel").mockResolvedValue(handOff(true));
    configureAgentRuntimeForTests(mock);
    get().openPane();
    await get().sendMessage("first");
    useAgentStore.setState((st) => {
      const c = st.chats[st.activeChatId!]!;
      return { chats: { ...st.chats, [c.chatId]: { ...c, state: "running" } } };
    });
    let release!: () => void;
    const held = new Promise<void>((r) => (release = r));
    configureRefIoForTests({
      exists: async () => {
        await held;
        return false;
      },
      findByName: async () => [],
    } as never);
    try {
      const steering = get().sendMessage("go left @docs/x.md", { steer: true });
      await vi.waitFor(() =>
        expect(chat().turns.some((t) => t.blocks.some((b) => b.kind === "steer"))).toBe(true),
      );
      await get().stop();
      release();
      await steering;
      expect(steer).not.toHaveBeenCalled();
      const card = chat()
        .turns.flatMap((t) => t.blocks)
        .find((b) => b.kind === "steer") as { undelivered?: boolean } | undefined;
      expect(card?.undelivered).toBe(true);
    } finally {
      configureRefIoForTests(null);
    }
  });

  it("a Stop the backend rejects on a turn that has events keeps the chat stoppable", async () => {
    await lostMessage(async () => {
      throw new Error("backend gone");
    });
    useAgentStore.setState((s) => {
      const c = s.chats[s.activeChatId!]!;
      const turns = c.turns.slice();
      turns[0] = {
        ...turns[0]!,
        blocks: [{ kind: "text", id: "b", text: "partial", streaming: false } as never],
      };
      return { chats: { ...s.chats, [c.chatId]: { ...c, turns } } };
    });
    await get().stop();
    expect(chat().error?.message).toMatch(/backend gone/);
    expect(canStop(chat())).toBe(true);
  });

  /** A chat whose `start` is held: the send is pending, the message typed. */
  async function sendHeldAtStart(text: string) {
    const history = fakeHistory();
    // the autosave never fires on its own here: only a flush or a close writes
    configureChatPersistenceForTests({
      history: history.client,
      delayMs: 60_000,
      reload: async () => false,
    });
    const mock = createMockAgentClient({ goldens: g });
    let release!: () => void;
    const held = new Promise<void>((r) => (release = r));
    vi.spyOn(mock, "start").mockImplementation(async () => {
      await held;
      return { chatId: "x", sessionId: "s" };
    });
    const send = vi.spyOn(mock, "send").mockResolvedValue(handOff());
    vi.spyOn(mock, "cancel").mockResolvedValue(handOff(false));
    configureAgentRuntimeForTests(mock);
    get().openPane();
    const sending = get().sendMessage(text);
    await vi.waitFor(() => expect(chat().turns).toHaveLength(1));
    return { ...history, release, sending, send, id: get().activeChatId! };
  }
  const lastSave = (saves: { markdown: string }[]) => saves[saves.length - 1]?.markdown ?? "";

  it("a send still starting when the window closes is in the note, marked not sent", async () => {
    const { saves, release, sending, send } = await sendHeldAtStart("slow start text");
    await flushAgentChats();
    const written = parseChatNote(lastSave(saves));
    expect(written.messages.map((m) => [m.text, m.unsent])).toEqual([["slow start text", true]]);
    // reopened: the pane shows what a stopped send shows
    const reopened = chatFromNote(written, { projectPath: null });
    expect(reopened.turns[0]!.user?.text).toBe("slow start text");
    expect(reopened.state).toBe("error");
    expect(reopened.error).toMatchObject({ message: "Not sent", retryable: true });
    // the send goes on and is taken: the next write clears the mark
    release();
    await sending;
    expect(send).toHaveBeenCalledTimes(1);
    await flushAgentChats();
    expect(parseChatNote(lastSave(saves)).messages[0]!.unsent).toBeUndefined();
  });

  it("a Stop during a held start keeps the message marked in the note", async () => {
    const { saves, release, sending, send } = await sendHeldAtStart("stopped text");
    await get().stop();
    release();
    await sending;
    expect(send).not.toHaveBeenCalled();
    await flushAgentChats();
    expect(parseChatNote(lastSave(saves)).messages.map((m) => [m.text, m.unsent])).toEqual([
      ["stopped text", true],
    ]);
  });

  it("a send the backend refuses keeps the message marked in the note", async () => {
    const { saves, release, sending, send } = await sendHeldAtStart("refused text");
    send.mockRejectedValue(new Error("backend gone"));
    release();
    await sending;
    await flushAgentChats();
    expect(parseChatNote(lastSave(saves)).messages[0]!.unsent).toBe(true);
    expect(chat().error?.message).toMatch(/backend gone/);
  });

  it("a chat closed while its send was still starting is on disk marked, not as a sent message", async () => {
    const { saves, release, sending, send, id } = await sendHeldAtStart("closed text");
    get().closeChat(id);
    release();
    await sending;
    await new Promise((r) => setTimeout(r, 10));
    expect(send).not.toHaveBeenCalled();
    expect(parseChatNote(lastSave(saves)).messages.map((m) => [m.text, m.unsent])).toEqual([
      ["closed text", true],
    ]);
  });

  it("retrying a send that was not taken replaces its marked message in the note", async () => {
    const { saves, release, sending, send } = await sendHeldAtStart("again text");
    send.mockRejectedValueOnce(new Error("backend gone"));
    release();
    await sending;
    await get().retry();
    await flushAgentChats();
    expect(parseChatNote(lastSave(saves)).messages.map((m) => [m.text, m.unsent])).toEqual([
      ["again text", undefined],
    ]);
  });

  it("two steers waiting for the backend are marked, and the one it takes is cleared", async () => {
    const { client, saves } = fakeHistory();
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    const mock = createMockAgentClient({ goldens: g });
    vi.spyOn(mock, "start").mockResolvedValue({ chatId: "x", sessionId: "s" });
    vi.spyOn(mock, "send").mockResolvedValue(handOff());
    let takeSecond!: () => void;
    const second = new Promise<HandOff>((r) => (takeSecond = () => r(handOff())));
    let calls = 0;
    vi.spyOn(mock, "steer").mockImplementation(() =>
      ++calls === 1 ? new Promise(() => {}) : second,
    );
    configureAgentRuntimeForTests(mock);
    get().openPane();
    await get().sendMessage("first");
    const id = get().activeChatId!;
    useAgentStore.setState((st) => {
      const c = st.chats[id]!;
      return { chats: { ...st.chats, [id]: { ...c, state: "running" } } };
    });
    void get().sendMessage("steer one", { steer: true });
    await vi.waitFor(() => expect(calls).toBe(1));
    void get().sendMessage("steer two", { steer: true });
    await vi.waitFor(() => expect(calls).toBe(2));
    // the turn ends: both steers fold into the note, and its save is due
    act(() =>
      get().ingest(
        id,
        [
          {
            type: "turn-finished",
            reason: "completed",
            durationMs: 1,
            apiDurationMs: null,
            numTurns: 1,
            isError: false,
            result: null,
            sessionId: null,
            errors: [],
          },
        ] as AgentEvent[],
        1,
      ),
    );
    await settle(20);
    const marks = () =>
      parseChatNote(lastSave(saves))
        .messages.filter((m) => m.steer)
        .map((m) => [m.text, m.unsent]);
    expect(marks()).toEqual([
      ["steer one", true],
      ["steer two", true],
    ]);
    // the backend takes the second: its mark goes with the next write
    takeSecond();
    await vi.waitFor(() =>
      expect(marks()).toEqual([
        ["steer one", true],
        ["steer two", undefined],
      ]),
    );
  });

  it("a steer a Stop cancelled is gone from the note too, folded or not", async () => {
    const { client } = fakeHistory();
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    const mock = createMockAgentClient({ goldens: g });
    vi.spyOn(mock, "start").mockResolvedValue({ chatId: "x", sessionId: "s" });
    vi.spyOn(mock, "send").mockResolvedValue(handOff());
    vi.spyOn(mock, "steer").mockResolvedValue(handOff());
    vi.spyOn(mock, "cancel").mockResolvedValue(handOff(true));
    configureAgentRuntimeForTests(mock);
    get().openPane();
    await get().sendMessage("first");
    const id = get().activeChatId!;
    useAgentStore.setState((st) => {
      const c = st.chats[id]!;
      return { chats: { ...st.chats, [id]: { ...c, state: "running" } } };
    });
    let release!: () => void;
    const held = new Promise<void>((r) => (release = r));
    configureRefIoForTests({
      exists: async () => {
        await held;
        return false;
      },
      findByName: async () => [],
    } as never);
    try {
      const steering = get().sendMessage("go left @docs/x.md", { steer: true });
      await vi.waitFor(() => expect(get().notes[id]!.steers ?? []).toHaveLength(1));
      await get().stop();
      release();
      await steering;
      expect(get().notes[id]!.steers ?? []).toHaveLength(0);
      expect(
        get()
          .notes[id]!.messages.map((m) => m.text)
          .join("\n"),
      ).not.toContain("go left");
    } finally {
      configureRefIoForTests(null);
    }
  });

  it("a Stop whose cancel fails on a delivered turn with no output yet keeps it running", async () => {
    await lostMessage(async () => {
      throw new Error("backend gone");
    });
    await get().stop();
    // the send was taken (it resolved): this is a turn waiting for its first output, not "Not sent"
    expect(chat().error?.message).toMatch(/backend gone/);
    expect(chat().turns[0]!.status).toBe("running");
    expect(canStop(chat())).toBe(true);
  });

  it("a turn that got backend events only leaves Stopping", async () => {
    await lostMessage(async () => handOff());
    useAgentStore.setState((s) => {
      const c = s.chats[s.activeChatId!]!;
      const turns = c.turns.slice();
      turns[0] = {
        ...turns[0]!,
        blocks: [{ kind: "text", id: "b", text: "partial", streaming: false } as never],
      };
      return { chats: { ...s.chats, [c.chatId]: { ...c, turns } } };
    });
    await get().stop();
    expect(chat().state).not.toBe("cancelling");
    expect(chat().error).toBeNull();
    expect(chat().turns[0]!.status).toBe("running");
  });

  it("a stop the backend answers true waits for its events", async () => {
    await lostMessage(async () => handOff(true));
    await get().stop();
    expect(chat().state).toBe("cancelling");
  });
});

describe("openSavedChat", () => {
  beforeEach(() => {
    resetStore();
  });

  it("opens the note as a tab with its transcript, replacing an empty untouched tab", async () => {
    const { client } = fakeHistory();
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    configureAgentRuntimeForTests(createMockAgentClient({ goldens: g }));
    get().openPane();
    const empty = get().activeChatId!;
    await get().openSavedChat("saved-1");
    expect(get().activeChatId).toBe("saved-1");
    expect(get().order).toEqual(["saved-1"]);
    expect(get().chats[empty]).toBeUndefined();
    expect(chat().turns).toHaveLength(2);
    expect(get().view).toBe("chat");
    // opening it again only selects it
    await get().openSavedChat("saved-1");
    expect(client.load).toHaveBeenCalledTimes(1);
  });

  it("loads a chat owned by another device read-only with the composer disabled", async () => {
    const { client } = fakeHistory({
      load: vi.fn(async () => ({
        summary: SUMMARY,
        markdown: serializeChatNote(NOTE_DOC()),
        readOnly: true,
      })),
    });
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    configureAgentRuntimeForTests(createMockAgentClient({ goldens: g }));
    get().openPane();
    await get().openSavedChat("saved-1");
    const chat = get().chats["saved-1"]!;
    expect(chat.ownershipRefused).toBe(true);
    expect(chat.state).toBe("ended");
    expect(chat.localNotice).toBe(CHAT_OWNERSHIP_REFUSED_NOTICE);
    expect(isComposerDisabled(chat)).toBe(true);
    // the composer refuses to send anything for this chat
    await get().sendMessage("not allowed");
    expect(get().drafts["saved-1"]?.text ?? "").toBe("");
  });

  it("a read-only chat shows no save error: nothing was saved", async () => {
    const { client } = fakeHistory({
      load: vi.fn(async () => ({
        summary: { ...SUMMARY, owner: "host-1", ownerEpoch: 1 },
        markdown: serializeChatNote(NOTE_DOC()),
        readOnly: true,
      })),
    });
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    configureAgentRuntimeForTests(createMockAgentClient({ goldens: g }));
    const container = document.body.appendChild(document.createElement("div"));
    const root = createRoot(container);
    try {
      act(() => get().openPane());
      await act(async () => root.render(<AgentPane />));
      await act(async () => void (await get().openSavedChat("saved-1")));
      await act(async () => void (await settle(20)));
      expect(client.save).not.toHaveBeenCalled();
      expect(get().chats["saved-1"]!.ownershipRefused).toBe(true);
      expect(container.querySelector("[data-agent-save-error]")).toBeNull();
    } finally {
      act(() => root.unmount());
      container.remove();
    }
  });

  it("an action that reclaims the note for this device gives the open tab its owner", async () => {
    const row = { ...SUMMARY, owner: "dev-old", ownerEpoch: 1 };
    const { client, saves } = fakeHistory({
      list: vi.fn(async () => [row]),
      load: vi.fn(async () => ({
        summary: row,
        markdown: serializeChatNote(NOTE_DOC({ owner: "dev-old", ownerEpoch: 1 })),
        readOnly: false,
      })),
      action: vi.fn(async () => ({ ...row, pinned: true, owner: "dev-new", ownerEpoch: 2 })),
    });
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    configureAgentRuntimeForTests(createMockAgentClient({ goldens: g }));
    const container = document.body.appendChild(document.createElement("div"));
    const root = createRoot(container);
    try {
      act(() => get().openPane());
      await get().openSavedChat("saved-1");
      await act(async () => root.render(<HistoryList client={client} onOpen={() => {}} />));
      await act(async () =>
        container.querySelector<HTMLButtonElement>('button[aria-label="More actions"]')!.click(),
      );
      const pin = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find(
        (b) => b.textContent === "Pin",
      )!;
      await act(async () => pin.click());
      await act(async () => void (await get().sendMessage("next message")));
      await act(async () => void (await settle(40)));
      expect(saves[0]).toMatchObject({ owner: "dev-new", epoch: 2 });
    } finally {
      act(() => root.unmount());
      container.remove();
    }
  });

  it("puts the message back in the composer when its save is refused", async () => {
    let refuse = false;
    const saved: string[] = [];
    const { client } = fakeHistory({
      save: vi.fn(async (a) => {
        if (refuse) throw new Error(CHAT_OWNERSHIP_REFUSED);
        saved.push(a.markdown);
        return { ...SUMMARY, chatId: a.chatId };
      }),
    });
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    const mock = createMockAgentClient({ goldens: g });
    configureAgentRuntimeForTests(mock);
    resetStore();
    get().openPane();
    const id = get().activeChatId!;
    await get().sendMessage("first");
    await mock.idle(id);
    await vi.waitFor(() => expect(saved.at(-1)).toContain("## assistant"));
    refuse = true;
    const sending = get().sendMessage("the second message");
    get().setDraft(id, { text: "typed since" });
    await sending;
    await vi.waitFor(() => expect(get().chats[id]!.ownershipRefused).toBe(true));
    await settle(20);
    expect(saved.some((m) => m.includes("the second message"))).toBe(false);
    expect(JSON.stringify(get().chats[id]!.turns)).toContain("the second message");
    // what was typed meanwhile is not lost, and a message that was saved never comes back
    expect(get().drafts[id]?.text).toBe("the second message\n\ntyped since");
  });

  describe("a message no save wrote when the chat goes to another device", () => {
    // the automatic title writes the note first, which would save the message
    const { settings } = useSettingsStore.getState();
    beforeEach(() =>
      useSettingsStore.setState({ settings: { ...settings, "agent.auto-title-chats": false } }),
    );
    afterEach(() => useSettingsStore.setState({ settings }));

    /** A chat with one saved turn, whose next saves only run when they are flushed. */
    async function savedChat(save: ChatHistoryClient["save"], delayMs = 0) {
      const { client } = fakeHistory({
        save,
        peek: vi.fn(async () => ({
          summary: SUMMARY,
          markdown: serializeChatNote(NOTE_DOC({ owner: "host-1", ownerEpoch: 2 })),
          readOnly: true,
        })),
      });
      configureChatPersistenceForTests({
        history: client,
        delayMs: 60_000,
        reload: async () => false,
      });
      const mock = createMockAgentClient({ goldens: g, delayMs });
      configureAgentRuntimeForTests(mock);
      resetStore();
      get().openPane();
      const id = get().activeChatId!;
      await get().sendMessage("first");
      await mock.idle(id);
      await flushAgentChats();
      return { id, mock };
    }
    const landed: ChatHistoryClient["save"] = async (a) => ({ ...SUMMARY, chatId: a.chatId });
    const draft = (id: string) => get().drafts[id]?.text ?? "";

    it("is not the only one that comes back: each unsaved message does, in order", async () => {
      const { id, mock } = await savedChat(landed);
      await get().sendMessage("the second message");
      await mock.idle(id);
      await get().sendMessage("the third message");
      get().setDraft(id, { text: "typed since" });
      notifyChatMovedToServer(id);
      await settle(20);
      expect(draft(id)).toBe("the second message\n\nthe third message\n\ntyped since");
    });

    it("waits for the save that holds it: refused it comes back, written it does not", async () => {
      for (const refused of [true, false]) {
        let answer: () => void = () => {};
        let hold = false;
        const { id } = await savedChat((a) =>
          hold
            ? new Promise((resolve, reject) => {
                answer = () =>
                  refused
                    ? reject(new Error(CHAT_OWNERSHIP_REFUSED))
                    : resolve({ ...SUMMARY, chatId: a.chatId });
              })
            : landed(a),
        );
        hold = true;
        await get().sendMessage("the second message");
        const saving = flushAgentChats();
        notifyChatMovedToServer(id);
        expect(draft(id)).toBe("");
        answer();
        await saving;
        await settle(20);
        expect(draft(id)).toBe(refused ? "the second message" : "");
      }
    });

    it("a steer the user stopped before it went out is in the composer, not lost", async () => {
      const { id } = await savedChat(landed, 15);
      void get().sendMessage("go on");
      await vi.waitFor(() => expect(get().chats[id]!.state).toBe("running"));
      await flushAgentChats();
      const steering = get().sendMessage("no, wait", { steer: true });
      await get().stop();
      await steering;
      await flushAgentChats();
      notifyChatMovedToServer(id);
      await settle(20);
      expect(draft(id)).toBe("no, wait");
      // its card went with it: the text is in one place
      expect(JSON.stringify(get().chats[id]!.turns)).not.toContain("no, wait");
    });

    /** Text the user wrote ends in the note or in the composer, once: every place it can be in, for
     *  every way its chat stops being writable here or its send is replaced. */
    describe("text the user wrote", () => {
      const TEXT = "KEEP THIS TEXT";
      const MORE = "AND THIS TOO";
      const ROOT = "/vault";
      const { root } = useWorkspaceStore.getState();
      beforeEach(() => useWorkspaceStore.setState({ root: ROOT }));
      afterEach(() => useWorkspaceStore.setState({ root }));
      const IMAGE: ContextRef = { kind: "image", path: ".chats/images/a.png" };
      const event = (e: object) => e as AgentEvent;
      const started = event({
        type: "session-started",
        sessionId: "s-1",
        model: null,
        cwd: "/",
        permissionMode: null,
        tools: [],
        slashCommands: [],
      });
      const working = event({ type: "text-delta", messageId: "m", blockIndex: 0, text: "so" });
      const finished = (reason: string) =>
        event({ type: "turn-finished", reason, durationMs: 1, isError: false, errors: [] });
      const ended = event({
        type: "session-ended",
        reason: "closed",
        exitCode: null,
        signal: null,
      });

      /** A chat with one saved turn, over a backend that answers as Rust does: it emits nothing by
       *  itself, and refuses everything for a session that is closed or being handed off. Saves run
       *  when they are flushed. */
      async function scene() {
        const at = {
          id: "",
          /** The note as the last save that landed left it. */
          note: "",
          /** Why saves are refused now. */
          refused: null as string | null,
          missing: false,
          /** `agent.restore-chats`. */
          restores: true,
          /** A handoff to a server is under way. */
          gate: false,
          session: false,
          /** The CLI does not know the session any more. */
          lost: false,
          failNextSend: false,
          /** Sends, and saves, are answered by `release`. */
          hold: false,
          holdSaves: false,
          holdLoad: undefined as Promise<void> | undefined,
          /** The CLI has already taken every line it was given. */
          keepsLines: false,
          release: () => {},
          emit: (...events: AgentEvent[]) => get().ingest(at.id, events, 0),
          /** A turn runs, and its message is saved. */
          run: async () => {
            await get().sendMessage("go on");
            at.emit(working);
            await flushAgentChats();
          },
          write: (text: string, opts?: { steer?: boolean }) => {
            get().addDraftImages(at.id, [IMAGE]);
            return get().sendMessage(text, opts);
          },
        };
        const gated = () => {
          if (at.gate) throw new Error("a handoff is in progress for this chat");
        };
        const released = () =>
          new Promise<void>((resolve) => {
            const before = at.release;
            at.release = () => (before(), resolve());
          });
        const take = async () => {
          gated();
          if (!at.session) throw new Error("cannot send: Ended");
          if (at.failNextSend) {
            at.failNextSend = false;
            throw new Error("pipe closed");
          }
          if (at.hold) await released();
          return handOff();
        };
        const disk = noteOwners();
        const { client } = fakeHistory({
          save: async (a) => {
            if (at.holdSaves) await released();
            if (at.refused) throw new Error(at.refused);
            if (at.missing) disk.owners.delete(a.chatId);
            const summary = disk.save(a);
            // the claim is in the note
            const doc = parseChatNote(a.markdown);
            const { owner, ownerEpoch } = summary;
            at.note = serializeChatNote({ ...doc, meta: { ...doc.meta, owner, ownerEpoch } });
            return summary;
          },
          peek: async (chatId) => {
            if (at.missing || chatId !== at.id) throw new Error(CHAT_NOT_FOUND);
            return {
              summary: SUMMARY,
              markdown: at.refused
                ? serializeChatNote(NOTE_DOC({ owner: "host-1", ownerEpoch: 2 }))
                : at.note,
              readOnly: at.refused !== null,
            };
          },
          load: async () => {
            await at.holdLoad;
            if (at.missing) throw new Error(CHAT_NOT_FOUND);
            return {
              summary: { ...SUMMARY, chatId: at.id },
              markdown: at.note,
              readOnly: at.refused !== null,
            };
          },
        });
        configureChatPersistenceForTests({
          history: client,
          delayMs: 60_000,
          reload: async () => false,
          chatsIo: {
            load: async () =>
              at.restores
                ? { chats: [{ chatId: at.id, sessionId: null }], activeChatId: at.id }
                : null,
            save: async () => {},
          },
        });
        configureAgentRuntimeForTests({
          ...createMockAgentClient({ goldens: g }),
          start: async (a) => {
            gated();
            if (at.lost && a.resumeSessionId)
              throw new Error("No conversation found with session ID");
            at.session = true;
            return { chatId: a.chatId, sessionId: "s-1" };
          },
          send: take,
          steer: take,
          queue: take,
          unqueue: async () => {
            if (!at.session) throw new Error("cannot remove: Ended");
            return !at.keepsLines;
          },
          cancel: async () => handOff(true),
          close: async () => {
            at.session = false;
            return handOff();
          },
        });
        resetStore();
        useAgentStore.setState({ written: {} });
        get().openPane();
        at.id = get().activeChatId!;
        await get().sendMessage("first");
        at.emit(started, finished("completed"));
        await flushAgentChats();
        return at;
      }
      type Scene = Awaited<ReturnType<typeof scene>>;

      /** The steer whose card says "not delivered". */
      const undelivered = (s: Scene) => {
        const block = get()
          .chats[s.id]!.turns.flatMap((t) => t.blocks)
          .find((b) => b.kind === "steer" && b.undelivered);
        return block?.kind === "steer" ? block.message.messageId : "";
      };
      /** A steer the backend took and then dropped. */
      const dropSteer = async (s: Scene) => {
        await s.run();
        await s.write(TEXT, { steer: true });
        const { id } = get()
          .chats[s.id]!.turns.flatMap((t) => t.blocks)
          .find((b) => b.kind === "steer")!;
        s.emit(event({ type: "steer-undelivered", messageId: id.slice("steer:".length) }));
      };

      /** Where the text is: `ready` brings the chat there, `write` is what the user does. */
      const places: Record<
        string,
        // `taken`: the backend took it before anything happened to the chat
        // `stopped`: the user stopped it, so only its card has it while the transcript stays
        {
          taken?: boolean;
          stopped?: boolean;
          ready?: (s: Scene) => unknown;
          write: (s: Scene) => unknown;
        }
      > = {
        "typed, not sent": {
          write: (s) => {
            get().addDraftImages(s.id, [IMAGE]);
            get().setDraft(s.id, { text: TEXT });
          },
        },
        "sent, not saved": { write: (s) => s.write(TEXT) },
        "sent, the backend not answering yet": {
          write: (s) => {
            s.hold = true;
            void s.write(TEXT);
          },
        },
        "queued in the CLI": { ready: (s) => s.run(), write: (s) => s.write(TEXT) },
        "queued in Writer": {
          ready: (s) => s.run(),
          write: (s) => {
            s.failNextSend = !s.gate;
            return s.write(TEXT);
          },
        },
        "queued, with more text being merged": {
          ready: (s) => s.run(),
          write: async (s) => {
            await s.write(TEXT);
            void get().sendMessage(MORE);
          },
        },
        "queued a moment ago, its turn to be handled not come": {
          ready: (s) => s.run(),
          write: (s) => void s.write(TEXT),
        },
        "taken by the CLI mid-turn, not saved": {
          taken: true,
          ready: async (s) => {
            await s.run();
            await s.write(TEXT);
            const { id } = get().queued[s.id]!;
            s.emit(event({ type: "message-received", messageId: id }));
          },
          write: () => {},
        },
        "steered into the turn": {
          ready: (s) => s.run(),
          write: (s) => s.write(TEXT, { steer: true }),
        },
        "steered, the backend not answering yet": {
          ready: (s) => s.run(),
          write: (s) => {
            s.hold = true;
            void s.write(TEXT, { steer: true });
          },
        },
        "sent again by Retry": {
          write: async (s) => {
            s.failNextSend = !s.gate;
            await s.write(TEXT);
            await get().retry();
          },
        },
        "saved as not sent, then sent again by Retry": {
          ready: async (s) => {
            s.failNextSend = true;
            await s.write(TEXT);
            await flushAgentChats();
          },
          write: () => get().retry(),
        },
        "steered, dropped, then sent again by its Retry": {
          ready: dropSteer,
          write: (s) => get().retry(undelivered(s)),
        },
        "steered, dropped and saved so, then sent again by its Retry": {
          ready: async (s) => {
            await dropSteer(s);
            s.emit(finished("completed"));
            await flushAgentChats();
          },
          write: (s) => get().retry(undelivered(s)),
        },
        "steered, stopped before it went out, then sent again by its Retry": {
          ready: async (s) => {
            await s.run();
            const sent = s.write(TEXT, { steer: true });
            await get().stop();
            await sent;
            s.emit(finished("interrupted"));
          },
          write: (s) => get().retry(undelivered(s)),
        },
        "steered, stopped before it went out": {
          stopped: true,
          ready: async (s) => {
            await s.run();
            const sent = s.write(TEXT, { steer: true });
            await get().stop();
            await sent;
            s.emit(finished("interrupted"));
          },
          write: () => {},
        },
        "sent again to a new session": {
          ready: (s) => {
            s.emit(ended);
            s.session = false;
            s.lost = true;
          },
          write: (s) => s.write(TEXT),
        },
        "sent again to a new session, and saved": {
          ready: async (s) => {
            s.emit(ended);
            s.session = false;
            s.lost = true;
            await s.write(TEXT);
            await flushAgentChats();
          },
          write: () => {},
        },
      };

      /** Move to server, with a server that answers `answer`. */
      const moveTo = async (s: Scene, answer: () => { markdown: string; epoch: number }) => {
        const remove = agentRemoteChatContributions.add("test.move", {
          id: "test.move",
          owner: "test",
          remoteChat: () => null,
          moveTarget: () =>
            ({
              ownerDeviceId: "host-1",
              state: "remote-offline",
              moveToServer: async () => answer(),
            }) as never,
        });
        await moveRemoteChatToServer(s.id).finally(remove);
      };

      /** A Matrix take that began before the text was written: it stops the turn first; what waited
       *  behind it goes out and is refused. */
      const takeCommits = async (s: Scene, saves: () => unknown) => {
        if (get().chats[s.id]!.state !== "idle") s.emit(finished("interrupted"));
        await settle(5);
        await saves();
        s.refused = CHAT_OWNERSHIP_REFUSED;
        s.gate = false;
        notifyChatMovedToServer(s.id);
      };

      /** What happens to the chat: `before` the text is written, and after. */
      const happenings: Record<
        string,
        // `stays`: the pane goes on with the transcript it has
        { stays?: boolean; before?: (s: Scene) => void; run: (s: Scene) => unknown }
      > = {
        "a Matrix take": {
          run: (s) => {
            s.refused = CHAT_OWNERSHIP_REFUSED;
            notifyChatMovedToServer(s.id);
          },
        },
        "a Matrix take under way when it is written": {
          before: (s) => void (s.gate = true),
          // the summary takes seconds, so a save lands before the host has the chat
          run: (s) => takeCommits(s, flushAgentChats),
        },
        "a Matrix take under way when it is written, that commits before the next save": {
          before: (s) => void (s.gate = true),
          run: (s) => takeCommits(s, () => {}),
        },
        "a save refused after another desktop took it": {
          run: async (s) => {
            s.refused = CHAT_OWNERSHIP_REFUSED;
            await flushAgentChats();
            notifyChatSaveErrorForTests(s.id, new Error(CHAT_OWNERSHIP_REFUSED));
          },
        },
        "another owner on disk": {
          run: async (s) => {
            s.refused = CHAT_OWNERSHIP_REFUSED;
            await refreshOwnership(s.id);
            // a running chat does not read its note: its next save says it
            await settle(5);
            await flushAgentChats();
          },
        },
        "Move to server": {
          run: (s) =>
            moveTo(s, () => {
              s.refused = CHAT_OWNERSHIP_REFUSED;
              return { markdown: s.note, epoch: 2 };
            }),
        },
        "Move to server while saves fail": {
          run: async (s) => {
            s.refused = "disk full";
            await happenings["Move to server"]!.run(s);
          },
        },
        "a move the server declined": {
          run: (s) =>
            moveTo(s, () => {
              notifyChatReturned(s.id, "The chat stays here.");
              throw new Error("The chat stays here.");
            }),
        },
        "a move the server declined while saves fail": {
          run: async (s) => {
            s.refused = "disk full";
            await happenings["a move the server declined"]!.run(s);
          },
        },
        "a missing note, saved as a new one": {
          stays: true,
          run: async (s) => {
            s.missing = true;
            notifyChatSaveErrorForTests(s.id, new Error(CHAT_NOT_FOUND));
            s.release();
            await settle(5);
            get().saveMissingChatAsNewNote(s.id);
            await settle(5);
            await flushAgentChats();
          },
        },
        "its session closed": {
          stays: true,
          run: async (s) => {
            s.session = false;
            s.emit(ended);
            s.release();
            await settle(5);
            await flushAgentChats();
          },
        },
        "its tab closed, the save refused, and opened again": {
          run: async (s) => {
            s.refused = CHAT_OWNERSHIP_REFUSED;
            get().closeChat(s.id);
            await settle(5);
            await get().openSavedChat(s.id);
          },
        },
        "its tab closed and opened again": {
          run: async (s) => {
            get().closeChat(s.id);
            await settle(5);
            await get().openSavedChat(s.id);
          },
        },
        "the agent turned off and on again": {
          run: async (s) => {
            resetAgentStoreForTests();
            s.session = false;
            expect(get().order).toEqual([]);
            await get().restoreChats(ROOT);
          },
        },
        "the agent turned off and on again, and opened from History": {
          run: async (s) => {
            resetAgentStoreForTests();
            s.session = false;
            await get().openSavedChat(s.id);
          },
        },
        "the agent turned off and on again while saves fail": {
          run: async (s) => {
            s.refused = "disk full";
            await happenings["the agent turned off and on again"]!.run(s);
          },
        },
      };

      const times = (text: string, part: string) => text.split(part).length - 1;

      for (const [place, { taken, stopped, ready, write }] of Object.entries(places))
        for (const [happening, { stays, before, run }] of Object.entries(happenings))
          it(`${place}; ${happening}`, async () => {
            const s = await scene();
            await ready?.(s);
            before?.(s);
            await write(s);
            await run(s);
            s.release();
            await settle(5);
            const { messages } = parseChatNote(s.note);
            const note = messages.map((m) => m.text);
            const draft = get().drafts[s.id];
            // refused by the handoff: not left as "not sent" in the note the server owns now
            if (before) expect(messages.filter((m) => m.unsent)).toEqual([]);
            // nor on a card with its own Retry, for the handoff may still fail
            if (before && !taken && draft?.text.includes(TEXT))
              expect(JSON.stringify(get().chats[s.id]!.turns)).not.toContain(TEXT);
            if (stopped)
              expect({
                note: times(note.join("\n"), TEXT),
                composer: times(draft?.text ?? "", TEXT),
                card: times(JSON.stringify(get().chats[s.id]!.turns), TEXT),
              }).toEqual({ note: 0, composer: stays ? 0 : 1, card: stays ? 1 : 0 });
            for (const part of stopped ? [] : place.includes("more text") ? [TEXT, MORE] : [TEXT])
              expect({
                part,
                note: times(note.join("\n"), part),
                composer: times(draft?.text ?? "", part),
              }).toSatisfy(
                (r: { note: number; composer: number }) => r.note + r.composer === 1,
                "in the note or in the composer, once",
              );
            // what it carried comes back with it
            if (draft?.text.includes(TEXT)) expect(draft.mentions).toEqual([IMAGE]);
            // nothing is left that cannot be sent or removed
            expect(get().queued[s.id]).toBeUndefined();
            expect(Object.values(get().written).filter((l) => l.chatId === s.id)).toEqual([]);
          });

      it("a draft of a chat that was never sent is there when the agent is on again, in its vault only", async () => {
        const s = await scene();
        get().newChat();
        const empty = get().activeChatId!;
        const child = get().newChat("Projects/Demo", "opencode");
        useAgentStore.setState((st) => ({
          notes: {
            ...st.notes,
            [child]: { ...st.notes[child]!, meta: { ...st.notes[child]!.meta, parentId: s.id } },
          },
        }));
        get().addDraftImages(child, [IMAGE]);
        get().setDraft(child, { text: TEXT, activeNote: false });
        resetAgentStoreForTests();
        useWorkspaceStore.setState({ root: "/other" });
        await get().restoreChats("/other");
        expect(get().chats[child]).toBeUndefined();
        resetAgentStoreForTests();
        useWorkspaceStore.setState({ root: ROOT });
        await get().restoreChats(ROOT);
        expect(get().order).toEqual([s.id, child]);
        expect(get().chats[empty]).toBeUndefined();
        expect(get().chats[child]).toMatchObject({
          projectPath: "Projects/Demo",
          backendId: "opencode",
        });
        expect(get().notes[child]!.meta.parentId).toBe(s.id);
        expect(get().drafts[child]).toMatchObject({
          text: TEXT,
          mentions: [IMAGE],
          activeNote: false,
        });
      });

      it("a chat whose note is gone keeps its transcript and its draft when the agent is turned off and on", async () => {
        const s = await scene();
        s.missing = true;
        notifyChatSaveErrorForTests(s.id, new Error(CHAT_NOT_FOUND));
        get().setDraft(s.id, { text: TEXT });
        resetAgentStoreForTests();
        await get().restoreChats(ROOT);
        expect(get().drafts[s.id]!.text).toBe(TEXT);
        expect(get().chats[s.id]!.turns[0]!.user?.text).toBe("first");
        expect(get().chats[s.id]!.noteMissing).toBe(true);
      });

      const firstText = (id: string) => get().chats[id]!.turns[0]!.user?.text;

      it("a chat whose note went unnoticed keeps its transcript and its text", async () => {
        for (const gone of ["before the agent is off", "while it is off"])
          for (const running of [false, true]) {
            const s = await scene();
            if (running) await s.run();
            get().setDraft(s.id, { text: TEXT });
            s.missing = gone === "before the agent is off";
            resetAgentStoreForTests();
            s.missing = true;
            await get().restoreChats(ROOT);
            expect(get().order).toEqual([s.id]);
            expect(get().drafts[s.id]!.text).toBe(TEXT);
            expect(firstText(s.id)).toBe("first");
            expect(get().chats[s.id]).toMatchObject({ noteMissing: true, state: "ended" });
            // nothing runs any more
            expect(get().chats[s.id]!.turns.filter((t) => t.status === "running")).toEqual([]);
          }
      });

      it("a new chat whose first save failed comes back with its text", async () => {
        const s = await scene();
        const fresh = get().newChat();
        s.refused = "disk full";
        await get().sendMessage(MORE);
        await flushAgentChats();
        get().setDraft(fresh, { text: TEXT });
        resetAgentStoreForTests();
        s.refused = null;
        await get().restoreChats(ROOT);
        expect(get().order).toEqual([s.id, fresh]);
        expect(get().drafts[fresh]!.text).toBe(TEXT);
        expect(firstText(fresh)).toBe(MORE);
      });

      it("a missing note that is back is read again, in one tab", async () => {
        const s = await scene();
        notifyChatSaveErrorForTests(s.id, new Error(CHAT_NOT_FOUND));
        get().setDraft(s.id, { text: TEXT });
        resetAgentStoreForTests();
        s.note = s.note.replaceAll("first", "from the disk");
        await get().restoreChats(ROOT);
        expect(get().order).toEqual([s.id]);
        expect(get().drafts[s.id]!.text).toBe(TEXT);
        expect(firstText(s.id)).toBe("from the disk");
        expect(get().chats[s.id]!.noteMissing).toBeFalsy();
      });

      it("a chat that is not in the restored list waits in History when its note is there", async () => {
        const s = await scene();
        s.restores = false;
        get().setDraft(s.id, { text: TEXT });
        resetAgentStoreForTests();
        await get().restoreChats(ROOT);
        expect(get().chats[s.id]).toBeUndefined();
        await get().openSavedChat(s.id);
        expect(get().drafts[s.id]!.text).toBe(TEXT);
        // and in a tab when it is not
        s.missing = true;
        resetAgentStoreForTests();
        await get().restoreChats(ROOT);
        expect(get().order).toEqual([s.id]);
        expect(get().drafts[s.id]!.text).toBe(TEXT);
      });

      it("a change that waits behind a save is written when the agent is turned off", async () => {
        for (const elsewhere of [false, true]) {
          const s = await scene();
          await s.run();
          s.holdSaves = true;
          await s.write(MORE, { steer: true });
          const first = flushAgentChats();
          await settle();
          // the answer ends while that save is held
          s.emit(event({ type: "text", messageId: "m", blockIndex: 0, text: "THE ANSWER" }));
          s.emit(finished("completed"));
          resetAgentStoreForTests();
          if (elsewhere) useWorkspaceStore.setState({ root: "/other" });
          s.holdSaves = false;
          s.release();
          await first;
          await settle(5);
          // never written into another vault
          expect(s.note.includes("THE ANSWER")).toBe(!elsewhere);
          useWorkspaceStore.setState({ root: ROOT });
          if (elsewhere) continue;
          await get().restoreChats(ROOT);
          expect(JSON.stringify(get().chats[s.id]!.turns)).toContain("THE ANSWER");
        }
      });

      it("a change that waits behind a chat's first save is written when the agent is turned off", async () => {
        const s = await scene();
        s.id = get().newChat();
        await get().sendMessage("a question");
        s.holdSaves = true;
        const first = flushAgentChats();
        await settle();
        s.emit(event({ type: "text", messageId: "m", blockIndex: 0, text: "THE ANSWER" }));
        s.emit(finished("completed"));
        resetAgentStoreForTests();
        s.holdSaves = false;
        s.release();
        await first;
        await get().restoreChats(ROOT);
        expect(JSON.stringify(get().chats[s.id]!.turns)).toContain("THE ANSWER");
      });

      it("a chat that comes back waits for the save that turning the agent off began", async () => {
        for (const how of ["restored", "opened"]) {
          const s = await scene();
          s.holdSaves = true;
          await s.write(TEXT);
          resetAgentStoreForTests();
          const back = how === "restored" ? get().restoreChats(ROOT) : get().openSavedChat(s.id);
          await settle(5);
          s.holdSaves = false;
          s.release();
          await back;
          expect(times(JSON.stringify(get().chats[s.id]!.turns), TEXT)).toBe(1);
          expect(get().drafts[s.id]).toBeUndefined();
        }
      });

      it("a send under way when the agent is turned off never goes out", async () => {
        const s = await scene();
        const find = heldRefs();
        try {
          const sent = s.write(`${TEXT} @docs/x.md`);
          await settle(5);
          resetAgentStoreForTests();
          await get().restoreChats(ROOT);
          await find("x.md");
          await sent;
          const { messages } = parseChatNote(s.note);
          expect(messages.filter((m) => m.unsent).map((m) => m.text)).toEqual([
            `${TEXT} @docs/x.md`,
          ]);
          await flushAgentChats();
          expect(parseChatNote(s.note).messages.at(-1)!.unsent).toBe(true);
          expect(get().drafts[s.id]).toBeUndefined();
        } finally {
          configureRefIoForTests(null);
        }
      });

      it("a stopped steer comes back whatever a save did with it before the Stop", async () => {
        for (const save of ["none", "landed", "under way"]) {
          const s = await scene();
          await s.run();
          let resolveRefs = () => {};
          const held = new Promise<void>((r) => (resolveRefs = r));
          configureRefIoForTests({
            exists: async () => (await held, false),
            findByName: async () => [],
          } as never);
          try {
            const sent = s.write(`${TEXT} @docs/x.md`, { steer: true });
            s.holdSaves = save === "under way";
            const saving = save === "none" ? undefined : flushAgentChats();
            if (save === "landed") {
              await saving;
              expect(times(s.note, TEXT)).toBe(1);
            } else await settle(5);
            await get().stop();
            resolveRefs();
            await sent;
            s.holdSaves = false;
            s.release();
            await saving;
            s.emit(finished("interrupted"));
            await flushAgentChats();
            expect(times(s.note, TEXT)).toBe(0);
            get().closeChat(s.id);
            await settle(5);
            await get().openSavedChat(s.id);
            expect(times(get().drafts[s.id]?.text ?? "", TEXT)).toBe(1);
          } finally {
            configureRefIoForTests(null);
          }
        }
      });

      it("a stopped steer does not keep the pane from what another program wrote in the note", async () => {
        const s = await scene();
        await places["steered, stopped before it went out"]!.ready!(s);
        await flushAgentChats();
        s.note = s.note.replace("go on", "go on, renamed");
        expect(await syncChatFromNote(s.id)).toBe(true);
        get().closeChat(s.id);
        await settle(5);
        await get().openSavedChat(s.id);
        expect(times(s.note, "go on, renamed")).toBe(1);
        expect(get().drafts[s.id]!.text).toBe(TEXT);
      });

      it("a stopped steer the note on disk still has is not in the composer too", async () => {
        const s = await scene();
        await s.run();
        let resolveRefs = () => {};
        const held = new Promise<void>((r) => (resolveRefs = r));
        configureRefIoForTests({
          exists: async () => (await held, false),
          findByName: async () => [],
        } as never);
        try {
          const sent = s.write(`${TEXT} @docs/x.md`, { steer: true });
          await flushAgentChats();
          // the save that takes it out of the note again fails
          s.refused = "disk full";
          await get().stop();
          resolveRefs();
          await sent;
          s.emit(finished("interrupted"));
          await flushAgentChats();
          s.refused = null;
          expect(await syncChatFromNote(s.id)).toBe(true);
          await happenings["a Matrix take"]!.run(s);
          expect(times(s.note, TEXT)).toBe(1);
          expect(times(get().drafts[s.id]?.text ?? "", TEXT)).toBe(0);
        } finally {
          configureRefIoForTests(null);
        }
      });

      /** Steers whose references are being looked up until `find` is called with their path. */
      const heldRefs = () => {
        const waits = new Map<string, () => void>();
        const found = new Set<string>();
        configureRefIoForTests({
          exists: async (path: string) => {
            const name = path.split("/").pop()!;
            if (!found.has(name)) await new Promise<void>((r) => waits.set(name, r));
            return false;
          },
          findByName: async () => [],
        } as never);
        return async (name: string) => {
          found.add(name);
          waits.get(name)?.();
          await settle(5);
        };
      };
      const reopen = async (s: Scene) => {
        get().closeChat(s.id);
        await settle(5);
        await get().openSavedChat(s.id);
        await settle(5);
      };
      const saveMissing = async (s: Scene) => {
        s.missing = true;
        notifyChatSaveErrorForTests(s.id, new Error(CHAT_NOT_FOUND));
        await settle(5);
        get().saveMissingChatAsNewNote(s.id);
        await settle(5);
      };
      const HELD = `${TEXT} @docs/x.md`;

      /** What happens while a steer is prepared, and who has its text then. `find` ends the
       *  preparation. */
      const whilePrepared: Record<
        string,
        { has: "note" | "composer"; run: (s: Scene, find: () => Promise<void>) => Promise<void> }
      > = {
        "its tab closed and opened again": {
          has: "note",
          run: async (s, find) => {
            await reopen(s);
            await find();
          },
        },
        "its tab closed, and still being opened when it is ready": {
          has: "note",
          run: async (s, find) => {
            let loaded = () => {};
            s.holdLoad = new Promise<void>((r) => (loaded = r));
            get().closeChat(s.id);
            await settle(5);
            const opening = get().openSavedChat(s.id);
            await find();
            loaded();
            await opening;
          },
        },
        "a missing note saved as a new one": {
          has: "note",
          run: async (s, find) => {
            await saveMissing(s);
            await find();
          },
        },
        "a Stop, then its tab closed and opened again": {
          has: "note",
          run: async (s, find) => {
            await get().stop();
            await reopen(s);
            await find();
          },
        },
        "a Stop, then a missing note saved as a new one": {
          has: "note",
          run: async (s, find) => {
            await get().stop();
            await saveMissing(s);
            await find();
          },
        },
        "a Stop, then a late turn that answers it": {
          has: "composer",
          run: async (s, find) => {
            await get().stop();
            s.emit(finished("interrupted"));
            s.emit(working, finished("completed"));
            await find();
          },
        },
        "a Stop, then a declined move": {
          has: "note",
          run: async (s, find) => {
            await get().stop();
            await happenings["a move the server declined"]!.run(s);
            await find();
          },
        },
        "a Stop, then a Matrix take": {
          has: "note",
          run: async (s, find) => {
            await get().stop();
            await happenings["a Matrix take"]!.run(s);
            await find();
          },
        },
      };
      for (const [what, { has, run }] of Object.entries(whilePrepared))
        it(`a steer being prepared; ${what}`, async () => {
          const s = await scene();
          await s.run();
          const find = heldRefs();
          try {
            const sent = s.write(HELD, { steer: true });
            await flushAgentChats();
            await run(s, () => find("x.md"));
            await sent;
            await flushAgentChats();
            const where = () => ({
              unsent: parseChatNote(s.note).messages.filter((m) => m.unsent && m.text === HELD)
                .length,
              note: times(s.note, TEXT),
              composer: times(get().drafts[s.id]?.text ?? "", TEXT),
            });
            const inNote = { unsent: 1, note: 1, composer: 0 };
            if (has === "note") expect(where()).toEqual(inNote);
            // and whoever opens it later finds it there
            await reopen(s);
            expect(where()).toEqual(has === "note" ? inNote : { unsent: 0, note: 0, composer: 1 });
          } finally {
            configureRefIoForTests(null);
          }
        });

      it("two stopped steers come back in the order they were typed", async () => {
        const s = await scene();
        await s.run();
        const find = heldRefs();
        try {
          const one = get().sendMessage("one @docs/a.md", { steer: true });
          const two = get().sendMessage("two @docs/b.md", { steer: true });
          // a save has both, so neither has an entry of its own when it is stopped
          await flushAgentChats();
          await get().stop();
          await find("b.md");
          await two;
          await find("a.md");
          await one;
          s.emit(finished("interrupted"));
          await flushAgentChats();
          await reopen(s);
          expect(get().drafts[s.id]!.text).toBe("one @docs/a.md\n\ntwo @docs/b.md");
        } finally {
          configureRefIoForTests(null);
        }
      });

      it("a message is in the note by its own id, however it got there", () => {
        const sent = { messageId: "S", text: TEXT, context: [], ts: 1 };
        const empty = newNoteState("c-1", null, 1);
        const steered = recordSteer(recordSend(empty, { ...sent, messageId: "F" }), sent);
        const end = [working, finished("completed")];
        const answered = recordEvents(recordSend(empty, sent), end, 2).note;
        const cases: [string, NoteState, boolean][] = [
          ["sent", recordSend(empty, sent), true],
          ["sent and taken", markDelivered(recordSend(empty, sent), "S"), true],
          ["steered", steered, true],
          ["steered and dropped", markUndelivered(markDelivered(steered, "S"), "S"), true],
          ["steered, its turn over", recordEvents(steered, end, 2).note, true],
          ["answered", answered, true],
          ["taken out, its answer still there", unrecordSend(answered, "S"), false],
        ];
        for (const [how, note, held] of cases) {
          const chat = { chatId: "c-1", title: "T", projectPath: null } as never;
          const { markdown } = buildNote(chat, note, 3);
          expect([how, writtenIn(markdown, [{ messageId: "S" }, { messageId: null }])]).toEqual([
            how,
            held ? [{ messageId: "S" }] : [],
          ]);
        }
      });

      it("a message taken into a turn whose session was lost is in the composer", async () => {
        for (const saved of [false, true]) {
          const s = await scene();
          s.emit(ended);
          await get().sendMessage("go on");
          useAgentStore.setState((st) => ({
            chats: { [s.id]: { ...st.chats[s.id]!, state: "running" } },
          }));
          await s.write(TEXT);
          s.emit(event({ type: "message-received", messageId: get().queued[s.id]!.id! }));
          if (saved) await flushAgentChats();
          s.emit(
            event({
              type: "error",
              kind: "api",
              message: "No conversation found with session ID: s-1",
              retryable: false,
            }),
            finished("error"),
          );
          await settle(5);
          await flushAgentChats();
          expect(get().drafts[s.id]).toMatchObject({ text: TEXT, mentions: [IMAGE] });
          expect(times(s.note, TEXT)).toBe(0);
          expect(times(s.note, "go on")).toBe(1);
        }
      });

      it("a stopped steer is in the composer when a Matrix take is followed, its tab loading or not", async () => {
        for (const loading of [false, true]) {
          const s = await scene();
          await places["steered, stopped before it went out"]!.ready!(s);
          await flushAgentChats();
          let loaded = () => {};
          let opening: Promise<unknown> | undefined;
          if (loading) {
            get().closeChat(s.id);
            await settle(5);
            s.holdLoad = new Promise<void>((r) => (loaded = r));
            opening = get().openSavedChat(s.id);
            await settle(5);
          }
          const remove = agentRemoteChatContributions.add("test.follow", {
            id: "test.follow",
            owner: "test",
            remoteChat: () =>
              ({
                ownerDeviceId: "host-1",
                state: "remote-online",
                read: async () => ({
                  markdown: serializeChatNote(NOTE_DOC({ owner: "host-1", ownerEpoch: 2 })),
                }),
                follow: async (_: unknown, h: { onSnapshot: (s: object) => void }) => {
                  h.onSnapshot({
                    chatId: s.id,
                    stream: "1",
                    afterSeq: 0,
                    state: "idle",
                    events: [],
                  });
                  return () => {};
                },
              }) as never,
          });
          try {
            await happenings["a Matrix take"]!.run(s);
            await vi.waitFor(() => expect(get().chats[s.id]!.remoteFollowing).toBe(true));
            expect(get().drafts[s.id]).toMatchObject({ text: TEXT, mentions: [IMAGE] });
            loaded();
            await opening;
            expect(times(get().drafts[s.id]!.text, TEXT)).toBe(1);
          } finally {
            remove();
            get().closeChat(s.id);
          }
        }
      });

      it("a tab still loading when its move ends has what the closed one left", async () => {
        const s = await scene();
        get().setDraft(s.id, { text: TEXT });
        get().closeChat(s.id);
        await settle(5);
        let loaded = () => {};
        s.holdLoad = new Promise<void>((r) => (loaded = r));
        const opening = get().openSavedChat(s.id);
        await settle(5);
        expect(get().chats[s.id]!.opening).toBe(true);
        await happenings["Move to server"]!.run(s);
        expect(get().chats[s.id]!.opening).toBeUndefined();
        loaded();
        await opening;
        expect(get().drafts[s.id]?.text).toBe(TEXT);
      });

      it("a send that Retry replaced while a save holds it comes back only if that save fails", async () => {
        for (const fails of [true, false]) {
          const s = await scene();
          s.failNextSend = true;
          await s.write(TEXT);
          s.holdSaves = true;
          const saving = flushAgentChats();
          await get().retry();
          s.refused = fails ? CHAT_OWNERSHIP_REFUSED : null;
          notifyChatMovedToServer(s.id);
          s.release();
          await saving;
          await settle(5);
          expect(times(s.note, TEXT)).toBe(fails ? 0 : 1);
          expect(get().drafts[s.id]?.text ?? "").toBe(fails ? TEXT : "");
        }
      });

      it("a line the CLI lost after a later one became the chip is back in the composer", async () => {
        const s = await scene();
        await s.run();
        s.keepsLines = true;
        await s.write(TEXT);
        const { id } = get().queued[s.id]!;
        await get().sendMessage(MORE);
        s.emit(event({ type: "steer-undelivered", messageId: id }));
        expect(get().queued[s.id]!.text).toBe(MORE);
        expect(get().drafts[s.id]).toMatchObject({ text: TEXT, mentions: [IMAGE] });
      });

      it("Send now sends what was added to the chip while the CLI was asked", async () => {
        const s = await scene();
        await s.run();
        await s.write(TEXT);
        const sending = get().sendNow("");
        const adding = get().sendMessage(MORE);
        await Promise.all([sending, adding]);
        await settle(5);
        await flushAgentChats();
        expect(get().queued[s.id]).toBeUndefined();
        expect(parseChatNote(s.note).messages.map((m) => m.text)).toContain(`${TEXT}\n\n${MORE}`);
      });

      it("sending an undelivered steer again leaves the composer as it is, text or only an image", async () => {
        const OTHER: ContextRef = { kind: "image", path: ".chats/images/b.png" };
        for (const typed of ["", MORE, TEXT]) {
          const s = await scene();
          await dropSteer(s);
          get().addDraftImages(s.id, [OTHER]);
          get().setDraft(s.id, { text: typed });
          await get().retry(undelivered(s));
          expect(get().drafts[s.id]).toMatchObject({ text: typed, mentions: [OTHER] });
          const cards = get()
            .chats[s.id]!.turns.flatMap((t) => t.blocks)
            .flatMap((b) => (b.kind === "steer" ? [b] : []));
          expect(cards).toHaveLength(1);
          expect(cards[0]).toMatchObject({ message: { text: TEXT, context: [IMAGE] } });
          expect(cards[0]).not.toHaveProperty("undelivered");
        }
      });

      it("Retry waits for a Move to server under way", async () => {
        for (const steer of [false, true]) {
          const s = await scene();
          if (steer) await dropSteer(s);
          else {
            s.failNextSend = true;
            await s.write(TEXT);
          }
          const id = steer ? undelivered(s) : undefined;
          useAgentStore.setState((st) => ({
            chats: { [s.id]: { ...st.chats[s.id]!, remotePending: "moving-to-server" } },
          }));
          const before = get().chats[s.id]!;
          await get().retry(id);
          expect(get().chats[s.id]).toBe(before);
        }
      });

      it("a message refused by a Matrix take says why it is in the composer", async () => {
        const s = await scene();
        s.gate = true;
        await s.write(TEXT);
        expect(get().drafts[s.id]!.text).toBe(TEXT);
        expect(get().chats[s.id]!.localNotice).toBe("This chat is moving to the server.");
      });

      it("the text a closed tab left goes with its chat, and to no chat of another vault", async () => {
        const root = (path: string | null) => useWorkspaceStore.setState({ root: path } as never);
        const was = useWorkspaceStore.getState().root;
        try {
          for (const what of ["delete", "other vault", "same vault"]) {
            root("/vault-a");
            const s = await scene();
            get().setDraft(s.id, { text: TEXT });
            get().closeChat(s.id);
            await settle(5);
            if (what === "delete") get().discardDeletedChat(s.id);
            if (what === "other vault") {
              root("/vault-b");
              await get().openSavedChat(s.id);
              expect(get().drafts[s.id]?.text ?? "").toBe("");
              get().closeChat(s.id);
              root("/vault-a");
            }
            await get().openSavedChat(s.id);
            expect(get().drafts[s.id]?.text ?? "").toBe(what === "delete" ? "" : TEXT);
          }
        } finally {
          root(was);
        }
      });

      it("a note changed on disk does not drop a message whose save failed", async () => {
        const s = await scene();
        s.refused = "disk full";
        await s.write(TEXT);
        s.emit(finished("completed"));
        await flushAgentChats();
        s.refused = null;
        await refreshOwnership(s.id);
        await get().sendMessage("next");
        await flushAgentChats();
        expect(times(s.note, TEXT)).toBe(1);
      });

      it("Retry does nothing in a chat another device has", async () => {
        const s = await scene();
        s.failNextSend = true;
        await s.write(TEXT);
        await flushAgentChats();
        s.refused = CHAT_OWNERSHIP_REFUSED;
        notifyChatSaveErrorForTests(s.id, new Error(CHAT_OWNERSHIP_REFUSED));
        const before = get().chats[s.id]!.turns;
        await get().retry();
        expect(get().chats[s.id]).toMatchObject({ state: "ended", turns: before });
      });
    });
  });

  it("a message sent as the chat leaves for a server is back in the composer, not in the note", async () => {
    const { client, saves } = fakeHistory();
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    const mock = createMockAgentClient({ goldens: g });
    configureAgentRuntimeForTests(mock);
    resetStore();
    get().openPane();
    const id = get().activeChatId!;
    await get().sendMessage("first");
    await mock.idle(id);
    vi.spyOn(mock, "send").mockImplementation(async () => {
      useAgentStore.setState((s) => ({
        chats: { [id]: { ...s.chats[id]!, remotePending: "moving-to-server" } },
      }));
      throw new Error("a handoff is in progress for this chat");
    });
    await get().sendMessage("one more thing");
    await settle(20);
    expect(get().drafts[id]?.text).toBe("one more thing");
    expect(JSON.stringify(get().chats[id]!.turns)).not.toContain("one more thing");
    expect(get().chats[id]!.state).toBe("idle");
    expect(saves.at(-1)!.markdown).not.toContain("one more thing");
  });

  it("after Save as new note the next message starts the agent again, with the conversation it had", async () => {
    const { client } = fakeHistory({
      peek: vi.fn(async () => Promise.reject(new Error(CHAT_NOT_FOUND))),
    });
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    const mock = createMockAgentClient({ goldens: g });
    let closed = false;
    const calls: string[] = [];
    const realStart = mock.start.bind(mock);
    const realSend = mock.send.bind(mock);
    vi.spyOn(mock, "start").mockImplementation(async (a) => {
      calls.push(`start resume=${String(a.resumeSessionId)}`);
      closed = false;
      return realStart(a);
    });
    vi.spyOn(mock, "send").mockImplementation(async (m) => {
      calls.push("send");
      if (closed) throw new Error("cannot send: Ended");
      return realSend(m);
    });
    vi.spyOn(mock, "close").mockImplementation(async () => {
      closed = true;
      return handOff();
    });
    configureAgentRuntimeForTests(mock);
    resetStore();
    get().openPane();
    const id = get().activeChatId!;
    await get().sendMessage("first");
    await mock.idle(id);
    const session = get().chats[id]!.session?.sessionId;
    notifyChatSaveErrorForTests(id, new Error(CHAT_NOT_FOUND));
    await vi.waitFor(() => expect(closed).toBe(true));
    get().saveMissingChatAsNewNote(id);
    await settle(20);
    calls.length = 0;
    await get().sendMessage("after");
    await settle(20);
    expect(calls[0]).toBe(`start resume=${session}`);
  });

  it("Save as new note goes on in the note that is back, under the owner it names", async () => {
    let readOnly = false;
    const { client, saves } = fakeHistory({
      peek: vi.fn(async () => ({
        summary: SUMMARY,
        markdown: serializeChatNote(NOTE_DOC({ owner: "dev-a", ownerEpoch: 3 })),
        readOnly,
      })),
    });
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    configureAgentRuntimeForTests(createMockAgentClient({ goldens: g }));
    get().openPane();
    await get().openSavedChat("saved-1");
    notifyChatSaveErrorForTests("saved-1", new Error(CHAT_NOT_FOUND));
    get().saveMissingChatAsNewNote("saved-1");
    await settle(30);
    expect(saves.at(-1)).toMatchObject({ owner: "dev-a", epoch: 3 });
    // another device has it by now: read-only, nothing is written over it
    const before = saves.length;
    readOnly = true;
    notifyChatSaveErrorForTests("saved-1", new Error(CHAT_NOT_FOUND));
    get().saveMissingChatAsNewNote("saved-1");
    await settle(30);
    expect(get().chats["saved-1"]!.ownershipRefused).toBe(true);
    expect(saves).toHaveLength(before);
  });

  it("a tab opened while its chat moves to a server says so", async () => {
    const { client } = fakeHistory();
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    configureAgentRuntimeForTests(createMockAgentClient({ goldens: g }));
    useAgentStore.setState({ movingToServer: { "saved-1": true } });
    try {
      get().openPane();
      await get().openSavedChat("saved-1");
      expect(isComposerDisabled(get().chats["saved-1"]!)).toBe(true);
    } finally {
      useAgentStore.setState({ movingToServer: {} });
    }
  });

  it("reports a vanished note as the missing-note state and saves the transcript as a new note", async () => {
    const { client, saves } = fakeHistory();
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    configureAgentRuntimeForTests(createMockAgentClient({ goldens: g }));
    get().openPane();
    await get().openSavedChat("saved-1");
    notifyChatSaveErrorForTests("saved-1", new Error(`Not found: ${CHAT_NOT_FOUND}`));
    const missing = get().chats["saved-1"]!;
    expect(missing.noteMissing).toBe(true);
    expect(missing.ownershipRefused).toBeFalsy();
    expect(missing.saveError).toContain(CHAT_NOT_FOUND);
    expect(missing.localNotice).toBe(CHAT_NOTE_MISSING_NOTICE);
    expect(isComposerDisabled(missing)).toBe(true);
    // "Save as new note" drops the old ownership expectation and saves again unowned
    get().saveMissingChatAsNewNote("saved-1");
    expect(get().chats["saved-1"]!.noteMissing).toBe(false);
    expect(get().notes["saved-1"]!.meta.owner ?? null).toBeNull();
    await settle(30);
    expect(saves.length).toBeGreaterThan(0);
    expect(saves[saves.length - 1]!.owner ?? null).toBeNull();
    expect(saves[saves.length - 1]!.epoch ?? null).toBeNull();
  });

  /** A `load` the test settles itself: the wait the user sees. */

  it("shows the tab, its title and a loading state at once, before the note is read", async () => {
    const d = deferredLoad();
    const { client } = fakeHistory({ load: d.load });
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    configureAgentRuntimeForTests(createMockAgentClient({ goldens: g }));
    useChatFamilyStore.getState().adopt(SUMMARY);
    get().openPane();
    const opening = get().openSavedChat("saved-1");
    // synchronously: tab, title, view and the loading marker
    expect(get().activeChatId).toBe("saved-1");
    expect(get().order).toEqual(["saved-1"]);
    expect(get().view).toBe("chat");
    expect(chat().title).toBe("Plan the review");
    expect(chat().opening).toBe(true);
    d.resolve({ summary: SUMMARY, markdown: serializeChatNote(NOTE_DOC()), readOnly: false });
    await opening;
    expect(chat().opening).toBeUndefined();
    expect(chat().turns).toHaveLength(2);
  });

  it("clicks while it loads read the note once and keep one tab", async () => {
    const d = deferredLoad();
    const { client } = fakeHistory({ load: d.load });
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    configureAgentRuntimeForTests(createMockAgentClient({ goldens: g }));
    get().openPane();
    const first = get().openSavedChat("saved-1");
    const second = get().openSavedChat("saved-1");
    const third = get().openSavedChat("saved-1");
    expect(second).toBe(first);
    d.resolve({ summary: SUMMARY, markdown: serializeChatNote(NOTE_DOC()), readOnly: false });
    await Promise.all([first, second, third]);
    expect(client.load).toHaveBeenCalledTimes(1);
    expect(get().order).toEqual(["saved-1"]);
    expect(chat().turns).toHaveLength(2);
  });

  it("closing the loading placeholder of a chat whose start finished meanwhile closes its session", async () => {
    const d = deferredLoad();
    const { client } = fakeHistory({ load: d.load });
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    const mock = createMockAgentClient({ goldens: g });
    let release!: () => void;
    const held = new Promise<void>((r) => (release = r));
    vi.spyOn(mock, "start").mockImplementation(async () => {
      await held;
      return { chatId: "x", sessionId: "s" };
    });
    vi.spyOn(mock, "send").mockResolvedValue(handOff());
    const close = vi.spyOn(mock, "close").mockResolvedValue(handOff());
    configureAgentRuntimeForTests(mock);
    get().openPane();
    const sending = get().sendMessage("hello");
    await vi.waitFor(() => expect(chat().turns).toHaveLength(1));
    const id = get().activeChatId!;
    get().closeChat(id);
    await vi.waitFor(() => expect(close).toHaveBeenCalledTimes(1));
    // reopened from History while the start is still running: a placeholder holds the chat's id
    const opening = get().openSavedChat(id);
    expect(get().chats[id]?.opening).toBe(true);
    release();
    await sending;
    // the start finds a tab (the placeholder) and leaves the session to it
    expect(close).toHaveBeenCalledTimes(1);
    get().closeChat(id);
    await vi.waitFor(() => expect(close).toHaveBeenCalledTimes(2));
    d.resolve({ summary: SUMMARY, markdown: serializeChatNote(NOTE_DOC()), readOnly: false });
    await opening;
  });

  it("a click after the pending tab was closed shows the chat again once the read lands", async () => {
    const d = deferredLoad();
    const { client } = fakeHistory({ load: d.load });
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    configureAgentRuntimeForTests(createMockAgentClient({ goldens: g }));
    get().openPane();
    const first = get().openSavedChat("saved-1");
    await get().closeChat("saved-1");
    expect(get().chats["saved-1"]).toBeUndefined();
    const second = get().openSavedChat("saved-1");
    expect(get().chats["saved-1"]?.opening).toBe(true);
    d.resolve({ summary: SUMMARY, markdown: serializeChatNote(NOTE_DOC()), readOnly: false });
    await Promise.all([first, second]);
    expect(client.load).toHaveBeenCalledTimes(1);
    expect(get().activeChatId).toBe("saved-1");
    expect(get().order.filter((id) => id === "saved-1")).toHaveLength(1);
    expect(chat().turns).toHaveLength(2);
  });

  it("a read that fails removes the pending tab and says why", async () => {
    const d = deferredLoad();
    const { client } = fakeHistory({ load: d.load });
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    configureAgentRuntimeForTests(createMockAgentClient({ goldens: g }));
    get().openPane();
    const opening = get().openSavedChat("saved-1");
    expect(get().chats["saved-1"]?.opening).toBe(true);
    d.reject(new Error("disk gone"));
    await opening;
    expect(get().chats["saved-1"]).toBeUndefined();
    expect(get().order).not.toContain("saved-1");
    expect(get().historyError).toMatch(/Could not open this chat/);
    // a later click tries again
    await get().openSavedChat("saved-1");
    expect(client.load).toHaveBeenCalledTimes(2);
  });

  it("a read that fails while its tab is shown returns to the list that holds the error", async () => {
    const d = deferredLoad();
    const { client } = fakeHistory({ load: d.load });
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    configureAgentRuntimeForTests(createMockAgentClient({ goldens: g }));
    get().openPane();
    get().setView("history");
    const opening = get().openSavedChat("saved-1");
    expect(get().view).toBe("chat");
    d.reject(new Error("disk gone"));
    await opening;
    expect(get().view).toBe("history");
    expect(get().historyError).toMatch(/Could not open this chat/);
  });

  it("a read that fails after the user left its tab removes the tab and publishes no error", async () => {
    const d = deferredLoad();
    const { client } = fakeHistory({ load: d.load });
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    configureAgentRuntimeForTests(createMockAgentClient({ goldens: g }));
    get().openPane();
    const opening = get().openSavedChat("saved-1");
    // the user went on to another tab while the note was read
    get().newChat(null);
    expect(get().activeChatId).not.toBe("saved-1");
    d.reject(new Error("disk gone"));
    await opening;
    expect(get().chats["saved-1"]).toBeUndefined();
    expect(get().historyError).toBeNull();
  });

  it("a note opened by its path is resolved by the index, whatever the vault list holds", async () => {
    const { client } = fakeHistory();
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    configureAgentRuntimeForTests(createMockAgentClient({ goldens: g }));
    useChatFamilyStore.getState().adopt(SUMMARY);
    hoisted.invoke.mockClear();
    hoisted.invoke.mockImplementation(async (cmd: string) =>
      cmd.includes("agent_chat_by_path") ? { chatId: "saved-1" } : undefined,
    );
    get().openPane();
    await agentChatsService.openChatNote(SUMMARY.path);
    expect(get().activeChatId).toBe("saved-1");
    expect(hoisted.invoke.mock.calls.some(([cmd]) => cmd.includes("agent_chat_by_path"))).toBe(
      true,
    );
    hoisted.invoke.mockImplementation(async () => undefined);
  });

  it("keeps an empty tab that is waiting for its branch summary", async () => {
    const { client } = fakeHistory();
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    configureAgentRuntimeForTests(createMockAgentClient({ goldens: g }));
    get().openPane();
    const waiting = get().activeChatId!;
    useBranchLoadStore.getState().set(waiting, {
      seq: 1,
      status: "loading",
      startedAt: 0,
      request: { parentId: "parent", upTo: null, parentBackend: "claude" },
    });
    try {
      await get().openSavedChat("saved-1");
      expect(get().activeChatId).toBe("saved-1");
      expect(get().chats[waiting]).toBeDefined();
      expect(get().order).toEqual([waiting, "saved-1"]);
    } finally {
      useBranchLoadStore.getState().clear(waiting, 1);
    }
  });

  it("a note that cannot be read sets an error and changes nothing", async () => {
    const { client } = fakeHistory({
      load: vi.fn(async () => ({ summary: SUMMARY, markdown: "not a chat note", readOnly: false })),
    });
    configureChatPersistenceForTests({ history: client, reload: async () => false });
    configureAgentRuntimeForTests(createMockAgentClient({ goldens: g }));
    get().openPane();
    await get().openSavedChat("saved-1");
    expect(get().historyError).toMatch(/Could not open this chat/);
    expect(get().chats["saved-1"]).toBeUndefined();
  });

  it("the next send resumes the saved CLI session", async () => {
    const { client } = fakeHistory();
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    const mock = createMockAgentClient({ goldens: g });
    const start = vi.spyOn(mock, "start");
    configureAgentRuntimeForTests(mock);
    get().openPane();
    await get().openSavedChat("saved-1");
    await get().sendMessage("one more thing");
    expect(start.mock.calls[0]![0]).toMatchObject({
      chatId: "saved-1",
      resumeSessionId: "sess-9",
      projectPath: "Projects/Demo",
    });
    await mock.idle("saved-1");
    await settle(5);
    expect(chat().turns).toHaveLength(3);
    expect(get().resuming["saved-1"]).toBe(false);
  });

  it("restores the chat's saved model and starts the resumed session with it", async () => {
    const { client } = fakeHistory({
      load: vi.fn(async () => ({
        summary: SUMMARY,
        markdown: serializeChatNote(NOTE_DOC({ model: "claude-haiku-5-5" })),
        readOnly: false,
      })),
    });
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    const mock = createMockAgentClient({ goldens: g });
    const start = vi.spyOn(mock, "start");
    configureAgentRuntimeForTests(mock);
    get().openPane();
    await get().openSavedChat("saved-1");
    expect(get().chatModels["saved-1"]).toMatchObject({ model: "claude-haiku-5-5" });
    await get().sendMessage("go on");
    expect(start.mock.calls[0]![0].settings.model).toBe("claude-haiku-5-5");
  });

  it("restores an explicit Agent default choice, not the agent.model setting", async () => {
    useSettingsStore.setState({
      settings: { "agent.model": "opus", "agent.effort": "high" },
    } as never);
    const { client } = fakeHistory({
      load: vi.fn(async () => ({
        summary: SUMMARY,
        markdown: serializeChatNote(NOTE_DOC({ model: null, modelDefault: true })),
        readOnly: false,
      })),
    });
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    configureAgentRuntimeForTests(createMockAgentClient({ goldens: g }));
    get().openPane();
    await get().openSavedChat("saved-1");
    expect(get().chatModels["saved-1"]).toEqual({ model: null, effort: "high" });
  });

  it("session missing at start: replays the note into a new session, one exchange in the transcript", async () => {
    const { client, saves } = fakeHistory();
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    const mock = createMockAgentClient({ goldens: g });
    const starts: (string | null)[] = [];
    const sends: string[] = [];
    const real = { start: mock.start, send: mock.send };
    configureAgentRuntimeForTests({
      ...mock,
      start: async (a: Parameters<AgentClient["start"]>[0]) => {
        starts.push(a.resumeSessionId);
        if (a.resumeSessionId) throw new Error("No conversation found with session ID");
        return real.start(a);
      },
      send: async (a: Parameters<AgentClient["send"]>[0]) => {
        sends.push(a.text);
        return real.send(a);
      },
    });
    get().openPane();
    await get().openSavedChat("saved-1");
    await get().sendMessage("continue please");
    expect(starts).toEqual(["sess-9", null]);
    expect(client.replay).toHaveBeenCalledWith("saved-1");
    expect(sends).toHaveLength(1);
    expect(sends[0]).toMatch(/^\[Resumed from notes\] earlier text\n\ncontinue please$/);
    // the visible message and the note hold only what the user typed
    expect(chat().turns).toHaveLength(3);
    expect(chat().turns[2]!.user?.text).toBe("continue please");
    expect(chat().resumeSessionId).toBeNull();
    await mock.idle("saved-1");
    await vi.waitFor(() => expect(saves.length).toBeGreaterThan(0));
    await settle(10);
    const doc = parseChatNote(saves[saves.length - 1]!.markdown);
    expect(doc.messages.filter((m) => m.text === "continue please")).toHaveLength(1);
  });

  it("session missing reported by the CLI after start (error event) recovers the same way", async () => {
    const { client } = fakeHistory();
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    const mock = createMockAgentClient({ goldens: g });
    const sends: string[] = [];
    configureAgentRuntimeForTests({
      ...mock,
      send: async (a: Parameters<AgentClient["send"]>[0]) => {
        sends.push(a.text);
        return handOff();
      },
    });
    get().openPane();
    await get().openSavedChat("saved-1");
    await get().sendMessage("hello again");
    expect(get().resuming["saved-1"]).toBe(true);
    act(() =>
      get().ingest(
        "saved-1",
        [
          {
            type: "error",
            kind: "api",
            message: "No conversation found with session ID: sess-9",
            retryable: false,
          },
          {
            type: "turn-finished",
            reason: "error",
            durationMs: 1,
            apiDurationMs: null,
            numTurns: 0,
            isError: true,
            result: null,
            sessionId: null,
            errors: [],
          },
        ] as AgentEvent[],
        1,
      ),
    );
    await vi.waitFor(() => expect(sends).toHaveLength(2));
    expect(sends[0]).toBe("hello again");
    expect(sends[1]).toMatch(/^\[Resumed from notes\] earlier text\n\nhello again$/);
    expect(
      chat().turns.filter(
        (t: ReturnType<typeof chat>["turns"][number]) => t.user?.text === "hello again",
      ),
    ).toHaveLength(1);
    expect(chat().error).toBeNull();
    expect(get().resuming["saved-1"]).toBe(false);
  });
});

describe("pane width setting and defaults", () => {
  it("the schema is the one source of defaults", () => {
    expect(agentSettingDefault("agent.permission-mode")).toBe("manual");
    expect(agentSettingDefault("agent.pane-width")).toBe(AGENT_PANE_DEFAULT_WIDTH);
    expect(agentSettingDefault("agent.chats-keep-days")).toBe(0);
    expect(agentSettingsFrom({}).permissionMode).toBe("manual");
    expect(agentSettingsFrom({ "agent.model": " opus " }).model).toBe("opus");
    expect(
      agentSettingsFrom({ "agent.effort": "high", "agent.disallowed-tools": ["Bash(rm:*)"] }),
    ).toMatchObject({
      effort: "high",
      disallowedTools: ["Bash(rm:*)"],
    });
  });

  it("adopts the setting, clamps it and saves a change through the settings store", () => {
    resetStore();
    const setSetting = vi
      .spyOn(useSettingsStore.getState(), "setSetting")
      .mockResolvedValue(undefined);
    useSettingsStore.setState({ setSetting });
    usePaneStore.getState().syncWidth(500);
    expect(usePaneStore.getState().width).toBe(500);
    usePaneStore.getState().syncWidth(5000);
    expect(usePaneStore.getState().width).toBe(900);
    usePaneStore.getState().syncWidth("wide");
    expect(usePaneStore.getState().width).toBe(900);
    usePaneStore.getState().setWidth(600, false);
    expect(setSetting).not.toHaveBeenCalled();
    usePaneStore.getState().persistWidth();
    expect(setSetting).toHaveBeenCalledWith("agent.pane-width", 600);
  });
});

describe("pane open/closed state", () => {
  const spySetting = () => {
    const setSetting = vi.fn(async () => undefined);
    useSettingsStore.setState({ setSetting });
    return setSetting;
  };

  it("persists on toggle, open and close, once per change", () => {
    resetStore();
    const setSetting = spySetting();
    get().togglePane();
    expect(setSetting).toHaveBeenLastCalledWith("agent.pane-open", true);
    get().openPane();
    expect(setSetting).toHaveBeenCalledTimes(1);
    get().closePane();
    expect(setSetting).toHaveBeenLastCalledWith("agent.pane-open", false);
    get().togglePane();
    get().togglePane();
    expect(setSetting).toHaveBeenLastCalledWith("agent.pane-open", false);
    expect(setSetting).toHaveBeenCalledTimes(4);
  });

  it("restores open (with a chat tab) and closed, without writing back or spawning", () => {
    resetStore();
    const setSetting = spySetting();
    const start = vi.fn();
    configureAgentRuntimeForTests({ ...createMockAgentClient({ goldens: g }), start });
    usePaneStore.getState().syncOpen(true);
    expect(usePaneStore.getState().open).toBe(true);
    expect(get().order).toHaveLength(1);
    usePaneStore.getState().syncOpen(false);
    expect(usePaneStore.getState().open).toBe(false);
    usePaneStore.getState().syncOpen("yes");
    expect(usePaneStore.getState().open).toBe(false);
    expect(setSetting).not.toHaveBeenCalled();
    expect(start).not.toHaveBeenCalled();
  });

  it("the imperative API calls go through the same write path", () => {
    resetStore();
    const setSetting = spySetting();
    startNewAgentChat();
    expect(usePaneStore.getState().open).toBe(true);
    expect(setSetting).toHaveBeenLastCalledWith("agent.pane-open", true);
    closeAgentPane();
    expect(setSetting).toHaveBeenLastCalledWith("agent.pane-open", false);
    openAgentHistory();
    expect(usePaneStore.getState().open).toBe(true);
    expect(get().view).toBe("history");
    expect(setSetting).toHaveBeenLastCalledWith("agent.pane-open", true);
    expect(setSetting).toHaveBeenCalledTimes(3);
  });
});

// ---------------------------------------------------------------------------------------------
describe("history and project home in the pane", () => {
  let container: HTMLElement;
  let root: Root;
  beforeEach(() => {
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
    resetStore();
    hoisted.invoke.mockReset();
    hoisted.invoke.mockImplementation(async (cmd: string) => {
      if (cmd === "plugin:agent|agent_list_chats") return [SUMMARY];
      if (cmd === "plugin:agent|agent_load_chat")
        return { summary: SUMMARY, markdown: serializeChatNote(NOTE_DOC()), readOnly: false };
      return undefined;
    });
    configureChatPersistenceForTests({ reload: async () => false });
    configureAgentRuntimeForTests(createMockAgentClient({ goldens: g }));
  });
  afterEach(() => {
    act(() => root.unmount());
    container.remove();
  });
  const flush = async (ms = 0) =>
    act(async () => void (await new Promise((r) => setTimeout(r, ms))));

  it("History shows the saved chats; choosing one opens its transcript in the chat view", async () => {
    act(() => get().openPane());
    act(() => get().setView("history"));
    await act(async () => root.render(<AgentPane />));
    await flush(10);
    expect(container.querySelector("[data-agent-slot=history]")).not.toBeNull();
    const row = [...container.querySelectorAll<HTMLElement>("button")].find((b) =>
      b.textContent?.includes("Plan the review"),
    );
    expect(row).toBeDefined();
    await act(async () => row!.click());
    await flush(10);
    expect(get().view).toBe("chat");
    expect(get().activeChatId).toBe("saved-1");
    expect(container.querySelectorAll("[data-agent-user-turn]")).toHaveLength(2);
    expect(container.textContent).toContain("the answer");
    expect(container.textContent).toContain("[[Plan]], #client");
  });

  it("choosing a chat moves focus into the pane before its note is read", async () => {
    let release!: () => void;
    const held = new Promise<void>((r) => (release = r));
    hoisted.invoke.mockImplementation(async (cmd: string) => {
      if (cmd === "plugin:agent|agent_list_chats") return [SUMMARY];
      if (cmd === "plugin:agent|agent_load_chat") {
        await held;
        return { summary: SUMMARY, markdown: serializeChatNote(NOTE_DOC()), readOnly: false };
      }
      return undefined;
    });
    act(() => get().openPane());
    act(() => get().setView("history"));
    await act(async () => root.render(<AgentPane />));
    await flush(10);
    const row = [...container.querySelectorAll<HTMLElement>("button")].find((b) =>
      b.textContent?.includes("Plan the review"),
    )!;
    row.focus();
    await act(async () => row.click());
    await flush(10);
    expect(get().chats["saved-1"]?.opening).toBe(true);
    const pane = container.querySelector("[data-agent-pane]")!;
    expect(pane.contains(document.activeElement)).toBe(true);
    expect(document.activeElement).not.toBe(document.body);
    release();
    await flush(20);
  });

  it("the header History button switches to the history view", async () => {
    act(() => get().openPane());
    await act(async () => root.render(<AgentPane />));
    const btn = container.querySelector<HTMLElement>(
      "[data-agent-header] button[aria-label='Chat history']",
    )!;
    act(() => btn.click());
    expect(get().view).toBe("history");
    const pane = container.querySelector("[data-agent-pane]")!;
    act(
      () =>
        void pane.dispatchEvent(
          new KeyboardEvent("keydown", { key: "h", metaKey: true, shiftKey: true, bubbles: true }),
        ),
    );
    expect(get().view).toBe("history");
  });

  it("the project home lists the project's saved chats and opens one", async () => {
    const { client } = fakeHistory();
    await act(async () =>
      root.render(<ProjectRecentChats projectPath="Projects/Demo" client={client} />),
    );
    await flush();
    expect(client.list).toHaveBeenCalledWith({ projectPath: "Projects/Demo" });
    const row = container.querySelector<HTMLElement>("[data-agent-recent-chats] button")!;
    expect(row.textContent).toBe("Plan the review");
    act(() => get().openPane());
    await act(async () => row.click());
    await flush(10);
    expect(get().activeChatId).toBe("saved-1");
  });

  it("says so when there are none or the list fails", async () => {
    const empty = fakeHistory({ list: vi.fn(async () => []) }).client;
    await act(async () => root.render(<ProjectRecentChats projectPath="P" client={empty} />));
    await flush();
    expect(container.textContent).toContain("No chats yet.");
    const bad = fakeHistory({
      list: vi.fn(async () => {
        throw new Error("nope");
      }),
    }).client;
    await act(async () => root.render(<ProjectRecentChats projectPath="Q" client={bad} />));
    await flush();
    expect(container.querySelector("[role=alert]")!.textContent).toContain("nope");
  });
});

// ---------------------------------------------------------------------------------------------
// What the backend took and what it dropped (`HandOff`): the note's "not sent" mark is exact

describe("the not-sent mark follows what the backend says", () => {
  beforeEach(() => {
    resetStore();
  });

  type Held = { id: string; answer: (reply: HandOff) => void };

  /** A chat whose next send stays in flight until the test answers it. */
  async function inFlight(
    over: Partial<AgentClient> = {},
    history: Parameters<typeof fakeHistory>[0] = {},
  ) {
    const { client, saves } = fakeHistory(history);
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    const mock = createMockAgentClient({ goldens: g });
    const held: Held[] = [];
    configureAgentRuntimeForTests({
      ...mock,
      start: async () => ({ chatId: "x", sessionId: "s" }),
      send: (a: Parameters<AgentClient["send"]>[0]) =>
        new Promise<HandOff>((answer) => held.push({ id: a.messageId, answer })),
      cancel: async () => handOff(),
      close: async () => handOff(),
      ...over,
    });
    get().openPane();
    const sent = get().sendMessage("in flight");
    await vi.waitFor(() => expect(held).toHaveLength(1));
    return { send: held[0]!, sent, saves };
  }

  const marks = (saves: { markdown: string }[]) =>
    parseChatNote(saves[saves.length - 1]!.markdown).messages.map((m) => [m.text, !!m.unsent]);

  it("a send that answers its message as dropped keeps the mark", async () => {
    const { send, sent, saves } = await inFlight();
    send.answer(handOff(false, [send.id]));
    await sent;
    await flushAgentChats();
    expect(marks(saves)).toEqual([["in flight", true]]);
  });

  it("a drop named by another command is final, whichever answer comes last", async () => {
    let id = "";
    const { send, sent, saves } = await inFlight({
      cancel: async () => handOff(true, [id]),
    });
    id = send.id;
    await get().stop();
    // the send's own answer, late, says nothing was dropped
    send.answer(handOff());
    await sent;
    await flushAgentChats();
    expect(marks(saves)).toEqual([["in flight", true]]);
  });

  it("a tab closed before the send answered still saves the cleared mark", async () => {
    const { send, sent, saves } = await inFlight();
    get().closeChat(get().activeChatId!);
    await settle(10);
    expect(marks(saves)).toEqual([["in flight", true]]);
    send.answer(handOff());
    await sent;
    await vi.waitFor(() => expect(marks(saves)).toEqual([["in flight", false]]));
  });

  /** Closes the tab of the send in flight and reopens it, the note's read held. */
  async function reopened() {
    const load = deferredLoad();
    const held = await inFlight({}, { load: load.load });
    const id = get().activeChatId!;
    get().closeChat(id);
    await vi.waitFor(() => expect(held.saves).not.toHaveLength(0));
    const markdown = held.saves.at(-1)!.markdown;
    const opening = get().openSavedChat(id);
    const read = async () => {
      load.resolve({ summary: { ...SUMMARY, chatId: id }, markdown, readOnly: false });
      await opening;
    };
    return { ...held, id, read };
  }

  it("a chat reopened while its send is in flight keeps the cleared mark", async () => {
    const { send, sent, saves, read } = await reopened();
    // the answer comes while the reopened tab is still loading
    send.answer(handOff());
    await sent;
    await read();
    expect(chat().turns[0]!.user?.unsent).toBeFalsy();
    await flushAgentChats();
    expect(marks(saves)).toEqual([["in flight", false]]);
  });

  it("a send answered after the chat was reopened clears the card's mark and its error", async () => {
    const { send, sent, read } = await reopened();
    await read();
    expect(chat().error?.message).toBe("Not sent");
    send.answer(handOff());
    await sent;
    expect(chat().turns[0]!.user?.unsent).toBeFalsy();
    expect(chat().turns[0]!.status).toBe("completed");
    expect(chat().error).toBeNull();
    expect(chat().state).toBe("idle");
  });

  it("a steer answered after the chat was reopened clears its card's mark", async () => {
    const load = deferredLoad();
    let take!: () => void;
    const steer = vi.fn(() => new Promise<HandOff>((r) => (take = () => r(handOff()))));
    const { send, sent, saves } = await inFlight({ steer }, { load: load.load });
    send.answer(handOff());
    await sent;
    const id = get().activeChatId!;
    useAgentStore.setState((s) => ({
      chats: { ...s.chats, [id]: { ...s.chats[id]!, state: "running" } },
    }));
    const steered = get().sendMessage("and this", { steer: true });
    await vi.waitFor(() => expect(steer).toHaveBeenCalled());
    get().closeChat(id);
    await vi.waitFor(() =>
      expect(marks(saves)).toEqual([
        ["in flight", false],
        ["and this", true],
      ]),
    );
    const markdown = saves.at(-1)!.markdown;
    const opening = get().openSavedChat(id);
    load.resolve({ summary: { ...SUMMARY, chatId: id }, markdown, readOnly: false });
    await opening;
    const card = () => chat().turns[0]!.blocks.find((b) => b.kind === "steer");
    expect(card()).toMatchObject({ undelivered: true });
    take();
    await steered;
    expect(card()).not.toHaveProperty("undelivered");
  });

  it("a chat reopened before its close-time save landed keeps the message", async () => {
    // the disk: a read gets the last save that landed, and a save can be held
    let disk = serializeChatNote(NOTE_DOC());
    let holding = false;
    const held: (() => void)[] = [];
    const { client } = fakeHistory({
      load: async () => ({ summary: SUMMARY, markdown: disk, readOnly: false }),
      save: async (a) => {
        if (holding) await new Promise<void>((done) => held.push(done));
        disk = a.markdown;
        return SUMMARY;
      },
    });
    configureChatPersistenceForTests({ history: client, delayMs: 2, reload: async () => false });
    configureAgentRuntimeForTests({
      ...createMockAgentClient({ goldens: g }),
      start: async () => ({ chatId: SUMMARY.chatId, sessionId: "s" }),
      send: async () => handOff(),
      close: async () => handOff(),
    });
    get().openPane();
    await get().openSavedChat(SUMMARY.chatId);
    holding = true;
    await get().sendMessage("written just before closing");
    get().closeChat(SUMMARY.chatId);
    await vi.waitFor(() => expect(held).not.toHaveLength(0));
    const opening = get().openSavedChat(SUMMARY.chatId);
    await settle(10);
    holding = false;
    held.forEach((done) => done());
    await opening;
    expect(chat().turns.at(-1)!.user?.text).toBe("written just before closing");
    await flushAgentChats();
    await settle(10);
    expect(parseChatNote(disk).messages.at(-1)!.text).toBe("written just before closing");
  });

  it("closing the reopened tab while it loads keeps what the answer still has to say", async () => {
    const { send, sent, saves, id } = await reopened();
    get().closeChat(id);
    send.answer(handOff());
    await sent;
    await vi.waitFor(() => expect(marks(saves)).toEqual([["in flight", false]]));
  });

  it("a close that dropped the message keeps the mark", async () => {
    let id = "";
    const { send, sent, saves } = await inFlight({ close: async () => handOff(false, [id]) });
    id = send.id;
    get().closeChat(get().activeChatId!);
    await settle(10);
    send.answer(handOff());
    await sent;
    await settle(10);
    expect(marks(saves)).toEqual([["in flight", true]]);
  });

  it("a Stop that found nothing is repeated once the message turns out taken", async () => {
    const cancel = vi.fn(async () => handOff(cancel.mock.calls.length > 1));
    const { send, sent, saves } = await inFlight({ cancel });
    await get().stop();
    expect(chat().error?.message).toBe("Not sent");
    send.answer(handOff());
    await sent;
    await vi.waitFor(() => expect(cancel).toHaveBeenCalledTimes(2));
    expect(chat().error).toBeNull();
    expect(chat().state).toBe("cancelling");
    expect(chat().turns).toHaveLength(1);
    await flushAgentChats();
    expect(marks(saves)).toEqual([["in flight", false]]);
  });

  it("a message refused after it was taken is marked again", async () => {
    const { send, sent, saves } = await inFlight();
    send.answer(handOff());
    await sent;
    get().ingest(get().activeChatId!, [{ type: "steer-undelivered", messageId: send.id }], 1);
    await flushAgentChats();
    expect(marks(saves)).toEqual([["in flight", true]]);
  });

  it("a steer waiting for its turn's end is in the saved note", () => {
    let note = markDelivered(
      recordSend(newNoteState("c1", null, 0), { messageId: "m1", text: "go", context: [], ts: 1 }),
      "m1",
    );
    note = recordSteer(note, { messageId: "m2", text: "also this", context: [], ts: 2 });
    const chatLike = {
      chatId: "c1",
      title: "x",
      projectPath: null,
      session: null,
      resumeSessionId: null,
    };
    const saved = parseChatNote(buildNote(chatLike, note, 3).markdown);
    expect(saved.messages.map((m) => [m.text, m.steer ?? false, m.unsent ?? false])).toEqual([
      ["go", false, false],
      ["also this", true, true],
    ]);
    // neither counted nor previewed while the backend has not taken it
    expect(saved.meta).toMatchObject({ turns: 1, preview: "go" });
    // the turn's end writes it once
    const ended = recordEvents(note, goldens["permission-allow"]!, 4).note;
    expect(
      parseChatNote(buildNote(chatLike, ended, 5).markdown).messages.filter((m) => m.id === "m2"),
    ).toHaveLength(1);
  });

  it("a reopened chat marks every message never taken, the last one not sent", () => {
    let note = newNoteState("c1", null, 0);
    note = recordSend(note, { messageId: "m1", text: "first", context: [], ts: 1 });
    note = recordSend(note, { messageId: "m2", text: "second", context: [], ts: 2 });
    const chatLike = {
      chatId: "c1",
      title: "x",
      projectPath: null,
      session: null,
      resumeSessionId: null,
    };
    const doc = parseChatNote(buildNote(chatLike, note, 3).markdown);
    expect(doc.meta).toMatchObject({ turns: 0, preview: null });
    const reopened = chatFromNote(doc, { projectPath: null });
    expect(reopened.turns.map((t) => [t.status, t.user?.unsent])).toEqual([
      ["error", true],
      ["error", true],
    ]);
    expect(reopened.error?.message).toBe("Not sent");
  });
});
