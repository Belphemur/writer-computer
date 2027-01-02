/**
 * Pure reducer: `AgentEvent` -> `Chat` (spec section 3.3). No IO, no clock except the `now`
 * argument, so the golden files replay deterministically in tests.
 *
 * Rules: events are idempotent where the CLI repeats them (`session-started` every turn);
 * unknown event types are ignored (forward compatible); user actions that are not events
 * (send, stop) have their own helpers below so the state machine lives in one file.
 */
import { DEFAULT_BACKEND_ID } from "./backends";
import type {
  AgentEvent,
  AgentSessionState,
  CardWaitRow,
  ChatId,
  ContextRef,
  MessageId,
  PermissionResolution,
  PermissionSuggestion,
  SubagentRunStatus,
} from "./events";
import { contextTokensOf } from "./context-usage";
import { foldSessionChanges } from "./session-changes";
import { keptReport, splitRuns } from "./subagents";
import { trimNoteWs } from "./chat-note";
import { writerCommandOf } from "./tool-kinds";
import type {
  Block,
  Chat,
  ContextUsage,
  PermissionView,
  SubagentMeta,
  SubagentResume,
  ThinkingBlock,
  ToolBlock,
  ToolPermission,
  Turn,
  TurnStatus,
  UserMessage,
} from "./transcript";

export function createChat(
  chatId: ChatId,
  opts: { projectPath?: string | null; backendId?: string } = {},
): Chat {
  return {
    chatId,
    backendId: opts.backendId ?? DEFAULT_BACKEND_ID,
    title: "New chat",
    projectPath: opts.projectPath ?? null,
    state: "idle",
    turns: [],
    session: null,
    pendingPermissions: [],
    error: null,
    banner: null,
    localNotice: null,
    retry: null,
    rateLimit: null,
    contextWindow: null,
    reportedModel: null,
    contextUsage: null,
    totalCostUsd: 0,
    lastSeq: 0,
    resumeSessionId: null,
    saveError: null,
  };
}

// ---------------------------------------------------------------------------------------------
// Helpers

const isRunning = (turn: Turn | undefined): turn is Turn => turn?.status === "running";

function newTurn(chat: Chat, now: number, user: Turn["user"]): Turn {
  return {
    id: `turn-${chat.turns.length}`,
    user,
    blocks: [],
    status: "running",
    startedAt: now,
    finishedAt: null,
    durationMs: null,
    usage: null,
    liveOutputTokens: 0,
    errors: [],
  };
}

/** Records the context size from a usage event. A call without input tokens (a stream that only
 *  reports output) never zeroes the ring; a turn-scope sum yields to the per-call numbers already
 *  recorded in the same turn. */
function withContextUsage(
  chat: Chat,
  event: Extract<AgentEvent, { type: "usage" }>,
  perCall: boolean,
): Chat {
  const usage: ContextUsage = {
    inputTokens: event.inputTokens,
    cacheReadTokens: event.cacheReadTokens,
    cacheCreationTokens: event.cacheCreationTokens,
    outputTokens: event.outputTokens,
    turnIndex: chat.turns.length,
  };
  if (contextTokensOf(usage) === 0) return chat;
  if (!perCall && chat.contextUsage?.turnIndex === usage.turnIndex) return chat;
  return { ...chat, contextUsage: usage };
}

/** Applies `fn` to the running turn, opening an agent-initiated one when none runs. */
function inTurn(chat: Chat, now: number, fn: (turn: Turn) => Turn): Chat {
  const last = chat.turns[chat.turns.length - 1];
  if (isRunning(last)) {
    const turns = chat.turns.slice();
    turns[turns.length - 1] = fn(last);
    return { ...chat, turns };
  }
  return { ...chat, turns: [...chat.turns, fn(newTurn(chat, now, null))] };
}

function mapBlock(blocks: Block[], id: string, fn: (b: Block) => Block): Block[] | null {
  const i = blocks.findIndex((b) => b.id === id);
  if (i < 0) return null;
  const next = blocks.slice();
  next[i] = fn(blocks[i]!);
  return next;
}

/** Any turn's tool block (a late result can arrive after the turn closed). */
const without = (waits: Chat["cardWaits"], id: string): NonNullable<Chat["cardWaits"]> => {
  const { [id]: _gone, ...rest } = waits ?? {};
  return rest;
};

/** A call waits on the card `cardId`: the card says so, and for a feature's card (the app named
 *  the command) the call's row carries the card, so it is pinned from the app's own card while the
 *  call blocks. */
function markWaiting(
  chat: Chat,
  cardId: string,
  command: string | null,
  toolCallId: string | null,
): Chat {
  const next = { ...chat, cardWaits: { ...chat.cardWaits, [cardId]: { command, toolCallId } } };
  if (!command) return next;
  const isIt = (b: ToolBlock) => commandOf(b) === command;
  // A named wait lands only on its named row: the app spreads the bound id as the pane's rows
  // carry it (a Code Mode inner call's synthetic `<execute>:<n>`, a direct part's own), so the
  // row is exact once it exists, and `attachWaits` puts the wait there when it arrives. Guessing
  // the newest free row of the command instead pinned parallel reviews on each other's rows. An
  // unnamed wait (no call id on its route) still takes the newest working call of its command,
  // as before. And no wait ever replaces another wait's hold on a row.
  const call = callFor(chat, toolCallId, isIt);
  if (!call || (call.waitingCard && call.waitingCard.key !== cardId)) return next;
  return patchTool(next, call.id, (b) => ({ ...b, waitingCard: { key: cardId, command } }));
}

