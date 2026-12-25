import process from "node:process";
import { existsSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vite-plus/test";
import {
  parseChatNote,
  serializeChatNote,
  type ChatNoteDoc,
  type ChatNoteMeta,
  type HandoffComment,
} from "@features/agent/web/lib/chat-note";
import type { AgentEvent, ContextRef } from "@features/agent/web/lib/events";
import {
  applySessionStarted,
  buildNote,
  dropLastExchange,
  markDelivered,
  newNoteState,
  noteStateFromDoc,
  recordEvents,
  recordSend,
  recordSteer,
  unrecordSend,
  type ChatSessionInfo,
  type NoteState,
} from "@features/agent/web/lib/chat-persist";
import type { Chat } from "@features/agent/web/lib/transcript";

// Event-sequence goldens: the TS fold is the one generator; Rust `chat_fold_tests.rs` reads the
// same inputs and asserts the same `.md` / `.parsed.json` byte for byte.
// Regenerate with `WRITER_UPDATE_GOLDEN=1 pnpm exec vp test run features/agent/tests/agent-chat-fold.test.ts`.
const SEQ_DIR = join(
  dirname(fileURLToPath(import.meta.url)),
  "../../../tests/fixtures/agent-chat-notes/event-sequences",
);
const DEFAULT_CHAT_ID = "5328964b-5fe4-4e06-8843-5cf92bdc9e7c";

type SentLine = {
  messageId: string;
  text: string;
  context: ContextRef[];
  ts: number;
  /** `false`: only in the `written` lines lookup (a queued line the receipt resolves). */
  record?: boolean;
};

type Step =
  | { kind: "sessionStarted"; info: ChatSessionInfo }
  | { kind: "event"; ts: number; event: AgentEvent }
  | { kind: "markDelivered"; messageId: string }
  | { kind: "unrecordSend"; messageId: string }
  | { kind: "steer"; messageId: string; text: string; context: ContextRef[]; ts: number }
  | { kind: "turnFinished"; ts: number; reason?: string }
  | { kind: "dropLastExchange" };

type SequenceInput = {
  initial: ChatNoteDoc | null;
  chat: {
    title: string;
    projectPath: string | null;
    backendId: string;
    session: { sessionId: string; cliVersion: string | null; model: string | null } | null;
    resumeSessionId?: string;
    reportedModel?: string;
  };
  chosenModel?: string | null;
  sentLines: SentLine[];
  events: { ts: number; event: AgentEvent }[];
  steps: Step[];
  now: number;
  owner: { device: string; epoch: number } | null;
};

/** Run one fixture input through the TS fold (the one algorithm both twins share). */
export function runSequence(input: SequenceInput): string {
  const chatId = input.initial?.meta.chatId ?? DEFAULT_CHAT_ID;
  const lines = new Map<string, { text: string; context: ContextRef[] }>();
  for (const line of input.sentLines)
    lines.set(line.messageId, { text: line.text, context: line.context ?? [] });
  const lineLookup = (id: string) => lines.get(id);

  let note: NoteState = input.initial
    ? noteStateFromDoc(input.initial)
    : newNoteState(chatId, input.chat.projectPath ?? null, input.now, input.chat.backendId);
  for (const line of input.sentLines) {
    if (line.record === false) continue;
    note = recordSend(note, {
      messageId: line.messageId,
      text: line.text,
      context: line.context ?? [],
      ts: line.ts,
    });
  }
  for (const item of input.events) {
    note = recordEvents(note, [item.event], item.ts, lineLookup).note;
  }
  for (const step of input.steps) {
    switch (step.kind) {
      case "sessionStarted":
        note = applySessionStarted(note, step.info);
        break;
      case "markDelivered":
        note = markDelivered(note, step.messageId);
        break;
      case "unrecordSend":
        note = unrecordSend(note, step.messageId);
        break;
      case "steer":
        note = recordSteer(note, {
          messageId: step.messageId,
          text: step.text,
          context: step.context ?? [],
          ts: step.ts,
        });
        break;
      case "turnFinished": {
        const ev = {
          type: "turn-finished",
          reason: step.reason ?? "completed",
          durationMs: 0,
          isError: false,
          errors: [],
        } as AgentEvent;
        note = recordEvents(note, [ev], step.ts, lineLookup).note;
        break;
      }
      case "dropLastExchange":
        note = dropLastExchange(note);
        break;
      case "event":
        note = recordEvents(note, [step.event], step.ts, lineLookup).note;
        break;
    }
  }
  if (input.owner) {
    note = {
      ...note,
      meta: {
        ...note.meta,
        owner: input.owner.device,
        ownerEpoch: input.owner.epoch,
        ownerAt: input.now,
      },
    };
  }
  const chat = {
    chatId,
    title: input.chat.title,
    projectPath: input.chat.projectPath,
    backendId: input.chat.backendId,
    session: input.chat.session
      ? ({
          ...input.chat.session,
          cwd: "",
          permissionMode: null,
          tools: [],
          slashCommands: [],
          skills: [],
          mcpServers: [],
        } as unknown as Chat["session"])
      : null,
    resumeSessionId: input.chat.resumeSessionId ?? null,
    reportedModel: input.chat.reportedModel ?? null,
  };
  const chosenModel = Object.prototype.hasOwnProperty.call(input, "chosenModel")
    ? input.chosenModel
    : undefined;
  return buildNote(chat, note, input.now, chosenModel).markdown;
}

describe("chat fold event-sequence cut rules", () => {
  it("cuts preview and title on a code-point boundary, never splitting an emoji", () => {
    const input = JSON.parse(
      readFileSync(join(SEQ_DIR, "preview-utf16-cut.json"), "utf8"),
    ) as SequenceInput;
    const parsed = parseChatNote(runSequence(input));
    expect(parsed.meta.preview).toBe(`The plan${"😀".repeat(75)}…`);
    expect(parsed.meta.title).toBe(`The plan${"😀".repeat(25)}…`);
  });
});

describe("chat fold event-sequence goldens", () => {
  const files = existsSync(SEQ_DIR)
    ? readdirSync(SEQ_DIR)
        .filter((f) => f.endsWith(".json") && !f.endsWith(".parsed.json"))
        .sort()
    : [];
  for (const file of files) {
    const name = file.replace(/\.json$/, "");
    it(`${name}: folds to the golden note and parses back`, () => {
      const input = JSON.parse(readFileSync(join(SEQ_DIR, file), "utf8")) as SequenceInput;
      const note = runSequence(input);
      const mdPath = join(SEQ_DIR, `${name}.md`);
      const jsonPath = join(SEQ_DIR, `${name}.parsed.json`);
      const parsed = parseChatNote(note);
      if (process.env.WRITER_UPDATE_GOLDEN || !existsSync(mdPath)) {
        mkdirSync(SEQ_DIR, { recursive: true });
        writeFileSync(mdPath, note);
        writeFileSync(
          jsonPath,
          `${JSON.stringify(
            { meta: parsed.meta, trimmed: parsed.trimmed, turns: parsed.messages },
            null,
            2,
          )}\n`,
        );
      }
      expect(note).toBe(readFileSync(mdPath, "utf8"));
      const golden = JSON.parse(readFileSync(jsonPath, "utf8"));
      expect(JSON.parse(JSON.stringify(parsed.messages))).toEqual(golden.turns);
      expect(JSON.parse(JSON.stringify(parsed.meta))).toEqual(golden.meta);
      expect(parsed.trimmed).toBe(golden.trimmed);
      expect(serializeChatNote(parsed)).toBe(note);
      // one shape for every case: a real handoff comment line never leaks into message text;
      // a message deliberately carrying a (escaped or indented) marker keeps its own text
      const inputCarriesMarker = input.sentLines.some((l) => l.text.includes("writer:handoff"));
      if (!inputCarriesMarker)
        expect(parsed.messages.every((m) => !m.text.includes("writer:handoff"))).toBe(true);
    });
  }
});

// --- unit pins of the new behaviours (not golden-driven) ---

describe("handoff comment and session start", () => {
  const handoff: HandoffComment = {
    from: "dev-a",
    fromName: "Studio Mac",
    to: "dev-b",
    epoch: 2,
    at: 5000,
    source: "agent",
    reason: "provider",
    summary: "Goal: carry on. --> <tag>",
  };
  const meta = (over: Partial<ChatNoteMeta> = {}): ChatNoteMeta => ({
    chatId: DEFAULT_CHAT_ID,
    title: "Plan",
    titleRenamed: false,
    titleAuto: false,
    backend: "claude",
    sessionId: null,
    project: null,
    projectPath: null,
    cliVersion: null,
    model: null,
    createdAt: 1,
    updatedAt: 1,
    turns: 0,
    pinned: false,
    archivedAt: null,
    usage: null,
    preview: null,
    owner: null,
    ownerEpoch: null,
    ownerAt: null,
    ...over,
  });
  const doc = (over: Partial<ChatNoteDoc> = {}): ChatNoteDoc => ({
    meta: meta(),
    messages: [{ role: "user", id: "u1", at: 10, text: "hello" }],
    trimmed: 0,
    extraFrontmatter: "",
    ...over,
  });

  it("round-trips the comment out of the body without leaking into message text", () => {
    const note = serializeChatNote(doc({ handoff }));
    const parsed = parseChatNote(note);
    expect(parsed.handoff).toEqual(handoff);
    expect(parsed.messages[0]!.text).toBe("hello");
    expect(serializeChatNote(parsed)).toBe(note);
    // the arrow cannot close the comment early: escaped, single real close
    const line = note.split("\n").find((l) => l.startsWith("<!-- writer:handoff "))!;
    expect(line).toContain("--\\u003e");
    expect(line).toContain("\\u003c");
    expect(line.split("-->").length).toBe(2);
  });

  it("omits an oversized fromName and caps the JSON", () => {
    const note = serializeChatNote(doc({ handoff: { ...handoff, fromName: "n".repeat(81) } }));
    const parsed = parseChatNote(note);
    expect(parsed.handoff?.fromName).toBeUndefined();
    const line = note.split("\n").find((l) => l.startsWith("<!-- writer:handoff "))!;
    expect(line).not.toContain("fromName");
    const ok = parseChatNote(
      serializeChatNote(doc({ handoff: { ...handoff, fromName: "n".repeat(80) } })),
    );
    expect(ok.handoff?.fromName).toHaveLength(80);
  });

  it("applySessionStarted sets session fields and clears the handoff once", () => {
    const state = noteStateFromDoc(doc({ handoff }));
    const info: ChatSessionInfo = {
      chatId: DEFAULT_CHAT_ID,
      sessionId: "ses-new",
      cliVersion: "2.1.346",
      model: "claude-sonnet-5-5",
    };
    const once = applySessionStarted(state, info);
    expect(once.handoff).toBeUndefined();
    expect(once.meta.sessionId).toBe("ses-new");
    expect(once.meta.cliVersion).toBe("2.1.346");
    expect(once.meta.model).toBe("claude-sonnet-5-5");
    const twice = applySessionStarted(once, info);
    expect(twice.handoff).toBeUndefined();
    expect(twice.meta).toEqual(once.meta);
    // missing model leaves the previous one
    const kept = applySessionStarted(once, { ...info, model: null });
    expect(kept.meta.model).toBe("claude-sonnet-5-5");
  });

  it("a send before sessionStarted keeps the comment; sessionStarted removes it", () => {
    const state = noteStateFromDoc(doc({ handoff }));
    const sent = recordSend(state, {
      messageId: "u2",
      text: "carry on",
      context: [],
      ts: 20,
    });
    const kept = buildNote(
      {
        chatId: DEFAULT_CHAT_ID,
        title: "Plan",
        projectPath: null,
        session: null,
        resumeSessionId: null,
      },
      sent,
      30,
    ).markdown;
    expect(kept).toContain("<!-- writer:handoff ");
    const cleared = applySessionStarted(sent, {
      chatId: DEFAULT_CHAT_ID,
      sessionId: "ses-1",
      cliVersion: "2.1.346",
      model: null,
    });
    const after = buildNote(
      {
        chatId: DEFAULT_CHAT_ID,
        title: "Plan",
        projectPath: null,
        session: null,
        resumeSessionId: null,
      },
      cleared,
      30,
    ).markdown;
    expect(after).not.toContain("writer:handoff");
    expect(after).toContain("writer-chat-session-id: ses-1");
  });

  it("owner keys round-trip and are written only when set", () => {
    const plain = serializeChatNote(doc());
    expect(plain).not.toContain("writer-chat-owner");
    const owned = serializeChatNote(
      doc({ meta: meta({ owner: "dev-a", ownerEpoch: 3, ownerAt: 99 }) }),
    );
    expect(owned).toContain("writer-chat-owner: dev-a");
    expect(owned).toContain("writer-chat-owner-epoch: 3");
    expect(owned).toContain("writer-chat-owner-at: 99");
    const parsed = parseChatNote(owned);
    expect(parsed.meta.owner).toBe("dev-a");
    expect(parsed.meta.ownerEpoch).toBe(3);
    expect(parsed.meta.ownerAt).toBe(99);
    expect(parseChatNote(plain).meta.owner).toBeUndefined();
  });
});
