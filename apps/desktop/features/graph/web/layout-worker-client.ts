// The supervisor's side of the layout worker: builds the matrices once per run, sends them, applies
// each batch of positions to the graph and asks for the next, until stopped. A change to the graph's
// structure while it runs makes the matrices stale: the run stops (the owner, `layout.ts`, starts a
// fresh one after every structural change). Same contract as `FA2Layout`: start, stop, kill, running.
import { describeError, logger } from "@/lib/logger";
import { detectCommunities } from "./communities";
import { createLayoutHandler } from "./layout-worker-core";
import {
  applyPositions,
  nonFinitePositions,
  buildMatrices,
  type FA2Settings,
  type Matrices,
  type WorkerRequest,
  type WorkerResponse,
} from "./layout-protocol";
import type { GraphModel } from "./model";

/** The part of `Worker` the client uses (a fake in tests). `message` carries a reply; `error`
 *  means the worker could not start or died (its event carries a `message`, read by `errorText`). */
export interface WorkerLike {
  postMessage(message: WorkerRequest, transfer: Transferable[]): void;
  terminate(): void;
  addEventListener(
    type: "message" | "error",
    listener: (event: MessageEvent<WorkerResponse>) => void,
  ): void;
}

/** Why a worker failed, from its error event or a thrown value (never more than the message). */
const errorText = (event: unknown): string => {
  const m = (event as { message?: unknown } | null)?.message;
  return describeError(typeof m === "string" && m !== "" ? m : event).message;
};

/** One fact for the whole module: this webview refuses (or breaks) our worker. After the first
 *  failure every later layout and cluster job goes straight to the main thread. */
let workerBroken = false;
let startLogged = false;
let firstMessageLogged = false;
export const resetWorkerBroken = () => {
  workerBroken = false;
  startLogged = false;
  firstMessageLogged = false;
};

/** A worker that starts and never answers (blocked script, dead event loop) is as good as a
 *  failure, and is treated as one after this long. */
export const WORKER_SILENT_MS = 3000;
const now = () => performance.now();

/** Info lines of the worker's lifecycle, once per run of the app: created, then first reply. */
function noteStarted() {
  if (startLogged) return;
  startLogged = true;
  logger.log("info", "app", "graph layout worker started");
}
function noteFirstMessage(since: number) {
  if (firstMessageLogged) return;
  firstMessageLogged = true;
  logger.log(
    "info",
    "app",
    `graph layout worker first message after ${Math.round(now() - since)} ms`,
  );
}
/** `remember`: a worker that threw or fired an `error` event is broken for good. A silent one is
 *  not (a slow start, a busy machine): that run alone moves to the main thread. */
function markWorkerBroken(why: string, remember = true) {
  if (!remember) {
    logger.warn("app", `graph worker ${why}; this run uses the main thread`);
    return;
  }
  if (workerBroken) return;
  workerBroken = true;
  logger.warn("app", `graph worker ${why}; layout and clusters run on the main thread`);
}

/** Wall-clock work the inline layout does per timer tick (the rest of the tick is the browser's). */
export const INLINE_TICK_MS = 8;
/** And never more than this many per tick, whatever the clock says (small graphs, frozen clocks). */
export const INLINE_MAX_ITERATIONS = 20;
/** How long an inline layout runs before it stops as settled (it is ~20x slower than a worker). */
export const INLINE_RUN_MS = 3000;

/** The layout handler on this thread behind the worker's interface: the fallback for a webview that
 *  refuses the worker. Each timer tick runs ForceAtlas2 iterations until `INLINE_TICK_MS` is spent
 *  (at least one), so input and painting stay responsive even at 10,000 notes. */
export function createInlineWorker(clock: () => number = now): WorkerLike {
  const listeners = new Set<(event: MessageEvent<WorkerResponse>) => void>();
  let dead = false;
  let last: WorkerResponse | null = null;
  const handle = createLayoutHandler((message) => {
    last = message;
  }, 1);
  const deliver = () => {
    if (dead || !last) return;
    const data = last;
    last = null;
    for (const l of listeners) l({ data } as MessageEvent<WorkerResponse>);
  };
  return {
    postMessage: (message) => {
      setTimeout(() => {
        if (dead) return;
        const t0 = clock();
        handle(message);
        // Positions are updated in place (no transfer here): keep stepping while the tick has time.
        for (
          let i = 1;
          i < INLINE_MAX_ITERATIONS && last && "nodes" in last && clock() - t0 < INLINE_TICK_MS;
          i++
        ) {
          handle({ type: "step", nodes: last.nodes });
        }
        deliver();
      }, 0);
    },
    terminate: () => {
      dead = true;
      listeners.clear();
    },
    addEventListener: (type, listener) => {
      if (type === "message") listeners.add(listener);
    },
  };
}

const STRUCTURE_EVENTS = ["nodeAdded", "nodeDropped", "edgeAdded", "edgeDropped"] as const;