/** Puts every wait the app announced on its call's row, once the row is there to take it. A wait
 *  can beat its row: a Code Mode script's first inner call opens its review before the stream
 *  shows the inner row, so `markWaiting` found none and the card was never pinned (the call waited
 *  out its bound unanswered). The wait is kept whole in `cardWaits`; each new row retries it, by
 *  the same one rule as the first try. A wait already on a row is left alone, and so is one that
 *  names no call: its row made the call before the wait was announced, so a later row is never
 *  its own. */
function attachWaits(chat: Chat): Chat {
  let next = chat;
  for (const [cardId, wait] of Object.entries(chat.cardWaits ?? {})) {
    if (!wait.toolCallId) continue;
    const placed = next.turns.some((t) =>
      t.blocks.some((b) => b.kind === "tool" && b.waitingCard?.key === cardId),
    );
    if (!placed) next = markWaiting(next, cardId, wait.command ?? null, wait.toolCallId);
  }
  return next;
}

/** The waits the app reports after a resync: session state, so it replaces what the events said. */
export function withCardWaits(chat: Chat, rows: readonly CardWaitRow[]): Chat {
  return rows.reduce((c, r) => markWaiting(c, r.cardId, r.command ?? null, r.toolCallId ?? null), {
    ...chat,
    cardWaits: {},
  } as Chat);
}

/** The command of Writer's server a tool row is: by its tool name (MCP, the plugin), else by the
 *  bare `writer <command>` the backend read from a shell call. */
const commandOf = (b: ToolBlock): string | undefined =>
  writerCommandOf(b) ?? b.writerCommand?.command;

/** The still-working tool rows of the last turn, newest first. */
const workingCalls = (chat: Chat): ToolBlock[] => {
  const blocks = chat.turns[chat.turns.length - 1]?.blocks ?? [];
  return blocks
    .filter(
      (b): b is ToolBlock =>
        b.kind === "tool" && (b.status === "running" || b.status === "waiting"),
    )
    .reverse();
};

/** The tool call of the last turn a card raised by a call belongs to: the one the route named
 *  (OpenCode's plugin), else the newest still-working call `isIt` accepts, else the newest working
 *  call that is no Writer tool (a shell call the pane could not read). The last fallback is for a
 *  call with NO id: a named id that is no row is never guessed onto another call. One rule for
 *  every card that attaches to a row (`secret-run-covered`, `card-waiting`). */
function callFor(
  chat: Chat,
  toolCallId: string | null | undefined,
  isIt: (b: ToolBlock) => boolean,
): ToolBlock | undefined {
  const blocks = chat.turns[chat.turns.length - 1]?.blocks ?? [];
  const tools = blocks.filter((b): b is ToolBlock => b.kind === "tool");
  if (toolCallId) return tools.find((b) => b.id === toolCallId);
  const working = workingCalls(chat);
  return working.find(isIt) ?? working.find((b) => writerCommandOf(b) === undefined);
}

function patchTool(chat: Chat, toolCallId: string, fn: (b: ToolBlock) => ToolBlock): Chat {
  for (let t = chat.turns.length - 1; t >= 0; t--) {
    const turn = chat.turns[t]!;
    const blocks = mapBlock(turn.blocks, toolCallId, (b) => (b.kind === "tool" ? fn(b) : b));
    if (blocks) {
      const turns = chat.turns.slice();
      turns[t] = { ...turn, blocks };
      return { ...chat, turns };
    }
  }
  return chat;
}

/** The sub-agent run of a launch call, in whichever turn holds the call (a background run's status
 *  can arrive after its turn closed); a run nothing launched is ignored. */
function patchSubagent(
  chat: Chat,
  toolCallId: string,
  fn: (meta: SubagentMeta | undefined, block: ToolBlock, turn: Turn) => SubagentMeta | undefined,
): Chat {
  for (let t = chat.turns.length - 1; t >= 0; t--) {
    const turn = chat.turns[t]!;
    const block = turn.blocks.find((b) => b.id === toolCallId);
    if (block?.kind !== "tool") continue;
    const meta = fn(turn.subagents?.[toolCallId], block, turn);
    if (!meta) return chat;
    const turns = chat.turns.slice();
    turns[t] = { ...turn, subagents: { ...turn.subagents, [toolCallId]: meta } };
    return { ...chat, turns };
  }
  return chat;
}

/** A run that ended works again: a new run starts at the next block it makes. The earlier run's
 *  report and time move into `resumes`; the card's time is their sum plus the new run's. */
function resumeSubagent(
  turn: Turn,
  toolCallId: string,
  base: SubagentMeta,
  now: number,
): SubagentMeta {
  const at = splitRuns(turn).runs.get(toolCallId)?.children.length ?? 0;
  const resume: SubagentResume = {
    at,
    ...(base.summary ? { report: base.summary } : {}),
    ms: base.startedAt === null ? null : Math.max(0, (base.endedAt ?? now) - base.startedAt),
  };
  return {
    ...base,
    status: "running",
    summary: undefined,
    startedAt: now,
    endedAt: null,
    resumes: [...(base.resumes ?? []), resume],
  };
}

const blankSubagent = (): SubagentMeta => ({
  role: null,
  name: "",
  model: null,
  status: null,
  startedAt: null,
  endedAt: null,
});

/** A run that never reported its end: it ended as `status` (`stopped` when its turn was stopped,
 *  `interrupted` when the process went away). */
function endRunning(chat: Chat, now: number, status: "stopped" | "interrupted"): Chat {
  let changed = false;
  const turns = chat.turns.map((turn) => {
    const runs = Object.entries(turn.subagents ?? {}).filter(([, m]) => m.status === "running");
    if (runs.length === 0) return turn;
    changed = true;
    const subagents = { ...turn.subagents };
    for (const [id, m] of runs) subagents[id] = { ...m, status, endedAt: m.endedAt ?? now };
    return { ...turn, subagents };
  });
  return changed ? { ...chat, turns } : chat;
}

