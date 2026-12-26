/**
 * A saved chat note as a pane transcript (spec section 9: "the transcript rendered in the pane
 * comes from the note alone"). Tool rows come back collapsed with their input and outcome; tool
 * output is never stored, so it is absent.
 */
import type { ChatNoteDoc, ChatNoteMessage, ChatNoteResume } from "./chat-note";
import { selectionRefs, summaryRefs, trimNoteWs } from "./chat-note";
import { chatFileRef } from "./chat-files";
import type { ChatSummary, WriterShellCall } from "./events";
import { chatIdIsSession, DEFAULT_BACKEND_ID } from "./backends";
import { createChat, failSend, NOT_SENT } from "./reduce";
import type { Chat, SubagentMeta, ToolBlock, Turn, UserMessage } from "./transcript";
import { restoreSessionChanges } from "./session-changes";
import { isLaunchCall } from "./subagents";

/** The Writer command a noted shell call ran, when the note holds one in the shape written; its
 *  arguments when they were kept whole (a capped input is a string: no fields then). */
function writerCommandOf(w: unknown): { writerCommand: WriterShellCall } | Record<string, never> {
  const rec = w && typeof w === "object" ? (w as Record<string, unknown>) : null;
  if (!rec || typeof rec.command !== "string") return {};
  const input =
    rec.input && typeof rec.input === "object" && !Array.isArray(rec.input)
      ? Object.fromEntries(
          Object.entries(rec.input as Record<string, unknown>).filter(
            (e): e is [string, string] => typeof e[1] === "string",
          ),
        )
      : {};
  const streamed = Array.isArray(rec.streamed)
    ? rec.streamed.filter((s): s is string => typeof s === "string")
    : [];
  const vault = typeof rec.vault === "string" && rec.vault ? { vault: rec.vault } : {};
  return { writerCommand: { command: rec.command, input, streamed, ...vault } };
}

function toolBlocks(m: ChatNoteMessage): ToolBlock[] {
  return (m.tools ?? []).map((t) => ({
    kind: "tool",
    id: t.id,
    messageId: m.id,
    tool: t.tool,
    parentToolCallId: t.parent ?? null,
    inputText: "",
    input: t.input,
    hasInput: true,
    status: t.outcome,
    output: null,
    truncated: false,
    permission: null,
    // the note is a file a person can edit: only the shape written is read
    ...(t.foreign === true ? { foreign: true as const } : {}),
    ...writerCommandOf(t.writerCommand),
    ...(t.ask
      ? {
          question: {
            requestId: null,
            questions: [],
            status: t.ask.status,
            answers: t.ask.answers,
          },
        }
      : {}),
  }));
}

/** The sub-agent runs a note kept (who, which model, how it ended, the report). The time is not
 *  stored; a run the note never saw end is `interrupted`, never done. */
function subagentsOf(m: ChatNoteMessage): Record<string, SubagentMeta> | null {
  const runs = (m.tools ?? []).filter((t) => t.sub);
  if (runs.length === 0) return null;
  return Object.fromEntries(
    runs.map((t) => {
      const { resumes, interrupted: _cut, ...sub } = t.sub!;
      // the note is a file a person can edit: only entries of the shape written are read
      const valid = (Array.isArray(resumes) ? resumes : []).filter(
        (r): r is ChatNoteResume =>
          typeof r === "object" && r !== null && typeof r.at === "number" && Number.isFinite(r.at),
      );
      return [
        t.id,
        {
          ...sub,
          status: sub.status ?? "interrupted",
          startedAt: null,
          endedAt: null,
          // each earlier run's report and where the run restarted; the time was never stored
          ...(valid.length
            ? {
                resumes: valid.map((r) => ({
                  at: r.at,
                  ms: null,
                  ...(typeof r.summary === "string" && r.summary ? { report: r.summary } : {}),
                })),
              }
            : {}),
        } satisfies SubagentMeta,
      ];
    }),
  );
}

function userMessage(m: ChatNoteMessage): UserMessage {
  return {
    messageId: m.id,
    text: m.text,
    // the attached files come back as refs (thumbnails, PDF chips) and the selections as the
    // refs their quotes were stored from (the card renders the same blockquotes); the other
    // attachments only as the label
    context: [
      ...(m.images ?? []).map(chatFileRef),
      ...selectionRefs(m.selections ?? []),
      ...summaryRefs(m.summaries ?? []),
    ],
    ...(m.context ? { contextLabel: m.context } : {}),
    ts: m.at,
  };
}

