/**
 * Where the time of opening a chat or switching to one goes (spec 3.5). One trace is live at a
 * time: the store starts it for a chat, the transcript of that chat marks its first commit and
 * first paint, and every IPC the open fires reports its duration through `traceIpc`. Debug level
 * lists every stage; a switch that takes over a second (to the first paint) is also logged once at
 * info with the same breakdown. A chat that never draws a transcript (an empty one shows its
 * start screen) never paints a trace: it expires after `EXPIRE_MS` and logs nothing, so no
 * "slow" line comes minutes later. Marks of another chat are ignored. Stage names, counts and
 * durations only: never a title, a path or any text.
 */
import { logger } from "@/lib/logger";

export const SLOW_OPEN_MS = 1000;
export const EXPIRE_MS = 10_000;
const SOURCE = "agent-open";

type Trace = {
  chatId: string;
  /** `switch` (a tab already open) or `open` (a saved chat, read from disk). */
  kind: "switch" | "open";
  t0: number;
  marks: [string, number][];
  turns: number | null;
  ipc: string[];
};

let live: Trace | null = null;
const now = () => performance.now();
const ms = (n: number) => `${Math.round(n)}ms`;

/** The live trace of `chatId`, unless it is another chat's or too old to mean anything. */
function liveFor(chatId: string): Trace | null {
  if (live && now() - live.t0 > EXPIRE_MS) live = null;
  return live && live.chatId === chatId ? live : null;
}

/** A new trace for `chatId`; the previous one, if it never reached a paint, is dropped. */
export function beginOpenTrace(chatId: string, kind: Trace["kind"]): void {
  // a click on a chat that is already being opened is part of the same wait: the first click's
  // start stands, or the time logged would understate what the user waited
  const same = liveFor(chatId);
  if (kind === "open" && same?.kind === "open") return;
  live = { chatId, kind, t0: now(), marks: [], turns: null, ipc: [] };
}

/** A stage of `chatId`'s trace reached, once per name, with the time since it began. */
export function markOpen(chatId: string, stage: string, turns?: number): void {
  const t = liveFor(chatId);
  if (!t || t.marks.some(([s]) => s === stage)) return;
  t.marks.push([stage, now() - t.t0]);
  if (turns !== undefined) t.turns = turns;
}

/** The first paint after the commit: ends `chatId`'s trace. */
export function finishOpenTrace(chatId: string): void {
  const t = liveFor(chatId);
  if (!t) return;
  live = null;
  const total = now() - t.t0;
  const stages = t.marks.map(([s, at]) => `${s} ${ms(at)}`).join(", ");
  const ipc = t.ipc.length > 0 ? `; ipc: ${t.ipc.join(", ")}` : "";
  const text = `${t.kind}: ${ms(total)} to first paint (${stages})${t.turns === null ? "" : `, ${t.turns} turns`}${ipc}`;
  logger.log(total > SLOW_OPEN_MS ? "info" : "debug", SOURCE, text);
}

/** `promise` with its duration recorded under `name` (in the live trace, else a debug line). */
export function traceIpc<T>(name: string, promise: Promise<T>): Promise<T> {
  const start = now();
  const trace = live;
  logger.log("debug", SOURCE, `ipc ${name}: called`);
  const done = () => {
    const took = now() - start;
    logger.log("debug", SOURCE, `ipc ${name}: settled after ${ms(took)}`);
    if (trace && live === trace) trace.ipc.push(`${name} ${ms(took)}`);
    else logger.log(took > SLOW_OPEN_MS ? "info" : "debug", SOURCE, `ipc ${name} ${ms(took)}`);
  };
  void promise.then(done, done);
  return promise;
}