/** Activity moves an idle or starting chat to running; waiting/cancelling states are kept. */
function active(chat: Chat): Chat {
  return chat.state === "idle" || chat.state === "starting" || chat.state === "reconnecting"
    ? { ...chat, state: "running", banner: null }
    : chat;
}

function addBlock(turn: Turn, block: Block): Turn {
  return { ...turn, blocks: [...turn.blocks, block] };
}

function blockExists(chat: Chat, id: string, parent: string | null = null): boolean {
  const i = parent ? runTurnIndex(chat, parent) : -1;
  const turn = i >= 0 ? chat.turns[i] : chat.turns[chat.turns.length - 1];
  return (i >= 0 || isRunning(turn)) && !!turn?.blocks.some((b) => b.id === id);
}

/** The run (launch call) a sub-agent message belongs to, from `subagent-message`. */
function parentOfMessage(chat: Chat, messageId: string): string | null {
  for (let t = chat.turns.length - 1; t >= 0; t--) {
    const parent = chat.turns[t]!.messageParents?.[messageId];
    if (parent) return parent;
  }
  return null;
}

/** The turn holding a launch call: a background run keeps working after its turn closed, and its
 *  late rows belong in its card, not in a turn of their own. -1 when no turn holds it. */
function runTurnIndex(chat: Chat, launchId: string): number {
  for (let t = chat.turns.length - 1; t >= 0; t--)
    if (chat.turns[t]!.blocks.some((b) => b.id === launchId)) return t;
  return -1;
}

/** [`inTurn`] for something a sub-agent made: in the turn of its launch call when there is one. */
function inRunTurn(chat: Chat, now: number, parent: string | null, fn: (turn: Turn) => Turn): Chat {
  const i = parent ? runTurnIndex(chat, parent) : -1;
  if (i < 0) return inTurn(chat, now, fn);
  const turns = chat.turns.slice();
  turns[i] = fn(turns[i]!);
  return { ...chat, turns };
}

function removePending(chat: Chat, requestId: string): PermissionView[] {
  return chat.pendingPermissions.filter((p) => p.requestId !== requestId);
}

/** A question card is open in the running turn: the chat waits for the user like for a permission. */
function hasOpenQuestion(chat: Chat): boolean {
  const last = chat.turns[chat.turns.length - 1];
  return (
    isRunning(last) &&
    last.blocks.some((b) => b.kind === "tool" && b.question?.status === "pending")
  );
}

/** The error of an answer that could not be saved ends with its card (`ChatError.answering`): when
 *  `requestId` resolves, or with no id (the turn ended) whichever card it was. */
const withoutAnswerError = (chat: Chat, requestId?: string): Chat =>
  chat.error?.answering && (requestId === undefined || chat.error.answering === requestId)
    ? { ...chat, error: null }
    : chat;

/** A permission or question card with this request id is still open in the chat. */
export const isRequestOpen = (chat: Chat, requestId: string): boolean =>
  chat.pendingPermissions.some((p) => p.requestId === requestId) ||
  chat.turns.some((t) =>
    t.blocks.some(
      (b) =>
        b.kind === "tool" && b.question?.status === "pending" && b.question.requestId === requestId,
    ),
  );

function afterPermissionChange(chat: Chat, pending: PermissionView[]): Chat {
  let state: AgentSessionState = chat.state;
  const waiting = pending.length > 0 || hasOpenQuestion(chat);
  if (state === "awaiting-permission" && !waiting) state = "running";
  if (waiting && state === "running") state = "awaiting-permission";
  return { ...chat, pendingPermissions: pending, state };
}

function closeBlocks(blocks: Block[], now: number, toolStatus: ToolBlock["status"]): Block[] {
  return blocks.map((b) => {
    if (b.kind === "text") return b.final ? b : { ...b, final: true };
    if (b.kind === "thinking") return b.endedAt === null ? { ...b, endedAt: now } : b;
    if (b.kind === "steer") return b;
    return b.status === "running" || b.status === "waiting"
      ? {
          ...b,
          status: toolStatus,
          permission: b.permission === "pending" ? "cancelled" : b.permission,
          ...(b.question?.status === "pending"
            ? { question: { ...b.question, status: "cancelled" as const } }
            : {}),
        }
      : b;
  });
}

function finishTurns(
  chat: Chat,
  now: number,
  status: Exclude<TurnStatus, "running">,
  extra: Partial<Turn> = {},
): Chat {
  const last = chat.turns[chat.turns.length - 1];
  if (!isRunning(last)) return chat;
  const turns = chat.turns.slice();
  turns[turns.length - 1] = {
    ...last,
    ...extra,
    status,
    finishedAt: now,
    blocks: closeBlocks(last.blocks, now, status === "completed" ? "error" : "interrupted"),
  };
  return { ...chat, turns };
}

const toolStatusOf = (outcome: "ok" | "error" | "rejected"): ToolBlock["status"] => outcome;

// ---------------------------------------------------------------------------------------------
// The reducer

/** The message a `message-received` receipt names (the store keeps the lines it wrote). */
export type SentLine = { text: string; context: ContextRef[] };
export type LineLookup = (messageId: string) => SentLine | undefined;

export function reduceEvent(
  chat: Chat,
  event: AgentEvent,
  now: number = Date.now(),
  lines?: LineLookup,
): Chat {
  // the retry line lives until the next event of the turn (a retry or a notice keeps it)
  const live = chat.retry && event.type !== "retrying" && event.type !== "notice";
  return foldEvent(live ? { ...chat, retry: null } : chat, event, now, lines);
}

