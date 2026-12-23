/**
 * Transport for the agent pane: the ONLY module that calls `invoke`/`listen` for agent
 * commands (spec 3.2). Everything above it talks to the `AgentClient` interface, so the pane runs
 * unchanged against the Tauri backend or the golden-replaying `mock-client.ts`.
 *
 * `createEventPump` is the receiving half: it orders the per-chat `seq` numbers (drops
 * duplicates, resynchronises through `agent_snapshot` on a gap) and batches events per animation
 * frame so a delta storm costs at most one store update per frame (spec 3.5).
 */
import {
  agentEvents,
  callAgent as call,
  type AgentArgs as Args,
  type AgentResult as Result,
} from "@features/agent/web/ipc";
import {
  type AgentBinaryInfo,
  type AgentEvent,
  type AgentEventEnvelope,
  type AgentSessionState,
  type CardWaitRow,
  type ChatAllowance,
  type ChatId,
  type HandOff,
} from "./events";

export type Unsubscribe = () => void;

export interface AgentClient {
  detectBinary(args: Args<"agent_detect_binary">): Promise<AgentBinaryInfo>;
  start(args: Args<"agent_start">): Promise<Result<"agent_start">>;
  /** Resolves once the backend took the message, naming what it will never write (`HandOff`). */
  send(args: Args<"agent_send">): Promise<HandOff>;
  /** Like `send`, but into the running turn at once instead of queued after it. */
  steer(args: Args<"agent_steer">): Promise<HandOff>;
  /** A plain line into the running turn at once (Enter while a turn runs). */
  queue(args: Args<"agent_queue">): Promise<HandOff>;
  /** Takes a waiting queued line back: true when it is gone, false when the CLI already took it. */
  unqueue(args: Args<"agent_unqueue">): Promise<boolean>;
  /** Stop. `stopped`: the backend found a turn to stop (it says so with events); else there was
   *  nothing to stop and the pane settles its own "Stopping…" (`settleStopWithNothing`). */
  cancel(args: Args<"agent_cancel">): Promise<HandOff>;
  permission(args: Args<"agent_permission">): Promise<void>;
  answerQuestion(args: Args<"agent_answer_question">): Promise<void>;
  answerSecret(args: Args<"agent_answer_secret">): Promise<void>;
  /** Opens the secret-entry window for the open request card (Save or Replace): the value is
   *  typed there, never in the pane. */
  openSecretEntry(args: Args<"agent_open_secret_entry">): Promise<void>;
  /** Opens the same window for a token the composer found, holding the value there. */
  openSecretEntryWithValue(args: Args<"agent_open_secret_entry_with_value">): Promise<void>;
  answerSecretRun(args: Args<"agent_answer_secret_run">): Promise<void>;
  revokeChatAllow(args: Args<"agent_revoke_chat_allow">): Promise<void>;
  setPermissionMode(args: Args<"agent_set_permission_mode">): Promise<void>;
  setModel(args: Args<"agent_set_model">): Promise<void>;
  reload(args: Args<"agent_reload">): Promise<Result<"agent_reload">>;
  close(args: Args<"agent_close">): Promise<HandOff>;
  turnChanges(args: Args<"agent_turn_changes">): Promise<Result<"agent_turn_changes">>;
  sessionChanges(args: Args<"agent_session_changes">): Promise<Result<"agent_session_changes">>;
  revertChanges(args: Args<"agent_revert_changes">): Promise<Result<"agent_revert_changes">>;
  listSkills(args: Args<"agent_list_skills">): Promise<Result<"agent_list_skills">>;
  snapshot(args: Args<"agent_snapshot">): Promise<Result<"agent_snapshot">>;
  /** Registers the one envelope listener; resolves once the subscription is live. */
  subscribe(handler: (envelope: AgentEventEnvelope) => void): Promise<Unsubscribe>;
}

/** The wire answers `null` for a command without a result; the pane's interface says `void`. */
const done = (p: Promise<unknown>): Promise<void> => p.then(() => undefined);

/** The model list commands. Not part of the chat transport (`AgentClient`): they run no chat, so
 *  the golden-replaying client has none. */
export interface AgentModelsClient {
  /** Asks the backend's program for its models now (no chat, no turn) and keeps the answer. */
  listModels(args: Args<"agent_list_models">): Promise<Result<"agent_list_models">>;
  /** The last list the program gave, read from the app data without running it; null: never. */
  knownModels(args: Args<"agent_known_models">): Promise<Result<"agent_known_models">>;
}

export const createTauriModelsClient = (): AgentModelsClient => ({
  listModels: (a) => call("agent_list_models", a),
  knownModels: (a) => call("agent_known_models", a),
});