export function createWorkerSupervisor(
  graph: GraphModel,
  settings: FA2Settings,
  spawn: () => WorkerLike,
) {
  let worker: WorkerLike | null = null;
  let inline = false;
  let killed = false;
  let inlineTimer: ReturnType<typeof setTimeout> | null = null;
  let silentTimer: ReturnType<typeof setTimeout> | null = null;
  let startedAt = 0;
  let heard = false;
  let matrices: Matrices | null = null;
  let running = false;
  let stale = false;
  const markStale = () => {
    stale = true;
  };

  const clearSilent = () => {
    if (silentTimer) clearTimeout(silentTimer);
    silentTimer = null;
  };
  const onMessage = (event: MessageEvent<WorkerResponse>) => {
    if (!heard) {
      heard = true;
      clearSilent();
      noteFirstMessage(startedAt);
    }
    if (!running || !matrices || !("nodes" in event.data)) return;
    const nodes = event.data.nodes;
    // A divergent step must not reach the canvas (one NaN blanks it): keep the last good
    // positions, stop, and say so (counts only).
    const bad = nonFinitePositions(nodes);
    if (bad > 0) {
      logger.warn("app", `graph layout stopped: ${bad} of ${graph.order} positions not finite`);
      running = false;
      return;
    }
    if (stale || !applyPositions(graph, matrices.keys, nodes)) {
      running = false;
      return;
    }
    worker?.postMessage({ type: "step", nodes }, [nodes.buffer]);
  };

  const useInline = (why: string, remember = true) => {
    markWorkerBroken(why, remember);
    inline = true;
    worker = createInlineWorker();
  };

  // The worker script failed to load or crashed: switch to the inline worker and carry on.
  const onError = (event: unknown, remember = true) => {
    if (killed) return;
    clearSilent();
    const wasRunning = running;
    worker?.terminate();
    worker = null;
    matrices = null;
    running = false;
    detach();
    useInline(`failed (${errorText(event)})`, remember);
    if (wasRunning) api.start();
  };

  const detach = () => {
    for (const e of STRUCTURE_EVENTS) graph.removeListener(e, markStale);
  };

  const api = {
    start() {
      if (running) return;
      if (!worker) {
        if (workerBroken) useInline("is unavailable");
        else {
          try {
            worker = spawn();
          } catch (e) {
            useInline(`could not start (${errorText(e)})`);
          }
        }
      }
      if (!worker) return;
      if (matrices === null) {
        worker.addEventListener("message", onMessage);
        if (!inline) worker.addEventListener("error", onError);
      }
      matrices = buildMatrices(graph);
      stale = false;
      for (const e of STRUCTURE_EVENTS) graph.on(e, markStale);
      running = true;
      if (!inline && !heard) {
        noteStarted();
        startedAt = now();
        clearSilent();
        silentTimer = setTimeout(() => {
          // A reply landing on this very tick wins: look again after the queued tasks.
          silentTimer = setTimeout(() => {
            silentTimer = null;
            if (!heard)
              onError({ message: `silent, no message within ${WORKER_SILENT_MS} ms` }, false);
          }, 0);
        }, WORKER_SILENT_MS);
      }
      if (inline) {
        // The inline layout is slow: it runs a bounded time, then stops as settled.
        if (inlineTimer) clearTimeout(inlineTimer);
        inlineTimer = setTimeout(() => api.stop(), INLINE_RUN_MS);
      }
      worker.postMessage({ type: "init", nodes: matrices.nodes, edges: matrices.edges, settings }, [
        matrices.nodes.buffer,
        matrices.edges.buffer,
      ]);
    },
    stop() {
      running = false;
      clearSilent();
      if (inlineTimer) clearTimeout(inlineTimer);
      inlineTimer = null;
      detach();
    },
    kill() {
      killed = true;
      api.stop();
      worker?.terminate();
      worker = null;
      matrices = null;
    },
    isRunning: () => running,
  };
  return api;
}

/** The real worker, a module worker bundled as its own file. */
export const spawnLayoutWorker = (): WorkerLike =>
  new Worker(new URL("./layout.worker.ts", import.meta.url), { type: "module" }) as WorkerLike;

/** Runs community detection in a fresh worker (the same module as the layout, so the CSP needs
 *  nothing new), then ends it. Resolves with the community of each node. A worker that cannot start
 *  or errors is logged and the detection runs here instead (the answer is the same code). */
export function detectInWorker(
  order: number,
  edges: Float32Array,
  spawn: () => WorkerLike = spawnLayoutWorker,
): { result: Promise<Int32Array>; cancel: () => void } {
  let cancel = () => {};
  const result = new Promise<Int32Array>((resolve, reject) => {
    let settled = false;
    let timer: ReturnType<typeof setTimeout> | null = null;
    let silent: ReturnType<typeof setTimeout> | null = null;
    let worker: WorkerLike | null = null;
    // The transfer detaches `edges`: keep a copy for the fallback.
    const copy = edges.slice();
    const inline = (why: string, remember = true) => {
      if (settled) return;
      markWorkerBroken(why, remember);
      timer = setTimeout(() => {
        settled = true;
        resolve(detectCommunities(order, copy));
      }, 0);
    };
    cancel = () => {
      if (timer !== null) clearTimeout(timer);
      if (silent) clearTimeout(silent);
      worker?.terminate();
      if (!settled) {
        settled = true;
        reject(new Error("cancelled"));
      }
    };
    if (workerBroken) return inline("is unavailable");
    try {
      worker = spawn();
    } catch (e) {
      return inline(`could not start (${errorText(e)})`);
    }
    const w = worker;
    noteStarted();
    const startedAt = now();
    let heard = false;
    silent = setTimeout(() => {
      // A reply landing on this very tick wins: look again after the queued tasks.
      silent = setTimeout(() => {
        if (heard || settled) return;
        w.terminate();
        inline(`silent, no message within ${WORKER_SILENT_MS} ms`, false);
      }, 0);
    }, WORKER_SILENT_MS);
    w.addEventListener("message", (event) => {
      heard = true;
      if (silent) clearTimeout(silent);
      noteFirstMessage(startedAt);
      if (settled) return;
      w.terminate();
      settled = true;
      if ("communities" in event.data) resolve(event.data.communities);
      else reject(new Error("unexpected worker reply"));
    });
    w.addEventListener("error", (event) => {
      if (silent) clearTimeout(silent);
      w.terminate();
      inline(`failed (${errorText(event)})`);
    });
    w.postMessage({ type: "cluster", order, edges }, [edges.buffer]);
  });
  return { result, cancel: () => cancel() };
}