function foldEvent(chat: Chat, event: AgentEvent, now: number, lines?: LineLookup): Chat {
  switch (event.type) {
    case "session-started": {
      const hasTurn = isRunning(chat.turns[chat.turns.length - 1]);
      const state: AgentSessionState =
        chat.state === "starting" || chat.state === "reconnecting" || chat.state === "idle"
          ? hasTurn
            ? "running"
            : "idle"
          : chat.state;
      return {
        ...chat,
        state,
        banner: null,
        session: {
          sessionId: event.sessionId,
          model: event.model ?? null,
          cwd: event.cwd,
          permissionMode: event.permissionMode ?? null,
          tools: event.tools,
          slashCommands: event.slashCommands,
          skills: event.skills ?? [],
          mcpServers: event.mcpServers ?? [],
          cliVersion: event.cliVersion ?? null,
        },
      };
    }

    case "text-delta": {
      const id = `text:${event.messageId}:${event.blockIndex}`;
      let next = active(chat);
      const parent = parentOfMessage(next, event.messageId);
      if (blockExists(next, id, parent)) {
        return inRunTurn(next, now, parent, (t) => ({
          ...t,
          blocks: mapBlock(t.blocks, id, (b) =>
            b.kind === "text" && !b.final ? { ...b, text: b.text + event.text } : b,
          )!,
        }));
      }
      next = inRunTurn(next, now, parent, (t) =>
        addBlock(t, {
          kind: "text",
          id,
          messageId: event.messageId,
          blockIndex: event.blockIndex,
          text: event.text,
          final: false,
          parentToolCallId: t.messageParents?.[event.messageId] ?? null,
        }),
      );
      return next;
    }

    case "text": {
      const id = `text:${event.messageId}:${event.blockIndex}`;
      const next = active(chat);
      return inRunTurn(next, now, parentOfMessage(next, event.messageId), (t) => {
        const replaced = mapBlock(t.blocks, id, (b) =>
          b.kind === "text" ? { ...b, text: event.text, final: true } : b,
        );
        return replaced
          ? { ...t, blocks: replaced }
          : addBlock(t, {
              kind: "text",
              id,
              messageId: event.messageId,
              blockIndex: event.blockIndex,
              text: event.text,
              final: true,
              parentToolCallId: t.messageParents?.[event.messageId] ?? null,
            });
      });
    }

    case "thinking": {
      const id = `thinking:${event.messageId}:${event.blockIndex}`;
      const next = active(chat);
      return inRunTurn(next, now, parentOfMessage(next, event.messageId), (t) => {
        const update = (b: ThinkingBlock): ThinkingBlock => {
          const estimatedTokens = event.estimatedTokens ?? b.estimatedTokens;
          if (event.phase === "delta") return { ...b, text: b.text + event.text, estimatedTokens };
          if (event.phase === "end")
            return {
              ...b,
              text: event.text || b.text,
              endedAt: b.endedAt ?? now,
              estimatedTokens,
            };
          return { ...b, estimatedTokens };
        };
        const patched = mapBlock(t.blocks, id, (b) => (b.kind === "thinking" ? update(b) : b));
        if (patched) return { ...t, blocks: patched };
        const fresh: ThinkingBlock = {
          kind: "thinking",
          id,
          messageId: event.messageId,
          blockIndex: event.blockIndex,
          startedAt: now,
          endedAt: null,
          text: "",
          estimatedTokens: null,
          parentToolCallId: t.messageParents?.[event.messageId] ?? null,
        };
        return addBlock(t, update(fresh));
      });
    }

    case "tool-call-started": {
      if (chat.turns.some((t) => t.blocks.some((b) => b.id === event.toolCallId))) return chat;
      const block: ToolBlock = {
        kind: "tool",
        id: event.toolCallId,
        messageId: event.messageId,
        tool: event.tool,
        ...(event.foreign ? { foreign: true as const } : {}),
        parentToolCallId: event.parentToolCallId ?? null,
        inputText: "",
        input: undefined,
        hasInput: false,
        status: "running",
        output: null,
        truncated: false,
        permission: null,
      };
      // a row that just arrived may be the one a wait announced before it (see `attachWaits`)
      return attachWaits(
        inRunTurn(active(chat), now, event.parentToolCallId ?? null, (t) => addBlock(t, block)),
      );
    }

    case "tool-call-input-delta":
      return patchTool(chat, event.toolCallId, (b) =>
        b.hasInput ? b : { ...b, inputText: b.inputText + event.partialJson },
      );

    case "tool-call-input":
      return patchTool(chat, event.toolCallId, (b) => ({
        ...b,
        input: event.input,
        hasInput: true,
        inputText: "",
        ...(event.writerCommand ? { writerCommand: event.writerCommand } : {}),
      }));

    case "tool-call-finished": {
      const pending = chat.pendingPermissions.find((p) => p.toolCallId === event.toolCallId);
      let next = patchTool(chat, event.toolCallId, (b) => ({
        ...b,
        // a question the CLI settled itself (its result came first): nothing is left to answer
        ...(b.question?.status === "pending"
          ? { question: { ...b.question, status: "cancelled" as const } }
          : {}),
        status:
          b.status === "interrupted" ||
          (event.outcome === "rejected" && b.permission === "cancelled")
            ? "interrupted"
            : toolStatusOf(event.outcome),
        output: event.output,
        truncated: event.truncated,
        permission:
          b.permission === "pending"
            ? event.outcome === "rejected"
              ? "denied"
              : "allowed"
            : b.permission,
      }));
      if (pending) next = afterPermissionChange(next, removePending(next, pending.requestId));
      else if (next.state === "awaiting-permission")
        next = afterPermissionChange(next, next.pendingPermissions);
      // a sub-agent's end is Rust's word (`subagent-status`), never this result
      return next;
    }

    case "subagent-message":
      return inRunTurn(active(chat), now, event.parentToolCallId, (t) => ({
        ...t,
        messageParents: { ...t.messageParents, [event.messageId]: event.parentToolCallId },
      }));

    case "subagent-started":
      return patchSubagent(chat, event.toolCallId, (meta) => ({
        ...(meta ?? blankSubagent()),
        role: event.role ?? null,
        name: event.name,
        model: event.model ?? null,
        startedAt: meta?.startedAt ?? now,
      }));

    case "subagent-model":
      return patchSubagent(chat, event.toolCallId, (meta) => ({
        ...(meta ?? blankSubagent()),
        ranOn: event.model,
      }));

    case "subagent-status":
      return patchSubagent(chat, event.toolCallId, (meta, _block, turn) => {
        const base = meta ?? blankSubagent();
        // a run that ended stays ended; its report may follow the end once. The exception is a
        // resume: Rust says `running` after an end when the orchestrator woke the run (a message
        // to it), and the run starts again, remembering the one before it.
        if (event.status === "running" && base.status !== null && base.status !== "running")
          return resumeSubagent(turn, event.toolCallId, base, now);
        const report = event.report ? keptReport(event.report) : event.report;
        if (base.status !== null && base.status !== "running")
          return report && !base.summary ? { ...base, summary: report } : base;
        const status: SubagentRunStatus = event.status;
        return {
          ...base,
          status,
          summary: report ?? base.summary,
          startedAt: base.startedAt ?? now,
          endedAt: status === "running" ? null : now,
        };
      });

    case "permission-request": {
      if (chat.pendingPermissions.some((p) => p.requestId === event.requestId)) return chat;
      const view: PermissionView = {
        requestId: event.requestId,
        toolCallId: event.toolCallId ?? null,
        tool: event.tool,
        displayName: event.displayName ?? null,
        input: event.input,
        description: event.description ?? null,
        decisionReason: event.decisionReason ?? null,
        // The wire type is `unknown[]` (opaque, as the CLI sent it); the view types what the label reads.
        suggestions: event.suggestions as PermissionSuggestion[],
        by: event.by,
        ...(event.foreign ? { foreign: true as const } : {}),
      };
      let next = inTurn(active(chat), now, (t) => t);
      if (event.toolCallId)
        next = patchTool(next, event.toolCallId, (b) => ({
          ...b,
          status: "waiting",
          permission: "pending",
        }));
      return {
        ...next,
        pendingPermissions: [...next.pendingPermissions, view],
        state: next.state === "cancelling" ? "cancelling" : "awaiting-permission",
      };
    }

    case "permission-resolved": {
      const req = chat.pendingPermissions.find((p) => p.requestId === event.requestId);
      let next = chat;
      if (req?.toolCallId) {
        const resolution: PermissionResolution = event.resolution;
        const permission: ToolPermission = resolution === "allowed" ? "allowed" : resolution;
        next = patchTool(next, req.toolCallId, (b) => ({
          ...b,
          permission,
          status:
            b.status !== "waiting"
              ? b.status
              : resolution === "allowed"
                ? "running"
                : resolution === "denied"
                  ? "rejected"
                  : "interrupted",
        }));
      }
      return withoutAnswerError(
        afterPermissionChange(next, removePending(next, event.requestId)),
        event.requestId,
      );
    }

    case "secret-request":
      return {
        ...chat,
        secretRequest: {
          requestId: event.requestId,
          secrets: event.secrets.map((r) => ({
            name: r.name,
            reason: r.reason,
            hint: r.hint ?? null,
            exists: r.exists,
            update: r.update,
            stored: false,
          })),
        },
      };

    case "secret-row-stored":
      return chat.secretRequest?.requestId === event.requestId
        ? {
            ...chat,
            secretRequest: {
              ...chat.secretRequest,
              secrets: chat.secretRequest.secrets.map((r) =>
                r.name === event.name ? { ...r, stored: true } : r,
              ),
            },
          }
        : chat;

    case "secret-run-request":
      return {
        ...chat,
        secretRun: {
          requestId: event.requestId,
          secrets: event.secrets,
          folders: event.folders,
          online: event.online,
          input: event.input,
          viaShell: event.viaShell,
        },
      };

    case "secret-resolved": {
      // the card is closed: no call waits on it any more, whichever event said so first
      const closed = { ...chat, cardWaits: without(chat.cardWaits, event.requestId) };
      if (chat.secretRun?.requestId === event.requestId) return { ...closed, secretRun: null };
      return chat.secretRequest?.requestId === event.requestId
        ? { ...closed, secretRequest: null }
        : closed;
    }

    case "chat-secret-allowances":
      return { ...chat, secretAllowances: event.allowances };

    case "runs-in-flight":
      return { ...chat, runsInFlight: event.count };

    case "secret-run-covered": {
      // under the call that ran: the one the route named, else the working run_python (or the
      // shell call that is one); with none, a line of its own, never silent
      const call = callFor(chat, event.toolCallId, (b) => commandOf(b) === "run_python");
      return call
        ? patchTool(chat, call.id, (b) => ({ ...b, secretsUsed: event.secrets }))
        : { ...chat, localNotice: `${event.secrets.join(", ")} used (allowed for this chat)` };
    }

    case "card-waiting":
      return event.waiting
        ? markWaiting(chat, event.cardId, event.command ?? null, event.toolCallId ?? null)
        : { ...chat, cardWaits: without(chat.cardWaits, event.cardId) };

    case "question-request": {
      let next = inTurn(active(chat), now, (t) => t);
      if (!event.toolCallId) return next;
      next = patchTool(next, event.toolCallId, (b) => ({
        ...b,
        status: "waiting",
        question: {
          requestId: event.requestId,
          questions: event.questions,
          status: "pending",
          answers: [],
          by: event.by,
        },
      }));
      return {
        ...next,
        state: next.state === "cancelling" ? "cancelling" : "awaiting-permission",
      };
    }

    case "question-resolved": {
      if (!event.toolCallId) return withoutAnswerError(chat, event.requestId);
      const next = patchTool(chat, event.toolCallId, (b) =>
        b.question
          ? {
              ...b,
              question: { ...b.question, status: event.resolution, answers: event.answers ?? [] },
              status:
                b.status !== "waiting"
                  ? b.status
                  : event.resolution === "cancelled"
                    ? "interrupted"
                    : "running",
            }
          : b,
      );
      return withoutAnswerError(
        afterPermissionChange(next, chat.pendingPermissions),
        event.requestId,
      );
    }

    case "usage": {
      if (event.scope === "message") {
        const next = inTurn(chat, now, (t) => ({
          ...t,
          liveOutputTokens: t.liveOutputTokens + event.outputTokens,
        }));
        return withContextUsage(next, event, true);
      }
      const last = chat.turns[chat.turns.length - 1];
      const usage = {
        inputTokens: event.inputTokens,
        outputTokens: event.outputTokens,
        cacheReadTokens: event.cacheReadTokens,
        cacheCreationTokens: event.cacheCreationTokens,
        costUsd: event.costUsd ?? null,
      };
      const base: Chat = {
        ...chat,
        contextWindow: event.contextWindow ?? chat.contextWindow,
        reportedModel: event.model ?? chat.reportedModel,
        totalCostUsd: chat.totalCostUsd + (event.costUsd ?? 0),
      };
      // The turn's usage is summed over its API calls: only a fallback for the context size.
      const withContext = withContextUsage(base, event, false);
      if (!last) return withContext;
      const turns = withContext.turns.slice();
      turns[turns.length - 1] = { ...last, usage };
      return { ...withContext, turns };
    }

    case "model-refused":
      return {
        ...chat,
        reportedModel: event.using ?? chat.reportedModel,
        banner: `Model ${event.requested ?? "default"} is not available in your organization; using ${event.using ?? "the default"}`,
      };

    case "rate-limit":
      return { ...chat, rateLimit: { status: event.status, resetsAt: event.resetsAt ?? null } };

    case "turn-finished": {
      const finished = finishTurns(chat, now, event.reason, {
        durationMs: event.durationMs,
        numTurns: event.numTurns,
        errors: event.errors,
      });
      // a normal end can leave a background run going; a stopped or failed turn ends its runs
      const closed = event.reason === "completed" ? finished : endRunning(finished, now, "stopped");
      return {
        ...withoutAnswerError(closed),
        pendingPermissions: [],
        state: chat.state === "error" || chat.state === "ended" ? chat.state : "idle",
        banner: null,
      };
    }

    case "turn-changes": {
      // follows its `turn-finished`; a queued message may already have opened the next turn
      let i = chat.turns.length - 1;
      while (i >= 0 && isRunning(chat.turns[i])) i--;
      const turn = chat.turns[i];
      if (!turn || turn.changes) return chat;
      const { type: _type, ...summary } = event;
      const turns = chat.turns.slice();
      turns[i] = { ...turn, changes: summary };
      return { ...chat, turns };
    }

    case "session-changes":
      return { ...chat, sessionChanges: foldSessionChanges(chat.sessionChanges, event) };

    case "error": {
      const error = {
        kind: event.kind,
        message: event.message,
        retryable: event.retryable,
        at: now,
      };
      if (event.kind === "process-exited" && event.retryable)
        return { ...chat, error, state: "reconnecting", banner: "Connection lost, resuming" };
      if (!event.retryable) return { ...chat, error, state: "error" };
      // the start failed (retryable: the next send starts again): "Starting..." must not outlive it
      if (event.kind === "spawn-failed" && chat.state === "starting")
        return failStart(chat, event, now);
      return { ...chat, error, state: chat.state === "cancelling" ? "idle" : chat.state };
    }

    case "session-ended": {
      const midTurn = isRunning(chat.turns[chat.turns.length - 1]);
      const lost = midTurn && event.reason === "exit";
      const closed = endRunning(
        midTurn ? finishTurns(chat, now, lost ? "error" : "interrupted") : chat,
        now,
        "interrupted",
      );
      // A killed process (a stop the CLI ignored) ends the turn, never the chat: the session
      // lives on in Rust and the next message resumes it. Other ends are resumable by a send too
      // (`deliver` starts a session with `--resume`), so the composer stays usable in "ended".
      return {
        ...closed,
        pendingPermissions: [],
        state: lost ? "reconnecting" : event.reason === "killed" ? "idle" : "ended",
        banner: lost ? "Connection lost, resuming" : null,
      };
    }

    // The process was replaced (the user's reload, or Writer after a config change): a transient
    // notice, never stored in the chat note, and the lists of the old process are no longer
    // current until the next message's `init`.
    case "steer-undelivered": {
      const id = `steer:${event.messageId}`;
      let found = false;
      const turns = chat.turns.map((t) => {
        const blocks = mapBlock(t.blocks, id, (b) => {
          found = true;
          return b.kind === "steer" ? { ...b, undelivered: true } : b;
        });
        return blocks ? { ...t, blocks } : t;
      });
      return found ? { ...chat, turns, localNotice: STEER_UNDELIVERED_TEXT } : chat;
    }

    case "message-received": {
      const line = lines?.(event.messageId);
      return line ? placeReceived(chat, { messageId: event.messageId, ...line }, now) : chat;
    }

    // the backend retries by itself: a countdown line, never an error card; the chat stays busy
    case "retrying":
      return {
        ...chat,
        retry: {
          attempt: event.attempt,
          maxAttempts: event.maxAttempts ?? null,
          at: event.delayMs == null ? null : now + event.delayMs,
          cause: event.cause,
        },
      };

    case "notice":
      return event.lasting
        ? { ...chat, banner: null, localNotice: event.text }
        : { ...chat, banner: event.text };

    case "session-reloaded":
      return {
        ...chat,
        localNotice: reloadedNotice(event.reason),
        session: chat.session && { ...chat.session, mcpServers: null },
      };

    default:
      return chat;
  }
}