export function chatFromNote(doc: ChatNoteDoc, summary: Pick<ChatSummary, "projectPath">): Chat {
  const turns: Turn[] = [];
  const open = (m: ChatNoteMessage | null, at: number): Turn => ({
    id: `turn-${turns.length}`,
    user: m && { ...userMessage(m), ...(m.unsent ? { unsent: true as const } : {}) },
    blocks: [],
    status: "completed",
    startedAt: at,
    finishedAt: at,
    durationMs: null,
    usage: null,
    liveOutputTokens: 0,
    errors: [],
  });
  let current: Turn | null = null;
  // the turn a mid-turn message went into: the assistant message after it goes on in that turn
  let resumed: Turn | null = null;
  // the turn of each launch call, for the calls of its run that came later
  const launchTurns = new Map<string, Turn>();
  for (const [index, m] of doc.messages.entries()) {
    const last = turns[turns.length - 1];
    if (m.role === "user" && m.steer && last) {
      // a steer sits in the timeline of the turn it cut short; its answer is the next turn
      last.blocks.push({
        kind: "steer",
        id: `steer:${m.id}`,
        message: userMessage(m),
        ...(m.unsent ? { undelivered: true } : {}),
      });
      current = null;
      continue;
    }
    const before = doc.messages[index - 1];
    if (m.role === "user" && last && before?.role === "assistant" && !before.reason) {
      // a message the CLI injected mid-turn: the assistant part before it did not end the turn
      // (no `reason`), so the message sits in that turn's timeline and the answer goes on there
      last.blocks.push({
        kind: "steer",
        id: `steer:${m.id}`,
        message: userMessage(m),
        injected: true,
      });
      resumed = last;
      continue;
    }
    if (m.role === "user") {
      resumed = null;
      current = open(m, m.at);
      turns.push(current);
      continue;
    }
    if (resumed) {
      current = resumed;
      resumed = null;
    } else if (!current || current.blocks.length > 0) {
      current = open(null, m.at);
      turns.push(current);
    }
    for (const block of toolBlocks(m)) {
      // a run's call that comes after its turn closed (a background run, or one resumed in a later
      // turn) belongs to the turn that launched it, as live
      const launched = block.parentToolCallId ? launchTurns.get(block.parentToolCallId) : undefined;
      (launched ?? current).blocks.push(block);
      if (isLaunchCall(block)) launchTurns.set(block.id, current);
    }
    const subagents = subagentsOf(m);
    if (subagents) current.subagents = { ...current.subagents, ...subagents };
    if (trimNoteWs(m.text)) {
      current.blocks.push({
        kind: "text",
        id: `text:${m.id}:0`,
        messageId: m.id,
        blockIndex: 0,
        text: m.text,
        final: true,
      });
    }
    if (m.changes) current.changes = m.changes;
    current.status = m.reason ?? "completed";
    current.finishedAt = m.at;
    // An assistant message closes its turn: the next user message opens a new one.
    current = null;
  }
  // a message the backend never took, and nothing after it in its turn, is not a finished turn
  for (const turn of turns)
    if (turn.user?.unsent && turn.blocks.length === 0) turn.status = "error";
  const backendId = doc.meta.backend ?? DEFAULT_BACKEND_ID;
  const base = {
    ...createChat(doc.meta.chatId, { projectPath: summary.projectPath, backendId }),
    turns,
  };
  // the last message went out of Writer's hands but never reached the backend: as a stopped send
  const lastMessage = doc.messages[doc.messages.length - 1];
  const notSent =
    lastMessage?.role === "user" && lastMessage.unsent && !lastMessage.steer
      ? failSend(base, NOT_SENT, "unknown", lastMessage.at)
      : base;
  return {
    ...notSent,
    title: doc.meta.title,
    resumeSessionId: doc.meta.sessionId ?? (chatIdIsSession(backendId) ? doc.meta.chatId : null),
    totalCostUsd: doc.meta.usage?.costUsd ?? 0,
    ...(doc.sessionChanges ? { sessionChanges: restoreSessionChanges(doc.sessionChanges) } : {}),
  };
}