export function createTauriAgentClient(): AgentClient {
  return {
    detectBinary: (a) => call("agent_detect_binary", a),
    start: (a) => call("agent_start", a),
    send: (a) => call("agent_send", a),
    steer: (a) => call("agent_steer", a),
    queue: (a) => call("agent_queue", a),
    unqueue: (a) => call("agent_unqueue", a),
    cancel: (a) => call("agent_cancel", a),
    permission: (a) => done(call("agent_permission", a)),
    answerQuestion: (a) => done(call("agent_answer_question", a)),
    answerSecret: (a) => done(call("agent_answer_secret", a)),
    openSecretEntry: (a) => done(call("agent_open_secret_entry", a)),
    openSecretEntryWithValue: (a) => done(call("agent_open_secret_entry_with_value", a)),
    answerSecretRun: (a) => done(call("agent_answer_secret_run", a)),
    revokeChatAllow: (a) => done(call("agent_revoke_chat_allow", a)),
    setPermissionMode: (a) => done(call("agent_set_permission_mode", a)),
    setModel: (a) => done(call("agent_set_model", a)),
    reload: (a) => call("agent_reload", a),
    close: (a) => call("agent_close", a),
    turnChanges: (a) => call("agent_turn_changes", a),
    sessionChanges: (a) => call("agent_session_changes", a),
    revertChanges: (a) => call("agent_revert_changes", a),
    listSkills: (a) => call("agent_list_skills", a),
    snapshot: (a) => call("agent_snapshot", a),
    subscribe: (handler) => agentEvents.listen("event", handler),
  };
}

// ---------------------------------------------------------------------------------------------
// Event pump: seq ordering plus per-frame batching

export type PumpOptions = {
  snapshot: AgentClient["snapshot"];
  /** One call per chat per frame with the new events in order and the last applied `seq`. */
  onBatch: (chatId: ChatId, events: AgentEvent[], lastSeq: number) => void;
  /** The backend's view of the session state after a resync (the events alone can miss it), and
   *  the chat's "Allow for this chat" list, which is session state too: the event that announced
   *  it may have left the ring. */
  onResync?: (
    chatId: ChatId,
    state: AgentSessionState,
    allowances: ChatAllowance[],
    cardWaits: CardWaitRow[],
    runsInFlight: number,
  ) => void;
  onResyncError?: (chatId: ChatId, error: unknown) => void;
  /** Defaults to `requestAnimationFrame`, falling back to a 16 ms timeout. */
  schedule?: (flush: () => void) => void;
};

type ChatPump = {
  last: number;
  resyncing: boolean;
  buffer: AgentEventEnvelope[];
  queue: AgentEvent[];
  scheduled: boolean;
};

export type EventPump = {
  push(envelope: AgentEventEnvelope): void;
  /** Declares that events up to `seq` are already applied (after loading a snapshot). */
  setLastSeq(chatId: ChatId, seq: number): void;
  forget(chatId: ChatId): void;
  /** Delivers queued events now (tests, unmount). */
  flush(): void;
};

const defaultSchedule = (flush: () => void) => {
  if (typeof requestAnimationFrame === "function") requestAnimationFrame(() => flush());
  else setTimeout(flush, 16);
};

export function createEventPump(opts: PumpOptions): EventPump {
  const schedule = opts.schedule ?? defaultSchedule;
  const chats = new Map<ChatId, ChatPump>();
  const get = (id: ChatId): ChatPump => {
    let c = chats.get(id);
    if (!c) {
      c = { last: 0, resyncing: false, buffer: [], queue: [], scheduled: false };
      chats.set(id, c);
    }
    return c;
  };

  function flushChat(id: ChatId, c: ChatPump) {
    c.scheduled = false;
    if (c.queue.length === 0) return;
    const events = c.queue;
    c.queue = [];
    opts.onBatch(id, events, c.last);
  }

  function accept(id: ChatId, c: ChatPump, env: AgentEventEnvelope) {
    c.last = env.seq;
    c.queue.push(env.event);
    if (!c.scheduled) {
      c.scheduled = true;
      schedule(() => flushChat(id, c));
    }
  }

  function drain(id: ChatId, c: ChatPump) {
    const pending = c.buffer.sort((a, b) => a.seq - b.seq);
    c.buffer = [];
    for (const env of pending) handle(id, c, env);
  }

  function resync(id: ChatId, c: ChatPump) {
    c.resyncing = true;
    opts
      .snapshot({ chatId: id, afterSeq: c.last })
      .then((snap) => {
        for (const env of [...snap.events].sort((a, b) => a.seq - b.seq))
          if (env.seq > c.last) accept(id, c, env);
        opts.onResync?.(id, snap.state, snap.allowances, snap.cardWaits, snap.runsInFlight);
      })
      .catch((error: unknown) => opts.onResyncError?.(id, error))
      .finally(() => {
        // The snapshot is the most the backend still has. A hole it could not fill (a ring that
        // already dropped those events, or a failed call) is accepted: resyncing again would loop.
        const first = c.buffer.reduce((m, e) => Math.min(m, e.seq), Infinity);
        if (Number.isFinite(first) && first > c.last + 1) c.last = first - 1;
        c.resyncing = false;
        drain(id, c);
      });
  }

  function handle(id: ChatId, c: ChatPump, env: AgentEventEnvelope) {
    if (c.resyncing) {
      c.buffer.push(env);
      return;
    }
    if (env.seq <= c.last) return; // duplicate
    if (env.seq === c.last + 1) {
      accept(id, c, env);
      return;
    }
    c.buffer.push(env); // gap
    resync(id, c);
  }

  return {
    push: (env) => handle(env.chatId, get(env.chatId), env),
    setLastSeq: (id, seq) => {
      get(id).last = seq;
    },
    forget: (id) => void chats.delete(id),
    flush: () => {
      for (const [id, c] of chats) flushChat(id, c);
    },
  };
}