/** "Session reloaded", with the cause when Writer restarted the chat by itself. */
export const reloadedNotice = (reason: string | null | undefined): string =>
  reason ? `Session reloaded: ${reason}` : "Session reloaded";

/** Folds a batch (one animation frame) into the chat. */
export function reduceEvents(
  chat: Chat,
  events: readonly AgentEvent[],
  now?: number,
  lines?: LineLookup,
): Chat {
  let next = chat;
  for (const event of events) next = reduceEvent(next, event, now, lines);
  return next;
}

// ---------------------------------------------------------------------------------------------
// User actions (not events)

export function titleFromText(text: string): string {
  const line = trimNoteWs(text).split("\n")[0] ?? "";
  const clean = line.replace(/[\s\u0085]+/g, " ");
  return clean.length > 40 ? `${clean.slice(0, 39)}…` : clean || "New chat";
}

/** Optimistic user card; `live` is whether a process already runs (else `starting`). */
export function appendUserTurn(
  chat: Chat,
  msg: { messageId: MessageId; text: string; context: ContextRef[] },
  now: number,
  live: boolean,
): Chat {
  const turn = newTurn(chat, now, { ...msg, ts: now });
  return {
    ...chat,
    turns: [...chat.turns, turn],
    title:
      chat.turns.length === 0 && chat.title === "New chat" ? titleFromText(msg.text) : chat.title,
    state: live ? "running" : "starting",
    error: null,
    banner: null,
    localNotice: null,
  };
}

export const STEER_UNDELIVERED_TEXT = "The steer was not acknowledged";

/** A message forced into the running turn (`priority:"now"`: the CLI aborts the running tool or
 *  text, ends the turn and starts the message's turn): a card at the tail of the timeline, where it
 *  was sent. What the abort will do is what an interrupt does, so it is done now by the same
 *  `closeBlocks` (running tools become "interrupted", their permission cards are cancelled);
 *  the CLI's own `turn-finished` and the aborted tool's result then change nothing.
 *  With no running turn it is a normal send. */
export function appendSteer(
  chat: Chat,
  msg: { messageId: MessageId; text: string; context: ContextRef[] },
  now: number,
): Chat {
  const last = chat.turns[chat.turns.length - 1];
  if (!isRunning(last)) return appendUserTurn(chat, msg, now, true);
  const block = {
    kind: "steer" as const,
    id: `steer:${msg.messageId}`,
    message: { ...msg, ts: now },
  };
  const turns = chat.turns.slice();
  turns[turns.length - 1] = addBlock(
    { ...last, blocks: closeBlocks(last.blocks, now, "interrupted") },
    block,
  );
  return { ...chat, turns, pendingPermissions: [], state: "running", localNotice: null };
}

/** The CLI took a message written while a turn ran (its echo): inside the running turn, as a card
 *  at the point the CLI injected it (after a tool result; nothing is interrupted), or, when the
 *  turn had ended, as the user card of the turn it starts. */
export function placeReceived(
  chat: Chat,
  msg: { messageId: MessageId; text: string; context: ContextRef[] },
  now: number,
): Chat {
  const last = chat.turns[chat.turns.length - 1];
  if (!isRunning(last)) return appendUserTurn(chat, msg, now, true);
  const block = {
    kind: "steer" as const,
    id: `steer:${msg.messageId}`,
    message: { ...msg, ts: now },
    injected: true,
  };
  const turns = chat.turns.slice();
  turns[turns.length - 1] = addBlock(last, block);
  return { ...chat, turns };
}

/** The user pressed stop: wait for `turn-finished`. */
export function markCancelling(chat: Chat): Chat {
  return chat.state === "running" ||
    chat.state === "awaiting-permission" ||
    chat.state === "starting"
    ? { ...chat, state: "cancelling" }
    : chat;
}

/** A start failed (a send before any event arrived, or the backend could not start): the turn is
 * closed and the chat is in `error`; `retryable` says whether sending again can work. */
function failStart(
  chat: Chat,
  error: { kind: ChatErrorKind; message: string; retryable: boolean },
  now: number,
): Chat {
  const closed = finishTurns(chat, now, "error");
  return {
    ...closed,
    pendingPermissions: [],
    banner: null,
    state: "error",
    error: { kind: error.kind, message: error.message, retryable: error.retryable, at: now },
  };
}

/** A send failed before any event arrived (spawn denied, binary missing, IPC error). */
export function failSend(chat: Chat, message: string, kind: ChatErrorKind, now: number): Chat {
  return failStart(
    chat,
    { kind, message, retryable: kind !== "binary-not-found" && kind !== "auth" },
    now,
  );
}
type ChatErrorKind = NonNullable<Chat["error"]>["kind"];

/** The error of a message the backend never took. */
export const NOT_SENT = "Not sent";

/** The chat without a message that never went out, its turn (when that shows nothing else) or its
 *  steer card: what sends it again adds its card. */
export function takeBackMessage(chat: Chat, messageId: MessageId): Chat {
  const steer = `steer:${messageId}`;
  const turns = chat.turns
    .filter((t) => t.user?.messageId !== messageId || t.blocks.length > 0)
    .map((t) =>
      t.blocks.some((b) => b.id === steer)
        ? { ...t, blocks: t.blocks.filter((b) => b.id !== steer) }
        : t,
    );
  return { ...chat, turns };
}

/** The message of a steer card that says "not delivered". */
export function undeliveredSteer(chat: Chat, messageId: MessageId): UserMessage | undefined {
  for (const turn of chat.turns)
    for (const b of turn.blocks)
      if (b.kind === "steer" && b.undelivered && b.message.messageId === messageId)
        return b.message;
  return undefined;
}

/** A chat read from its note showed this message as not sent, and the backend took it after all:
 *  its card says so no more. Only `chatFromNote` sets `unsent` on a card, so a turn a Stop settled
 *  here is left for `reopenStopped`. */
export function markTaken(chat: Chat, messageId: MessageId): Chat {
  let changed = false;
  let lastTaken = false;
  const turns = chat.turns.map((turn, i) => {
    const blocks = mapBlock(turn.blocks, `steer:${messageId}`, (b) => {
      if (b.kind !== "steer" || !b.undelivered) return b;
      const { undelivered: _undelivered, ...taken } = b;
      return taken;
    });
    if (blocks?.some((b, j) => b !== turn.blocks[j])) {
      changed = true;
      return { ...turn, blocks };
    }
    if (turn.user?.messageId !== messageId || !turn.user.unsent) return turn;
    changed = true;
    lastTaken = i === chat.turns.length - 1;
    const { unsent: _unsent, ...user } = turn.user;
    // a turn with nothing in it read as failed (`chatFromNote`)
    return { ...turn, user, ...(turn.blocks.length === 0 ? { status: "completed" as const } : {}) };
  });
  if (!changed) return chat;
  // the error of a later message stays
  return lastTaken && chat.error?.message === NOT_SENT
    ? { ...chat, turns, error: null, state: "idle" }
    : { ...chat, turns };
}

/** A Stop the backend took for a turn it then got: the turn settled as not sent runs after all,
 *  and is being stopped. */
export function reopenStopped(chat: Chat): Chat {
  const last = chat.turns[chat.turns.length - 1];
  if (!last || chat.error?.message !== NOT_SENT) return markCancelling(chat);
  const turns = [
    ...chat.turns.slice(0, -1),
    { ...last, status: "running" as const, finishedAt: null },
  ];
  return { ...chat, turns, error: null, state: "cancelling" };
}

/** A turn is running and takes a message into it (a starting or cancelling one does not). */
export const canSteer = (chat: Chat): boolean =>
  chat.state === "running" || chat.state === "awaiting-permission";

/** Stop has something to stop: a turn is busy, or a run of the chat goes on after it (a late run
 *  the call handed to Writer; `runs-in-flight`, from the session). `cardWaits`: a card of a followed
 *  chat waits, which can outlive its turn (`selectRemoteWaits`). */
export const canStop = (chat: Chat, cardWaits = false): boolean =>
  cardWaits ||
  isBusy(chat) ||
  (chat.runsInFlight ?? 0) > 0 ||
  // a followed chat has no session here: its transcript says that its host is in a turn
  (chat.remoteFollowing === true && isRunning(chat.turns[chat.turns.length - 1]));

export const isBusy = (chat: Chat): boolean =>
  chat.state === "running" ||
  chat.state === "awaiting-permission" ||
  chat.state === "cancelling" ||
  chat.state === "starting";

/** A turn is in flight, as the tab's spinner and the new chat page's dot show it: `isBusy`'s
 *  working states and a stream that is reconnecting (a permission wait is its own state). */
export const isWorking = (state: Chat["state"]): boolean =>
  state === "running" || state === "starting" || state === "cancelling" || state === "reconnecting";

/** Error kinds for which sending again cannot work until the user fixes something. */
export const BLOCKING_ERROR_KINDS = ["binary-not-found", "spawn-denied", "auth"] as const;

/** The chat takes no message from here now, a new one or one sent again: it is another device's or
 *  on its way there, its note is gone or being read, or its turn is being stopped. */
export const takesNoMessage = (chat: Chat): boolean =>
  chat.ownershipRefused === true ||
  chat.noteMissing === true ||
  chat.remotePending !== undefined ||
  chat.opening === true ||
  chat.state === "cancelling" ||
  chat.state === "reconnecting";

/** Sending again cannot work until the user fixes something. */
const isBlocked = (chat: Chat): boolean =>
  chat.state === "error" &&
  chat.error !== null &&
  (BLOCKING_ERROR_KINDS as readonly string[]).includes(chat.error.kind);

/** The chat is another device's, followed live, and that device takes messages from here. */
export const takesRemoteMessage = (chat: Chat): boolean =>
  chat.ownershipRefused === true &&
  chat.remoteFollowing === true &&
  chat.remoteInfo?.state === "remote-online" &&
  chat.remoteTakes !== undefined &&
  !chat.remoteTakes.noMessages &&
  chat.remotePending === undefined;

export const isComposerDisabled = (chat: Chat): boolean => {
  if (chat.ownershipRefused) return !takesRemoteMessage(chat);
  return takesNoMessage(chat) || isBlocked(chat);
};
